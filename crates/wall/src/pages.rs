//! What the wall can show other than the clients' pictures: everyone's vitals, and
//! everyone's chat. Both come from Alembic's DLL. The map is in `map`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use gpui::{
    AnyElement, Context, IntoElement, ListAlignment, ListState, SharedString, Window, div, list,
    prelude::*, px, relative, rgb,
};
use libalembic::link::{LONGEST_LINE, Vital, is_command};

use crate::wine::RelayStatus;
use crate::{Client, Wall, ui};

/// How many lines of chat to keep for each client.
const LINES: usize = 1000;
/// What to call the ways to travel, and the game's commands for them.
pub const RECALLS: [(&str, &str); 4] = [
    ("Lifestone", "@lifestone"),
    ("Marketplace", "@marketplace"),
    ("House", "@house recall"),
    ("Hometown", "@allegiance hometown"),
];
const HEALTH: u32 = 0xd9534f;
const STAMINA: u32 = 0xd9a441;
const MANA: u32 = 0x4a86e8;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Page {
    #[default]
    Clients,
    Vitals,
    Chat,
    Map,
}

struct Line {
    pid: u32,
    text: SharedString,
}

/// What clients' chat windows have said, oldest first.
pub struct ChatLog {
    lines: VecDeque<Line>,
    /// Only show this client's.
    only: Option<u32>,
    /// The last player to send each client a tell.
    tellers: BTreeMap<u32, String>,
    /// Has to be told of every change to the lines shown.
    list: ListState,
}

impl Default for ChatLog {
    fn default() -> Self {
        Self {
            lines: VecDeque::new(),
            only: None,
            tellers: BTreeMap::new(),
            // Stays at the newest line, unless scrolled up.
            list: ListState::new(0, ListAlignment::Bottom, px(200.0)),
        }
    }
}

impl ChatLog {
    pub fn add(&mut self, pid: u32, text: &str) {
        // Its own oldest line makes room, so that a busy client can't push out the rest.
        if self.lines.iter().filter(|line| line.pid == pid).count() >= LINES
            && let Some(oldest) = self.lines.iter().position(|line| line.pid == pid)
        {
            self.forget(oldest);
        }
        let text = readable(text).trim_end().to_string().into();
        self.lines.push_back(Line { pid, text });
        if self.shows(pid) {
            let end = self.list.item_count();
            self.list.splice(end..end, 1);
        }
    }

    /// A client got a tell from this player.
    pub fn told(&mut self, pid: u32, name: String) {
        self.tellers.insert(pid, name);
    }

    #[cfg(test)]
    pub fn has(&self, pid: u32) -> bool {
        self.lines.iter().any(|line| line.pid == pid)
    }

    /// Forget a client, whose PID could be another's next time.
    pub fn remove(&mut self, pid: u32) {
        self.tellers.remove(&pid);
        // One by one, to keep our place in the lines that stay.
        for i in (0..self.lines.len()).rev() {
            if self.lines[i].pid == pid {
                self.forget(i);
            }
        }
        if self.only == Some(pid) {
            self.show_only(None);
        }
    }

    fn forget(&mut self, i: usize) {
        if self.shows(self.lines[i].pid) {
            let before = self.lines.range(..i);
            let row = before.filter(|line| self.shows(line.pid)).count();
            self.list.splice(row..row + 1, 0);
        }
        self.lines.remove(i);
    }

    fn show_only(&mut self, only: Option<u32>) {
        self.only = only;
        self.list.reset(self.shown().count());
    }

    fn shows(&self, pid: u32) -> bool {
        self.only.is_none_or(|only| only == pid)
    }

    fn shown(&self) -> impl Iterator<Item = &Line> {
        self.lines.iter().filter(|line| self.shows(line.pid))
    }
}

/// Leave out the tags that make names clickable in the game:
/// `<Tell:IIDString:1:Bob>Bob<\Tell> says, "Hi"`.
fn readable(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let (before, tag) = rest.split_at(start);
        out.push_str(before);
        let end = tag.find('>').filter(|_| {
            tag.starts_with("<Tell:") || tag.starts_with("<\\Tell>")
        });
        match end {
            Some(end) => rest = &tag[end + 1..],
            None => {
                out.push('<');
                rest = &tag[1..];
            }
        }
    }
    out + rest
}

