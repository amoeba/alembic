//! What right-clicking a client, an account or a group's heading offers.

use gpui::{
    App, Context, Pixels, Point, SharedString, anchored, deferred, div, prelude::*, px,
    rgb,
};
use libalembic::link::Part;

use crate::sidebar::Batch;
use crate::Wall;
use crate::backend::LaunchOptions;
use crate::pages::{Page, RECALLS};
use crate::settings;
use crate::setup::Pane;
use crate::ui::{BAD, BORDER, HOVER, MUTED};

/// What was clicked.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A running client, in the sidebar or on the wall.
    Client(u32),
    /// Several running clients picked in the sidebar, when one of them is right-clicked.
    Clients {
        /// The client that was clicked. Actions that only make sense for one client use it.
        clicked: u32,
        /// Every running client that's picked, including the one clicked.
        picked: Vec<u32>,
    },
    /// An account that isn't running, by its index.
    Account(usize),
    /// A group or server in the sidebar.
    Batch(Batch),
    /// Who's signed in.
    Profile,
}

pub struct Menu {
    target: Target,
    /// Where in the window.
    at: Point<Pixels>,
    /// What it offered when it was opened, in groups. These stay where they are while it's
    /// open, so that nothing else moves under the pointer.
    groups: Vec<Vec<Item>>,
}

#[derive(Clone, Debug, PartialEq)]
enum Action {
    Play(u32),
    Chat(u32),
    /// Send a command to one or more clients.
    Type(Vec<u32>, &'static str),
    /// Draw a part of the game, or leave it out.
    Show(u32, Part, bool),
    ToggleDll(u32),
    Close(u32),
    Launch(usize, LaunchOptions),
    Pick(usize),
    LaunchBatch(Batch),
    /// Pick all of a batch, or none of it.
    PickBatch(Batch, bool),
    CreateAccount,
    SignOut,
    CancelSignIn,
}

type Item = (SharedString, Action);

impl Wall {
    pub fn open_menu(&mut self, target: Target, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.playing.is_some() {
            // It's zooming in, and is about to cover this and take its input.
            return;
        }
        self.view_open = false;
        let groups = self.menu_items(&target, cx);
        self.menu = Some(Menu { target, at, groups });
        cx.notify();
    }

    /// What can be done with it now, in groups.
    fn menu_items(&self, target: &Target, cx: &App) -> Vec<Vec<Item>> {
        match target {
            Target::Client(pid) => self.client_menu(*pid, std::slice::from_ref(pid)),
            Target::Clients { clicked, picked } => {
                let open: Vec<u32> = picked
                    .iter()
                    .copied()
                    .filter(|&pid| self.clients.get(&pid).is_some_and(|client| client.open))
                    .collect();
                self.client_menu(*clicked, &open)
            }
            Target::Account(i) => {
                // It may have started since, or be about to.
                if !self.is_stopped(*i) || self.may_have_client(*i) {
                    return Vec::new();
                }
                let chosen = self.view.launch;
                let other = LaunchOptions {
                    without_relay: !chosen.without_relay,
                    ..chosen
                };
                let other_label = if other.without_relay {
                    "Launch without Relay"
                } else {
                    "Launch with Relay"
                };
                let pick = if self.ticked.contains(i) {
                    "Unpick"
                } else {
                    "Pick"
                };
                vec![
                    vec![
                        ("Launch".into(), Action::Launch(*i, chosen)),
                        (other_label.into(), Action::Launch(*i, other)),
                    ],
                    vec![(pick.into(), Action::Pick(*i))],
                ]
            }
            Target::Profile => {
                let profile = &self.config.read(cx).profile;
                if profile.is_signing_in() {
                    return vec![vec![("Cancel Sign-In".into(), Action::CancelSignIn)]];
                }
                if !profile.is_signed_in() {
                    return Vec::new();
                }
                vec![
                    vec![("Create Account…".into(), Action::CreateAccount)],
                    vec![("Sign Out".into(), Action::SignOut)],
                ]
            }
            Target::Batch(id) => {
                let stopped = self.stopped_in(*id);
                if stopped.is_empty() {
                    return Vec::new();
                }
                let all = stopped.iter().all(|i| self.ticked.contains(i));
                let pick = if all { "Unpick All" } else { "Pick All" };
                vec![
                    vec![("Launch All".into(), Action::LaunchBatch(*id))],
                    vec![(pick.into(), Action::PickBatch(*id, !all))],
                ]
            }
        }
    }

