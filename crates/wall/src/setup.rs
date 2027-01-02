//! The panes that set up the app. The wizard shows them one at a time, and the Settings
//! window shows them all, so anything you can set in one you can set in the other.

use std::time::Duration;

use anyhow::Result;
use gpui::{
    AnyElement, Context, Entity, PathPromptOptions, PromptLevel, Render, SharedString, Window, div,
    prelude::*, px, rgb,
};
use libalembic::command_line::login_arguments;
use libalembic::community::CommunityServer;
use libalembic::scanner::Discovery;
use libalembic::settings::{ClientConfigType, ServerInfo};

use crate::checks::Finding;
use crate::config::Config;
use crate::graphics::Graphics;
use crate::text_field::{Submitted, TextField};
use crate::ui::{BAD, BORDER, CHOSEN, GOOD, HOVER, MUTED, WARNING, button, main_button, pill};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pane {
    Client,
    Game,
    Recording,
    Servers,
    Accounts,
}

impl Pane {
    /// The ones for this system. Only macOS needs permission to record the screen.
    pub fn all() -> &'static [Pane] {
        if cfg!(target_os = "macos") {
            &[
                Pane::Client,
                Pane::Game,
                Pane::Recording,
                Pane::Servers,
                Pane::Accounts,
            ]
        } else {
            &[Pane::Client, Pane::Game, Pane::Servers, Pane::Accounts]
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Pane::Client => "Game Client",
            Pane::Game => "Game Settings",
            Pane::Recording => "Screen Recording",
            Pane::Servers => "Servers",
            Pane::Accounts => "Accounts",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Pane::Client => {
                if cfg!(target_os = "windows") {
                    "Alembic runs the Asheron's Call client that's installed on this computer."
                } else {
                    "Alembic runs the Asheron's Call client that's installed in one of your Wine prefixes."
                }
            }
            Pane::Game => {
                "Some of the game's own settings keep Alembic from showing your clients, or from running several. Nothing is changed until you click Fix."
            }
            Pane::Recording => {
                "Alembic shows your clients by recording their windows, which macOS needs your permission for. It doesn't record anything else, and nothing is saved."
            }
            Pane::Servers => "Pick from the community's list of servers, or add your own.",
            Pane::Accounts => {
                "Add each account you play. Many servers create an account the first time you log in with a new name."
            }
        }
    }
}

/// Something that's fetched in the background.
enum Loading<T> {
    Not,
    Started,
    Done(T),
}

const CREATING: &str = "Still creating your account. Give it a moment.";
const LOOKING: &str = "Still looking for the game. Give it a moment.";

pub struct Panes {
    config: Entity<Config>,
    pane: Pane,
    /// Whether to point out the client that the wizard will use if you don't pick one.
    suggest: bool,

    discovery: Loading<Discovery>,
    community: Loading<Result<Vec<CommunityServer>>>,

    server_name: Entity<TextField>,
    server_host: Entity<TextField>,
    server_port: Entity<TextField>,
    /// Which server the account being added is on.
    account_server: usize,
    username: Entity<TextField>,
    password: Entity<TextField>,
    /// For a new account that belongs to their identity.
    identity_server: Entity<TextField>,
    identity_account: Entity<TextField>,
    /// Whether an account is being created, and its name.
    creating: bool,
    submitted: String,
    /// What's wrong with what was picked or typed.
    problem: Option<SharedString>,
}