impl Wall {
    /// Go to a page, from another or from the client being played.
    pub fn show(&mut self, page: Page) {
        self.play(None);
        if page != Page::Clients {
            // There's no tile to zoom out to.
            self.end_zoom();
        }
        self.page = page;
    }

    /// The number of a client's tile, and its name.
    pub fn numbered_name(&self, pid: u32) -> String {
        let i = self.open_clients().position(|p| p == pid);
        let number = i.map(|i| format!("{}  ", i + 1)).unwrap_or_default();
        format!("{number}{}", self.name(pid))
    }

    /// Every client's health, stamina and mana, and where it is. Click one to play it.
    pub fn vitals_page(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.open_clients().next().is_none() {
            return empty("No clients running.");
        }
        let rows = self.open_clients().map(|pid| {
            let client = &self.clients[&pid];
            let status = client.status.as_ref();
            let row = div()
                .id(("vitals", pid as usize))
                .debug_selector(move || format!("vitals-{pid}"))
                .flex()
                .flex_none()
                // The bars go below the name if they don't fit beside it.
                .flex_wrap()
                .items_center()
                .gap_x_4()
                .gap_y_2()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(ui::BACKGROUND))
                .cursor_pointer()
                .hover(|row| row.bg(rgb(ui::HOVER)))
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.play(Some(pid));
                    cx.notify();
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .child(div().text_sm().truncate().child(self.numbered_name(pid)))
                        .children(status.map(|status| {
                            let place = status.place.map(|place| place.to_string());
                            div()
                                .text_xs()
                                .text_color(rgb(ui::MUTED))
                                .child(place.unwrap_or_else(|| "Indoors".into()))
                        })),
                );
            let row = match status {
                Some(status) => row.child(
                    div()
                        .debug_selector(move || format!("vital-bars-{pid}"))
                        .flex_1()
                        .min_w(px(320.0))
                        .max_w(px(480.0))
                        .flex()
                        .gap_4()
                        .child(bar("Health", status.health, HEALTH))
                        .child(bar("Stamina", status.stamina, STAMINA))
                        .child(bar("Mana", status.mana, MANA)),
                ),
                None => row.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(ui::MUTED))
                        .child(if !client.links.is_empty() {
                            "Not in the world"
                        } else {
                            "Doesn't have Alembic's DLL"
                        }),
                ),
            };
            // The relay is what does it.
            row.when(self.relay.0 == RelayStatus::Connected, |row| {
                row.child(self.dll_button(pid, client, cx))
            })
        });
        div()
            .id("vitals")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .children(rows)
            .into_any_element()
    }

    /// Puts Alembic's DLL into a running client, or takes it out.
    pub fn dll_button(&self, pid: u32, client: &Client, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match (client.injecting, !client.links.is_empty()) {
            (true, true) => "Ejecting…",
            (true, false) => "Injecting…",
            (false, true) => "Eject",
            (false, false) => "Inject",
        };
        ui::pill(("dll-of", pid as usize), false)
            .w(px(70.0))
            .text_center()
            .when(client.injecting, |pill| pill.opacity(0.5))
            .child(label)
            .on_click(cx.listener(move |wall, _, _, cx| {
                // The rest of the row plays the client.
                cx.stop_propagation();
                wall.toggle_dll(pid);
                cx.notify();
            }))
    }

    /// What every client's chat window says, or only one's.
    pub fn chat_page(&self, cx: &mut Context<Self>) -> AnyElement {
        // We can have chat from clients that we've lost touch with.
        let mut lost: BTreeSet<u32> = self.chat.lines.iter().map(|line| line.pid).collect();
        // The one picked may have nothing to say, and then there has to be a way to see that.
        lost.extend(self.chat.only);
        // The rest are in the order of their numbers.
        let mut pids: Vec<u32> = self.open_clients().collect();
        lost.retain(|pid| !pids.contains(pid));
        pids.extend(lost);
        let choices = std::iter::once(None).chain(pids.into_iter().map(Some));
        let choices = choices.map(|only| {
            let label = only.map_or("Everyone".into(), |pid| self.numbered_name(pid));
            ui::pill(("chat-of", only.unwrap_or(0) as usize), self.chat.only == only)
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.show_chat_of(only, cx);
                }))
        });
        let lines = if self.chat.shown().next().is_none() {
            empty("No chat yet. It comes from clients that have Alembic's DLL.")
        } else {
            list(
                self.chat.list.clone(),
                cx.processor(|wall, i, _, _| wall.chat_line(i)),
            )
            .size_full()
            .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_1()
                    .p_2()
                    .border_b_1()
                    .border_color(rgb(ui::BORDER))
                    .children(choices),
            )
            .child(div().flex_1().min_h_0().child(lines))
            .children(self.typing_bar(cx))
            .into_any_element()
    }

    /// Another character may be next, who shouldn't answer for this one.
    pub fn forget_teller(&mut self, pid: u32) {
        self.chat.tellers.remove(&pid);
        self.drop_draft |= self.chat.only == Some(pid);
        self.map.left_world(pid);
    }

    pub fn show_chat_of(&mut self, only: Option<u32>, cx: &mut Context<Self>) {
        if self.chat.only != only {
            self.chat.show_only(only);
            // It was for another client.
            self.line.update(cx, |line, cx| line.set_text("", cx));
        }
        cx.notify();
    }

    /// Whether there's a client to type into, and a place to do it.
    pub fn can_type(&self) -> bool {
        self.page == Page::Chat && self.playing.is_none() && self.chat.only.is_some()
    }

    /// What's wrong with typing a command into a client, if anything.
    fn command_problem(&self, pid: u32) -> Option<String> {
        let client = self.clients.get(&pid);
        if client.is_none_or(|client| client.links.is_empty()) {
            Some(format!("{}: doesn't have Alembic's DLL", self.name(pid)))
        } else if client.is_none_or(|client| client.status.is_none()) {
            Some(format!("{}: isn't in the world", self.name(pid)))
        } else {
            None
        }
    }

    /// Type a command into one client, and send it. What went wrong, if anything.
    fn try_type(&self, pid: u32, line: &str) -> Option<String> {
        self.command_problem(pid).or_else(|| {
            (self.type_line)(pid, line.into())
                .err()
                .map(|error| format!("{}: {error:#}", self.name(pid)))
        })
    }

    /// Type a command into a client. Returns whether it could be.
    pub fn type_into(&mut self, pid: u32, line: &str) -> bool {
        self.type_into_all(&[pid], line)
    }

    /// Type a command into each of several clients. Returns whether all of them got it.
    /// What went wrong says how many did not, and why.
    pub fn type_into_all(&mut self, pids: &[u32], line: &str) -> bool {
        if !is_command(line) {
            self.error = Some(
                format!(
                    "Commands start with @ or /, and have up to {LONGEST_LINE} characters. \
                     To talk to everyone nearby, use @say"
                )
                .into(),
            );
            return false;
        }
        let failures: Vec<_> = pids
            .iter()
            .filter_map(|&pid| self.try_type(pid, line))
            .collect();
        if failures.is_empty() {
            self.error = None;
            return true;
        }
        if pids.len() == 1 {
            self.error = Some(failures[0].clone().into());
            return false;
        }
        let total = pids.len();
        let failed = failures.len();
        let head = if failed == total {
            format!("Couldn't send {line} to any of {total} clients")
        } else {
            format!("Couldn't send {line} to {failed} of {total} clients")
        };
        self.error = Some(format!("{head}: {}", failures.join("; ")).into());
        false
    }

    /// Type what's in the text field into the client picked.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        let line = self.line.read(cx).text().trim().to_string();
        if let Some(pid) = self.chat.only
            && !line.is_empty()
            && self.type_into(pid, &line)
        {
            self.line.update(cx, |line, cx| line.set_text("", cx));
        }
        cx.notify();
    }

    /// Get ready to answer the last player who sent this client a tell.
    fn reply(&mut self, pid: u32, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_chat_of(Some(pid), cx);
        self.line.update(cx, |line, cx| {
            line.set_text(&format!("@tell {name}, "), cx);
            line.focus(window, cx);
        });
    }

    /// Players to answer, and if a client is picked, recalls and somewhere to type.
    fn typing_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let tellers = self.chat.tellers.iter();
        let replies: Vec<_> = tellers
            .filter(|(pid, _)| self.chat.shows(**pid))
            .map(|(pid, name)| {
                let (pid, name) = (*pid, name.clone());
                let label = match self.chat.only {
                    Some(_) => format!("Reply to {name}"),
                    None => format!("{}: reply to {name}", self.numbered_name(pid)),
                };
                ui::pill(("reply", pid as usize), false)
                    .child(label)
                    .on_click(cx.listener(move |wall, _, window, cx| {
                        wall.reply(pid, &name, window, cx);
                    }))
            })
            .collect();
        if self.chat.only.is_none() && replies.is_empty() {
            return None;
        }
        let recalls = self.chat.only.into_iter().flat_map(|pid| {
            RECALLS.iter().enumerate().map(move |(i, recall)| (pid, i, recall))
        });
        let recalls = recalls.map(|(pid, i, (label, command))| {
            ui::pill(("recall", i), false)
                .child(*label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.type_into(pid, command);
                    cx.notify();
                }))
        });
        let pills = div().flex().flex_wrap().gap_1().children(recalls);
        Some(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap_2()
                .p_2()
                .border_t_1()
                .border_color(rgb(ui::BORDER))
                .child(pills.children(replies))
                .when(self.chat.only.is_some(), |bar| bar.child(self.line.clone())),
        )
    }

    fn chat_line(&self, i: usize) -> AnyElement {
        let Some(line) = self.chat.shown().nth(i) else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .flex()
            .gap_3()
            .px_3()
            .py(px(2.0))
            .text_sm()
            // Who it is goes without saying if there's only one.
            .when(self.chat.only.is_none(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .w(px(180.0))
                        .truncate()
                        .text_color(rgb(ui::MUTED))
                        .child(self.numbered_name(line.pid)),
                )
            })
            .child(div().flex_1().min_w_0().child(line.text.clone()))
            .into_any_element()
    }
}

