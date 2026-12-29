//! Who the player is, if they've signed in, as the command line knows it too: the profile at the
//! bottom of the sidebar, and what it and Settings can do.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::unbounded;
use gpui::{Context, Image, ImageFormat, ObjectFit, RenderImage, SharedString, div, img, prelude::*, px, rgb};
use identity::Identity;
use identity::sign_in::{DEFAULT_SITE, SignIn};
use libalembic::characters::AccountKey;
use libalembic::settings::{Account, ServerInfo, get_state_dir};
use serde::Deserialize;

use crate::Wall;
use crate::config::Config;
use crate::context_menu::Target;
use crate::ui::{ACCENT, BORDER, HOVER, MUTED, RAISED};

/// How often to look whether the command line changed something.
const LOOK: Duration = Duration::from_secs(2);

/// Where identities come from, so that they can be faked. These all take a while.
pub trait Identities: Send + Sync {
    fn load(&self) -> Result<Identity>;
    /// Have them sign in with their browser. Fails once it's `cancelled`.
    fn sign_in(&self, cancelled: &AtomicBool) -> Result<()>;
    fn sign_out(&self) -> Result<()>;
    fn create_account(&self, server: &str, name: &str) -> Result<()>;
    /// Their picture, if they have one.
    fn picture(&self, did: &str) -> Result<Option<Vec<u8>>>;
    /// The picture that was kept for them, which doesn't need the internet.
    fn kept_picture(&self, did: &str) -> Option<Vec<u8>>;
    /// Keep their picture for next time, or that they have none.
    fn keep_picture(&self, did: &str, picture: Option<&[u8]>) -> Result<()>;
}

pub struct Real;

impl Identities for Real {
    fn load(&self) -> Result<Identity> {
        Identity::load()
    }

    fn sign_in(&self, cancelled: &AtomicBool) -> Result<()> {
        let sign_in = SignIn::begin(DEFAULT_SITE)?;
        sign_in.open_browser()?;
        // Nobody types codes here.
        let (_nobody, typed) = std::sync::mpsc::channel();
        sign_in.finish(&typed, || {}, cancelled)?;
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        identity::sign_out()?.unwrap_or(Ok(()))
    }

    fn create_account(&self, server: &str, name: &str) -> Result<()> {
        identity::create_account(server, name).map(|_| ())
    }

    /// From Bluesky, which has a copy of most people's profiles.
    fn picture(&self, did: &str) -> Result<Option<Vec<u8>>> {
        #[derive(Deserialize)]
        struct Profile {
            avatar: Option<String>,
        }
        let config = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15)));
        let agent: ureq::Agent = config.https_only(true).build().into();
        let answer = agent
            .get("https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile")
            .query("actor", did)
            .call();
        let mut answer = match answer {
            // It doesn't know them.
            Err(ureq::Error::StatusCode(400 | 404)) => return Ok(None),
            answer => answer?,
        };
        let profile: Profile = serde_json::from_str(&answer.body_mut().read_to_string()?)?;
        let Some(avatar) = profile.avatar else {
            return Ok(None);
        };
        let mut picture = agent.get(&avatar).call()?;
        let picture = picture.body_mut().with_config().limit(4 * 1024 * 1024);
        Ok(Some(picture.read_to_vec()?))
    }

    fn kept_picture(&self, did: &str) -> Option<Vec<u8>> {
        read_picture(&picture_path().ok()?, did)
    }

    fn keep_picture(&self, did: &str, picture: Option<&[u8]>) -> Result<()> {
        write_picture(&picture_path()?, did, picture)
    }
}

/// Where the picture of whoever signed in last is kept: their DID on a line, then the picture.
fn picture_path() -> Result<PathBuf> {
    Ok(get_state_dir()?.join("avatar"))
}

fn read_picture(path: &Path, did: &str) -> Option<Vec<u8>> {
    let kept = std::fs::read(path).ok()?;
    let picture = kept.strip_prefix(did.as_bytes())?.strip_prefix(b"\n")?;
    Some(picture.into())
}