impl Panes {
    pub fn new(pane: Pane, suggest: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field =
            |placeholder, cx: &mut Context<Self>| cx.new(|cx| TextField::new(placeholder, cx));
        let config = Config::shared(cx);
        cx.observe(&config, |panes: &mut Self, config, cx| {
            let profile = &config.read(cx).profile;
            let (creating, failed) = (profile.creating, profile.problem.is_some());
            if std::mem::replace(&mut panes.creating, creating) && !creating {
                panes.problem.take_if(|problem| *problem == CREATING);
                // They may have typed another one by now.
                let submitted = std::mem::take(&mut panes.submitted);
                let name = &panes.identity_account;
                if !failed && name.read(cx).text().trim() == submitted {
                    name.update(cx, |name, cx| name.set_text("", cx));
                }
            }
            cx.notify();
        })
        .detach();
        let mut panes = Self {
            config,
            pane,
            suggest,
            discovery: Loading::Not,
            community: Loading::Not,
            server_name: field("Name", cx),
            server_host: field("Address", cx),
            server_port: field("Port", cx),
            account_server: 0,
            username: field("Account name", cx),
            password: cx.new(|cx| TextField::new("Password", cx).secret()),
            identity_server: field("Server, like server.example.org", cx),
            identity_account: field("Account name", cx),
            creating: false,
            submitted: String::new(),
            problem: None,
        };
        panes
            .server_port
            .update(cx, |port, cx| port.set_text("9000", cx));
        for field in [&panes.server_name, &panes.server_host, &panes.server_port] {
            cx.subscribe_in(field, window, |panes, _, _: &Submitted, window, cx| {
                panes.add_server(window, cx);
            })
            .detach();
        }
        for field in [&panes.identity_server, &panes.identity_account] {
            cx.subscribe_in(field, window, |panes, _, _: &Submitted, _, cx| {
                panes.create_account(cx);
            })
            .detach();
        }
        for field in [&panes.username, &panes.password] {
            cx.subscribe_in(field, window, |panes, _, _: &Submitted, window, cx| {
                panes.add_account(window, cx);
            })
            .detach();
        }
        // macOS doesn't say when permission is given, so keep checking.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let checked = this.update(cx, |panes, cx| {
                    if panes.pane == Pane::Recording {
                        cx.notify();
                    }
                });
                if checked.is_err() {
                    return;
                }
            }
        })
        .detach();
        panes.show(pane, cx);
        panes
    }

    pub fn pane(&self) -> Pane {
        self.pane
    }

    pub fn show(&mut self, pane: Pane, cx: &mut Context<Self>) {
        self.pane = pane;
        self.problem = None;
        match pane {
            Pane::Client if matches!(self.discovery, Loading::Not) => self.discover(cx),
            Pane::Game => self.config.update(cx, |config, cx| config.look(cx)),
            Pane::Servers if matches!(self.community, Loading::Not) => self.fetch_servers(cx),
            _ => {}
        }
        cx.notify();
    }

    /// Finish with the current pane, taking what was suggested or typed but not added.
    /// Returns false if there's something wrong with it.
    pub fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.problem = None;
        let typed = |fields: &[&Entity<TextField>], cx: &Context<Self>| {
            fields
                .iter()
                .any(|field| !field.read(cx).text().trim().is_empty())
        };
        match self.pane {
            Pane::Client => {
                let looking = matches!(self.discovery, Loading::Started);
                if looking && self.suggest && self.config.read(cx).client().is_none() {
                    self.problem = Some(LOOKING.into());
                    cx.notify();
                    return false;
                }
                if let Some(found) = self.suggested(cx) {
                    self.use_client(found, cx);
                }
                true
            }
            Pane::Game | Pane::Recording => true,
            Pane::Servers => {
                !typed(&[&self.server_name, &self.server_host], cx) || self.add_server(window, cx)
            }
            Pane::Accounts => {
                let profile = &self.config.read(cx).profile;
                if profile.creating {
                    self.problem = Some(CREATING.into());
                    cx.notify();
                    return false;
                }
                if profile.is_signed_in() && typed(&[&self.identity_account], cx) {
                    // The name goes away once that worked.
                    self.create_account(cx);
                    return false;
                }
                !typed(&[&self.username, &self.password], cx) || self.add_account(window, cx)
            }
        }
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        self.discovery = Loading::Started;
        let discover = self.config.read(cx).sources.discover;
        let discovery = cx.background_executor().spawn(async move { discover() });
        cx.spawn(async move |this, cx| {
            let discovery = discovery.await;
            let _ = this.update(cx, |panes, cx| {
                panes.discovery = Loading::Done(discovery);
                if panes
                    .problem
                    .as_ref()
                    .is_some_and(|problem| problem == LOOKING)
                {
                    panes.problem = None;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn fetch_servers(&mut self, cx: &mut Context<Self>) {
        self.community = Loading::Started;
        let fetch = self.config.read(cx).sources.community;
        let servers = cx.background_executor().spawn(async move { fetch() });
        cx.spawn(async move |this, cx| {
            let servers = servers.await;
            let _ = this.update(cx, |panes, cx| {
                panes.community = Loading::Done(servers);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The client to use if none has been picked. Never one that wouldn't run.
    fn suggested(&self, cx: &Context<Self>) -> Option<ClientConfigType> {
        let Loading::Done(discovery) = &self.discovery else {
            return None;
        };
        if !self.suggest || self.config.read(cx).client().is_some() {
            return None;
        }
        let best = discovery.clients.first()?;
        best.warning().is_none().then(|| best.config.clone())
    }

    fn use_client(&mut self, client: ClientConfigType, cx: &mut Context<Self>) {
        self.problem = None;
        self.config
            .update(cx, |config, cx| config.use_client(client, cx));
        cx.notify();
    }

    fn choose_client(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        let locate = self.config.read(cx).sources.locate;
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let found = cx.background_executor().spawn(async move { locate(&path) });
            let found = found.await;
            let _ = this.update(cx, |panes, cx| match found {
                Ok(found) => {
                    let warning = found.warning();
                    panes.use_client(found.config, cx);
                    panes.problem = warning.map(Into::into);
                }
                Err(error) => {
                    panes.problem = Some(format!("{error:#}").into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Add the server that's been typed in. Returns whether it was fine.
    fn add_server(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = |field: &Entity<TextField>| field.read(cx).text().trim().to_string();
        let server = ServerInfo {
            name: text(&self.server_name),
            hostname: text(&self.server_host),
            port: text(&self.server_port),
        };
        self.problem = if server.hostname.is_empty() || server.name.is_empty() {
            Some("A server needs a name and an address.".into())
        } else if server
            .hostname
            .contains(|c: char| c.is_whitespace() || c == ':' || c == '/')
        {
            Some(
                "The address should be just a host name or IP address, like play.example.com."
                    .into(),
            )
        } else if !server.port.parse::<u16>().is_ok_and(|port| port != 0) {
            Some("The port should be a number, usually 9000.".into())
        } else {
            None
        };
        cx.notify();
        if self.problem.is_some() {
            return false;
        }
        self.config
            .update(cx, |config, cx| config.add_server(server, cx));
        for field in [&self.server_name, &self.server_host] {
            field.update(cx, |field, cx| field.set_text("", cx));
        }
        self.server_name
            .update(cx, |name, cx| name.focus(window, cx));
        true
    }

    /// Add the account that's been typed in. Returns whether it was fine.
    fn add_account(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let servers = &self.config.read(cx).settings.servers;
        let server = servers
            .get(self.account_server)
            // As the pane shows it, if servers have been removed since it was picked.
            .or(servers.last())
            .cloned();
        let username = self.username.read(cx).text().trim().to_string();
        let password = self.password.read(cx).text().to_string();
        cx.notify();
        let Some(server) = server else {
            self.problem = Some("Add a server first.".into());
            return false;
        };
        if username.is_empty() || password.is_empty() {
            self.problem = Some("An account needs a name and a password.".into());
            return false;
        }
        if let Err(error) = login_arguments(&server.hostname, &server.port, &username, &password) {
            self.problem = Some(format!("{error}.").into());
            return false;
        }
        self.problem = None;
        self.config.update(cx, |config, cx| {
            config.add_account(&server, username, password, cx);
        });
        for field in [&self.username, &self.password] {
            field.update(cx, |field, cx| field.set_text("", cx));
        }
        self.username.update(cx, |name, cx| name.focus(window, cx));
        true
    }

    /// Ask before removing something that can't be found again.
    fn confirm(
        &self,
        question: String,
        detail: &str,
        remove: impl FnOnce(&mut Config, &mut Context<Config>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answers = ["Remove", "Cancel"];
        let answer = window.prompt(PromptLevel::Warning, &question, Some(detail), &answers, cx);
        let config = self.config.clone();
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(0) {
                config.update(cx, remove);
            }
        })
        .detach();
    }

    fn client_pane(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = self.config.read(cx);
        let chosen = config.client().cloned().or(self.suggested(cx));
        let locked = config.running > 0;

        // Clients in the config, then others that were found.
        let configured = config.settings.clients.iter();
        let mut rows: Vec<(ClientConfigType, Option<&str>, bool)> = configured
            .filter(|client| client.runs_here())
            .map(|client| (client.clone(), None, true))
            .collect();
        if let Loading::Done(discovery) = &self.discovery {
            for found in &discovery.clients {
                match rows
                    .iter_mut()
                    .find(|(known, ..)| known.is_same(&found.config))
                {
                    Some((_, note, _)) => *note = found.warning(),
                    None => rows.push((found.config.clone(), found.warning(), false)),
                }
            }
        }

        let mut pane = Vec::new();
        let none = rows.is_empty();
        let list = rows
            .into_iter()
            .enumerate()
            .map(|(i, (client, note, saved))| {
                let chosen = chosen
                    .as_ref()
                    .is_some_and(|chosen| chosen.is_same(&client));
                let (title, detail) = describe(&client);
                let remove = client.clone();
                row(("client-row", i), chosen)
                    .when(!locked, |row| {
                        row.cursor_pointer()
                            .on_click(cx.listener(move |panes, _, _, cx| {
                                panes.use_client(client.clone(), cx);
                            }))
                    })
                    .child(radio(chosen))
                    .child(details(title, detail).children(
                        note.map(|note| div().text_xs().text_color(rgb(WARNING)).child(note)),
                    ))
                    .when(saved && !locked, |row| {
                        row.child(
                            remove_button(i).on_click(cx.listener(move |panes, _, _, cx| {
                                // Not also a click on the row, which would add it back.
                                cx.stop_propagation();
                                let client = remove.clone();
                                panes
                                    .config
                                    .update(cx, |config, cx| config.remove_client(&client, cx));
                            })),
                        )
                    })
            });
        pane.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(list)
                .into_any_element(),
        );

        match &self.discovery {
            Loading::Started => pane.push(muted("Looking for Asheron's Call…")),
            Loading::Done(discovery) if !discovery.without_wine.is_empty() => {
                let prefixes = discovery.without_wine.iter().map(|p| tilde(&p.display().to_string()));
                pane.push(note(
                    WARNING,
                    format!(
                        "Found the client in {}, but not the Wine that runs it. Install that Wine, then scan again.",
                        prefixes.collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
            Loading::Done(_) if none => pane.push(note(
                WARNING,
                if cfg!(target_os = "windows") {
                    "Couldn't find Asheron's Call. If it's installed, choose its folder. If not, install it, then scan again.".into()
                } else {
                    "Couldn't find Asheron's Call. If it's installed, choose its Wine prefix. If not, install it with Wine, then scan again.".into()
                },
            )),
            _ => {}
        }
        if locked {
            pane.push(muted("Close your running clients to change this."));
        }
        pane.push(
            div()
                .flex()
                .gap_2()
                .when(!locked, |buttons| {
                    buttons.child(
                        button("choose-client", "Choose…")
                            .on_click(cx.listener(|panes, _, _, cx| panes.choose_client(cx))),
                    )
                })
                .child(
                    button("scan", "Scan Again").on_click(cx.listener(|panes, _, _, cx| {
                        panes.problem = None;
                        panes.discover(cx);
                    })),
                )
                .into_any_element(),
        );

        // A plug-in loader that's installed in the prefix.
        let client = self.config.read(cx).client();
        if let Some(client) = client.filter(|client| !client.dlls().is_empty()) {
            let selected = client.selected_dll();
            let mut dlls = vec![(None, "None".to_string())];
            let names = client.dlls().iter().map(|dll| dll.dll_type.to_string());
            dlls.extend(names.enumerate().map(|(i, name)| (Some(i), name)));
            let dlls = dlls.into_iter().enumerate().map(|(i, (dll, name))| {
                pill(("dll", i), dll == selected)
                    .child(name)
                    .on_click(cx.listener(move |panes, _, _, cx| {
                        panes
                            .config
                            .update(cx, |config, cx| config.select_dll(dll, cx));
                    }))
            });
            pane.push(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .pr_2()
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .child("Load with the game"),
                    )
                    .children(dlls)
                    .into_any_element(),
            );
        }
        if cfg!(target_os = "linux") {
            pane.push(self.graphics_choice(cx));
            pane.push(muted(
                "What draws the game in clients you launch. Automatic follows Wine's settings if they say, and otherwise uses DXVK if it's installed.",
            ));
        }
        pane
    }

    fn graphics_choice(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.config.read(cx).graphics;
        let choice = |label: &'static str, graphics: Graphics| {
            pill(("graphics", graphics as usize), chosen == graphics)
                .child(label)
                .on_click(cx.listener(move |panes, _, _, cx| {
                    panes
                        .config
                        .update(cx, |config, cx| config.choose_graphics(graphics, cx));
                }))
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .pr_2()
                    .text_sm()
                    .text_color(rgb(MUTED))
                    .child("Graphics"),
            )
            .children([
                choice("Automatic", Graphics::Automatic),
                choice("DXVK", Graphics::Dxvk),
                choice("Wine", Graphics::Wine),
            ])
            .into_any_element()
    }

    fn game_pane(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = self.config.read(cx);
        if config.client().is_none() {
            return vec![muted("Choose a game client first.")];
        }
        let Some(report) = config.report.clone() else {
            return vec![muted("Checking the game's settings…")];
        };
        let (locked, fixing) = (config.running > 0, config.fixing);
        let problem = config.fix_problem.clone();
        let rows = report.findings.iter().enumerate().map(|(i, finding)| {
            let &Finding { check, fixable, .. } = finding;
            let (color, mark) = match finding.problem {
                None => (GOOD, "✓"),
                Some(_) => (WARNING, "!"),
            };
            row(("check", i), false)
                .child(div().flex_none().w(px(12.0)).text_color(rgb(color)).child(mark))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().child(check.title()))
                        .children(finding.problem.clone().map(|problem| {
                            div().text_xs().text_color(rgb(MUTED)).child(problem)
                        })),
                )
                .when(fixing == Some(check), |row| row.child(note(MUTED, "Fixing…".into())))
                .when(fixable && !locked && fixing.is_none(), |row| {
                    row.child(button(format!("fix-{i}"), "Fix").on_click(cx.listener(
                        move |panes, _, _, cx| {
                            panes.config.update(cx, |config, cx| config.fix(check, cx));
                        },
                    )))
                })
        });
        let rows = div().flex().flex_col().gap_1().children(rows);
        let mut pane = vec![rows.into_any_element()];
        pane.extend(problem.map(|problem| note(BAD, problem)));
        if locked && report.findings.iter().any(|finding| finding.fixable) {
            pane.push(muted("Close your running clients to fix these."));
        }
        if let Some(file) = &report.file {
            pane.push(note(MUTED, format!("Checked {}", tilde(&file.display().to_string()))));
        }
        pane.push(
            button("look-again", "Check Again")
                .self_start()
                .on_click(cx.listener(|panes, _, _, cx| {
                    panes.config.update(cx, |config, cx| {
                        config.fix_problem = None;
                        config.look(cx);
                    });
                }))
                .into_any_element(),
        );
        pane
    }

    fn recording_pane(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let sources = self.config.read(cx).sources;
        if (sources.can_record)() {
            return vec![note(GOOD, "✓ Alembic can show your clients.".into())];
        }
        vec![
            main_button("ask-to-record", "Allow…")
                .self_start()
                .on_click(move |_, _, _| (sources.ask_to_record)())
                .into_any_element(),
            muted(
                "Turn on Alembic in System Settings → Privacy & Security → Screen Recording. If it isn't listed there, turn on the terminal you started it from. macOS may then ask you to reopen it.",
            ),
        ]
    }

    fn servers_pane(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let settings = &self.config.read(cx).settings;
        let servers = settings.servers.clone();
        let mut pane = Vec::new();

        let rows = servers.iter().enumerate().map(|(i, server)| {
            let accounts = settings
                .accounts
                .iter()
                .filter(|a| a.server_index == i)
                .count();
            let address = format!("{}:{}", server.hostname, server.port);
            let server = server.clone();
            row(("server-row", i), false)
                .child(details(server.name.clone(), address))
                .child(
                    remove_button(i).on_click(cx.listener(move |panes, _, window, cx| {
                        let server = server.clone();
                        if accounts == 0 {
                            panes
                                .config
                                .update(cx, |config, cx| config.remove_server(&server, cx));
                            return;
                        }
                        panes.confirm(
                            format!("Remove {}?", server.name),
                            &format!(
                                "This also removes its accounts ({accounts}) and their passwords."
                            ),
                            move |config, cx| config.remove_server(&server, cx),
                            window,
                            cx,
                        );
                    })),
                )
        });
        pane.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
                .into_any_element(),
        );

        pane.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "server-name".into())
                        .flex_1()
                        .child(self.server_name.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "server-host".into())
                        .flex_1()
                        .child(self.server_host.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "server-port".into())
                        .w(px(70.0))
                        .child(self.server_port.clone()),
                )
                .child(
                    button("add-server", "Add").on_click(cx.listener(|panes, _, window, cx| {
                        panes.add_server(window, cx);
                    })),
                )
                .into_any_element(),
        );

        pane.push(heading("Community servers"));
        match &self.community {
            Loading::Done(Ok(community)) => {
                let new = community.iter().enumerate();
                let new = new.filter(|(_, server)| !servers.contains(&server.info()));
                let rows =
                    new.map(|(i, server)| {
                        let info = server.info();
                        let title = match server.r#type.as_str() {
                            "" => server.name.clone(),
                            kind => format!("{}  ·  {kind}", server.name),
                        };
                        row(("community-row", i), false)
                            .child(details(title, server.description.clone()))
                            .child(button(format!("add-community-{i}"), "Add").on_click(
                                cx.listener(move |panes, _, _, cx| {
                                    let info = info.clone();
                                    panes
                                        .config
                                        .update(cx, |config, cx| config.add_server(info, cx));
                                }),
                            ))
                    });
                pane.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(rows)
                        .into_any_element(),
                );
            }
            Loading::Done(Err(error)) => {
                pane.push(note(WARNING, format!("Couldn't get the list. {error:#}")));
                pane.push(
                    button("retry-servers", "Try Again")
                        .self_start()
                        .on_click(cx.listener(|panes, _, _, cx| panes.fetch_servers(cx)))
                        .into_any_element(),
                );
            }
            _ => pane.push(muted("Getting the list…")),
        }
        pane
    }

    /// Create an account that belongs to their identity.
    fn create_account(&mut self, cx: &mut Context<Self>) {
        let text = |field: &Entity<TextField>| field.read(cx).text().trim().to_string();
        let (server, name) = (text(&self.identity_server), text(&self.identity_account));
        if server.is_empty() || name.is_empty() {
            self.problem = Some("Enter the server's address, and a name for the account.".into());
        } else {
            self.problem = None;
            if !self.creating {
                self.submitted = name.clone();
            }
            self.config
                .update(cx, |config, cx| config.create_account(server, name, cx));
        }
        cx.notify();
    }

    /// Accounts that belong to their identity, which need no password.
    fn identity_accounts(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let profile = &self.config.read(cx).profile;
        let mut pane = vec![heading("Without passwords")];
        let Some(signed_in) = &profile.identity.signed_in else {
            pane.push(muted(
                "Some servers let you play with an identity you already have, such as a Bluesky account.",
            ));
            let button = if profile.is_signing_in() {
                button("cancel-identity", "Cancel Signing In")
                    .on_click(cx.listener(|panes, _, _, cx| {
                        panes.config.update(cx, |config, cx| config.cancel_sign_in(cx));
                    }))
            } else {
                button("sign-in", "Sign In…").on_click(cx.listener(|panes, _, _, cx| {
                    panes.config.update(cx, |config, cx| config.sign_in(cx));
                }))
            };
            pane.push(button.self_start().into_any_element());
            return pane;
        };

        pane.push(note(MUTED, format!("Signed in as {}.", signed_in.name())));
        let rows = profile.identity.accounts().enumerate().map(|(i, account)| {
            row(("identity-row", i), false)
                .child(details(account.account.clone(), account.place().name))
        });
        let rows = div().flex().flex_col().gap_1().children(rows);
        pane.push(rows.into_any_element());
        let create = if profile.creating {
            button("create-account", "Creating…")
        } else {
            button("create-account", "Create")
                .on_click(cx.listener(|panes, _, _, cx| panes.create_account(cx)))
        };
        let field = |name: &'static str, field: &Entity<TextField>| {
            div()
                .debug_selector(move || name.into())
                .flex_1()
                .child(field.clone())
        };
        pane.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(field("identity-server", &self.identity_server))
                .child(field("identity-account", &self.identity_account))
                .child(create)
                .into_any_element(),
        );
        pane.push(muted(
            "The server remembers that the account is yours. To add one from another computer, create it again here.",
        ));
        pane
    }

    fn accounts_pane(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut pane = self.identity_accounts(cx);
        pane.push(heading("With passwords"));
        let settings = &self.config.read(cx).settings;
        let servers = settings.servers.clone();
        if servers.is_empty() {
            pane.push(muted("Add a server first."));
            return pane;
        }

        let mut accounts: Vec<_> = settings.accounts.iter().enumerate().collect();
        accounts.sort_by_key(|(_, account)| account.server_index);
        let rows = accounts.into_iter().filter_map(|(i, account)| {
            let server = servers.get(account.server_index)?.clone();
            let username = account.username.clone();
            let row = row(("account-row", i), false)
                .child(details(username.clone(), server.name.clone()))
                .child(
                    remove_button(i).on_click(cx.listener(move |panes, _, window, cx| {
                        let (server, username) = (server.clone(), username.clone());
                        panes.confirm(
                            format!("Remove {username}?"),
                            "Alembic will forget its password. The account stays on the server.",
                            move |config, cx| config.remove_account(&server, &username, cx),
                            window,
                            cx,
                        );
                    })),
                );
            Some(row)
        });
        pane.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(rows)
                .into_any_element(),
        );

        let chosen = self.account_server.min(servers.len() - 1);
        if servers.len() > 1 {
            let pills = servers.iter().enumerate().map(|(i, server)| {
                pill(("account-server", i), i == chosen)
                    .child(server.name.clone())
                    .on_click(cx.listener(move |panes, _, _, cx| {
                        panes.account_server = i;
                        cx.notify();
                    }))
            });
            pane.push(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(pills)
                    .into_any_element(),
            );
        }
        pane.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "username".into())
                        .flex_1()
                        .child(self.username.clone()),
                )
                .child(
                    div()
                        .debug_selector(|| "password".into())
                        .flex_1()
                        .child(self.password.clone()),
                )
                .child(button("add-account", "Add").on_click(cx.listener(
                    |panes, _, window, cx| {
                        panes.add_account(window, cx);
                    },
                )))
                .into_any_element(),
        );
        pane.push(muted(
            "Passwords are saved unencrypted in Alembic's config file, which only your user can read.",
        ));
        pane
    }
}