fn bar(name: &'static str, vital: Vital, color: u32) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .flex()
                .justify_between()
                .text_xs()
                .child(div().text_color(rgb(ui::MUTED)).child(name))
                .child(format!("{} / {}", vital.now, vital.max)),
        )
        .child(
            div().w_full().h(px(6.0)).bg(rgb(ui::BORDER)).child(
                div()
                    .h_full()
                    .w(relative(vital.fraction()))
                    .bg(rgb(color)),
            ),
        )
}

fn empty(message: &'static str) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(ui::MUTED))
        .child(message)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui::ListOffset;

    use super::*;

    fn texts(log: &ChatLog) -> Vec<&str> {
        log.shown().map(|line| line.text.as_ref()).collect()
    }

    #[test]
    fn names_lose_their_tags() {
        let tell = r#"<Tell:IIDString:1342541073:Buffy the Buffbot>Buffy the Buffbot<\Tell> says, "Hi""#;
        assert_eq!(readable(tell), r#"Buffy the Buffbot says, "Hi""#);
        for text in ["1 < 2 > 0", "<3", "a <b> c", "<Tell:unfinished"] {
            assert_eq!(readable(text), text);
        }
    }

    #[test]
    fn chat_can_be_only_one_clients() {
        let mut log = ChatLog::default();
        for (pid, text) in [(1, "a\n"), (2, "b"), (1, "c")] {
            log.add(pid, text);
        }
        assert_eq!(texts(&log), ["a", "b", "c"]);
        log.show_only(Some(1));
        log.add(2, "d");
        log.add(1, "e");
        assert_eq!(texts(&log), ["a", "c", "e"]);
        assert_eq!(log.list.item_count(), 3);
        // Back to everyone, rather than nobody.
        log.remove(1);
        assert_eq!(texts(&log), ["b", "d"]);
        assert_eq!(log.list.item_count(), 2);
    }

    #[test]
    fn old_chat_makes_room_for_the_same_clients() {
        let mut log = ChatLog::default();
        log.add(2, "quiet");
        for i in 0..LINES + 5 {
            log.add(1, &i.to_string());
            assert_eq!(log.list.item_count(), log.shown().count());
        }
        assert_eq!(texts(&log)[..2], ["quiet", "5"]);
        assert_eq!(log.lines.len(), LINES + 1);
    }

    #[test]
    fn other_clients_closing_keeps_our_place() {
        let mut log = ChatLog::default();
        for i in 0..20 {
            log.add(1 + i % 2, &i.to_string());
        }
        let at = |item_ix| ListOffset {
            item_ix,
            offset_in_item: px(0.0),
        };
        // Line 9, from client 2.
        log.list.scroll_to(at(9));
        log.remove(1);
        assert_eq!(log.list.logical_scroll_top().item_ix, 4);
        assert_eq!(texts(&log)[4], "9");
        log.show_only(Some(2));
        log.list.scroll_to(at(3));
        log.add(3, "unseen");
        log.remove(3);
        assert_eq!(log.list.logical_scroll_top().item_ix, 3);
    }
}