fn write_picture(path: &Path, did: &str, picture: Option<&[u8]>) -> Result<()> {
    let Some(picture) = picture else {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    };
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // Another launcher may be reading it.
    let new = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::write(&new, [did.as_bytes(), b"\n", picture].concat())
        .and_then(|()| std::fs::rename(&new, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    Ok(written?)
}

/// Someone who's only in memory, for `--fake` and tests.
#[derive(Default)]
pub struct Fake {
    identity: Mutex<Identity>,
    /// Their picture on the internet, unless that can't be reached.
    online: Mutex<Option<Option<Vec<u8>>>>,
    kept: Mutex<Option<Vec<u8>>>,
}

impl Fake {
    const DID: &str = "did:web:bob.fake";

    fn place(server: &str) -> identity::Server {
        identity::Server {
            name: format!("Server at {server}"),
            host: server.into(),
            port: 9000,
        }
    }

    /// Bob, with accounts on a server of their own and one that's in the settings too.
    pub fn signed_in() -> Self {
        let fake = Self::default();
        let _ = fake.sign_in(&AtomicBool::new(false));
        let _ = fake.create_account("ticket.fake", "bob");
        let _ = fake.create_account("fake", "bob");
        fake
    }
}

impl Identities for Fake {
    fn load(&self) -> Result<Identity> {
        Ok(self.identity.lock().unwrap().clone())
    }

    fn sign_in(&self, _: &AtomicBool) -> Result<()> {
        let signed_in = serde_json::json!({
            "site": "https://sign-in.fake",
            "session": "",
            "did": Self::DID,
            "handle": "bob.fake",
        });
        self.identity.lock().unwrap().signed_in = Some(serde_json::from_value(signed_in)?);
        Ok(())
    }

    fn sign_out(&self) -> Result<()> {
        self.identity.lock().unwrap().signed_in = None;
        Ok(())
    }

    fn create_account(&self, server: &str, name: &str) -> Result<()> {
        anyhow::ensure!(name != "taken", "The name is taken");
        let place = Self::place(server);
        self.identity.lock().unwrap().add(Self::DID, server, name, &place);
        Ok(())
    }

    fn picture(&self, _: &str) -> Result<Option<Vec<u8>>> {
        self.online.lock().unwrap().clone().context("Offline")
    }

    fn kept_picture(&self, _: &str) -> Option<Vec<u8>> {
        self.kept.lock().unwrap().clone()
    }

    fn keep_picture(&self, _: &str, picture: Option<&[u8]>) -> Result<()> {
        *self.kept.lock().unwrap() = picture.map(Into::into);
        Ok(())
    }
}

pub struct Profile {
    source: Arc<dyn Identities>,
    pub identity: Identity,
    /// Whose picture we have, or have looked for.
    picture: Option<(String, Option<Arc<RenderImage>>)>,
    /// While they're signing in with their browser. Setting it stops that.
    signing_in: Option<Arc<AtomicBool>>,
    /// Whether an account is being created.
    pub creating: bool,
    /// Why the last thing they did here failed.
    pub problem: Option<String>,
}

impl Profile {
    pub fn new(source: Arc<dyn Identities>) -> Self {
        Self {
            source,
            identity: Identity::default(),
            picture: None,
            signing_in: None,
            creating: false,
            problem: None,
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.identity.signed_in.is_some()
    }

    pub fn is_signing_in(&self) -> bool {
        self.signing_in.is_some()
    }
}

/// An account to list, and how to log in to it.
pub struct Listed {
    pub servers: Vec<ServerInfo>,
    pub accounts: Vec<Account>,
    /// For each account that logs in with a ticket, what the website calls its server.
    pub tickets: Vec<Option<String>>,
    /// What identifies each account, unless its server doesn't exist.
    pub keys: Vec<Option<AccountKey>>,
    /// Accounts with a password that belong to the identity too, and what would identify them
    /// without the password.
    pub merged: Vec<(AccountKey, AccountKey)>,
}

impl Config {
    /// Every account, those in the settings first and in the same order.
    pub fn listed(&self) -> Listed {
        let mut servers = self.settings.servers.clone();
        let mut accounts = self.settings.accounts.clone();
        // Those whose server doesn't exist mustn't get one that's added here, or their passwords
        // would go there.
        for account in &mut accounts {
            if account.server_index >= servers.len() {
                account.server_index = usize::MAX;
            }
        }
        let mut tickets = vec![None; accounts.len()];
        let key = |it: &Account| Some(AccountKey::new(servers.get(it.server_index)?, it));
        let mut keys: Vec<_> = accounts.iter().map(key).collect();
        let mut merged = Vec::new();
        for account in self.profile.identity.accounts() {
            let place = account.place();
            let server = ServerInfo {
                name: place.name,
                hostname: place.host,
                port: place.port.to_string(),
            };
            let same = |known: &ServerInfo| {
                known.hostname.eq_ignore_ascii_case(&server.hostname) && known.port == server.port
            };
            let server_index = servers.iter().position(same).unwrap_or_else(|| {
                servers.push(server);
                servers.len() - 1
            });
            let known = accounts
                .iter()
                .position(|it| it.server_index == server_index && it.username == account.account);
            let ticket = Some(account.server.clone());
            // Its server's address can change at any time.
            let key = AccountKey {
                hostname: account.server.clone(),
                port: "ticket".into(),
                username: account.account.clone(),
            };
            if let Some(i) = known {
                tickets[i] = ticket;
                merged.extend(keys[i].clone().map(|with_password| (with_password, key)));
                continue;
            }
            accounts.push(Account {
                server_index,
                username: account.account.clone(),
                password: String::new(),
            });
            tickets.push(ticket);
            keys.push(Some(key));
        }
        Listed {
            servers,
            accounts,
            tickets,
            keys,
            merged,
        }
    }

    /// Notice whatever the command line does, from now on.
    pub fn watch_identity(&mut self, cx: &mut Context<Self>) {
        // It's only a small file, and the window shouldn't open as if nobody was signed in.
        if let Ok(identity) = self.profile.source.load() {
            self.profile.identity = identity;
            self.look_up_picture(cx);
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK).await;
                if this.update(cx, |config, cx| config.look_up_identity(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn look_up_identity(&self, cx: &mut Context<Self>) {
        let source = self.profile.source.clone();
        let found = cx.background_spawn(async move { source.load() });
        cx.spawn(async move |this, cx| {
            // If it can't be read, signing in says so.
            let Ok(identity) = found.await else { return };
            let _ = this.update(cx, |config, cx| {
                if config.profile.identity != identity {
                    config.profile.identity = identity;
                    config.look_up_picture(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn look_up_picture(&mut self, cx: &mut Context<Self>) {
        let Some(signed_in) = &self.profile.identity.signed_in else {
            return;
        };
        let did = signed_in.did.clone();
        if self.profile.picture.as_ref().is_some_and(|it| it.0 == did) {
            return;
        }
        let source = self.profile.source.clone();
        let renderer = cx.svg_renderer();
        let decode = move |bytes: &[u8]| {
            let picture = Image::from_bytes(format(bytes)?, bytes.into());
            picture.to_image_data(renderer.clone()).ok()
        };
        // It's small, and the window shouldn't open without it. They may have another by now.
        let kept = source.kept_picture(&did);
        let picture = kept.as_deref().and_then(&decode);
        let is_shown = picture.is_some();
        self.profile.picture = Some((did.clone(), picture));
        let whose = did.clone();
        let found = cx.background_spawn(async move {
            // They can do without.
            let now = source.picture(&whose).ok()?;
            if is_shown && now == kept {
                return None;
            }
            let picture = now.as_deref().and_then(decode);
            // If it can't be kept, it's looked up again next time.
            let _ = source.keep_picture(&whose, now.as_deref().filter(|_| picture.is_some()));
            Some(picture)
        });
        cx.spawn(async move |this, cx| {
            let Some(picture) = found.await else { return };
            let _ = this.update(cx, |config, cx| {
                if let Some((shown, place)) = &mut config.profile.picture
                    && *shown == did
                {
                    *place = picture;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn sign_in(&mut self, cx: &mut Context<Self>) {
        if self.profile.is_signing_in() {
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.profile.signing_in = Some(cancelled.clone());
        self.attempt(
            {
                let cancelled = cancelled.clone();
                move |source| source.sign_in(&cancelled)
            },
            move |config, result| {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                config.profile.signing_in = None;
                config.profile.problem = result.err().map(|error| format!("{error:#}"));
            },
            cx,
        );
    }

    pub fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        if let Some(cancelled) = self.profile.signing_in.take() {
            cancelled.store(true, Ordering::Relaxed);
        }
        cx.notify();
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        self.attempt(
            |source| source.sign_out(),
            |config, result| {
                config.profile.problem = result.err().map(|error| format!("{error:#}"));
            },
            cx,
        );
    }

    /// Create an account that belongs to their identity.
    pub fn create_account(&mut self, server: String, name: String, cx: &mut Context<Self>) {
        if self.profile.creating {
            return;
        }
        self.profile.creating = true;
        self.attempt(
            move |source| source.create_account(&server, &name),
            |config, result| {
                config.profile.creating = false;
                config.profile.problem = result.err().map(|error| format!("{error:#}"));
            },
            cx,
        );
    }

    /// Do something that takes a while, and then catch up.
    fn attempt(
        &mut self,
        what: impl FnOnce(&dyn Identities) -> Result<()> + Send + 'static,
        then: impl FnOnce(&mut Self, Result<()>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.profile.problem = None;
        cx.notify();
        let source = self.profile.source.clone();
        // It can wait for minutes, which would keep others from using the executor's threads.
        let (done, mut result) = unbounded();
        let run = move || {
            let _ = done.unbounded_send(what(&*source));
        };
        #[cfg(not(test))]
        std::thread::spawn(run);
        #[cfg(test)]
        run();
        cx.spawn(async move |this, cx| {
            let result = futures::StreamExt::next(&mut result).await;
            let result = result.unwrap_or_else(|| Err(anyhow::anyhow!("It crashed")));
            let _ = this.update(cx, |config, cx| {
                then(config, result);
                config.look_up_identity(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn format(picture: &[u8]) -> Option<ImageFormat> {
    match picture {
        [0xff, 0xd8, 0xff, ..] => Some(ImageFormat::Jpeg),
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
        _ => None,
    }
}

impl Wall {
    /// Who's signed in, at the bottom of the sidebar.
    pub fn profile(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let profile = &self.config.read(cx).profile;
        let signed_in = profile.identity.signed_in.as_ref();
        let (name, detail) = match signed_in {
            _ if profile.is_signing_in() => ("Signing in…".into(), "Go to your browser".into()),
            Some(signed_in) => {
                let detail = match profile.identity.accounts().count() {
                    0 => "No accounts yet".into(),
                    1 => "1 account".into(),
                    n => format!("{n} accounts"),
                };
                (signed_in.name().to_string(), detail)
            }
            None => ("Sign In".into(), "Play without passwords".into()),
        };
        let signing_in = profile.is_signing_in();
        let is_signed_in = signed_in.is_some();
        let picture = profile.picture.as_ref().filter(|_| is_signed_in);
        let picture = picture.and_then(|(_, picture)| picture.clone());
        let initial = signed_in.and_then(|_| name.chars().next());
        let initial = initial.map_or("?".into(), |c| c.to_uppercase().to_string());

        div()
            .id("profile")
            .debug_selector(|| "profile".into())
            .flex_none()
            .mx_2()
            .mb_2()
            .p_2()
            .flex()
            .items_center()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(RAISED))
            .child(
                div()
                    .flex_none()
                    .size(px(32.0))
                    .rounded_full()
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(if is_signed_in { ACCENT } else { BORDER }))
                    .map(|circle| match picture {
                        Some(picture) => circle.child(
                            img(picture)
                                .size_full()
                                .rounded_full()
                                .object_fit(ObjectFit::Cover),
                        ),
                        None => circle.child(initial),
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child(SharedString::from(detail)),
                    ),
            )
            .map(|card| {
                if signing_in {
                    return card.child(crate::ui::button("cancel-sign-in", "Cancel").on_click(
                        cx.listener(|wall, _, _, cx| {
                            wall.config.update(cx, |config, cx| config.cancel_sign_in(cx));
                        }),
                    ));
                }
                card.cursor_pointer()
                    .hover(|card| card.bg(rgb(HOVER)))
                    .on_click(cx.listener(move |wall, event: &gpui::ClickEvent, _, cx| {
                        if is_signed_in {
                            wall.open_menu(Target::Profile, event.position(), cx);
                        } else {
                            wall.config.update(cx, |config, cx| config.sign_in(cx));
                        }
                    }))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use futures::channel::mpsc::unbounded;
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

    use super::*;
    use crate::backend::Backend;
    use crate::capture::Frames;
    use crate::fake;
    use crate::setup::{Pane, Panes};
    use crate::sidebar::View;

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector);
        let bounds = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// The launcher with this identity, and what it launched.
    fn open(
        identities: Fake,
        cx: &mut TestAppContext,
    ) -> (Entity<Wall>, Rc<RefCell<Vec<String>>>, &mut VisualTestContext) {
        cx.update(|cx| {
            let mut config = fake::config(true);
            config.profile = Profile::new(Arc::new(identities));
            let config = config.share(cx);
            config.update(cx, |config, cx| config.watch_identity(cx));
        });
        let launched = Rc::new(RefCell::new(Vec::new()));
        let backend = Backend {
            launch: Box::new({
                let launched = launched.clone();
                move |starts, _| {
                    let starts = starts.into_iter();
                    launched.borrow_mut().extend(starts.map(|it| {
                        let ticket = it.ticket.unwrap_or("password".into());
                        format!("{} {} {ticket}", it.server.hostname, it.account.username)
                    }));
                }
            }),
            ..Backend::inert()
        };
        let (wall, cx) = cx.add_window_view(|window, cx| {
            let events = unbounded().1;
            Wall::new(View::default(), backend, Frames::default(), events, None, window, cx)
        });
        cx.run_until_parked();
        (wall, launched, cx)
    }

    #[gpui::test]
    fn signing_in_and_out(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(Fake::default(), cx);
        let signed_in = |cx: &mut VisualTestContext| {
            wall.read_with(cx, |wall, cx| wall.config.read(cx).profile.is_signed_in())
        };
        assert!(!signed_in(cx));
        click(cx, "profile");
        assert!(signed_in(cx));
        // From then on, it has a menu.
        click(cx, "profile");
        assert!(signed_in(cx));
        click(cx, "menu-Sign Out");
        assert!(!signed_in(cx));
    }

    #[gpui::test]
    fn accounts_of_an_identity_launch_with_a_ticket(cx: &mut TestAppContext) {
        let (wall, launched, cx) = open(Fake::signed_in(), cx);
        let before = fake::settings().1.len();
        wall.update(cx, |wall, _| {
            let names = wall.accounts[before..].iter();
            let names: Vec<_> = names
                .map(|it| (&*wall.servers[it.server_index].hostname, &*it.username))
                .collect();
            // The second is on a server that's in the settings too.
            assert_eq!(names, [("ticket.fake", "bob"), ("fake", "bob")]);
            assert_eq!(wall.accounts[before + 1].server_index, 0);
            wall.ticked = [0, before, before + 1].into();
            wall.launch();
        });
        let expected = ["fake Fake 1 password", "ticket.fake bob ticket.fake", "fake bob fake"];
        assert_eq!(*launched.borrow(), expected);
    }

    #[gpui::test]
    fn passwords_never_go_to_the_servers_of_an_identity(cx: &mut TestAppContext) {
        let (wall, launched, cx) = open(Fake::signed_in(), cx);
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                // As if someone edited the file.
                config.settings.accounts[0].server_index = config.settings.servers.len();
                cx.notify();
            });
        });
        cx.run_until_parked();
        wall.update(cx, |wall, _| {
            wall.ticked = [0].into();
            wall.launch();
            assert!(wall.error.as_ref().unwrap().contains("doesn't exist"));
        });
        assert!(launched.borrow().is_empty());
    }

    #[gpui::test]
    fn clients_stay_with_their_account_when_the_server_moves(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(Fake::signed_in(), cx);
        let bob = fake::settings().1.len();
        let source = wall.update(cx, |wall, cx| {
            wall.launch_accounts(vec![bob], Default::default());
            wall.config.read(cx).profile.source.clone()
        });
        let key = wall.read_with(cx, |wall, _| wall.key(bob).unwrap());
        let mut moved = source.load().unwrap();
        let mut place = Fake::place("ticket.fake");
        place.host = "elsewhere".into();
        moved.add(Fake::DID, "ticket.fake", "bob", &place);
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.profile.source =
                    Arc::new(Fake { identity: Mutex::new(moved), ..Fake::default() });
                config.look_up_identity(cx);
            });
        });
        cx.run_until_parked();
        wall.update(cx, |wall, _| {
            let server = wall.accounts[bob].server_index;
            assert_eq!(wall.servers[server].hostname, "elsewhere");
            assert!(wall.may_have_client(bob));
            wall.handle(crate::Event::Launched(7, key));
            assert!(wall.launching.is_empty() && wall.may_have_client(bob));
        });
    }

    #[gpui::test]
    fn clients_stay_with_their_account_when_the_player_signs_out(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        // This one has a password too.
        fake.create_account("fake", "Fake 1").unwrap();
        let (wall, _, cx) = open(fake, cx);
        wall.update(cx, |wall, cx| {
            assert!(wall.tickets[0].is_some());
            let key = wall.key(0).unwrap();
            wall.handle(crate::Event::Launched(7, key));
            wall.config.update(cx, |config, cx| config.sign_out(cx));
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, _| {
            assert!(wall.tickets[0].is_none() && wall.may_have_client(0));
        });
    }

    #[gpui::test]
    fn clients_stay_with_their_account_without_its_password(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        fake.create_account("fake", "Fake 1").unwrap();
        let (wall, _, cx) = open(fake, cx);
        wall.update(cx, |wall, cx| {
            let key = wall.key(0).unwrap();
            wall.handle(crate::Event::Launched(7, key));
            wall.config.update(cx, |config, cx| {
                config.settings.accounts.remove(0);
                cx.notify();
            });
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, _| {
            let named = |it: &Account| it.username == "Fake 1";
            let i = wall.accounts.iter().position(named).unwrap();
            assert!(wall.tickets[i].is_some() && wall.may_have_client(i));
            // Others can have a client of their own.
            assert!(!wall.may_have_client(0));
        });
    }

    #[gpui::test]
    fn problems_are_shown_until_the_next_thing(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(Fake::signed_in(), cx);
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.create_account("fake".into(), "taken".into(), cx);
            });
        });
        cx.run_until_parked();
        wall.update(cx, |wall, cx| {
            assert_eq!(wall.shown_error().unwrap(), "The name is taken");
            wall.launch_accounts(vec![0], Default::default());
            wall.refresh(cx);
            assert_eq!(wall.error, None);
        });
    }

    #[gpui::test]
    fn what_the_command_line_does_is_noticed(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(Fake::default(), cx);
        let source = wall.read_with(cx, |wall, cx| wall.config.read(cx).profile.source.clone());
        source.sign_in(&AtomicBool::new(false)).unwrap();
        source.create_account("ticket.fake", "ann").unwrap();
        cx.executor().advance_clock(2 * LOOK);
        cx.run_until_parked();
        wall.read_with(cx, |wall, _| {
            assert_eq!(wall.accounts.last().unwrap().username, "ann");
        });
    }

    #[gpui::test]
    fn settings_create_accounts(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut config = fake::config(true);
            config.profile = Profile::new(Arc::new(Fake::default()));
            config.share(cx);
        });
        let (panes, cx) =
            cx.add_window_view(|window, cx| Panes::new(Pane::Accounts, false, window, cx));
        cx.run_until_parked();
        click(cx, "sign-in");
        let profile = |cx: &mut VisualTestContext| {
            panes.read_with(cx, |_, cx| {
                let profile = &Config::shared(cx).read(cx).profile;
                let names = profile.identity.accounts().map(|it| it.account.clone());
                (names.collect::<Vec<_>>(), profile.problem.clone())
            })
        };
        click(cx, "identity-server");
        cx.simulate_input("ticket.fake");
        click(cx, "identity-account");
        cx.simulate_input("taken");
        click(cx, "create-account");
        assert_eq!(profile(cx), (vec![], Some("The name is taken".into())));
        click(cx, "identity-account");
        cx.simulate_input("not");
        click(cx, "create-account");
        assert_eq!(profile(cx), (vec!["takennot".into()], None));
        // There's room for another.
        click(cx, "identity-account");
        cx.simulate_input("two");
        click(cx, "create-account");
        assert_eq!(profile(cx).0, ["takennot", "two"]);
        // Leaving creates what's typed first.
        click(cx, "identity-account");
        cx.simulate_input("three");
        let leave = |cx: &mut VisualTestContext| {
            panes.update_in(cx, |panes, window, cx| panes.leave(window, cx))
        };
        assert!(!leave(cx));
        cx.run_until_parked();
        assert!(leave(cx));
        assert_eq!(profile(cx).0, ["takennot", "two", "three"]);
    }

    /// A PNG that's this many pixels wide.
    fn png(width: u32) -> Vec<u8> {
        let mut png = Vec::new();
        let picture = image::RgbaImage::new(width, 1);
        let to = &mut std::io::Cursor::new(&mut png);
        picture.write_to(to, image::ImageFormat::Png).unwrap();
        png
    }

    /// How wide the picture is that's shown to someone who was signed in already.
    fn shown(identities: Fake, cx: &mut TestAppContext) -> (Option<i32>, Option<Vec<u8>>) {
        let (wall, _, cx) = open(identities, cx);
        wall.read_with(cx, |wall, cx| {
            let profile = &wall.config.read(cx).profile;
            let picture = profile.picture.as_ref().and_then(|it| it.1.as_ref());
            let width = picture.map(|it| it.size(0).width.0);
            (width, profile.source.kept_picture(Fake::DID))
        })
    }

    #[gpui::test]
    fn pictures_are_kept_for_next_time(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        *fake.online.lock().unwrap() = Some(Some(png(2)));
        assert_eq!(shown(fake, cx), (Some(2), Some(png(2))));
    }

    #[gpui::test]
    fn kept_pictures_are_shown_offline(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        *fake.kept.lock().unwrap() = Some(png(1));
        assert_eq!(shown(fake, cx), (Some(1), Some(png(1))));
    }

    #[gpui::test]
    fn the_launcher_opens_with_the_kept_picture(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        *fake.kept.lock().unwrap() = Some(png(1));
        cx.update(|cx| {
            let mut config = fake::config(true);
            config.profile = Profile::new(Arc::new(fake));
            let config = config.share(cx);
            config.update(cx, |config, cx| config.watch_identity(cx));
            let picture = &config.read(cx).profile.picture;
            assert!(picture.as_ref().is_some_and(|it| it.1.is_some()));
        });
    }

    #[gpui::test]
    fn new_pictures_replace_kept_ones(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        *fake.kept.lock().unwrap() = Some(png(1));
        *fake.online.lock().unwrap() = Some(Some(png(2)));
        assert_eq!(shown(fake, cx), (Some(2), Some(png(2))));
    }

    #[gpui::test]
    fn pictures_that_were_removed_are_not_kept(cx: &mut TestAppContext) {
        let fake = Fake::signed_in();
        *fake.kept.lock().unwrap() = Some(png(1));
        *fake.online.lock().unwrap() = Some(None);
        assert_eq!(shown(fake, cx), (None, None));
    }

    #[gpui::test]
    fn signing_in_shows_the_picture(cx: &mut TestAppContext) {
        let fake = Fake::default();
        *fake.online.lock().unwrap() = Some(Some(png(2)));
        let (wall, _, cx) = open(fake, cx);
        click(cx, "profile");
        wall.read_with(cx, |wall, cx| {
            let picture = &wall.config.read(cx).profile.picture;
            assert!(picture.as_ref().is_some_and(|it| it.1.is_some()));
        });
    }

    #[test]
    fn kept_pictures_are_only_for_their_owner() {
        let folder = std::env::temp_dir().join(format!("alembic-avatar-{}", std::process::id()));
        let path = folder.join("avatar");
        assert_eq!(read_picture(&path, "did:web:ann"), None);
        // Pictures can have line breaks too.
        write_picture(&path, "did:web:ann", Some(b"\x89PNG\r\n\x1a\n")).unwrap();
        assert_eq!(read_picture(&path, "did:web:ann").unwrap(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(read_picture(&path, "did:web:an"), None);
        assert_eq!(read_picture(&path, "did:web:bob"), None);
        write_picture(&path, "did:web:ann", None).unwrap();
        assert_eq!(read_picture(&path, "did:web:ann"), None);
        // There's nothing to forget.
        write_picture(&path, "did:web:ann", None).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn knows_pictures_by_how_they_start() {
        assert_eq!(format(b"\xff\xd8\xff\xe0"), Some(ImageFormat::Jpeg));
        assert_eq!(format(b"RIFF\x01\x02\x03\x04WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(format(b"<svg"), None);
    }
}