impl Render for Panes {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.pane {
            Pane::Client => self.client_pane(cx),
            Pane::Game => self.game_pane(cx),
            Pane::Recording => self.recording_pane(cx),
            Pane::Servers => self.servers_pane(cx),
            Pane::Accounts => self.accounts_pane(cx),
        };
        let config = self.config.read(cx);
        let error = config.error.clone().map(SharedString::from);
        let error = error.or_else(|| config.profile.problem.clone().map(SharedString::from));
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xl().child(self.pane.title()))
                    .child(muted(self.pane.description())),
            )
            .child(
                div()
                    .id(self.pane.title())
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    // Scroll what doesn't fit, rather than squash it.
                    .children(
                        content
                            .into_iter()
                            .map(|part| div().flex_none().flex().flex_col().child(part)),
                    ),
            )
            .children(self.problem.clone().or(error).map(|problem| {
                div()
                    .flex_none()
                    .pt_3()
                    .text_sm()
                    .text_color(rgb(BAD))
                    .child(problem)
            }))
    }
}

/// A client's name and prefix, or folder on Windows, without repeating a prefix that's in its name.
fn describe(client: &ClientConfigType) -> (String, String) {
    let name = client.name();
    let Some(prefix) = client.wine_prefix() else {
        let folder = client.install_path().display().to_string();
        let named = name.strip_suffix(&folder);
        let title = named.map_or(name, |name| name.trim_end_matches(" - "));
        return (title.into(), folder);
    };
    let path = prefix.display().to_string();
    let title = match (name.strip_prefix("Wine: "), prefix.file_name()) {
        (Some(named), Some(folder)) if named == path => folder.to_string_lossy().into_owned(),
        _ => name.into(),
    };
    (title, tilde(&path))
}