    /// What can be done with one or more clients, in groups. `picked` are the clients that
    /// selection-wide actions, like recalling, apply to. Single-client actions use `pid`, the
    /// client that was clicked.
    fn client_menu(&self, pid: u32, picked: &[u32]) -> Vec<Vec<Item>> {
        let Some(client) = self.clients.get(&pid).filter(|client| client.open) else {
            return Vec::new();
        };
        let linked = !client.links.is_empty();
        let mut groups = vec![vec![("Play".into(), Action::Play(pid))]];
        if linked {
            groups[0].push(("Show Chat".into(), Action::Chat(pid)));
        }
        let recallable = picked.iter().any(|pid| {
            self.clients
                .get(pid)
                .is_some_and(|client| !client.links.is_empty() && client.status.is_some())
        });
        if recallable {
            let recall = |&(label, command): &(&str, &'static str)| {
                let text = if picked.len() > 1 {
                    format!("Recall {} Clients to {label}", picked.len())
                } else {
                    format!("Recall to {label}")
                };
                (text.into(), Action::Type(picked.to_vec(), command))
            };
            groups.push(RECALLS.iter().map(recall).collect());
        }
        if let Some(shown) = client.shown {
            let item = |part, name| {
                let on = !shown.get(part);
                let verb = if on { "Show" } else { "Hide" };
                (format!("{verb} {name}").into(), Action::Show(pid, part, on))
            };
            groups.push(vec![item(Part::Ui, "UI"), item(Part::World, "World")]);
        }
        if !client.injecting {
            let label = if linked {
                "Eject Relay"
            } else {
                "Inject Relay"
            };
            groups.push(vec![(label.into(), Action::ToggleDll(pid))]);
        }
        groups.push(vec![("Close Client…".into(), Action::Close(pid))]);
        groups
    }

    /// Do what was chosen, unless it can't be done any more.
    fn choose(&mut self, item: &Item, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        cx.notify();
        let now = self.menu_items(&menu.target, cx);
        if !now.iter().flatten().any(|now| now == item) {
            return;
        }
        match &item.1 {
            Action::Play(pid) => self.play(Some(*pid)),
            Action::Chat(pid) => {
                self.show(Page::Chat);
                self.show_chat_of(Some(*pid), cx);
            }
            Action::Type(pids, command) => {
                self.type_into_all(pids, command);
            }
            Action::Show(pid, part, on) => {
                self.error = None;
                self.show_part_of(*pid, *part, *on);
            }
            Action::ToggleDll(pid) => self.toggle_dll(*pid),
            Action::Close(pid) => self.ask_to_close(*pid, cx),
            Action::Launch(i, options) => {
                self.ticked.remove(i);
                self.launch_accounts(vec![*i], *options);
            }
            Action::Pick(i) => self.toggle_picked(*i),
            Action::LaunchBatch(id) => {
                let stopped = self.stopped_in(*id);
                self.ticked.retain(|i| !stopped.contains(i));
                self.launch_accounts(stopped, self.view.launch);
            }
            Action::CreateAccount => cx.defer(|cx| settings::open_at(Some(Pane::Accounts), cx)),
            Action::CancelSignIn => self.config.update(cx, |config, cx| config.cancel_sign_in(cx)),
            Action::SignOut => self.config.update(cx, |config, cx| config.sign_out(cx)),
            Action::PickBatch(id, true) => self.ticked.extend(self.stopped_in(*id)),
            Action::PickBatch(id, false) => {
                let stopped = self.stopped_in(*id);
                self.ticked.retain(|i| !stopped.contains(i));
            }
        }
    }

