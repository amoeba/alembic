//! The list of clients beside the wall: every account, running or not, and any client
//! that was started elsewhere.
//!
//! The controls copy Linear's issue lists. Tabs for the filter you switch most are always
//! visible, and one button opens a panel with how to group and order the rest.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use gpui::{Context, FontWeight, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};
use libalembic::characters::{AccountKey, Screen};
use serde::{Deserialize, Serialize};

use crate::backend::LaunchOptions;
use crate::context_menu::Target;
use crate::graphics::Graphics;
use crate::platform::SETTINGS_KEYS;
use crate::ui::{ACCENT, CHOSEN, HOVER, MUTED, pill};
use crate::{CLIENT_START, Client, SIDEBAR, STATUS_BAR, Wall};

/// The height of the tabs, which the panel opens under.
const TABS: f32 = 40.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Show {
    #[default]
    All,
    Running,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum GroupBy {
    Nothing,
    #[default]
    Server,
    Status,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum OrderBy {
    /// As in Alembic's config.
    #[default]
    Config,
    Name,
    /// Whoever is closest to dying first.
    Health,
}

/// What the sidebar lists, and how. Saved between runs.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    show: Show,
    group: GroupBy,
    order: OrderBy,
    /// Titles of groups that are folded away.
    collapsed: BTreeSet<String>,
    #[serde(flatten)]
    pub launch: LaunchOptions,
    /// Where to save, or None to only remember until we exit.
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl View {
    pub fn load(path: &Path) -> Self {
        let view = std::fs::read_to_string(path)
            .ok()
            .and_then(|contents| {
                serde_json::from_str(&contents)
                    .inspect_err(|error| eprintln!("Ignoring invalid {}: {error}", path.display()))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            path: Some(path.into()),
            ..view
        }
    }

    /// Launch clients with this from now on.
    pub fn choose_graphics(&mut self, graphics: Graphics) {
        if self.launch.graphics != graphics {
            self.launch.graphics = graphics;
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let save = || -> anyhow::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            Ok(std::fs::write(path, serde_json::to_string_pretty(self)?)?)
        };
        if let Err(error) = save() {
            eprintln!("Failed to save {}: {error}", path.display());
        }
    }
}

/// In the order that groups are listed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Status {
    World,
    Login,
    Starting,
    Stopped,
}

impl Status {
    fn title(self) -> &'static str {
        match self {
            Status::World => "In the world",
            Status::Login => "At login",
            Status::Starting => "Starting",
            Status::Stopped => "Not running",
        }
    }

    fn color(self) -> Option<u32> {
        match self {
            Status::World => Some(0x4fb477),
            Status::Login | Status::Starting => Some(0xd9a441),
            Status::Stopped => None,
        }
    }
}

/// A running client, or an account without one.
#[derive(Clone, Debug)]
struct Entry {
    pid: Option<u32>,
    /// Indices into the config, unless the client was started elsewhere.
    account: Option<usize>,
    server: Option<usize>,
    name: String,
    status: Status,
    health: Option<f32>,
}

struct Group {
    /// What tells it from the others, however the list is grouped now.
    id: usize,
    title: Option<String>,
    entries: Vec<Entry>,
}

fn shown(show: Show, entry: &Entry) -> bool {
    match show {
        Show::All => true,
        Show::Running => entry.pid.is_some(),
        Show::Stopped => entry.pid.is_none(),
    }
}

/// Filter, order and group entries, which come in the config's order.
fn arrange(mut entries: Vec<Entry>, view: &View, servers: &[String]) -> Vec<Group> {
    entries.retain(|entry| shown(view.show, entry));
    match view.order {
        OrderBy::Config => {}
        OrderBy::Name => entries.sort_by(|a, b| natural(&a.name, &b.name)),
        OrderBy::Health => entries.sort_by(|a, b| {
            let health = |entry: &Entry| entry.health.unwrap_or(f32::INFINITY);
            health(a).total_cmp(&health(b))
        }),
    }

    let mut groups = BTreeMap::new();
    for entry in entries {
        let (position, title) = match view.group {
            GroupBy::Nothing => (0, None),
            GroupBy::Server => match entry.server {
                Some(i) => (i, Some(servers[i].clone())),
                None => (usize::MAX, Some("Started elsewhere".into())),
            },
            GroupBy::Status => (entry.status as usize, Some(entry.status.title().into())),
        };
        groups
            .entry(position)
            .or_insert_with(|| Group {
                id: position,
                title,
                entries: Vec::new(),
            })
            .entries
            .push(entry);
    }
    groups.into_values().collect()
}

/// Compare names ignoring case, and with "Mule 2" before "Mule 10".
fn natural(a: &str, b: &str) -> Ordering {
    fn parts(name: &str) -> Vec<(u128, String)> {
        let mut parts: Vec<(u128, String)> = Vec::new();
        let mut digits = false;
        for c in name.to_lowercase().chars() {
            if parts.is_empty() || c.is_ascii_digit() != digits {
                digits = c.is_ascii_digit();
                parts.push((0, String::new()));
            }
            if let Some((_, text)) = parts.last_mut() {
                text.push(c);
            }
        }
        for (number, text) in &mut parts {
            *number = text.parse().unwrap_or(0);
        }
        parts
    }
    parts(a).cmp(&parts(b)).then_with(|| a.cmp(b))
}

impl Wall {
    fn entries(&self) -> Vec<Entry> {
        let running = |pid: u32, client: &Client, account: Option<usize>| Entry {
            pid: Some(pid),
            account,
            server: account.map(|i| self.accounts[i].server_index),
            name: match &client.account {
                Some(key) => key.username.clone(),
                None => format!("Client {pid}"),
            },
            status: match client.state.as_ref().map(|state| state.screen) {
                Some(Screen::World) => Status::World,
                Some(Screen::Login) => Status::Login,
                Some(Screen::Other) | None => Status::Starting,
            },
            health: client.status.as_ref().map(|s| s.health.fraction()),
        };

        let open = || self.clients.iter().filter(|(_, client)| client.open);
        let mut entries = Vec::new();
        let mut listed = HashSet::new();
        for (i, account) in self.accounts.iter().enumerate() {
            if self.key(i).is_none() {
                continue;
            }
            let before = entries.len();
            for (pid, client) in open() {
                let ours = client.account.as_ref().is_some_and(|key| self.is_account(key, i));
                if ours && listed.insert(*pid) {
                    entries.push(running(*pid, client, Some(i)));
                }
            }
            if entries.len() == before {
                entries.push(Entry {
                    pid: None,
                    account: Some(i),
                    server: Some(account.server_index),
                    name: account.username.clone(),
                    status: Status::Stopped,
                    health: None,
                });
            }
        }
        let elsewhere = open().filter(|(pid, _)| !listed.contains(pid));
        entries.extend(elsewhere.map(|(pid, client)| running(*pid, client, None)));
        entries
    }

    fn set_view(&mut self, change: impl FnOnce(&mut View), cx: &mut Context<Self>) {
        change(&mut self.view);
        if self.view.show == Show::Running {
            // Don't launch accounts that can't be seen.
            self.ticked.clear();
        }
        self.view.save();
        cx.notify();
    }

    /// What's listed, in groups. Folded groups have all of their entries too.
    fn groups(&self, entries: Vec<Entry>) -> Vec<Group> {
        let servers: Vec<String> = self.servers.iter().map(|s| s.name.clone()).collect();
        arrange(entries, &self.view, &servers)
    }

    /// What identifies an account, unless its server doesn't exist.
    pub fn key(&self, i: usize) -> Option<AccountKey> {
        self.keys.get(i)?.clone()
    }

    /// Whether this key is an account's, now or when its client was launched.
    pub fn is_account(&self, key: &AccountKey, i: usize) -> bool {
        self.keys.get(i).and_then(Option::as_ref).is_some_and(|now| {
            let either = |(a, b): &(AccountKey, AccountKey)| {
                (a, b) == (key, now) || (a, b) == (now, key)
            };
            now == key || self.merged.iter().any(either)
        })
    }

    /// Whether this account could have a client, as a second one would take its login. Until
    /// its window opens, or if we lose the relay, a client's account is listed as stopped.
    pub fn may_have_client(&self, i: usize) -> bool {
        self.launching.iter().any(|key| self.is_account(key, i))
            || self.clients.values().any(|client| {
                let starting = client.launched.is_some_and(|at| at.elapsed() < CLIENT_START);
                let alive = client.opened || starting || !client.links.is_empty();
                alive && client.account.as_ref().is_some_and(|key| self.is_account(key, i))
            })
    }

    /// The accounts in a group to launch or pick all at once, in the config's order. This
    /// leaves out any that could have a client.
    pub fn stopped_in(&self, group: usize) -> Vec<usize> {
        let mut groups = self.groups(self.entries()).into_iter();
        let entries = groups.find(|g| g.id == group).map(|g| g.entries);
        let stopped = entries.into_iter().flatten().filter(|e| e.pid.is_none());
        let mut accounts: Vec<usize> = stopped
            .filter_map(|e| e.account)
            .filter(|&i| !self.may_have_client(i))
            .collect();
        accounts.sort();
        accounts
    }

    pub fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entries = self.entries();
        let tabs = self.tabs(&entries, cx);
        let groups = self.groups(entries);
        let empty = groups.is_empty();

        let mut list = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            let mut open = true;
            if let Some(title) = group.title {
                open = !self.view.collapsed.contains(&title);
                list.push(
                    group_heading(i, group.id, title, group.entries.len(), open, cx).into_any_element(),
                );
            }
            if open {
                for entry in group.entries {
                    list.push(self.entry(entry, cx).into_any_element());
                }
            }
        }

        div()
            .absolute()
            .top_0()
            .left_0()
            .bottom(px(STATUS_BAR))
            .w(px(SIDEBAR))
            .flex()
            .flex_col()
            .bg(rgb(0x16181c))
            .text_sm()
            .child(tabs)
            .child(
                div()
                    .id("sidebar")
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .pb_3()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(list)
                    .when(empty, |list| {
                        let text = match self.view.show {
                            Show::Running => "No clients are running.".into(),
                            Show::Stopped => "Every account is running.".into(),
                            Show::All => {
                                format!("No accounts yet. Add one in Settings ({SETTINGS_KEYS}).")
                            }
                        };
                        list.child(div().pt_3().px_2().text_color(rgb(MUTED)).child(text))
                    }),
            )
            // Nothing can be picked while only running clients are listed.
            .when(self.view.show != Show::Running, |sidebar| {
                sidebar
                    .child(self.relay_choice(cx))
                    .child(self.launch_button(cx))
            })
            .child(self.profile(cx))
    }

    fn tabs(&self, entries: &[Entry], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = |label: &'static str, show: Show| {
            let count = entries.iter().filter(|entry| shown(show, entry)).count();
            pill(("show", show as usize), self.view.show == show)
                .child(format!("{label} {count}"))
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.set_view(|view| view.show = show, cx);
                }))
        };
        div()
            .flex_none()
            .h(px(TABS))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(tab("All", Show::All))
                    .child(tab("Running", Show::Running))
                    .child(tab("Stopped", Show::Stopped)),
            )
            .child(
                pill(("view", 0), self.view_open)
                    .when(!self.view_open, |button| button.bg(rgb(HOVER)))
                    .child("View ▾")
                    .on_click(cx.listener(|wall, _, _, cx| {
                        wall.view_open = true;
                        cx.notify();
                    })),
            )
    }

    /// The panel that the View button opens, over everything else.
    pub fn view_panel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let setting = |label: &'static str, options: Vec<gpui::AnyElement>| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_color(rgb(MUTED)).child(label))
                .child(div().flex().gap_1().children(options))
        };
        let group = |label: &'static str, group: GroupBy| {
            pill(("group", group as usize), self.view.group == group)
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.set_view(|view| view.group = group, cx);
                }))
                .into_any_element()
        };
        let order = |label: &'static str, order: OrderBy| {
            pill(("order", order as usize), self.view.order == order)
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.set_view(|view| view.order = order, cx);
                }))
                .into_any_element()
        };
        div()
            .id("view-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            // A click outside the panel only closes it.
            .occlude()
            .on_click(cx.listener(|wall, _, _, cx| {
                wall.view_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("view-panel")
                    .occlude()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .absolute()
                    .top(px(TABS))
                    .left(px(12.0))
                    .w(px(320.0))
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(0x363a44))
                    .bg(rgb(0x1f2228))
                    .shadow_lg()
                    .text_sm()
                    .child(setting(
                        "Group by",
                        vec![
                            group("None", GroupBy::Nothing),
                            group("Server", GroupBy::Server),
                            group("Status", GroupBy::Status),
                        ],
                    ))
                    .child(setting(
                        "Order by",
                        vec![
                            order("Default", OrderBy::Config),
                            order("Name", OrderBy::Name),
                            order("Lowest health", OrderBy::Health),
                        ],
                    )),
            )
    }

    fn entry(&self, entry: Entry, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ticked = entry.pid.is_none() && entry.account.is_some_and(|i| self.ticked.contains(&i));
        // Accounts and PIDs could otherwise share an ID.
        let id = match (entry.pid, entry.account) {
            (Some(pid), _) => ("client", pid as usize),
            (None, account) => ("account", account.unwrap_or_default()),
        };

        // What the name and the group's heading don't say.
        let mut details = Vec::new();
        if self.view.group != GroupBy::Server
            && self.servers.len() > 1
            && let Some(server) = entry.server
        {
            details.push(self.servers[server].name.clone());
        }
        let tile = entry
            .pid
            .and_then(|pid| self.open_clients().position(|client| client == pid));
        let aside = match (self.view.order, entry.health, tile) {
            (OrderBy::Health, Some(health), _) => Some(format!("{:.0}%", health * 100.0)),
            (_, _, Some(tile)) => Some((tile + 1).to_string()),
            _ => None,
        };

        let target = match (entry.pid, entry.account) {
            (Some(pid), _) => Some(Target::Client(pid)),
            (None, account) => account.map(Target::Account),
        };

        div()
            .id(id)
            .debug_selector(|| format!("{}-{}", id.0, id.1))
            // Scroll a long list, rather than squash it.
            .flex_none()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .when(ticked, |row| row.bg(rgb(CHOSEN)))
            .hover(|row| row.bg(rgb(HOVER)))
            .child(div().flex_none().size(px(8.0)).rounded_full().map(|dot| {
                match entry.status.color() {
                    Some(color) => dot.bg(rgb(color)),
                    None => dot.border_1().border_color(rgb(MUTED)),
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(entry.name.clone()))
                    .when(!details.is_empty(), |text| {
                        text.child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child(details.join("  ·  ")),
                        )
                    }),
            )
            .children(aside.map(|aside| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(aside)
            }))
            .on_click(cx.listener(move |wall, _, _, cx| {
                if let Some(pid) = entry.pid {
                    wall.play(Some(pid));
                } else if let Some(i) = entry.account {
                    wall.toggle_picked(i);
                }
                cx.notify();
            }))
            .when_some(target, |row, target| {
                row.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |wall, event: &MouseDownEvent, _, cx| wall.open_menu(target, event.position, cx)),
                )
            })
    }

    /// Pick an account to launch, or not after all.
    pub fn toggle_picked(&mut self, i: usize) {
        if !self.ticked.remove(&i) {
            self.ticked.insert(i);
        }
    }

    /// Whether this account is listed as stopped. It can still be starting.
    pub fn is_stopped(&self, i: usize) -> bool {
        let entries = self.entries();
        entries.iter().any(|e| e.account == Some(i) && e.pid.is_none())
    }

    fn relay_choice(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let without = self.view.launch.without_relay;
        div()
            .id("without-relay")
            .debug_selector(|| "without-relay".into())
            .flex_none()
            .mx_3()
            .mt_2()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|row| row.bg(rgb(HOVER)))
            .text_xs()
            .when(!without, |row| row.text_color(rgb(MUTED)))
            .child(
                div()
                    .flex_none()
                    .size(px(12.0))
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(MUTED))
                    .when(without, |mark| mark.bg(rgb(ACCENT))),
            )
            .child("Launch without Relay")
            .on_click(cx.listener(|wall, _, _, cx| {
                wall.set_view(|view| view.launch.without_relay = !view.launch.without_relay, cx);
            }))
    }

    fn launch_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self.ticked.len();
        div()
            .id("launch")
            .debug_selector(|| "launch".into())
            .m_3()
            .py_2()
            .flex_none()
            .rounded_md()
            .text_center()
            .map(|button| {
                if count == 0 {
                    button
                        .bg(rgb(0x24272e))
                        .text_color(rgb(0x6b717c))
                        .child("Pick accounts to launch")
                } else {
                    button
                        .bg(rgb(0x3b6fd4))
                        .cursor_pointer()
                        .child(format!("Launch {count}"))
                        .on_click(cx.listener(|wall, _, _, cx| {
                            wall.launch();
                            cx.notify();
                        }))
                }
            })
    }
}

