//! Alembic's settings, shared by every window. They're saved in the same files that the
//! desktop app and command line use.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use gpui::{App, AppContext as _, Context, Entity, Global};
use libalembic::client_config::LaunchCommand;
use libalembic::community::CommunityServer;
use libalembic::scanner::{Discovery, Found};
use libalembic::settings::{Account, AlembicSettings, ClientConfigType, ServerInfo};

use crate::checks::{Check, Report};
use crate::graphics::Graphics;
use crate::map::MapData;
use crate::profile::{Identities, Profile};

/// Things that setting up needs from outside, so that they can be faked. The first
/// three are slow.
#[derive(Clone, Copy)]
pub struct Sources {
    pub discover: fn() -> Discovery,
    pub locate: fn(&Path) -> Result<Found>,
    pub community: fn() -> Result<Vec<CommunityServer>>,
    /// Whether we're allowed to record the screen, and asking to be.
    pub can_record: fn() -> bool,
    pub ask_to_record: fn(),
    /// Check the game's settings, and put one thing in them right. Both can be slow.
    pub look: fn(&ClientConfigType) -> Report,
    pub fix: fn(&ClientConfigType, Check) -> Result<()>,
    /// Open the files of a game client that maps are drawn from. Also slow.
    pub map: fn(&ClientConfigType) -> Result<Box<dyn MapData>>,
}

pub struct Config {
    pub settings: AlembicSettings,
    pub sources: Sources,
    /// Whether to save changes, or only keep them until we exit.
    saved: bool,
    /// How many clients are running. The game client can't be changed under them.
    pub running: usize,
    /// What draws the game on Linux. The wall saves this with its own choices.
    pub graphics: Graphics,
    /// Who the player is, and their accounts that need no password.
    pub profile: Profile,
    /// Why the last change wasn't saved.
    pub error: Option<String>,
    /// How the game's settings are, for the client in use. None until they've been checked.
    pub report: Option<Report>,
    /// Which client the report is for.
    report_for: Option<ClientKey>,
    /// Whether they're being checked, and whether to do that again after that.
    looking: bool,
    look_again: bool,
    /// What's being put right in them, and why the last one wasn't.
    pub fixing: Option<Check>,
    pub fix_problem: Option<String>,
}

struct Shared(Entity<Config>);
impl Global for Shared {}

/// What identifies the client that a settings report belongs to.
type ClientKey = (PathBuf, Option<LaunchCommand>);

fn client_key(client: &ClientConfigType) -> ClientKey {
    (
        client.client_path().to_path_buf(),
        client.launch_command().cloned(),
    )
}

impl Config {
    /// Read the settings from disk.
    pub fn load(sources: Sources, identities: Arc<dyn Identities>) -> Result<Self> {
        let mut settings = AlembicSettings::new();
        settings.load()?;
        Ok(Self {
            saved: true,
            ..Self::unsaved(settings, sources, identities)
        })
    }

    pub fn unsaved(
        settings: AlembicSettings,
        sources: Sources,
        identities: Arc<dyn Identities>,
    ) -> Self {
        Self {
            settings,
            sources,
            saved: false,
            running: 0,
            graphics: Graphics::default(),
            profile: Profile::new(identities),
            error: None,
            report: None,
            report_for: None,
            looking: false,
            look_again: false,
            fixing: None,
            fix_problem: None,
        }
    }

    pub fn share(self, cx: &mut App) -> Entity<Self> {
        let config = cx.new(|_| self);
        cx.set_global(Shared(config.clone()));
        config
    }