    /// The menu that's open, over everything else.
    pub fn context_menu(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let menu = self.menu.as_ref()?;
        let at = menu.at;
        let groups = menu.groups.clone();
        let target = menu.target.clone();
        let now: Vec<Item> = self.menu_items(&target, cx).into_iter().flatten().collect();
        if now.is_empty() {
            // It's gone.
            self.menu = None;
            return None;
        }
        let mut n = 0usize;
        let mut rows = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            if i > 0 {
                rows.push(div().my_1().h(px(1.0)).bg(rgb(BORDER)).into_any_element());
            }
            for item in group {
                let label = item.0.clone();
                let row = div()
                    .id(("menu-item", n))
                    .debug_selector({
                        let label = label.clone();
                        move || format!("menu-{label}")
                    })
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .when(matches!(&item.1, Action::Close(_)), |row| {
                        row.text_color(rgb(BAD))
                    })
                    .child(label)
                    .map(|row| {
                        if !now.contains(&item) {
                            return row.text_color(rgb(MUTED));
                        }
                        row.cursor_pointer()
                            .hover(|row| row.bg(rgb(HOVER)))
                            .on_click(cx.listener(move |wall, _, _, cx| wall.choose(&item, cx)))
                    });
                rows.push(row.into_any_element());
                n += 1;
            }
        }
        let panel = div()
            .debug_selector(|| "context-menu".into())
            .occlude()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .min_w(px(180.0))
            .p_1()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgb(0x363a44))
            .bg(rgb(0x1f2228))
            .shadow_lg()
            .text_sm()
            .children(rows);
        Some(
            div()
                .id("menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                // A click outside the menu only closes it.
                .occlude()
                .on_any_mouse_down(cx.listener(|wall, _, _, cx| {
                    wall.menu = None;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(deferred(
                    anchored()
                        .position(at)
                        .snap_to_window_with_margin(px(8.0))
                        .child(panel),
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    use futures::channel::mpsc::unbounded;
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use libalembic::characters::AccountKey;
    use libalembic::link::{Report, Shown, Status};

    use super::*;
    use crate::backend::{Backend, Start};
    use crate::capture::Frames;
    use crate::message::WM_CLOSE;
    use crate::sidebar::View;
    use crate::{CLIENT_START, Event, demo};

    type Log = Rc<RefCell<Vec<String>>>;

    fn open(cx: &mut TestAppContext) -> (Entity<Wall>, Log, &mut VisualTestContext) {
        cx.update(|cx| demo::config(true).share(cx));
        let log = Log::default();
        let [sent, launched, injected, typed, showed] = std::array::from_fn(|_| log.clone());
        let backend = Backend {
            send: Box::new(move |message| {
                if message.id == WM_CLOSE {
                    sent.borrow_mut().push(format!("close {}", message.pid));
                }
            }),
            watch: Box::new(|_| {}),
            launch: Box::new(move |accounts, options| {
                for Start { account, .. } in accounts {
                    let line = format!("launch {} {}", account.username, options.without_relay);
                    launched.borrow_mut().push(line);
                }
            }),
            configure: Box::new(|_| {}),
            reconnect: Box::new(|| {}),
            inject: Box::new(move |pid, on| {
                injected.borrow_mut().push(format!("inject {pid} {on}"));
            }),
            type_line: Box::new(move |pid, line| {
                typed.borrow_mut().push(format!("type {pid} {line}"));
                Ok(())
            }),
            show_part: Box::new(move |pid, part, on| {
                showed.borrow_mut().push(format!("show {pid} {part:?} {on}"));
                Ok(())
            }),
        };
        let (wall, cx) = cx.add_window_view(|window, cx| {
            let events = unbounded().1;
            let view = View::default();
            Wall::new(view, backend, Frames::default(), events, None, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (wall, log, cx)
    }

    fn press(cx: &mut VisualTestContext, selector: &'static str, button: MouseButton) {
        let bounds = cx.debug_bounds(selector);
        let at = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_mouse_down(at.center(), button, Modifiers::default());
        cx.simulate_mouse_up(at.center(), button, Modifiers::default());
        cx.run_until_parked();
    }

    fn pick(cx: &mut VisualTestContext, on: &'static str, item: &'static str) {
        press(cx, on, MouseButton::Right);
        press(cx, item, MouseButton::Left);
        assert!(cx.debug_bounds("context-menu").is_none());
    }

    fn click_with(cx: &mut VisualTestContext, selector: &'static str, modifiers: Modifiers) {
        let bounds = cx.debug_bounds(selector);
        let at = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(at.center(), modifiers);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn accounts_can_be_launched_and_picked(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        let name = wall.read_with(cx, |wall, _| wall.accounts[1].username.clone());
        let key = wall.read_with(cx, |wall, _| {
            let account = &wall.accounts[1];
            AccountKey::new(&wall.servers[account.server_index], account)
        });
        let fail = |cx: &mut VisualTestContext| {
            wall.update(cx, |wall, cx| {
                wall.handle(Event::LaunchFailed(key.clone(), "oh".into()));
                cx.notify();
            });
            cx.run_until_parked();
        };
        pick(cx, "account-1", "menu-Launch");
        // It isn't launched again while that's still to come, even if it's picked.
        press(cx, "account-1", MouseButton::Right);
        assert!(cx.debug_bounds("context-menu").is_none());
        press(cx, "account-1", MouseButton::Left);
        press(cx, "launch", MouseButton::Left);
        assert_eq!(log.borrow().len(), 1);
        wall.read_with(cx, |wall, _| assert!(wall.error.is_some()));
        fail(cx);
        pick(cx, "account-1", "menu-Launch without Relay");
        fail(cx);
        assert_eq!(
            *log.borrow(),
            [
                format!("launch {name} false"),
                format!("launch {name} true")
            ]
        );
        // That was only for once.
        wall.read_with(cx, |wall, _| assert!(!wall.view.launch.without_relay));

        pick(cx, "account-1", "menu-Pick");
        wall.read_with(cx, |wall, _| assert!(wall.ticked.contains(&1)));
        pick(cx, "account-1", "menu-Unpick");
        wall.read_with(cx, |wall, _| assert!(wall.ticked.is_empty()));
    }

    #[gpui::test]
    fn groups_can_be_launched_and_picked(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        let picked = |cx: &mut VisualTestContext| {
            let mut picked: Vec<_> = wall.read_with(cx, |w, _| w.ticked.iter().copied().collect());
            picked.sort();
            picked
        };
        // The second server has accounts 13 to 15. Start the first of them.
        let run = |cx: &mut VisualTestContext, pid: u32, i: usize| {
            wall.update(cx, |wall, cx| {
                let account = &wall.accounts[i];
                let key = AccountKey::new(&wall.servers[account.server_index], account);
                wall.handle(Event::Launched(pid, key));
                wall.handle(Event::Appeared(pid));
                cx.notify();
            });
            cx.run_until_parked();
        };
        run(cx, 7, 13);

        // Picking adds to what's picked, and leaves out what's running.
        pick(cx, "account-1", "menu-Pick");
        pick(cx, "account-14", "menu-Pick");
        pick(cx, "heading-1", "menu-Pick All");
        assert_eq!(picked(cx), [1, 14, 15]);
        pick(cx, "heading-1", "menu-Unpick All");
        assert_eq!(picked(cx), [1]);

        // It's the same if the group is folded. Other groups' picks stay.
        press(cx, "heading-1", MouseButton::Left);
        assert!(cx.debug_bounds("account-14").is_none());
        pick(cx, "heading-1", "menu-Pick All");
        assert!(log.borrow().is_empty());
        pick(cx, "heading-1", "menu-Launch All");
        assert_eq!(*log.borrow(), ["launch Other 2 false", "launch Other 3 false"]);
        assert_eq!(picked(cx), [1]);

        // They aren't launched again while that's still to come, even if we lose the relay.
        let offers = |cx: &mut VisualTestContext, events: Vec<Event>| {
            wall.update(cx, |wall, cx| {
                for event in events {
                    wall.handle(event);
                }
                cx.notify();
            });
            cx.run_until_parked();
            press(cx, "heading-1", MouseButton::Right);
            let offers = cx.debug_bounds("menu-Launch All").is_some();
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            offers
        };
        let key = wall.read_with(cx, |wall, _| {
            AccountKey::new(&wall.servers[1], &wall.accounts[14])
        });
        assert!(!offers(cx, vec![]));
        assert!(offers(cx, vec![Event::LaunchFailed(key.clone(), "oh".into())]));
        // It's most likely starting, but not forever.
        assert!(!offers(cx, vec![Event::Launched(8, key)]));
        let age = |cx: &mut VisualTestContext| {
            wall.update(cx, |wall, _| {
                for client in wall.clients.values_mut() {
                    client.launched = Some(Instant::now() - CLIENT_START);
                }
            });
        };
        age(cx);
        assert!(offers(cx, vec![]));
        assert!(!offers(cx, vec![Event::ReportsStarted(8, 1)]));
        run(cx, 9, 15);
        age(cx);
        let lost = Event::Disconnected { retrying: false };
        wall.update(cx, |wall, _| wall.handle(Event::ReportsStarted(9, 1)));
        wall.update(cx, |wall, _| wall.handle(Event::ReportsStarted(7, 1)));
        assert!(!offers(cx, vec![lost]));
        // Without the DLL either, only the next relay knows.
        assert!(!offers(cx, vec![Event::ReportsEnded(9, 1)]));
        assert!(offers(cx, vec![Event::Scanned]));
        run(cx, 9, 15);

        // There's nothing to do once they all run.
        press(cx, "heading-1", MouseButton::Right);
        assert!(cx.debug_bounds("context-menu").is_none());
    }

    #[gpui::test]
    fn picked_clients_share_recalls(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        let keys = wall.read_with(cx, |wall, _| {
            [0usize, 1, 2].map(|i| {
                let account = &wall.accounts[i];
                AccountKey::new(&wall.servers[account.server_index], account)
            })
        });
        wall.update(cx, |wall, cx| {
            for (pid, key) in [7, 8, 9].into_iter().zip(keys) {
                wall.handle(Event::Launched(pid, key));
                wall.handle(Event::Appeared(pid));
                wall.handle(Event::ReportsStarted(pid, pid as usize));
                wall.handle(Event::Report(pid, Report::Status(Some(Status::default()))));
            }
            cx.notify();
        });
        cx.run_until_parked();

        click_with(cx, "client-7", Modifiers::default());
        let toggle = cx.update(|_, cx| Modifiers::secondary_key(cx));
        click_with(cx, "client-8", toggle);
        press(cx, "client-7", MouseButton::Right);
        assert!(cx.debug_bounds("menu-Recall to Lifestone").is_none());
        press(cx, "menu-Recall 2 Clients to Lifestone", MouseButton::Left);
        assert_eq!(*log.borrow(), ["type 7 @lifestone", "type 8 @lifestone"]);
        log.borrow_mut().clear();

        // Right-clicking a client that isn't picked only recalls it, even while others are.
        press(cx, "client-9", MouseButton::Right);
        assert!(
            cx.debug_bounds("menu-Recall 2 Clients to Lifestone")
                .is_none()
        );
        press(cx, "menu-Recall to Lifestone", MouseButton::Left);
        assert_eq!(*log.borrow(), ["type 9 @lifestone"]);
    }

    #[gpui::test]
    fn clients_offer_what_they_can_do(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        let handle = |cx: &mut VisualTestContext, event| {
            wall.update(cx, |wall, cx| {
                wall.handle(event);
                cx.notify();
            });
            cx.run_until_parked();
        };
        handle(cx, Event::Appeared(7));
        press(cx, "tile-7", MouseButton::Right);
        assert!(cx.debug_bounds("menu-Show Chat").is_none());
        assert!(cx.debug_bounds("menu-Recall to Lifestone").is_none());
        press(cx, "menu-Inject Relay", MouseButton::Left);

        handle(cx, Event::ReportsStarted(7, 1));
        handle(cx, Event::InjectDone(7));
        handle(
            cx,
            Event::Report(7, Report::Status(Some(Status::default()))),
        );
        pick(cx, "tile-7", "menu-Recall to Lifestone");
        // Its DLL can be too old for this.
        press(cx, "tile-7", MouseButton::Right);
        assert!(cx.debug_bounds("menu-Hide UI").is_none());
        cx.simulate_keystrokes("escape");
        let all = Shown { ui: true, world: true };
        handle(cx, Event::Report(7, Report::Shown(all)));
        pick(cx, "tile-7", "menu-Hide UI");
        pick(cx, "tile-7", "menu-Hide World");
        pick(cx, "tile-7", "menu-Show UI");
        pick(cx, "tile-7", "menu-Eject Relay");
        handle(cx, Event::InjectDone(7));
        pick(cx, "tile-7", "menu-Close Client…");
        press(cx, "cancel-close", MouseButton::Left);
        pick(cx, "tile-7", "menu-Close Client…");
        assert!(!log.borrow().contains(&"close 7".into()));
        press(cx, "confirm-close", MouseButton::Left);
        assert_eq!(
            *log.borrow(),
            [
                "inject 7 true",
                "type 7 @lifestone",
                "show 7 Ui false",
                "show 7 World false",
                "show 7 Ui true",
                "inject 7 false",
                "close 7"
            ]
        );
        pick(cx, "tile-7", "menu-Show Chat");
        wall.read_with(cx, |wall, _| assert!(wall.can_type()));
        wall.update(cx, |wall, cx| {
            wall.show(Page::Clients);
            cx.notify();
        });
        cx.run_until_parked();
        pick(cx, "tile-7", "menu-Play");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(7)));
    }

    /// A client whose character is in the world.
    fn in_world(wall: &Entity<Wall>, cx: &mut VisualTestContext) {
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Appeared(7));
            wall.handle(Event::ReportsStarted(7, 1));
            wall.handle(Event::Report(7, Report::Status(Some(Status::default()))));
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn stays_put_when_the_client_changes(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        in_world(&wall, cx);
        press(cx, "tile-7", MouseButton::Right);
        let close = cx.debug_bounds("menu-Close Client…");
        let recall = cx.debug_bounds("menu-Recall to Marketplace");
        let recall = recall.unwrap().center();
        cx.simulate_mouse_down(recall, MouseButton::Left, Modifiers::default());
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Report(7, Report::Status(None)));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_up(recall, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(log.borrow().is_empty());
        assert_eq!(cx.debug_bounds("menu-Close Client…"), close);
        // The rest still works.
        press(cx, "menu-Close Client…", MouseButton::Left);
        press(cx, "confirm-close", MouseButton::Left);
        assert_eq!(*log.borrow(), ["close 7"]);
    }

    #[gpui::test]
    fn does_only_what_can_still_be_done(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        in_world(&wall, cx);
        press(cx, "tile-7", MouseButton::Right);
        wall.update(cx, |wall, cx| {
            // Before it's drawn again.
            wall.handle(Event::Report(7, Report::Status(None)));
            wall.choose(
                &(
                    "Recall to House".into(),
                    Action::Type(vec![7], "@house recall"),
                ),
                cx,
            );
            assert!(wall.menu.is_none());
        });
        assert!(log.borrow().is_empty());
    }

    #[gpui::test]
    fn goes_away_with_what_is_under_it(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(cx);
        in_world(&wall, cx);
        press(cx, "tile-7", MouseButton::Right);
        wall.update(cx, |wall, cx| {
            wall.show(Page::Vitals);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("context-menu").is_none());

        press(cx, "account-1", MouseButton::Right);
        assert!(cx.debug_bounds("context-menu").is_some());
        wall.update_in(cx, |wall, window, cx| {
            wall.open_setup(window, cx);
            assert!(wall.menu.is_none());
        });
    }

    #[gpui::test]
    fn does_not_open_over_a_client_being_played(cx: &mut TestAppContext) {
        let (wall, _, cx) = open(cx);
        in_world(&wall, cx);
        wall.update(cx, |wall, cx| {
            wall.play(Some(7));
            wall.open_menu(Target::Account(1), Point::default(), cx);
            assert!(wall.menu.is_none());
        });
    }

    #[gpui::test]
    fn goes_away_without_doing_anything(cx: &mut TestAppContext) {
        let (wall, log, cx) = open(cx);
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Appeared(7));
            cx.notify();
        });
        cx.run_until_parked();
        press(cx, "tile-7", MouseButton::Right);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("context-menu").is_none());

        // A click outside only closes it, even on something else.
        press(cx, "tile-7", MouseButton::Right);
        press(cx, "account-1", MouseButton::Left);
        assert!(cx.debug_bounds("context-menu").is_none());
        wall.read_with(cx, |wall, _| {
            assert!(wall.ticked.is_empty() && wall.playing.is_none());
        });

        press(cx, "tile-7", MouseButton::Right);
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Gone(7));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("context-menu").is_none());
        assert!(log.borrow().is_empty());
    }
}