fn tilde(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}

fn row(id: (&'static str, usize), chosen: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(|| format!("{}-{}", id.0, id.1))
        .flex_none()
        .px_3()
        .py_2()
        .flex()
        .items_center()
        .gap_3()
        .rounded_md()
        .border_1()
        .border_color(rgb(BORDER))
        .when(chosen, |row| row.bg(rgb(CHOSEN)))
        .when(!chosen, |row| row.hover(|row| row.bg(rgb(HOVER))))
}

fn radio(chosen: bool) -> impl IntoElement {
    div()
        .flex_none()
        .size(px(12.0))
        .rounded_full()
        .border_1()
        .border_color(rgb(MUTED))
        .when(chosen, |radio| radio.border_4().border_color(rgb(0xffffff)))
}

fn details(title: String, detail: String) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .child(div().text_sm().truncate().child(title))
        .when(!detail.is_empty(), |text| {
            text.child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .truncate()
                    .child(detail),
            )
        })
}

fn remove_button(i: usize) -> gpui::Stateful<gpui::Div> {
    pill(("remove", i), false).child("Remove")
}

fn heading(text: &'static str) -> AnyElement {
    div().pt_2().text_sm().child(text).into_any_element()
}

fn muted(text: &'static str) -> AnyElement {
    note(MUTED, text.into())
}