fn group_heading(
    i: usize,
    id: usize,
    title: String,
    count: usize,
    open: bool,
    cx: &mut Context<Wall>,
) -> impl IntoElement + use<> {
    div()
        .id(("heading", i))
        .debug_selector(|| format!("heading-{i}"))
        .flex_none()
        .mt_2()
        .px_2()
        .py_1()
        .flex()
        .gap_2()
        .rounded_md()
        .cursor_pointer()
        .hover(|heading| heading.bg(rgb(HOVER)))
        .text_xs()
        .text_color(rgb(MUTED))
        .child(div().w(px(8.0)).child(if open { "▾" } else { "▸" }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.clone()),
        )
        .child(count.to_string())
        .on_click(cx.listener(move |wall, _, _, cx| {
            wall.set_view(
                |view| {
                    if !view.collapsed.remove(&title) {
                        view.collapsed.insert(title.clone());
                    }
                },
                cx,
            );
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |wall, event: &MouseDownEvent, _, cx| wall.open_menu(Target::Group(id), event.position, cx)),
        )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use futures::channel::mpsc::unbounded;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use libalembic::characters::ClientState;

    use super::*;
    use crate::backend::Backend;
    use crate::capture::Frames;
    use crate::config::Config;
    use crate::{CloseClient, Event, LaunchPicked, ShowWall, fake};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector);
        let bounds = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn clicking_through_the_sidebar(cx: &mut TestAppContext) {
        let (servers, accounts) = fake::settings();
        let key = AccountKey::new(&servers[0], &accounts[0]);
        // The first account on the second server.
        assert_eq!(accounts[13].server_index, 1);
        let launched = Rc::new(RefCell::new(Vec::new()));
        let backend = Backend {
            launch: Box::new({
                let launched = launched.clone();
                move |accounts, options| {
                    let names = accounts.into_iter().map(|it| (it.server.name, it.account.username));
                    launched.borrow_mut().extend(names);
                    assert!(options.without_relay);
                    assert_eq!(options.graphics, Graphics::Wine);
                }
            }),
            ..Backend::inert()
        };
        cx.update(|cx| fake::config(true).share(cx));
        let (events, receiver) = unbounded();
        let (wall, cx) = cx.add_window_view(|window, cx| {
            Wall::new(
                View::default(),
                backend,
                Frames::default(),
                receiver,
                None,
                window,
                cx,
            )
        });
        events.unbounded_send(Event::Launched(7, key)).unwrap();
        events.unbounded_send(Event::Appeared(7)).unwrap();
        let state = ClientState::default();
        events.unbounded_send(Event::State(7, state)).unwrap();
        cx.run_until_parked();

        // The menu bar asks this about its items.
        let available = |cx: &mut VisualTestContext, action: &dyn gpui::Action| {
            cx.update(|window, cx| window.is_action_available(action, cx))
        };
        assert!(available(cx, &ShowWall));
        assert!(!available(cx, &LaunchPicked));
        assert!(!available(cx, &CloseClient));

        // Pick accounts on different servers, and launch them together.
        click(cx, "account-1");
        assert!(available(cx, &LaunchPicked));
        click(cx, "heading-0");
        assert!(cx.debug_bounds("account-1").is_none());
        click(cx, "account-13");
        // As Settings does.
        cx.update(|_, cx| {
            Config::shared(cx).update(cx, |config, cx| config.choose_graphics(Graphics::Wine, cx))
        });
        click(cx, "without-relay");
        click(cx, "launch");
        assert_eq!(
            *launched.borrow(),
            [
                ("Fake server".to_string(), "Fake 2".to_string()),
                ("Another fake server".to_string(), "Other 1".to_string()),
            ]
        );

        // The panel stays open while it's used, and a click outside only closes it.
        click(cx, "view-0");
        click(cx, "group-0");
        click(cx, "order-1");
        assert!(cx.debug_bounds("heading-0").is_none());
        wall.read_with(cx, |wall, _| {
            assert!(wall.view_open);
            assert_eq!(wall.view.group, GroupBy::Nothing);
            assert_eq!(wall.view.order, OrderBy::Name);
        });
        click(cx, "launch");
        wall.read_with(cx, |wall, _| assert!(!wall.view_open));

        // Accounts that have started since they were picked aren't left picked.
        click(cx, "account-1");
        wall.update(cx, |wall, _| {
            assert_eq!(wall.ticked.len(), 1);
            let account = &wall.accounts[1];
            let key = AccountKey::new(&wall.servers[account.server_index], account);
            wall.handle(Event::Launched(99, key));
            assert!(wall.ticked.is_empty());
            wall.handle(Event::Gone(99));
        });

        // Nor are ones that a filter hides.
        click(cx, "account-1");
        click(cx, "show-1");
        assert!(cx.debug_bounds("account-1").is_none());
        assert!(cx.debug_bounds("launch").is_none());
        wall.read_with(cx, |wall, _| assert!(wall.ticked.is_empty()));

        click(cx, "client-7");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(7)));
        assert!(available(cx, &CloseClient));
    }

    fn entry(name: &str, server: Option<usize>, status: Status, health: Option<f32>) -> Entry {
        Entry {
            pid: (status != Status::Stopped).then_some(1),
            account: None,
            server,
            name: name.into(),
            status,
            health,
        }
    }

    /// Each group's title and names.
    fn arranged(view: &View) -> Vec<(String, Vec<String>)> {
        let entries = vec![
            entry("Mule 10", Some(1), Status::World, Some(0.9)),
            entry("mule 2", Some(0), Status::Stopped, None),
            entry("Archer", Some(0), Status::World, Some(0.2)),
            entry("Stray", None, Status::Login, None),
        ];
        let servers = ["First".to_string(), "Second".to_string()];
        arrange(entries, view, &servers)
            .into_iter()
            .map(|group| {
                let names = group.entries.into_iter().map(|e| e.name).collect();
                (group.title.unwrap_or_default(), names)
            })
            .collect()
    }

    fn group(title: &str, names: &[&str]) -> (String, Vec<String>) {
        (title.into(), names.iter().map(|n| n.to_string()).collect())
    }

    #[test]
    fn groups_by_server_then_strays() {
        assert_eq!(
            arranged(&View::default()),
            [
                group("First", &["mule 2", "Archer"]),
                group("Second", &["Mule 10"]),
                group("Started elsewhere", &["Stray"]),
            ]
        );
    }

    #[test]
    fn groups_by_status() {
        let view = View {
            group: GroupBy::Status,
            ..View::default()
        };
        assert_eq!(
            arranged(&view),
            [
                group("In the world", &["Mule 10", "Archer"]),
                group("At login", &["Stray"]),
                group("Not running", &["mule 2"]),
            ]
        );
    }

    #[test]
    fn filters_and_orders_a_flat_list() {
        let mut view = View {
            group: GroupBy::Nothing,
            order: OrderBy::Name,
            ..View::default()
        };
        let names = ["Archer", "mule 2", "Mule 10", "Stray"];
        assert_eq!(arranged(&view), [group("", &names)]);

        view.order = OrderBy::Health;
        view.show = Show::Running;
        let names = ["Archer", "Mule 10", "Stray"];
        assert_eq!(arranged(&view), [group("", &names)]);

        view.show = Show::Stopped;
        assert_eq!(arranged(&view), [group("", &["mule 2"])]);
    }

    #[test]
    fn remembers_the_view() {
        let path = std::env::temp_dir().join(format!("wall-{}.json", std::process::id()));
        let mut view = View::load(&path);
        view.group = GroupBy::Status;
        view.collapsed.insert("Not running".into());
        view.save();
        assert_eq!(View::load(&path), view);

        // Settings that we no longer have don't lose the rest.
        std::fs::write(&path, r#"{"group":"Status","characters":true}"#).unwrap();
        assert_eq!(View::load(&path).group, GroupBy::Status);

        std::fs::write(&path, "nonsense").unwrap();
        assert_eq!(View::load(&path).group, GroupBy::default());
        std::fs::remove_file(path).unwrap();
    }
}