    pub fn shared(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    /// Change the settings, and save them. `change` should find what it's changing by
    /// its contents, not its index: the desktop app may have edited the files, so we
    /// read them again first.
    pub fn edit(&mut self, change: impl FnOnce(&mut AlembicSettings), cx: &mut Context<Self>) {
        self.error = None;
        let before = self.client().map(client_key);
        if self.saved {
            let mut latest = AlembicSettings::new();
            match latest.load() {
                Ok(()) => self.settings = latest,
                Err(error) => {
                    // Saving now would overwrite whatever is in there.
                    self.error = Some(format!("Couldn't read the settings: {error:#}"));
                    cx.notify();
                    return;
                }
            }
        }
        change(&mut self.settings);
        if before != self.client().map(client_key) {
            self.report = None;
            self.report_for = None;
            self.fix_problem = None;
        }
        if self.saved
            && let Err(error) = self.settings.save()
        {
            self.error = Some(format!("Couldn't save the settings: {error:#}"));
        }
        cx.notify();
    }

    pub fn choose_graphics(&mut self, graphics: Graphics, cx: &mut Context<Self>) {
        self.graphics = graphics;
        cx.notify();
    }

    /// The client to launch: the selected one, or the first that this system runs.
    pub fn client(&self) -> Option<&ClientConfigType> {
        let selected = self.settings.get_selected_client();
        let mut clients = selected.into_iter().chain(&self.settings.clients);
        clients.find(|client| client.runs_here())
    }

    /// Check the game's settings, in the background. The game writes them itself, so this is
    /// called whenever it may have.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client().cloned() else {
            self.report_for = None;
            if self.report.take().is_some() {
                cx.notify();
            }
            return;
        };
        let key = client_key(&client);
        if self.report_for.as_ref().is_some_and(|known| known != &key) {
            self.report = None;
            self.report_for = None;
            self.fix_problem = None;
            cx.notify();
        }
        if self.looking {
            self.look_again = true;
            return;
        }
        self.looking = true;
        let look = self.sources.look;
        let report = cx.background_executor().spawn(async move { look(&client) });
        cx.spawn(async move |this, cx| {
            let report = report.await;
            let _ = this.update(cx, |config, cx| {
                config.looking = false;
                if std::mem::take(&mut config.look_again) {
                    // It could have been for another client.
                    return config.look(cx);
                }
                if config.client().map(client_key).as_ref() == Some(&key) {
                    // Everyone hears about it, so only if there's news.
                    if config.report.as_ref() != Some(&report) {
                        config.report = Some(report);
                        cx.notify();
                    }
                    config.report_for = Some(key);
                } else {
                    // The client changed while this was being checked.
                    config.look(cx);
                }
            });
        })
        .detach();
    }

    /// Put one thing right in the game's settings, in the background.
    pub fn fix(&mut self, check: Check, cx: &mut Context<Self>) {
        let Some(client) = self.client().cloned().filter(|_| self.fixing.is_none()) else {
            return;
        };
        let key = client_key(&client);
        if self.report_for.as_ref() != Some(&key) {
            return;
        }
        self.fixing = Some(check);
        self.fix_problem = None;
        cx.notify();
        let fix = self.sources.fix;
        let fixed = cx
            .background_executor()
            .spawn(async move { fix(&client, check) });
        cx.spawn(async move |this, cx| {
            let fixed = fixed.await;
            let _ = this.update(cx, |config, cx| {
                config.fixing = None;
                config.fix_problem = if config.client().map(client_key).as_ref() == Some(&key) {
                    fixed.err().map(|error| format!("{error:#}."))
                } else {
                    None
                };
                config.look(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn use_client(&mut self, client: ClientConfigType, cx: &mut Context<Self>) {
        self.edit(|settings| settings.use_client(client), cx);
    }

    pub fn remove_client(&mut self, client: &ClientConfigType, cx: &mut Context<Self>) {
        self.edit(
            |settings| {
                if let Some(i) = settings.find_client(client) {
                    settings.remove_client(i);
                }
            },
            cx,
        );
    }

    /// Choose the DLL to inject into the client that's in use.
    pub fn select_dll(&mut self, dll: Option<usize>, cx: &mut Context<Self>) {
        let Some(client) = self.client().cloned() else {
            return;
        };
        self.edit(
            |settings| {
                if let Some(i) = settings.find_client(&client) {
                    let dll = dll.filter(|dll| *dll < settings.clients[i].dlls().len());
                    settings.select_dll_for_client(i, dll);
                }
            },
            cx,
        );
    }

    pub fn add_server(&mut self, server: ServerInfo, cx: &mut Context<Self>) {
        self.edit(
            |settings| {
                if !settings.servers.contains(&server) {
                    settings.servers.push(server);
                }
            },
            cx,
        );
    }

    /// Remove a server and its accounts.
    pub fn remove_server(&mut self, server: &ServerInfo, cx: &mut Context<Self>) {
        self.edit(
            |settings| {
                if let Some(i) = settings.servers.iter().position(|known| known == server) {
                    settings.remove_server(i);
                }
            },
            cx,
        );
    }

    /// Add an account to a server, or change its password.
    pub fn add_account(
        &mut self,
        server: &ServerInfo,
        username: String,
        password: String,
        cx: &mut Context<Self>,
    ) {
        self.edit(
            |settings| {
                let Some(i) = settings.servers.iter().position(|known| known == server) else {
                    return;
                };
                let mut accounts = settings.accounts.iter_mut();
                match accounts.find(|a| a.server_index == i && a.username == username) {
                    Some(account) => account.password = password,
                    None => settings.accounts.push(Account {
                        server_index: i,
                        username,
                        password,
                    }),
                }
            },
            cx,
        );
    }

    pub fn remove_account(&mut self, server: &ServerInfo, username: &str, cx: &mut Context<Self>) {
        self.edit(
            |settings| {
                let position = settings.accounts.iter().position(|account| {
                    settings.servers.get(account.server_index) == Some(server)
                        && account.username == username
                });
                if let Some(i) = position {
                    settings.remove_account(i);
                }
            },
            cx,
        );
    }

    /// Remember that setup was finished or skipped, so it isn't shown next time.
    pub fn finish_setup(&mut self, cx: &mut Context<Self>) {
        self.edit(|settings| settings.is_configured = true, cx);
    }
}