fn note(color: u32, text: String) -> AnyElement {
    div()
        .text_sm()
        .text_color(rgb(color))
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::demo;

    #[gpui::test]
    fn a_name_typed_while_creating_an_account_stays(cx: &mut TestAppContext) {
        cx.update(|cx| demo::config(true).share(cx));
        let (panes, cx) =
            cx.add_window_view(|window, cx| Panes::new(Pane::Accounts, false, window, cx));
        panes.update(cx, |panes, cx| {
            panes.config.update(cx, |config, cx| config.sign_in(cx));
        });
        cx.run_until_parked();
        panes.update(cx, |panes, cx| {
            let set = |field: &Entity<TextField>, text, cx: &mut Context<Panes>| {
                field.update(cx, |field, cx| field.set_text(text, cx));
            };
            set(&panes.identity_server, "ticket.fake", cx);
            set(&panes.identity_account, "one", cx);
            panes.create_account(cx);
            set(&panes.identity_account, "two", cx);
        });
        cx.run_until_parked();
        panes.read_with(cx, |panes, cx| {
            let names = panes.config.read(cx).profile.identity.accounts();
            assert_eq!(names.map(|it| &*it.account).collect::<Vec<_>>(), ["one"]);
            assert_eq!(panes.identity_account.read(cx).text(), "two");
        });
    }
}
