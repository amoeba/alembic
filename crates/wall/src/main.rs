#![cfg_attr(
    all(windows, not(debug_assertions)),
    windows_subsystem = "windows"
)]
//! Prototype launcher that shows every running client live, like a wall of security
//! cameras. Click one to play it in place.

mod backend;
#[cfg(all(feature = "bench", target_os = "linux"))]
mod bench;
mod capture;
mod checks;
mod close_prompt;
mod config;
mod context_menu;
mod demo;
#[cfg(not(target_os = "macos"))]
mod focus;
mod graphics;
mod http;
mod input;
mod link;
mod map;
#[cfg(target_os = "macos")]
mod menu;
mod message;
mod pages;
mod platform;
mod preferences;
mod profile;
#[cfg(target_os = "linux")]
mod prompt;
mod quit_prompt;
mod redraw;
mod settings;
mod setup;
mod sidebar;
#[cfg(target_os = "linux")]
mod stacking;
mod tell;
mod text_field;
mod titlebar;
mod ui;
mod update;
mod wine;
mod wizard;

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, KeyBinding, MouseButton, MouseDownEvent, Render, SharedString,
    Window, WindowBounds, WindowDecorations, WindowOptions, actions, div, prelude::*, px, rgb, size,
};
use libalembic::characters::{AccountKey, ClientState, Screen};
use libalembic::link::{Part, Report, Shown, Status};
use libalembic::settings::{
    Account, AlembicSettings, ClientConfigType, ServerInfo, get_state_dir,
};
use libalembic::{community, scanner};

use backend::{Backend, Configure, Inject, Launch, LaunchOptions, Reconnect, ShowPart, Start, TypeLine, Watch};
use capture::Frames;
use config::{Config, Sources};
use context_menu::Target;
use input::{Input, Viewport};
use map::MapState;
use pages::{ChatLog, Page};
use profile::Profile;
use redraw::FrameRedraws;
use settings::OpenSettings;
use sidebar::{View, natural_key};
use text_field::{Submitted, TextField};
use titlebar::{Frame, Framed as _};
use wine::RelayStatus;
use wizard::Wizard;

const STATUS_BAR: f32 = 28.0;

/// What to say if the game waits for the display's refresh. It has to fit in two lines of the
/// status bar.
const REFRESH_WARNING: &str = "Clients behind other windows nearly stop. Turn off SyncToRefresh \
    (game options or UserPreferences.ini) and restart them";
const SIDEBAR: f32 = 320.0;
const GAP: f32 = 12.0;
const LABEL: f32 = 24.0;
const ZOOM: Duration = Duration::from_millis(200);
/// How often to look for changes that nothing tells us about.
const TICK: Duration = Duration::from_millis(250);
/// The widest a tile gets, however much room there is. Clients only get big when played.
/// Three fit side by side in a window of the default size.
const TILE_WIDTH: f32 = 304.0;
/// How long the relay can take to start before we offer to start another. Wine takes a
/// while to set up a prefix.
const RELAY_START: Duration = Duration::from_secs(45);

/// How long a client can take to open its window. After this, it most likely never will.
const CLIENT_START: Duration = Duration::from_secs(45);

actions!(
    wall,
    [
        ShowWall,
        NextClient,
        PreviousClient,
        CloseClient,
        LaunchPicked,
        OpenSetup,
        ToggleUi,
        ToggleWorld
    ]
);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = wall, no_json)]
struct PlayClient(usize);

/// What the background threads tell the window.
#[derive(Debug)]
pub enum Event {
    /// A client's window appeared or went away.
    Appeared(u32),
    Gone(u32),
    /// The size of a client, in its own pixels.
    Resized(u32, (f64, f64)),
    /// We've lost touch with every client. Any that are still running appear again once
    /// there's a new relay, which there will be if `retrying`.
    Disconnected {
        retrying: bool,
    },
    /// We use another game client now, so the ones we knew aren't ours any more.
    ClientChanged,
    /// A new relay has reported every client that was running already.
    Scanned,
    /// How the relay is doing has changed.
    Relay(RelayStatus),
    /// A client we launched for this account.
    Launched(u32, AccountKey),
    /// What a client is doing has changed.
    State(u32, ClientState),
    /// The DLL in a client has connected to us. The number is only this connection's.
    ReportsStarted(u32, usize),
    /// Something from inside a client.
    Report(u32, Report),
    /// There won't be more from inside a client, most likely because it closed. Unlike
    /// `Gone`, this comes after all of its reports, and doesn't need the relay.
    ReportsEnded(u32, usize),
    /// Alembic's DLL has been put into a running client, or taken out.
    InjectDone(u32),
    /// Why Alembic's DLL couldn't be put into a running client, or taken out.
    InjectFailed(u32, String),
    Failed(String),
    /// Why no client can be shown, for as long as we're running.
    #[cfg(any(test, not(target_os = "macos")))]
    CantShow(String),
    /// Why a client couldn't be launched for this account.
    LaunchFailed(AccountKey, String),
    /// Something that had failed with this error works again.
    Recovered(String),
    /// Focus has moved. This is which client's own window has the keyboard now, if any.
    #[cfg(any(test, not(target_os = "macos")))]
    Focused(Option<u32>),
    /// There's a newer release.
    Update(update::Release),
    /// Some client has a new frame.
    Frame,
}

#[derive(Clone, Copy)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn towards(self, other: Rect, t: f32) -> Rect {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Rect {
            x: mix(self.x, other.x),
            y: mix(self.y, other.y),
            w: mix(self.w, other.w),
            h: mix(self.h, other.h),
        }
    }

    /// The largest rectangle with this aspect ratio that fits, centered.
    fn fit(self, aspect: f32) -> Rect {
        let w = self.w.min(self.h * aspect);
        let h = w / aspect;
        Rect {
            x: self.x + (self.w - w) / 2.0,
            y: self.y + (self.h - h) / 2.0,
            w,
            h,
        }
    }
}

/// Arrange `count` tiles in the columns that make them largest, up to `TILE_WIDTH`, and
/// in as many columns as possible once they're that large. They're packed into the top
/// left, so they stay put when another client appears, as long as there's room.
fn tile(area: Rect, count: usize, aspect: f32) -> Vec<Rect> {
    let width = |columns: usize| {
        let rows = count.div_ceil(columns);
        let w = (area.w - GAP * (columns + 1) as f32) / columns as f32;
        let h = (area.h - GAP * (rows + 1) as f32) / rows as f32 - LABEL;
        w.min(h * aspect).clamp(1.0, TILE_WIDTH)
    };
    // The last of equals wins, which is the one with the most columns.
    let columns = (1..=count.max(1))
        .max_by(|a, b| width(*a).total_cmp(&width(*b)))
        .unwrap_or(1);
    let w = width(columns);
    let h = w / aspect;
    (0..count)
        .map(|i| Rect {
            x: area.x + GAP + (i % columns) as f32 * (w + GAP),
            y: area.y + GAP + (i / columns) as f32 * (h + LABEL + GAP),
            w,
            h,
        })
        .collect()
}

/// How the played client's frames are arriving, over the last second.
#[derive(Default)]
struct Stats {
    since: Option<Instant>,
    last: f64,
    frames: u32,
    age: f64,
    /// Frames a second, and how old they were in milliseconds if there were any.
    shown: Option<(u32, Option<f64>)>,
}

impl Stats {
    /// Count a frame that's about to be drawn, unless it was drawn before.
    fn record(&mut self, frame_time: f64) {
        if frame_time != self.last {
            self.last = frame_time;
            self.frames += 1;
            self.age += capture::now() - frame_time;
        }
    }

    /// Update `shown` once a second, even if no frames came. Returns whether it did.
    fn tick(&mut self, now: Instant) -> bool {
        let since = *self.since.get_or_insert(now);
        let elapsed = now - since;
        if elapsed < Duration::from_secs(1) {
            return false;
        }
        let fps = (f64::from(self.frames) / elapsed.as_secs_f64()).round() as u32;
        let age = (self.frames > 0).then(|| self.age / f64::from(self.frames) * 1000.0);
        self.shown = Some((fps, age));
        (self.since, self.frames, self.age) = (Some(now), 0, 0.0);
        true
    }

    fn describe(&self) -> Option<String> {
        self.shown.map(|shown| match shown {
            (fps, Some(age)) => format!("{fps} fps  ·  {age:.0} ms behind"),
            (_, None) => "no new frames".into(),
        })
    }
}

/// Everything we know about a client, from the relay, its launch and Alembic's DLL. Any
/// of them can be the first to tell us about it.
#[derive(Default)]
struct Client {
    /// Whether the relay sees its window. If not, it's starting, or we've lost the relay.
    open: bool,
    /// Whether it ever was open.
    opened: bool,
    /// Whose it is, if we launched it.
    account: Option<AccountKey>,
    /// When we launched it.
    launched: Option<Instant>,
    state: Option<ClientState>,
    /// What Alembic's DLL last told us, if a character is in the world.
    status: Option<Status>,
    /// What it draws, if Alembic's DLL in it can change that.
    shown: Option<Shown>,
    /// Whether it's in mouse look.
    looking: bool,
    /// The connections from Alembic's DLL in it. There can be another for a moment when it
    /// connects again, and they can start and end in any order.
    links: HashSet<usize>,
    /// Whether the DLL is on its way in or out.
    injecting: bool,
    /// Its size in its own pixels, which Wine can show larger. Older versions of cork don't
    /// tell us.
    size: Option<(f64, f64)>,
}

struct Wall {
    config: Entity<Config>,
    /// The setup wizard, while it's open.
    setup: Option<Entity<Wizard>>,
    // Copied from the config whenever it changes.
    servers: Vec<ServerInfo>,
    accounts: Vec<Account>,
    /// For each account that logs in with a ticket, what the website calls its server.
    tickets: Vec<Option<String>>,
    /// What identifies each account, unless its server doesn't exist.
    keys: Vec<Option<AccountKey>>,
    /// Keys that mean the same account, or did before they signed out, say.
    merged: Vec<(AccountKey, AccountKey)>,
    /// Indices of accounts ticked for launch.
    ticked: HashSet<usize>,
    /// Where a range of the sidebar's rows starts: the last one clicked without Shift.
    anchor: Option<sidebar::Row>,
    /// Accounts whose clients are still to be launched, which happens one at a time.
    launching: HashSet<AccountKey>,
    view: View,
    /// A newer release, if we've heard of one.
    update: Option<update::Release>,
    /// The release whose notice has been dismissed, by its tag.
    dismissed: Option<String>,
    /// Whether the panel to change the view is open.
    view_open: bool,
    /// The context menu, while it's open.
    menu: Option<context_menu::Menu>,
    /// The client we're asking whether to close, if any.
    closing: Option<close_prompt::Closing>,
    /// The quit question, while it's open.
    quitting: Option<quit_prompt::Quitting>,
    /// DirectX demo clients to start once the relay is ready, if any.
    demo_clients: Option<PendingDemoClients>,
    /// Fake accounts can't launch anything in the DirectX demo.
    demo_mode: bool,

    frames: Frames,
    input: Input,
    watch: Watch,
    launch: Launch,
    configure: Configure,
    reconnect: Reconnect,
    inject: Inject,
    type_line: TypeLine,
    show_part: ShowPart,
    /// Keeps held keys from repeating shortcuts while the window is open.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    _shortcuts: Option<gpui::Subscription>,
    /// Keeps the macOS raw-input event monitor alive while the window is open.
    #[cfg(target_os = "macos")]
    _monitor: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,

    /// By PID. The wall shows the ones that are open, in the order of `open_clients`.
    clients: BTreeMap<u32, Client>,
    chat: ChatLog,
    map: MapState,
    /// Where to type commands for the client picked on the chat page.
    line: Entity<TextField>,
    /// Whether what's typed there was for a character who has left.
    drop_draft: bool,
    /// What's shown while no client is being played.
    page: Page,
    /// Whether our window is the one in use.
    active: bool,
    /// Whether the title bar is pressed, but hasn't been dragged yet.
    grabbed: bool,
    playing: Option<u32>,
    /// The client whose own window has the keyboard. Not known on macOS.
    focused: Option<u32>,
    /// The client zooming in or out, when that started, and where it started from.
    zoom: Option<(u32, Instant, f32)>,
    stats: Stats,
    /// On the wall, frames are drawn a few at a time.
    redraws: FrameRedraws,
    /// How the relay is doing, and since when.
    relay: (RelayStatus, Instant),
    error: Option<SharedString>,
    /// Why no client can be shown, if so. Unlike `error`, this lasts.
    cant_show: Option<SharedString>,
    /// What to put right, if anything. It gives way to errors.
    warning: Option<&'static str>,
    /// The game client in use, whose settings are checked for that.
    game: Option<ClientConfigType>,
    /// Whether to check them, once this is drawn.
    look_at_game: bool,
    /// What last went wrong with the player's identity. It has been shown as `error`.
    profile_problem: Option<SharedString>,
    focus: FocusHandle,
    /// Log events and statistics to stderr, if WALL_LOG is set.
    log: bool,
}

impl Wall {
    fn new(
        list: View,
        backend: Backend,
        frames: Frames,
        mut events: UnboundedReceiver<Event>,
        view: Option<platform::NativeView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = Input::new(backend.send);
        // The others watch the window itself, below.
        #[cfg(not(target_os = "macos"))]
        let _ = view;

        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let updated = this.update(cx, |wall, cx| {
                    let mut only_frames = matches!(event, Event::Frame);
                    wall.handle(event);
                    // Many frames can arrive between redraws.
                    while let Ok(event) = events.try_recv() {
                        only_frames &= matches!(event, Event::Frame);
                        wall.handle(event);
                    }
                    // Not on every frame, because everyone hears about it.
                    let running = wall.open_clients().count();
                    if wall.config.read(cx).running != running {
                        wall.config.update(cx, |config, cx| {
                            config.running = running;
                            cx.notify();
                        });
                    }
                    // The client being played can't wait.
                    if only_frames && wall.playing.is_none() {
                        FrameRedraws::frame(wall, |wall| &mut wall.redraws, cx);
                    } else {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let updated = this.update(cx, |wall, cx| {
                    // Nothing else redraws the status bar once frames stop coming.
                    if wall.playing.is_some() && wall.stats.tick(Instant::now()) {
                        cx.notify();
                    }
                    if wall.relay.0 == RelayStatus::Starting && wall.can_restart_relay() {
                        cx.notify();
                    }
                    #[cfg(target_os = "linux")]
                    if wall.input.has_new_problem() {
                        cx.notify();
                    }
                    // A hidden window isn't drawn, which is what usually does this.
                    if wall
                        .zoom
                        .is_some_and(|(_, start, _)| start.elapsed() >= ZOOM)
                    {
                        wall.end_zoom();
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();

        cx.observe_window_activation(window, |wall, window, cx| {
            wall.active = window.is_window_active();
            // The game's settings can have been edited while we were away.
            if wall.active {
                wall.check_settings();
                cx.notify();
            }
            if !wall.active {
                // We may not hear when the last one is let go of, such as `Ctrl+Alt+,`.
                #[cfg(target_os = "linux")]
                wall.input.key_up();
                wall.input.release();
            }
            wall.look();
        })
        .detach();
        // The desktop's choice of title bar buttons can come after the window.
        let wall = cx.weak_entity();
        window
            .observe_button_layout_changed(move |_, cx| {
                let _ = wall.update(cx, |_, cx| cx.notify());
            })
            .detach();
        // Closing the window drops us before the app quits.
        cx.on_release(|wall, _| wall.stop()).detach();
        cx.on_app_quit(|wall, _| {
            wall.stop();
            std::future::ready(())
        })
        .detach();
        let close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            close
                .update(cx, |wall, cx| wall.window_should_close(window, cx))
                .unwrap_or(true)
        });

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let config = Config::shared(cx);
        config.update(cx, |config, _| config.graphics = list.launch.graphics);
        cx.observe(&config, |wall, _, cx| wall.refresh(cx)).detach();
        let line = cx.new(|cx| TextField::new("A command, like @tell Bob, hello", cx));
        cx.subscribe(&line, |wall, _, _: &Submitted, cx| wall.submit(cx))
            .detach();
        let mut wall = Self {
            config,
            setup: None,
            servers: Vec::new(),
            accounts: Vec::new(),
            tickets: Vec::new(),
            keys: Vec::new(),
            merged: Vec::new(),
            ticked: HashSet::new(),
            anchor: None,
            launching: HashSet::new(),
            view: list,
            update: None,
            dismissed: None,
            view_open: false,
            menu: None,
            closing: None,
            quitting: None,
            demo_clients: None,
            demo_mode: false,
            frames,
            #[cfg(target_os = "macos")]
            _monitor: view.and_then(|view| input.watch(view)),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            _shortcuts: None,
            input,
            watch: backend.watch,
            launch: backend.launch,
            configure: backend.configure,
            reconnect: backend.reconnect,
            inject: backend.inject,
            type_line: backend.type_line,
            show_part: backend.show_part,
            clients: BTreeMap::new(),
            chat: ChatLog::default(),
            map: MapState::default(),
            line,
            drop_draft: false,
            page: Page::default(),
            active: window.is_window_active(),
            grabbed: false,
            playing: None,
            focused: None,
            zoom: None,
            stats: Stats::default(),
            redraws: FrameRedraws::default(),
            relay: (RelayStatus::Unused, Instant::now()),
            error: None,
            cant_show: None,
            warning: None,
            game: None,
            look_at_game: false,
            profile_problem: None,
            focus,
            log: std::env::var_os("WALL_LOG").is_some(),
        };
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            wall._shortcuts = Some(wall.input.guard_shortcuts(window, cx));
            wall.input.watch(window, cx);
        }
        wall.refresh(cx);
        if !wall.config.read(cx).settings.is_configured {
            wall.open_setup(window, cx);
        }
        wall
    }

    /// Catch up with the config.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let config = self.config.read(cx);
        let listed = config.listed();
        self.tickets = listed.tickets;
        self.keys = listed.keys;
        for merged in listed.merged {
            if !self.merged.contains(&merged) {
                self.merged.push(merged);
            }
        }
        if self.servers != listed.servers || self.accounts != listed.accounts {
            self.servers = listed.servers;
            self.accounts = listed.accounts;
            // These are indices, so they could be for other accounts now.
            self.ticked.clear();
            self.anchor = None;
            self.menu = None;
        }
        let problem = config.profile.problem.clone().map(SharedString::from);
        if problem != self.profile_problem {
            // Only once, so that it goes away like any other.
            if problem.is_some() || self.error == self.profile_problem {
                self.error = problem.clone();
            }
            self.profile_problem = problem;
        }
        self.view.choose_graphics(config.graphics);
        (self.configure)(config.client());
        self.warning = warning(config.report.as_ref());
        // Not whenever the config changes, as the report is part of it.
        let command = |client: &ClientConfigType| {
            (client.client_path().to_path_buf(), client.launch_command().cloned())
        };
        if self.game.as_ref().map(command) != config.client().map(command) {
            self.game = config.client().cloned();
            self.check_settings();
        }
        cx.notify();
    }

    /// Look for what to warn about in the game's settings. The game writes them itself, so
    /// this is called whenever it may have, and before launching it.
    fn check_settings(&mut self) {
        self.look_at_game = true;
    }

    fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setup.is_some() {
            return;
        }
        self.play(None);
        let wizard = cx.new(|cx| Wizard::new(window, cx));
        cx.subscribe_in(
            &wizard,
            window,
            |wall, _, _: &wizard::Closed, window, cx| {
                wall.setup = None;
                wall.focus.focus(window, cx);
                cx.notify();
            },
        )
        .detach();
        self.setup = Some(wizard);
        cx.notify();
    }

    fn handle(&mut self, event: Event) {
        if self.log && !matches!(event, Event::Frame) {
            eprintln!("{event:?}");
        }
        let known = self.clients.len();
        match event {
            Event::Update(update) => self.update = Some(update),
            Event::Appeared(pid) => {
                let first = self.open_clients().next().is_none();
                let client = self.client(pid);
                (client.open, client.opened) = (true, true);
                // It can be another client with the same PID.
                client.size = None;
                self.check_settings();
                if first {
                    // There's nothing to capture until now.
                    (self.watch)(self.playing);
                }
                if self.focused == Some(pid) {
                    self.input.wake(pid);
                } else if self.playing != Some(pid) {
                    self.input.idle(pid);
                }
            }
            #[cfg(any(test, not(target_os = "macos")))]
            Event::Focused(pid) => self.focus_client(pid),
            Event::Resized(pid, size) => self.client(pid).size = Some(size),
            Event::Gone(pid) => {
                self.check_settings();
                self.clients.remove(&pid);
                self.chat.remove(pid);
                self.map.forget(pid);
                if self.playing == Some(pid) || self.zoom.is_some_and(|(p, ..)| p == pid) {
                    self.play(None);
                    self.end_zoom();
                }
            }
            Event::Disconnected { retrying } => {
                self.play(None);
                self.end_zoom();
                for client in self.clients.values_mut() {
                    client.open = false;
                    client.state = None;
                    // Only it would have said that this failed.
                    client.injecting = false;
                }
                // Without Alembic's DLL either, nothing says if their characters leave.
                let unwatched = self.clients.iter().filter(|(_, client)| client.links.is_empty());
                for pid in unwatched.map(|(pid, _)| *pid).collect::<Vec<_>>() {
                    self.forget_teller(pid);
                }
                if retrying {
                    (self.reconnect)();
                } else {
                    self.relay = (RelayStatus::Stopped, Instant::now());
                }
            }
            Event::ClientChanged => {
                self.clients.clear();
                // The rest won't be.
                self.launching.clear();
                self.chat = ChatLog::default();
                self.map.pick(None);
            }
            Event::Scanned => {
                // Not the ones that are starting, or whose DLL is still talking to us.
                let gone = |client: &Client| client.opened && !client.open && client.links.is_empty();
                let gone = self.clients.iter().filter(|(_, client)| gone(client));
                for pid in gone.map(|(pid, _)| *pid).collect::<Vec<_>>() {
                    self.clients.remove(&pid);
                    self.chat.remove(pid);
                    self.map.forget(pid);
                }
            }
            Event::Relay(status) => {
                self.relay = (status, Instant::now());
                let given_up = |error: &SharedString| *error == wine::RELAY_STOPPED;
                if status == RelayStatus::Connected && self.error.as_ref().is_some_and(given_up) {
                    self.error = None;
                }
                if status == RelayStatus::Connected
                    && let Some(demo) = self.demo_clients.take()
                    && let Err(error) = spawn_demo_clients(&demo)
                {
                    eprintln!("{error:#}");
                    self.error = Some(error.to_string().into());
                }
            }
            Event::Launched(pid, key) => {
                self.launching.remove(&key);
                // It can have been picked again while it was starting.
                let mut ticked = std::mem::take(&mut self.ticked);
                ticked.retain(|&i| i < self.accounts.len() && !self.is_account(&key, i));
                self.ticked = ticked;
                let client = self.client(pid);
                (client.account, client.launched) = (Some(key), Some(Instant::now()));
            }
            Event::State(pid, state) => {
                // Alembic's DLL says if a character leaves too, but not while it's not connected.
                let playing = |state: &ClientState| {
                    (state.screen == Screen::World).then_some(state.selected)
                };
                let before = self.client(pid).state.as_ref().and_then(playing);
                if before.is_some() && before != playing(&state) {
                    self.forget_teller(pid);
                }
                self.client(pid).state = Some(state);
            }
            Event::Report(pid, Report::Status(status)) => {
                if status.is_none() {
                    self.forget_teller(pid);
                }
                self.client(pid).status = status;
                self.track_on_map();
            }
            Event::Report(pid, Report::Chat { text, .. }) => {
                self.chat.add(pid, &text);
            }
            Event::Report(pid, Report::Message(message)) => {
                // What it says is in chat too.
                if let Some(name) = tell::sender(&message) {
                    self.chat.told(pid, name);
                }
            }
            Event::Report(pid, Report::Shown(shown)) => {
                self.client(pid).shown = Some(shown);
            }
            Event::Report(pid, Report::MouseLook(on)) => {
                self.client(pid).looking = on;
                self.look();
            }
            Event::ReportsStarted(pid, link) => {
                let client = self.client(pid);
                client.links.insert(link);
                client.injecting = false;
            }
            Event::Report(_, Report::Hello { .. }) => {}
            Event::ReportsEnded(pid, link) => {
                let client = self.client(pid);
                client.links.remove(&link);
                if !client.links.is_empty() {
                    return;
                }
                (client.status, client.shown, client.looking) = (None, None, false);
                client.injecting = false;
                // It often connects again right away, so what's being typed stays, if the relay
                // will say when the character leaves.
                let in_world = |state: &ClientState| state.screen == Screen::World;
                let (open, watched) = (client.open, client.state.as_ref().is_some_and(in_world));
                if !open || !watched {
                    self.forget_teller(pid);
                }
                if !open {
                    self.chat.remove(pid);
                    // Without a relay, it could also have moved to another launcher. Then
                    // the next relay knows, and we still know whose it is.
                    if self.relay.0 == RelayStatus::Connected || !self.client(pid).opened {
                        self.clients.remove(&pid);
                        self.map.forget(pid);
                    }
                }
                self.look();
            }
            Event::InjectDone(pid) => {
                if let Some(client) = self.clients.get_mut(&pid) {
                    client.injecting = false;
                }
            }
            Event::InjectFailed(pid, error) => {
                if let Some(client) = self.clients.get_mut(&pid) {
                    client.injecting = false;
                }
                let error = format!("{}: {error}", self.name(pid));
                eprintln!("{error}");
                self.error = Some(error.into());
            }
            Event::LaunchFailed(key, error) => {
                self.launching.remove(&key);
                self.handle(Event::Failed(format!("{}: {error}", key.username)));
            }
            Event::Failed(error) => {
                eprintln!("{error}");
                self.error = Some(error.into());
            }
            #[cfg(any(test, not(target_os = "macos")))]
            Event::CantShow(error) => {
                eprintln!("{error}");
                self.cant_show = Some(error.into());
            }
            Event::Recovered(error) => {
                if self.error.as_ref().is_some_and(|shown| *shown == error) {
                    self.error = None;
                }
            }
            Event::Frame => {}
        }
        // Its PID can be another client's by the next event.
        self.check_closing();
        self.check_quitting();
        // Not when we lose the relay, as they're still there then.
        if self.clients.len() < known {
            self.leave_elsewhere();
        }
    }

    /// What we know about a client, from now on if it's news to us.
    fn client(&mut self, pid: u32) -> &mut Client {
        self.clients.entry(pid).or_default()
    }

    /// Put Alembic's DLL into a client, or take it out if it's there.
    fn toggle_dll(&mut self, pid: u32) {
        let client = self.client(pid);
        if client.injecting {
            return;
        }
        client.injecting = true;
        let inject = client.links.is_empty();
        self.error = None;
        (self.inject)(pid, inject);
    }

    /// The clients that the controls in the status bar are for, and what they draw: the one
    /// being played, or all of them. Leaves out those that can't change it.
    fn drawing(&self) -> Vec<(u32, Shown)> {
        let pids = self.open_clients().filter(|pid| self.playing.is_none_or(|p| p == *pid));
        pids.filter_map(|pid| Some((pid, self.clients[&pid].shown?))).collect()
    }

    /// Have a client draw a part of the game, or leave it out.
    fn show_part_of(&mut self, pid: u32, part: Part, on: bool) {
        if let Err(error) = (self.show_part)(pid, part, on) {
            self.error = Some(format!("{}: {error:#}", self.name(pid)).into());
        } else if let Some(shown) = &mut self.client(pid).shown {
            // It says so too, but idle clients take a moment.
            shown.set(part, on);
        }
    }

    /// Have the client being played, or all of them, leave out a part of the game. If any
    /// does already, they all draw it again instead.
    fn toggle_part(&mut self, part: Part) {
        let clients = self.drawing();
        self.error = None;
        let on = !clients.iter().all(|(_, shown)| shown.get(part));
        for (pid, shown) in clients {
            if shown.get(part) != on {
                self.show_part_of(pid, part, on);
            }
        }
    }

    /// Switches for what clients draw.
    fn part_switches(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let clients = self.drawing();
        if clients.is_empty() {
            return None;
        }
        let switch = |i, label, part| {
            let count = clients.iter().filter(|(_, shown)| shown.get(part)).count();
            let (on, some) = (count == clients.len(), count > 0);
            ui::pill(("show-part", i), on)
                .border_1()
                .border_color(gpui::transparent_black())
                .when(some, |pill| pill.text_color(rgb(ui::TEXT)))
                // Only in some of them.
                .when(some && !on, |pill| {
                    pill.border_color(rgb(ui::ACCENT))
                        .child(div().debug_selector(move || format!("mixed-part-{i}")))
                })
                .child(label)
                .on_click(cx.listener(move |wall, _, _, cx| {
                    wall.toggle_part(part);
                    cx.notify();
                }))
        };
        let label = if self.playing.is_some() { "Show" } else { "Show in all" };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(div().mr_1().child(label))
                .child(switch(0, "UI", Part::Ui))
                .child(switch(1, "World", Part::World)),
        )
    }

    /// Whether a client's picture is black because it draws nothing. Outside the world, it
    /// always draws its UI.
    fn draws_nothing(&self, pid: u32) -> bool {
        self.clients.get(&pid).is_some_and(|client| {
            client.status.is_some() && client.shown.is_some_and(|shown| !shown.ui && !shown.world)
        })
    }

    /// The clients on the wall, in its order: by account name, then server. Those whose
    /// account we don't know come last. Clients that are alike stay in the order of their
    /// PIDs, so only starting, closing or learning the account of one moves others.
    fn open_clients(&self) -> impl Iterator<Item = u32> + '_ {
        let open = self.clients.iter().filter(|(_, client)| client.open);
        let mut open: Vec<_> = open.collect();
        open.sort_by_cached_key(|(_, client)| {
            let account = client.account.as_ref();
            let key = account.map(|key| (natural_key(&key.username), &key.hostname, &key.port));
            (key.is_none(), key)
        });
        open.into_iter().map(|(pid, _)| *pid)
    }

    /// Whether a question is waiting to be answered.
    fn asking(&self) -> bool {
        self.closing.is_some() || self.quitting.is_some()
    }

    /// Play a client, or go back to the wall.
    fn play(&mut self, pid: Option<u32>) {
        // Every change of page comes through here too, even with nothing being played.
        self.menu = None;
        self.stop_asking();
        if self.playing == pid {
            return;
        }
        let zoomed = self.zoomed();
        self.zoom = match (pid, self.playing) {
            // Switching between clients is a cut, not a zoom.
            (Some(_), Some(_)) => None,
            // Other pages have no tile to zoom in from.
            (Some(_), None) if self.page != Page::Clients => None,
            (Some(pid), None) | (None, Some(pid)) => Some((pid, Instant::now(), zoomed)),
            (None, None) => None,
        };
        let before = std::mem::replace(&mut self.playing, pid);
        // The wall is where it matters, and they can have been changed in the game.
        if pid.is_none() {
            self.check_settings();
        }
        if pid.is_some() {
            // Which is what there is to go back to.
            self.page = Page::Clients;
        }
        self.view_open = false;
        self.stats = Stats::default();
        self.input.play(pid);
        if let Some(before) = before.filter(|_| before == self.focused) {
            // That told it that it's inactive, but its own window is in use.
            self.input.wake(before);
        }
        self.look();
        // Zooming out, the client stays sharp until `end_zoom`.
        if pid.is_some() {
            (self.watch)(pid);
        }
    }

    /// Finish zooming, or cut it short. Every zoom out has to end here, or in playing
    /// another client.
    fn end_zoom(&mut self) {
        if self.zoom.take().is_some() && self.playing.is_none() {
            (self.watch)(None);
        }
    }

    /// Hold the pointer while the client played is in mouse look. Other windows need it,
    /// even if the client is still in mouse look.
    fn look(&self) {
        let looking = self
            .playing
            .and_then(|pid| self.clients.get(&pid))
            .is_some_and(|client| client.looking);
        self.input
            .look(self.active && looking && !self.asking());
    }

    /// Leave the clients as if nobody is playing them, and stop the relay.
    fn stop(&mut self) {
        self.play(None);
        self.end_zoom();
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.input.unwatch();
        (self.configure)(None);
    }

    /// How far the zooming client is from its tile (0) to filling the window (1).
    fn zoomed(&self) -> f32 {
        let target = if self.playing.is_some() { 1.0 } else { 0.0 };
        match self.zoom {
            Some((_, start, from)) => {
                let t = (start.elapsed().as_secs_f32() / ZOOM.as_secs_f32()).min(1.0);
                let eased = 1.0 - (1.0 - t).powi(3);
                from + (target - from) * eased
            }
            None => target,
        }
    }

    fn step(&mut self, by: isize) {
        let pids: Vec<u32> = self.open_clients().collect();
        if pids.is_empty() {
            return;
        }
        let next = match self
            .playing
            .and_then(|p| pids.iter().position(|pid| *pid == p))
        {
            Some(i) => (i as isize + by).rem_euclid(pids.len() as isize) as usize,
            None if by < 0 => pids.len() - 1,
            None => 0,
        };
        self.play(Some(pids[next]));
    }

    fn launch(&mut self) {
        let mut ticked: Vec<usize> = self.ticked.drain().collect();
        ticked.sort();
        self.launch_accounts(ticked, self.view.launch);
    }

    /// Launch these accounts, by their indices, except any that could already have a client.
    fn launch_accounts(&mut self, indices: Vec<usize>, options: LaunchOptions) {
        self.error = None;
        if self.demo_mode {
            self.error = Some("Accounts can't be launched in the demo".into());
            return;
        }
        let mut accounts = Vec::new();
        for i in indices {
            let account = self.accounts[i].clone();
            if self.may_have_client(i) {
                self.error = Some(format!("{} is already starting or running", account.username).into());
                continue;
            }
            if let (Some(server), Some(key)) = (self.servers.get(account.server_index), self.key(i)) {
                self.launching.insert(key.clone());
                accounts.push(Start {
                    server: server.clone(),
                    account,
                    ticket: self.tickets[i].clone(),
                    key,
                });
            } else {
                let error = format!("{}: its server doesn't exist", account.username);
                eprintln!("{error}");
                self.error = Some(error.into());
            }
        }
        self.check_settings();
        (self.launch)(accounts, options);
    }

    /// Keep a client awake while its own window is in use, as if it was played here. We're
    /// told after focus moves, even if it's back in the same window.
    #[cfg(any(test, not(target_os = "macos")))]
    fn focus_client(&mut self, pid: Option<u32>) {
        let before = std::mem::replace(&mut self.focused, pid);
        if let Some(before) = before.filter(|_| before != pid && before != self.playing) {
            self.input.idle(before);
        }
        // Wine may have just told either that it's inactive.
        if let Some(playing) = self.playing {
            self.input.wake(playing);
        }
        if let Some(pid) = pid.filter(|_| pid != self.playing) {
            self.input.wake(pid);
        }
    }

    /// The character being played.
    fn character(&self, pid: u32) -> Option<String> {
        let state = self.clients.get(&pid)?.state.as_ref()?;
        (state.screen == Screen::World)
            .then(|| state.selected().map(|character| character.name.clone()))?
    }

    /// The account and character, as far as we know them.
    fn name(&self, pid: u32) -> SharedString {
        let account = self.clients.get(&pid).and_then(|client| client.account.as_ref());
        let account = account.map(|key| key.username.clone());
        match (account, self.character(pid)) {
            (Some(account), Some(character)) => format!("{account}  ·  {character}").into(),
            (Some(name), None) | (None, Some(name)) => name.into(),
            (None, None) => format!("Client {pid}").into(),
        }
    }

    fn picture(&self, pid: u32, at: Rect) -> gpui::Div {
        div()
            .absolute()
            .left(px(at.x))
            .top(px(at.y))
            .w(px(at.w))
            .h(px(at.h))
            .bg(rgb(0x000000))
            .children(crate::capture::tile_child(&self.frames, pid))
            .when(self.draws_nothing(pid), |picture| {
                // Or it would look broken.
                picture.child(
                    div()
                        .debug_selector(move || format!("draws-nothing-{pid}"))
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(rgb(ui::MUTED))
                        .child("UI and world hidden"),
                )
            })
    }

    fn size(&self, pid: u32) -> (f64, f64) {
        let frames = self.frames.lock().unwrap();
        frames.get(&pid).map_or((800.0, 600.0), |c| c.size)
    }

    /// Do what the shortcuts and the menu bar say.
    fn with_shortcuts(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root
            .on_action(cx.listener(|wall, _: &ShowWall, _, cx| {
                if wall.playing.is_some() || wall.page != Page::Clients {
                    wall.show(Page::Clients);
                } else {
                    wall.step(0);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|wall, _: &OpenSetup, window, cx| wall.open_setup(window, cx)))
            .on_action(cx.listener(|wall, _: &NextClient, _, cx| {
                wall.step(1);
                cx.notify();
            }))
            .on_action(cx.listener(|wall, _: &PreviousClient, _, cx| {
                wall.step(-1);
                cx.notify();
            }))
            // The menu bar enables these only while they're handled.
            .when(!self.drawing().is_empty(), |root| {
                root.on_action(cx.listener(|wall, _: &ToggleUi, _, cx| {
                    wall.toggle_part(Part::Ui);
                    cx.notify();
                }))
                .on_action(cx.listener(|wall, _: &ToggleWorld, _, cx| {
                    wall.toggle_part(Part::World);
                    cx.notify();
                }))
            })
            .when_some(self.playing, |root, pid| {
                root.on_action(cx.listener(move |wall, _: &CloseClient, _, cx| {
                    wall.ask_to_close(pid, cx);
                }))
            })
            .when(!self.ticked.is_empty(), |root| {
                root.on_action(cx.listener(|wall, _: &LaunchPicked, _, cx| {
                    wall.launch();
                    cx.notify();
                }))
            })
            .on_action(cx.listener(|wall, _: &settings::CloseWindow, window, cx| {
                wall.request_quit(window, cx);
            }))
            .on_action(cx.listener(|wall, PlayClient(i): &PlayClient, _, cx| {
                let pid = wall.open_clients().nth(*i);
                if pid.is_some() {
                    wall.play(pid);
                    cx.notify();
                }
            }))
    }

    /// Pass on input to the client played. macOS and Windows do that before gpui
    /// hears of any.
    #[cfg(target_os = "macos")]
    fn with_input(&self, root: gpui::Div, _: &mut Context<Self>) -> gpui::Div {
        root
    }

    #[cfg(target_os = "windows")]
    fn with_input(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.capture_key_down(cx.listener(|wall, _, _, cx| {
            if wall.input.take_alt_gr() {
                cx.propagate();
            }
        }))
    }

    #[cfg(target_os = "linux")]
    fn with_input(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        use gpui::{KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, canvas};

        let input = self.input.clone();
        root.on_key_down(cx.listener(|wall, event: &KeyDownEvent, _, cx| {
            if wall.input.key_down(event) {
                cx.stop_propagation();
            }
        }))
        .on_key_up(cx.listener(|wall, _: &KeyUpEvent, _, _| wall.input.key_up()))
        .on_modifiers_changed(
            cx.listener(|wall, _: &ModifiersChangedEvent, _, _| wall.input.keys_changed()),
        )
        .child(
            canvas(
                |_, _, _| {},
                move |_, _, window, _| input.watch_mouse(window),
            )
            .absolute(),
        )
    }

    /// Whether the relay is down, or has been starting for too long.
    fn can_restart_relay(&self) -> bool {
        match self.relay {
            (RelayStatus::Stopped, _) => true,
            (RelayStatus::Starting, since) => since.elapsed() >= RELAY_START,
            _ => false,
        }
    }

    /// Replace the relay. Clients keep running, and appear again once it has started.
    fn restart_relay(&mut self) {
        self.error = None;
        self.handle(Event::Disconnected { retrying: true });
    }

    /// How the relay is doing, and a button to start it again if it's down.
    fn relay_status(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (color, label) = match self.relay.0 {
            RelayStatus::Unused => return None,
            RelayStatus::Starting => (ui::WARNING, "Relay starting…"),
            RelayStatus::Connected => (ui::GOOD, "Relay connected"),
            RelayStatus::Stopped => (ui::BAD, "Relay stopped"),
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .child(div().size(px(7.0)).rounded_full().bg(rgb(color)))
                .child(label)
                .when(self.can_restart_relay(), |status| {
                    status.child(
                        ui::button("restart-relay", "Restart")
                            .text_xs()
                            .px_2()
                            .py(px(1.0))
                            .on_click(cx.listener(|wall, _, _, cx| {
                                wall.restart_relay();
                                cx.notify();
                            })),
                    )
                }),
        )
    }

    /// The latest error, or one that lasts.
    fn shown_error(&self) -> Option<SharedString> {
        let error = self.error.clone().or_else(|| self.cant_show.clone());
        #[cfg(target_os = "linux")]
        let error = error.or_else(|| self.input.problem().map(SharedString::from));
        error
    }

    fn status_bar(&self, frame: Frame, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let status = match (self.playing, self.stats.describe()) {
            (Some(pid), Some(stats)) => format!("{}  ·  {stats}", self.name(pid)),
            (Some(pid), None) => self.name(pid).to_string(),
            (None, _) => {
                let playing = |pid: &u32| {
                    let state = self.clients.get(pid).and_then(|client| client.state.as_ref());
                    state.is_some_and(|state| state.screen == Screen::World)
                };
                format!(
                    "{} running  ·  {} in the world",
                    self.open_clients().count(),
                    self.open_clients().filter(playing).count()
                )
            }
        };
        let hint = if self.playing.is_some() {
            platform::PLAYING_HINT
        } else {
            platform::WALL_HINT
        };
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(STATUS_BAR))
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .border_t_1()
            .border_color(rgb(0x2a2d35))
            .bg(rgb(0x1b1d22))
            .text_xs()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_4()
                    .children(self.relay_status(cx))
                    .child(status),
            )
            .children(
                self.shown_error()
                    .map(|error| {
                        let error = div().text_color(rgb(0xff7b72)).truncate().child(error);
                        error.into_any_element()
                    })
                    .or_else(|| {
                        self.warning.map(|warning| {
                            div()
                                .id("warning")
                                .debug_selector(|| "warning".into())
                                .cursor_pointer()
                                .on_click(|_, _, cx| {
                                    settings::open_at(Some(setup::Pane::Game), cx);
                                })
                                .text_color(rgb(ui::WARNING))
                                // All of it has to show, to say what to do.
                                .min_w_0()
                                .text_size(px(11.0))
                                .line_height(px(13.0))
                                .line_clamp(2)
                                .child(warning)
                                .into_any_element()
                        })
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .text_color(rgb(0x8b919c))
                    .children(self.part_switches(cx))
                    // They belong in the title bar, but that isn't always ours.
                    .when(!frame.is_drawn(), |right| {
                        right
                            .child(self.page_tabs(cx))
                            .children(self.settings_button())
                    })
                    .child(hint),
            )
    }
}

impl Render for Wall {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.redraws.drawn();
        if std::mem::take(&mut self.look_at_game) {
            self.config.update(cx, |config, cx| config.look(cx));
        }
        if self.log {
            eprintln!("render {} clients", self.open_clients().count());
        }
        let frame = Frame::new(window);
        if let Some(wizard) = &self.setup {
            let content = div()
                .size_full()
                .text_color(rgb(ui::TEXT))
                .child(wizard.clone())
                .on_action(cx.listener(|wall, _: &settings::CloseWindow, window, cx| {
                    wall.request_quit(window, cx);
                }))
                .when(self.quitting.is_some(), |root| {
                    root.capture_key_down(cx.listener(|wall, event, _, cx| {
                        wall.quitting_key_down(event, cx);
                    }))
                })
                .children(self.quit_prompt(cx))
                .into_any_element();
            return self.framed(frame, content, window, cx);
        }
        if std::mem::take(&mut self.drop_draft) {
            self.line.update(cx, |line, cx| line.set_text("", cx));
        }
        // Once it's out of sight, the client played or our shortcuts need the keys.
        let can_type = self.can_type() && !self.asking();
        if !can_type && self.line.read(cx).is_focused(window) {
            self.focus.focus(window, cx);
        }
        // Everything is laid out from the top left of this.
        let content = frame.content();
        let full = Rect {
            x: 0.0,
            y: 0.0,
            w: content.w,
            h: content.h - STATUS_BAR,
        };
        let area = Rect {
            x: SIDEBAR,
            w: content.w - SIDEBAR,
            ..full
        };

        let pids: Vec<u32> = self.open_clients().collect();
        let tiles = tile(area, pids.len(), 4.0 / 3.0);
        let zoomed = self.zoomed();
        if let Some((_, start, _)) = self.zoom {
            if start.elapsed() < ZOOM {
                window.request_animation_frame();
            } else {
                self.end_zoom();
            }
        }
        if self.page == Page::Map && zoomed < 1.0 {
            self.prepare_map(window, cx);
        }
        let front = self.playing.or(self.zoom.map(|(pid, ..)| pid));

        let front = front.map(|pid| {
            let client = self.size(pid);
            let target = full.fit((client.0 / client.1) as f32);
            let from = pids.iter().position(|p| *p == pid).map(|i| tiles[i]);
            let at = from.unwrap_or(target).towards(target, zoomed);
            if self.playing == Some(pid) {
                // It takes the mouse in its own pixels, not those of its window here.
                let own = self.clients.get(&pid).and_then(|client| client.size);
                self.input.set_viewport(Viewport {
                    x: (content.x + at.x).into(),
                    y: (content.y + at.y).into(),
                    width: at.w.into(),
                    height: at.h.into(),
                    client: own.unwrap_or(client),
                });
                if let Some(time) = crate::capture::frame_time(&self.frames, pid) {
                    self.stats.record(time);
                }
                if self.stats.tick(Instant::now())
                    && self.log
                    && let Some(stats) = self.stats.describe()
                {
                    eprintln!("{pid}: {stats}");
                }
            }
            self.picture(pid, at).debug_selector(|| "played".into())
        });

        let content = div()
            .track_focus(&self.focus)
            .key_context("Wall")
            // Nothing but an answer does anything while asking.
            .map(|root| {
                if self.closing.is_some() {
                    root.capture_key_down(cx.listener(|wall, event, _, cx| {
                        wall.closing_key_down(event, cx);
                    }))
                    // Otherwise the app would handle it, whatever the window is doing.
                    .on_action(|_: &OpenSettings, _, _| {})
                    .on_action(cx.listener(|wall, _: &settings::CloseWindow, window, cx| {
                        wall.request_quit(window, cx);
                    }))
                } else if self.quitting.is_some() {
                    root.capture_key_down(cx.listener(|wall, event, _, cx| {
                        wall.quitting_key_down(event, cx);
                    }))
                    .on_action(|_: &OpenSettings, _, _| {})
                    .on_action(cx.listener(|wall, _: &settings::CloseWindow, window, cx| {
                        wall.request_quit(window, cx);
                    }))
                } else {
                    self.with_shortcuts(root, cx)
                }
            })
            .relative()
            .size_full()
            .bg(rgb(0x0e0f12))
            .text_color(rgb(0xe6e8ec))
            // Nothing else is visible once a client fills the window.
            .when(zoomed < 1.0, |root| {
                let root = root.child(self.sidebar(cx));
                let page = match self.page {
                    Page::Clients => None,
                    Page::Vitals => Some(self.vitals_page(cx)),
                    Page::Chat => Some(self.chat_page(cx)),
                    Page::Map => Some(self.map_page(area, cx)),
                };
                if let Some(page) = page {
                    return root
                        .child(
                            div()
                                .absolute()
                                .left(px(area.x))
                                .top(px(area.y))
                                .w(px(area.w))
                                .h(px(area.h))
                                .child(page),
                        )
                        .when(self.view_open, |root| root.child(self.view_panel(cx)));
                }
                root.children(pids.iter().zip(&tiles).enumerate().map(|(i, (pid, at))| {
                        let pid = *pid;
                        self.picture(pid, *at)
                            .id(("tile", pid as usize))
                            .cursor_pointer()
                            .hover(|tile| tile.border_2().border_color(rgb(0x3b6fd4)))
                            .debug_selector(move || format!("tile-{pid}"))
                            .on_click(cx.listener(move |wall, _, _, cx| {
                                wall.play(Some(pid));
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |wall, event: &MouseDownEvent, _, cx| {
                                    wall.open_menu(Target::Client(pid), event.position, cx);
                                }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top(px(at.h))
                                    .left_0()
                                    .w_full()
                                    .h(px(LABEL))
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .child(div().truncate().child(format!(
                                        "{}  {}",
                                        i + 1,
                                        self.name(pid)
                                    ))),
                            )
                    }))
                    .when(pids.is_empty(), |root| {
                        root.child(
                            div()
                                .absolute()
                                .left(px(area.x))
                                .top(px(area.y))
                                .w(px(area.w))
                                .h(px(area.h))
                                .flex()
                                .flex_col()
                                .gap_4()
                                .items_center()
                                .justify_center()
                                .text_color(rgb(0x8b919c))
                                .map(|empty| {
                                    let ready = self.config.read(cx).client().is_some()
                                        && !self.accounts.is_empty();
                                    if ready {
                                        return empty.child(
                                            "No clients running. Pick accounts on the left to launch.",
                                        );
                                    }
                                    empty.child("Alembic isn't set up yet.").child(
                                        ui::main_button("set-up", "Set Up Alembic…").text_color(rgb(ui::TEXT)).on_click(
                                            cx.listener(|wall, _, window, cx| {
                                                wall.open_setup(window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        )
                    })
                    .when(self.view_open, |root| root.child(self.view_panel(cx)))
            })
            .when(zoomed >= 1.0, |root| {
                root.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .bg(rgb(0x000000)),
                )
            })
            .children(front)
            .map(|root| self.with_input(root, cx))
            .child(self.status_bar(frame, cx))
            // Never over a client, which would get the clicks too.
            .children((zoomed <= 0.0).then(|| self.update_toast(cx)).flatten())
            .children(self.context_menu(cx))
            .children(self.close_prompt(cx))
            .children(self.quit_prompt(cx))
            .when(self.menu.is_some(), |root| {
                root.on_key_down(cx.listener(|wall, event: &gpui::KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        wall.menu = None;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
            })
            .into_any_element();
        self.framed(frame, content, window, cx)
    }
}

/// What to say about the game's settings, if anything. On Linux, the first thing is what
/// makes clients look frozen.
fn warning(report: Option<&checks::Report>) -> Option<&'static str> {
    let report = report?;
    if cfg!(target_os = "linux") && report.waits_for_refresh {
        return Some(REFRESH_WARNING);
    }
    report.warning()
}

fn sources() -> Sources {
    Sources {
        discover: scanner::discover,
        locate: scanner::locate,
        community: || community::parse(&http::get(community::URL)?),
        can_record: platform::can_record,
        ask_to_record: platform::ask_to_record,
        look: checks::look,
        fix: checks::fix,
        map: map::open,
    }
}

/// What to run, from the command line.
#[derive(Debug, PartialEq)]
enum Mode {
    Demo(Demo),
    DemoClients(DemoClients),
}

/// Built-in pretend clients, if `--demo` was passed.
#[derive(Debug, PartialEq)]
struct Demo {
    /// How many clients to start with.
    count: u32,
    /// Start as if Alembic had never been set up.
    setup: bool,
}

/// DirectX demo clients to start once wall is up, with fake settings.
#[derive(Debug, PartialEq)]
struct DemoClients {
    count: u32,
    exe: PathBuf,
}

/// The demo clients and how to run them, once the relay is ready.
struct PendingDemoClients {
    count: u32,
    exe: PathBuf,
    client: ClientConfigType,
    events: UnboundedSender<Event>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Mode>> {
    const USAGE: &str = "Usage: Alembic [--demo [count | setup] | --demo-clients <count> <exe>]";
    match args.next().as_deref() {
        None => Ok(None),
        Some("--demo") => {
            let mut demo = Demo {
                count: 6,
                setup: false,
            };
            match args.next().as_deref() {
                None => {}
                Some("setup") => demo.setup = true,
                Some(count) => demo.count = count.parse().context(USAGE)?,
            }
            anyhow::ensure!(args.next().is_none(), USAGE);
            Ok(Some(Mode::Demo(demo)))
        }
        Some("--demo-clients") => {
            let count = args.next().context(USAGE)?.parse().context(USAGE)?;
            let exe = PathBuf::from(args.next().context(USAGE)?);
            anyhow::ensure!(args.next().is_none(), USAGE);
            Ok(Some(Mode::DemoClients(DemoClients { count, exe })))
        }
        Some(_) => anyhow::bail!(USAGE),
    }
}

/// The game client chosen in the user's settings, or the first that runs here.
fn runnable_client(settings: &AlembicSettings) -> Option<ClientConfigType> {
    let selected = settings.get_selected_client();
    selected
        .into_iter()
        .chain(&settings.clients)
        .find(|client| client.runs_here())
        .cloned()
}

fn real_client() -> Option<ClientConfigType> {
    let mut settings = AlembicSettings::new();
    settings.load().ok()?;
    runnable_client(&settings)
}

/// Start the DirectX demo clients through cork, in the same Wine prefix as the game
/// client, so they open in the background like clients the wall launches.
fn demo_cork_args(exe: &Path, index: u32) -> Vec<std::ffi::OsString> {
    let flag = if cfg!(target_os = "macos") {
        "--background"
    } else {
        "--inactive"
    };
    [
        "launch-demo".into(),
        "--client".into(),
        demo_arg_path(exe).into(),
        "--name".into(),
        format!("demo{index}").into(),
        flag.into(),
    ]
    .into()
}

fn spawn_demo_clients(demo: &PendingDemoClients) -> Result<()> {
    for index in 1..=demo.count {
        let mut cmd = libalembic::launcher::cork_command(&demo.client)?;
        cmd.args(demo_cork_args(&demo.exe, index));
        wine::hide_console(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to start cork for {}", demo.exe.display()))?;
        let stderr = child.stderr.take();
        let (error_sender, error_receiver) = mpsc::channel();
        if let Some(stderr) = stderr {
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                    let line = String::from_utf8_lossy(&line);
                    if let Some(error) = line.trim().strip_prefix("Error: ") {
                        let _ = error_sender.send(error.to_string());
                    }
                }
            });
        }
        let events = demo.events.clone();
        std::thread::spawn(move || {
            let error = match child.wait() {
                Ok(status) if status.success() => return,
                Ok(status) => error_receiver
                    .recv_timeout(Duration::from_secs(1))
                    .ok()
                    .unwrap_or_else(|| format!("cork failed ({status})")),
                Err(error) => error.to_string(),
            };
            let _ = events.unbounded_send(Event::Failed(format!(
                "Couldn't launch demo client: {error}"
            )));
        });
    }
    Ok(())
}

/// How cork sees the demo executable inside its Wine prefix.
#[cfg(not(target_os = "windows"))]
fn demo_arg_path(path: &Path) -> String {
    format!("Z:{}", path.to_string_lossy().replace('/', "\\"))
}

#[cfg(target_os = "windows")]
fn demo_arg_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A key with the modifiers that make it the launcher's, rather than the game's.
#[cfg(target_os = "macos")]
macro_rules! shortcut {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}

/// Desktops keep most of Super's shortcuts to themselves, and Windows all of them.
#[cfg(not(target_os = "macos"))]
macro_rules! shortcut {
    ($key:literal) => {
        concat!("ctrl-alt-", $key)
    };
}

fn bind_shortcuts(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(shortcut!("e"), ShowWall, None),
        KeyBinding::new(shortcut!("]"), NextClient, None),
        KeyBinding::new(shortcut!("["), PreviousClient, None),
        KeyBinding::new(shortcut!("w"), CloseClient, None),
        KeyBinding::new(shortcut!("l"), LaunchPicked, None),
        KeyBinding::new(shortcut!("u"), ToggleUi, None),
        KeyBinding::new(shortcut!("g"), ToggleWorld, None),
        KeyBinding::new(shortcut!(","), OpenSettings, None),
    ]);
    cx.bind_keys(
        [
            shortcut!("1"),
            shortcut!("2"),
            shortcut!("3"),
            shortcut!("4"),
            shortcut!("5"),
            shortcut!("6"),
            shortcut!("7"),
            shortcut!("8"),
            shortcut!("9"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, key)| KeyBinding::new(key, PlayClient(i), None)),
    );
}

fn main() -> Result<()> {
    #[cfg(target_os = "macos")]
    platform::own_permissions();
    #[cfg(target_os = "windows")]
    platform::use_console();

    #[cfg(all(feature = "bench", target_os = "linux"))]
    if std::env::args().nth(1).as_deref() == Some("--bench") {
        return bench::run();
    }

    let (sender, events) = unbounded();
    let frames = Frames::default();
    let mut pending_demo = None;
    let mut demo_mode = false;
    let (config, list, backend) = match parse_args(std::env::args().skip(1))? {
        Some(Mode::Demo(Demo { count, setup })) => {
            // Not saved, so demos never mix with real clients.
            let list = View::default();
            let count = if setup { 0 } else { count };
            if !setup {
                let _ = sender.unbounded_send(Event::Relay(RelayStatus::Connected));
            }
            // To see what the notice of a new version looks like.
            let _ = sender.unbounded_send(Event::Update(update::Release::example("v99.0.0")));
            let backend = demo::start(count, frames.clone(), sender);
            let mut config = demo::config(!setup);
            if !setup {
                config.profile = Profile::new(Arc::new(profile::Fake::signed_in()));
            }
            (config, list, backend)
        }
        Some(Mode::DemoClients(demo)) => {
            // Keep the fake servers and accounts, but borrow the real game client's Wine
            // setup so the relay finds the demo clients.
            #[cfg(not(target_os = "windows"))]
            let real = Some(
                real_client()
                    .context("No game client configured. Choose one in Alembic's settings first.")?,
            );
            #[cfg(target_os = "windows")]
            let real: Option<ClientConfigType> = None;
            let mut config = demo::config_with(true, real.as_ref());
            config.profile = Profile::new(Arc::new(profile::Fake::signed_in()));
            let _ = sender.unbounded_send(Event::Update(update::Release::example("v99.0.0")));
            let client = config
                .settings
                .get_selected_client()
                .cloned()
                .context("no demo client configured")?;
            let demo_events = sender.clone();
            let backend = Backend::real(platform::title_bar_height(), frames.clone(), sender)?;
            pending_demo = Some(PendingDemoClients {
                count: demo.count,
                exe: demo.exe,
                client,
                events: demo_events,
            });
            demo_mode = true;
            (config, View::default(), backend)
        }
        None => {
            let list = View::load(&get_state_dir()?.join("wall.json"));
            update::watch(sender.clone());
            let backend = Backend::real(platform::title_bar_height(), frames.clone(), sender)?;
            (Config::load(sources(), Arc::new(profile::Real))?, list, backend)
        }
    };

    gpui_platform::application().run(move |cx: &mut App| {
        let config = config.share(cx);
        config.update(cx, |config, cx| config.watch_identity(cx));
        platform::init_menu(cx);
        bind_shortcuts(cx);
        platform::show_menu(cx);

        let bounds = Bounds::centered(None, size(px(1280.0), px(860.0)), cx);
        #[cfg(target_os = "windows")]
        let bounds = platform::below_title_bar(bounds, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // On Linux, a title bar of our own has room for the button back to the
                // wall. macOS ignores this and keeps its native one.
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some(platform::APP_ID.into()),
                icon: platform::window_icon(),
                // Playing should never be held back by a power-saving frame limit.
                inactive_frame_interval: None,
                low_power_frame_interval: None,
                thermal_frame_interval: None,
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Alembic");
                let view = platform::native_view(window);
                cx.new(|cx| {
                    let mut wall = Wall::new(list, backend, frames, events, view, window, cx);
                    wall.demo_clients = pending_demo;
                    wall.demo_mode = demo_mode;
                    wall
                })
            },
        )
        .expect("couldn't open the main window");
        // Other windows can close without quitting.
        cx.on_window_closed(|cx, _| {
            let mut windows = cx.windows().into_iter();
            if !windows.any(|window| window.downcast::<Wall>().is_some()) {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Decorations, Modifiers, TestAppContext, Tiling, VisualTestContext};

    use super::*;
    use crate::message::*;

    #[test]
    fn notices_when_frames_stop() {
        let start = Instant::now();
        let at = |tenths: u64| start + Duration::from_millis(tenths * 100);
        let mut stats = Stats::default();
        assert!(!stats.tick(at(0)));
        for time in [1.0, 2.0, 2.0, 3.0, 4.0] {
            stats.record(time);
        }
        // Four frames, over two seconds.
        assert!(stats.tick(at(20)));
        assert_eq!(stats.shown.unwrap().0, 2);
        stats.record(4.0);
        assert!(!stats.tick(at(25)));
        assert!(stats.tick(at(30)));
        assert_eq!(stats.describe().unwrap(), "no new frames");
    }

    type Log = Rc<RefCell<Vec<String>>>;

    /// A window playing client 1 with W held down, and what it has told the backend
    /// since.
    fn walking(cx: &mut TestAppContext) -> (Entity<Wall>, Log, &mut VisualTestContext) {
        walking_with(unbounded().1, cx)
    }

    /// Like `walking`, but hearing these events.
    fn walking_with(
        events: UnboundedReceiver<Event>,
        cx: &mut TestAppContext,
    ) -> (Entity<Wall>, Log, &mut VisualTestContext) {
        cx.update(|cx| demo::config(true).share(cx));
        let log = Log::default();
        let (sent, configured, reconnected) = (log.clone(), log.clone(), log.clone());
        let backend = Backend {
            send: Box::new(move |message| sent.borrow_mut().push(format!("{:#x}", message.id))),
            configure: Box::new(move |client| {
                if client.is_none() {
                    configured.borrow_mut().push("stop".into());
                }
            }),
            reconnect: Box::new(move || reconnected.borrow_mut().push("reconnect".into())),
            ..Backend::inert()
        };
        let list = View::default();
        let (wall, cx) = cx.add_window_view(|window, cx| {
            Wall::new(list, backend, Frames::default(), events, None, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        wall.update(cx, |wall, _| {
            wall.handle(Event::Appeared(1));
            wall.play(Some(1));
            wall.input.hold_w();
        });
        log.borrow_mut().clear();
        (wall, log, cx)
    }

    #[gpui::test]
    fn only_frames_on_the_wall_wait_to_be_drawn(cx: &mut TestAppContext) {
        let (sender, events) = unbounded();
        let (wall, _, cx) = walking_with(events, cx);
        let redraws = Rc::new(std::cell::Cell::new(0));
        cx.update(|_, cx| {
            let redraws = redraws.clone();
            cx.observe(&wall, move |_, _| redraws.set(redraws.get() + 1)).detach();
        });
        // How many redraws this asks for, without time passing.
        let send = |event, cx: &mut VisualTestContext| {
            let before = redraws.get();
            sender.unbounded_send(event).unwrap();
            cx.run_until_parked();
            redraws.get() - before
        };
        // The first also tells the config about the client.
        send(Event::Frame, cx);

        // Client 1 is being played.
        assert_eq!(send(Event::Frame, cx), 1);
        assert_eq!(send(Event::Frame, cx), 1);

        wall.update(cx, |wall, _| {
            wall.play(None);
            wall.end_zoom();
        });
        assert_eq!(send(Event::Frame, cx), 1);
        assert_eq!(send(Event::Frame, cx), 0);
        assert_eq!(send(Event::Resized(1, (800.0, 600.0)), cx), 1);
        // Which drew the frame, so there's nothing left to draw.
        let before = redraws.get();
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(redraws.get(), before);

        assert_eq!(send(Event::Frame, cx), 1);
        assert_eq!(send(Event::Frame, cx), 0);
        let before = redraws.get();
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(redraws.get(), before + 1);
    }

    #[gpui::test]
    fn losing_the_relay_stops_playing(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, _| {
            wall.handle(Event::Disconnected { retrying: true });
            assert_eq!(wall.playing, None);
            assert_eq!(wall.open_clients().count(), 0);
            // The new relay finds the client again.
            wall.handle(Event::Appeared(1));
            assert_eq!(wall.open_clients().next(), Some(1));
        });
        assert!(log.borrow().contains(&"reconnect".into()));
    }

    #[gpui::test]
    fn a_stopped_relay_can_be_restarted(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        let tell = |cx: &mut VisualTestContext, events: Vec<Event>| {
            wall.update(cx, |wall, cx| {
                for event in events {
                    wall.handle(event);
                }
                cx.notify();
            });
            cx.run_until_parked();
        };
        tell(cx, vec![Event::Relay(RelayStatus::Connected)]);
        assert!(cx.debug_bounds("restart-relay").is_none());

        // It's not worth retrying by itself, but we can ask.
        let stopped = Event::Disconnected { retrying: false };
        let error = Event::Failed(wine::RELAY_STOPPED.into());
        tell(cx, vec![stopped, error]);
        assert!(!log.borrow().contains(&"reconnect".into()));
        click(cx, "restart-relay");
        assert!(log.borrow().contains(&"reconnect".into()));
        wall.read_with(cx, |wall, _| assert!(wall.error.is_none()));

        // Starting is fine for a while.
        tell(cx, vec![Event::Relay(RelayStatus::Starting)]);
        assert!(cx.debug_bounds("restart-relay").is_none());
        wall.update(cx, |wall, cx| {
            wall.relay.1 -= RELAY_START;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("restart-relay").is_some());

        let error = Event::Failed(wine::RELAY_STOPPED.into());
        tell(cx, vec![error, Event::Relay(RelayStatus::Connected)]);
        assert!(cx.debug_bounds("restart-relay").is_none());
        wall.read_with(cx, |wall, _| assert!(wall.error.is_none()));
    }

    type Watched = Rc<RefCell<Vec<Option<u32>>>>;

    /// Go back to the wall from client 1, and get what is watched from then on.
    fn zoom_out(wall: &mut Wall) -> Watched {
        let watched = Watched::default();
        let sent = watched.clone();
        wall.watch = Box::new(move |pid| sent.borrow_mut().push(pid));
        wall.play(None);
        assert!(wall.zoom.is_some());
        assert_eq!(*watched.borrow(), []);
        watched
    }

    fn finish_zoom(wall: &mut Wall) {
        wall.zoom.as_mut().unwrap().1 -= ZOOM;
    }

    #[gpui::test]
    fn stays_sharp_until_zoomed_out(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        let watched = wall.update(cx, |wall, _| {
            let watched = zoom_out(wall);
            // Input doesn't wait.
            assert!(log.borrow().contains(&format!("{WM_KEYUP:#x}")));
            assert!(log.borrow().contains(&format!("{WM_KILLFOCUS:#x}")));
            watched
        });
        wall.update(cx, |wall, cx| {
            finish_zoom(wall);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(*watched.borrow(), [None]);
    }

    #[gpui::test]
    fn zoom_ends_without_being_drawn(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let watched = wall.update(cx, |wall, _| {
            let watched = zoom_out(wall);
            finish_zoom(wall);
            watched
        });
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        assert_eq!(*watched.borrow(), [None]);
    }

    #[gpui::test]
    fn playing_again_while_zooming_out_keeps_watching(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let watched = wall.update(cx, |wall, cx| {
            let watched = zoom_out(wall);
            wall.handle(Event::Appeared(2));
            wall.play(Some(2));
            finish_zoom(wall);
            cx.notify();
            watched
        });
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        assert_eq!(*watched.borrow(), [Some(2)]);
    }

    #[gpui::test]
    fn losing_the_client_while_zooming_out_stops_watching(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        wall.update(cx, |wall, _| {
            for event in [Event::Gone(1), Event::Disconnected { retrying: true }] {
                wall.handle(Event::Appeared(1));
                wall.play(Some(1));
                let watched = zoom_out(wall);
                wall.handle(event);
                assert_eq!(*watched.borrow(), [None]);
            }
        });
    }

    #[gpui::test]
    fn closing_while_zooming_out_stops_watching(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let watched = wall.update(cx, |wall, _| zoom_out(wall));
        drop(wall);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert_eq!(*watched.borrow(), [None]);
    }

    #[gpui::test]
    fn quitting_while_zooming_out_stops_watching(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let watched = wall.update(cx, |wall, _| zoom_out(wall));
        cx.cx.update(|cx| cx.shutdown());
        assert_eq!(*watched.borrow(), [None]);
    }

    #[gpui::test]
    fn launching_without_a_server_is_an_error(cx: &mut TestAppContext) {
        let (wall, _log, cx) = walking(cx);
        let launched = Rc::new(RefCell::new(Vec::new()));
        let names = launched.clone();
        wall.update(cx, |wall, _| {
            wall.launch = Box::new(move |accounts, _| {
                let accounts = accounts.into_iter().map(|it| it.account.username);
                names.borrow_mut().extend(accounts);
            });
            wall.accounts[0].server_index = 99;
            wall.ticked.extend([0, 1]);
            wall.launch();
            let error = wall.error.as_ref().unwrap();
            assert_eq!(error.as_ref(), "Fake 1: its server doesn't exist");
        });
        assert_eq!(*launched.borrow(), ["Fake 2"]);
    }

    #[gpui::test]
    fn focusing_a_client_wakes_it(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        let (wake, idle) = (
            [WM_ACTIVATE, WM_SETFOCUS].map(|id| format!("{id:#x}")),
            [WM_KILLFOCUS, WM_ACTIVATE].map(|id| format!("{id:#x}")),
        );
        let mut sent = |event| {
            log.borrow_mut().clear();
            wall.update(cx, |wall, _| wall.handle(event));
            log.borrow().clone()
        };
        // Client 1 is played here, so it has to stay awake too.
        let both = [&wake[..], &wake[..]].concat();
        assert_eq!(sent(Event::Appeared(2)), idle);
        assert_eq!(sent(Event::Focused(Some(2))), both);
        assert_eq!(sent(Event::Focused(None)), [&idle[..], &wake[..]].concat());
        // Its window can have focus before we know it.
        assert_eq!(sent(Event::Focused(Some(3))), both);
        assert_eq!(sent(Event::Appeared(3)), wake);
        assert_eq!(sent(Event::Focused(Some(1))), [&idle[..], &wake[..]].concat());
        // Its own window losing focus doesn't matter, even if it only had it for a moment.
        assert_eq!(sent(Event::Focused(None)), wake);
        assert_eq!(sent(Event::Focused(None)), wake);
    }

    #[gpui::test]
    fn a_focused_client_stays_awake_when_let_go(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, _| wall.handle(Event::Focused(Some(1))));
        log.borrow_mut().clear();
        // Such as from the dock, which doesn't give the launcher focus.
        cx.cx.update(|cx| cx.shutdown());
        let messages = [WM_KEYUP, WM_KILLFOCUS, WM_ACTIVATE, WM_ACTIVATE, WM_SETFOCUS];
        let mut expected: Vec<_> = messages.iter().map(|id| format!("{id:#x}")).collect();
        expected.push("stop".into());
        assert_eq!(*log.borrow(), expected);
    }

    #[gpui::test]
    fn switching_apps_lets_go_of_keys(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.deactivate_window();
        cx.run_until_parked();
        assert_eq!(*log.borrow(), [format!("{WM_KEYUP:#x}")]);
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
    }

    #[gpui::test]
    fn quitting_lets_go_of_the_client(cx: &mut TestAppContext) {
        let (_wall, log, cx) = walking(cx);
        cx.cx.update(|cx| cx.shutdown());
        assert_let_go(&log);
    }

    #[gpui::test]
    fn closing_the_window_lets_go_of_the_client(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        drop(wall);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert_let_go(&log);
    }

    /// The relay has to stop last, to pass on the rest.
    fn assert_let_go(log: &Log) {
        let messages = [WM_KEYUP, WM_KILLFOCUS, WM_ACTIVATE];
        let mut expected: Vec<_> = messages.iter().map(|id| format!("{id:#x}")).collect();
        expected.push("stop".into());
        assert_eq!(*log.borrow(), expected);
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector);
        let bounds = bounds.unwrap_or_else(|| panic!("{selector} isn't shown"));
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// Leave the window's frame to us, as GNOME does.
    fn decorate(cx: &mut VisualTestContext) {
        let decorations = Decorations::Client {
            tiling: Tiling::default(),
        };
        let window = cx.window_handle();
        cx.simulate_window_decorations_change(window, decorations);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn title_bar_goes_back_to_the_wall(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        assert!(cx.debug_bounds("title-bar").is_some());
        click(cx, "expose");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
        // It's still there on the wall, but does nothing.
        click(cx, "expose");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
    }

    #[gpui::test]
    fn native_title_bars_leave_the_tabs_to_the_status_bar(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("title-bar").is_none());
        assert!(cx.debug_bounds("close").is_none());
        click(cx, "expose");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
        // Other pages have to be in reach from there too.
        click(cx, "chat-tab");
        wall.read_with(cx, |wall, _| assert_eq!(wall.page, Page::Chat));
    }

    /// The Settings window, if it's open.
    fn settings_window(cx: &VisualTestContext) -> Option<gpui::WindowHandle<settings::SettingsWindow>> {
        let mut windows = cx.cx.windows().into_iter();
        windows.find_map(|window| window.downcast())
    }

    #[gpui::test]
    fn settings_open_from_either_title_bar(cx: &mut TestAppContext) {
        let (_wall, _, cx) = walking(cx);
        cx.update(|_, cx| platform::init_menu(cx));
        for decorated in [false, true] {
            if decorated {
                decorate(cx);
            } else {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
            }
            // It's in the menu bar on macOS.
            if cfg!(target_os = "macos") {
                assert!(cx.debug_bounds("settings").is_none());
                continue;
            }
            click(cx, "settings");
            click(cx, "settings");
            let window = settings_window(cx).expect("Settings didn't open");
            assert_eq!(cx.cx.windows().len(), 2);
            window.update(&mut cx.cx, |_, window, _| window.remove_window()).unwrap();
            cx.run_until_parked();
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn warns_while_the_game_waits_for_the_display(cx: &mut TestAppContext) {
        let prefix = preferences::tests::Prefix::new("wall");
        let write = |value: &str| {
            let text = format!(
                "[Net]\nComputeUniquePort=True\n[Display]\nFullScreen=False\nSyncToRefresh={value}\n"
            );
            prefix.preferences("drive_c/users/steamuser/Documents", &text);
        };
        write("True");
        let (wall, _, cx) = walking(cx);
        // The user's name could have settings of its own.
        let folder = prefix.0.to_str().unwrap().to_string();
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                let Some(ClientConfigType::Wine(mut client)) = config.client().cloned() else {
                    panic!("no Wine client");
                };
                let env = &mut client.launch_command.env;
                env.insert("WINEPREFIX".into(), folder.clone());
                env.insert("USER".into(), "nobody".into());
                config.sources.look = checks::look;
                config.use_client(ClientConfigType::Wine(client), cx);
            });
        });
        cx.run_until_parked();
        // Whether it warns, having checked that the status bar says so unless it has an error,
        // which it can without a display.
        let warns = |cx: &mut VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let (warns, error) = wall.read_with(cx, |wall, _| {
                (wall.warning.is_some(), wall.shown_error().is_some())
            });
            assert_eq!(cx.debug_bounds("warning").is_some(), warns && !error);
            warns
        };
        assert!(warns(cx));
        // Errors come first.
        wall.update(cx, |wall, _| wall.handle(Event::Failed("no room".into())));
        assert!(warns(cx));
        wall.update(cx, |wall, _| wall.error = None);
        assert!(warns(cx));

        // It goes when the game opens or closes with it off, and comes back.
        for (value, event) in [("False", Event::Appeared(1)), ("True", Event::Gone(1))] {
            write(value);
            wall.update(cx, |wall, _| wall.handle(event));
            assert_eq!(warns(cx), value == "True");
        }
    }

    #[gpui::test]
    fn warns_about_the_games_settings_and_fixes_them(cx: &mut TestAppContext) {
        use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

        use checks::{Check, Finding, Report};

        /// 0 is bad and can't be fixed yet, 1 is bad, and 2 is good.
        static STATE: AtomicU8 = AtomicU8::new(2);
        let (wall, _, cx) = walking(cx);
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, _| {
                config.sources.look = |_| Report {
                    findings: vec![Finding {
                        check: Check::FullScreen,
                        problem: (STATE.load(Relaxed) < 2).then(|| "It's on.".into()),
                        fixable: STATE.load(Relaxed) < 2,
                    }],
                    ..Report::default()
                };
                config.sources.fix = |_, check| {
                    assert_eq!(check, Check::FullScreen);
                    anyhow::ensure!(STATE.load(Relaxed) == 1, "a client is running");
                    STATE.store(2, Relaxed);
                    Ok(())
                };
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("warning").is_none());

        // Launching checks again, but launches anyway.
        STATE.store(0, Relaxed);
        wall.update(cx, |wall, cx| {
            wall.error = None;
            wall.launch_accounts(vec![5], LaunchOptions::default());
            assert!(wall.may_have_client(5));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("warning").is_some());

        click(cx, "warning");
        let window = settings_window(cx).expect("Settings didn't open");
        let mut settings = VisualTestContext::from_window(window.into(), cx);
        click(&mut settings, "fix-0");
        let problem = |cx: &mut VisualTestContext| {
            wall.read_with(cx, |wall, cx| wall.config.read(cx).fix_problem.clone())
        };
        assert_eq!(problem(cx).as_deref(), Some("a client is running."));
        assert!(cx.debug_bounds("warning").is_some());
        STATE.store(1, Relaxed);
        click(&mut settings, "fix-0");
        assert_eq!(problem(cx), None);
        assert!(settings.debug_bounds("fix-0").is_none());
        assert!(cx.debug_bounds("warning").is_none());

        // There's nothing to click while clients are running.
        STATE.store(1, Relaxed);
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.running = 1;
                config.look(cx);
            });
        });
        cx.run_until_parked();
        assert!(settings.debug_bounds("check-0").is_some());
        assert!(settings.debug_bounds("fix-0").is_none());
    }

    static FIXED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[gpui::test]
    fn switching_clients_discards_the_old_settings_report(cx: &mut TestAppContext) {
        use std::sync::atomic::Ordering::Relaxed;

        use checks::{Check, Finding, Report};

        fn look(client: &ClientConfigType) -> Report {
            let path = client.client_path().display().to_string();
            Report {
                findings: vec![Finding {
                    check: Check::FullScreen,
                    problem: Some(path),
                    fixable: true,
                }],
                file: Some(client.client_path().to_path_buf()),
                waits_for_refresh: false,
            }
        }
        fn fix(_: &ClientConfigType, _: Check) -> anyhow::Result<()> {
            FIXED.fetch_add(1, Relaxed);
            Ok(())
        }

        let (wall, _, cx) = walking(cx);
        let first = wall.read_with(cx, |wall, cx| {
            wall.config.read(cx).client().cloned().expect("a client")
        });
        let mut second = first.clone();
        match &mut second {
            ClientConfigType::Wine(client) => {
                client.name = "Second".into();
                client.client_path = r"C:\Second\acclient.exe".into();
            }
            ClientConfigType::Windows(client) => {
                client.name = "Second".into();
                client.client_path = r"C:\Second\acclient.exe".into();
            }
        }
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.sources.look = look;
                config.sources.fix = fix;
                config.use_client(first.clone(), cx);
                config.look(cx);
            });
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, cx| {
            assert_eq!(
                wall.config.read(cx).report.as_ref().and_then(|r| r.file.as_deref()),
                Some(first.client_path())
            );
        });

        // Checking the old client hasn't finished when another is chosen.
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.look(cx);
                config.use_client(second.clone(), cx);
                config.look(cx);
                assert!(config.report.is_none());
                let fixed = FIXED.load(Relaxed);
                config.fix(Check::FullScreen, cx);
                assert_eq!(FIXED.load(Relaxed), fixed);
            });
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, cx| {
            let config = wall.config.read(cx);
            let report = config.report.as_ref().expect("the new report");
            let expected = second.client_path().display().to_string();
            assert_eq!(report.file.as_deref(), Some(second.client_path()));
            assert_eq!(report.findings[0].problem.as_deref(), Some(expected.as_str()));
        });
    }

    #[gpui::test]
    fn switching_clients_discards_the_old_fix_problem(cx: &mut TestAppContext) {
        use checks::{Check, Finding, Report};

        fn look(client: &ClientConfigType) -> Report {
            Report {
                findings: vec![Finding {
                    check: Check::FullScreen,
                    problem: Some("It's on.".into()),
                    fixable: true,
                }],
                file: Some(client.client_path().to_path_buf()),
                waits_for_refresh: false,
            }
        }
        fn fail(_: &ClientConfigType, _: Check) -> anyhow::Result<()> {
            anyhow::bail!("still running")
        }

        let (wall, _, cx) = walking(cx);
        let first = wall.read_with(cx, |wall, cx| {
            wall.config.read(cx).client().cloned().expect("a client")
        });
        let mut second = first.clone();
        match &mut second {
            ClientConfigType::Wine(client) => {
                client.name = "Second".into();
                client.client_path = r"C:\Second\acclient.exe".into();
            }
            ClientConfigType::Windows(client) => {
                client.name = "Second".into();
                client.client_path = r"C:\Second\acclient.exe".into();
            }
        }
        let setup = |config: &mut Config, client: &ClientConfigType, cx: &mut Context<Config>| {
            config.use_client(client.clone(), cx);
            config.look(cx);
        };
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.sources.look = look;
                config.sources.fix = fail;
                setup(config, &first, cx);
            });
        });
        cx.run_until_parked();
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.fix(Check::FullScreen, cx);
            });
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, cx| {
            assert_eq!(
                wall.config.read(cx).fix_problem.as_deref(),
                Some("still running.")
            );
        });

        // Switching clients clears the old error, including one that finishes later.
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                setup(config, &second, cx);
                assert_eq!(config.fix_problem, None);
            });
        });
        cx.run_until_parked();
        wall.update(cx, |wall, cx| {
            wall.config.update(cx, |config, cx| {
                config.fix(Check::FullScreen, cx);
                setup(config, &first, cx);
            });
        });
        cx.run_until_parked();
        wall.read_with(cx, |wall, cx| {
            let config = wall.config.read(cx);
            assert_eq!(config.fix_problem, None);
            assert_eq!(
                config.report.as_ref().and_then(|r| r.file.as_deref()),
                Some(first.client_path())
            );
        });
    }

    #[gpui::test]
    fn settings_choose_the_graphics(cx: &mut TestAppContext) {
        use graphics::Graphics;

        let (wall, _, cx) = walking(cx);
        let path = std::env::temp_dir().join(format!("wall-graphics-{}.json", std::process::id()));
        wall.update(cx, |wall, _| wall.view = View::load(&path));
        cx.update(|_, cx| settings::open(cx));
        cx.run_until_parked();
        let window = settings_window(cx).unwrap();
        let mut settings = VisualTestContext::from_window(window.into(), cx);
        if cfg!(not(target_os = "linux")) {
            assert!(settings.debug_bounds("graphics-2").is_none());
            return;
        }
        click(&mut settings, "graphics-2");
        wall.read_with(cx, |wall, _| assert_eq!(wall.view.launch.graphics, Graphics::Wine));
        assert_eq!(View::load(&path).launch.graphics, Graphics::Wine);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn settings_leave_the_client_alone(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.update(|_, cx| {
            platform::init_menu(cx);
            bind_shortcuts(cx);
        });
        // The first press after losing the window has to count, even if we never heard that
        // the last was let go of.
        for deaf in [false, true] {
            if deaf {
                wall.read_with(cx, |wall, _| wall.input.stop_hearing());
            }
            for _ in 0..2 {
                if !deaf {
                    wall.read_with(cx, |wall, _| wall.input.hear_key(51, true));
                }
                cx.simulate_keystrokes("ctrl-alt-,");
                cx.run_until_parked();
                let window = settings_window(cx).expect("Settings didn't open");
                let mut settings = VisualTestContext::from_window(window.into(), cx);
                settings.update(|window, _| window.activate_window());
                settings.run_until_parked();
                log.borrow_mut().clear();
                settings.simulate_keystrokes("w ctrl-v");
                settings.simulate_keystrokes("ctrl-alt-w");
                cx.run_until_parked();
                assert!(settings_window(cx).is_none(), "{deaf}");
                assert!(log.borrow().is_empty());
                wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
                cx.update(|window, _| window.activate_window());
                cx.run_until_parked();
            }
        }
    }

    /// Nothing says when a key is let go of in another window, so the next press there
    /// would look like a repeat.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn settings_close_again_with_the_same_shortcut(cx: &mut TestAppContext) {
        let (_wall, _, cx) = walking(cx);
        cx.update(|_, cx| {
            platform::init_menu(cx);
            bind_shortcuts(cx);
        });
        for _ in 0..2 {
            cx.update(|_, cx| settings::open(cx));
            cx.run_until_parked();
            let window = settings_window(cx).unwrap();
            let mut settings = VisualTestContext::from_window(window.into(), cx);
            settings.simulate_keystrokes("ctrl-alt-w");
            cx.run_until_parked();
            assert!(settings_window(cx).is_none());
        }
    }

    /// The shortcut also plays a client from the wall, so its repeats would undo it.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn holding_the_shortcut_stays_on_the_wall(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        wall.update(cx, |wall, _| {
            wall.handle(Event::Appeared(2));
            wall.play(Some(2));
        });
        log.borrow_mut().clear();
        let mut press = |repeat| {
            // gpui only hears what isn't taken, and doesn't tell repeats from presses.
            if !wall.read_with(cx, |wall, _| wall.input.takes_command_e(repeat)) {
                cx.simulate_keystrokes("cmd-e");
            }
            cx.run_until_parked();
            wall.read_with(cx, |wall, _| wall.playing)
        };
        assert_eq!(press(false), None);
        for _ in 0..3 {
            assert_eq!(press(true), None);
        }
        // The client only hears that it's inactive.
        assert_eq!(log.take(), names(&[WM_KILLFOCUS, WM_ACTIVATE]));
        // From the wall, it plays the first client, once.
        assert_eq!(press(false), Some(1));
        assert_eq!(press(true), Some(1));
        assert_eq!(press(false), None);
    }

    /// The window that's left can get the rest of a held key's repeats.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn holding_the_shortcut_only_closes_settings(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| {
            platform::init_menu(cx);
            bind_shortcuts(cx);
        });
        wall.read_with(cx, |wall, _| wall.input.stop_hearing());
        cx.update(|_, cx| settings::open(cx));
        cx.run_until_parked();
        let window = settings_window(cx).unwrap();
        VisualTestContext::from_window(window.into(), cx).simulate_keystrokes("ctrl-alt-w");
        cx.run_until_parked();
        assert!(settings_window(cx).is_none());
        cx.simulate_keystrokes("ctrl-alt-w ctrl-alt-w");
        assert!(!asks(cx));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::default(),
        });
        cx.simulate_keystrokes("ctrl-alt-w");
        assert!(asks(cx));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn the_shortcut_works_again_after_closing_settings(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| {
            platform::init_menu(cx);
            bind_shortcuts(cx);
        });
        // We hear that this is pressed, but not that it's let go of in Settings.
        press(&wall, cx, 51, "ctrl-alt-,");
        cx.run_until_parked();
        let window = settings_window(cx).unwrap();
        VisualTestContext::from_window(window.into(), cx).simulate_keystrokes("ctrl-alt-w");
        cx.run_until_parked();
        // On Wayland, gpui makes up the repeats, so we don't hear about them.
        cx.simulate_keystrokes("ctrl-alt-w ctrl-alt-w");
        assert!(!asks(cx));
        press(&wall, cx, 17, "ctrl-alt-w");
        assert!(asks(cx));
    }

    fn launched(pid: u32, username: &str, port: &str) -> Event {
        let account = AccountKey {
            hostname: "localhost".into(),
            port: port.into(),
            username: username.into(),
        };
        Event::Launched(pid, account)
    }

    #[gpui::test]
    fn the_wall_is_sorted_by_account(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let tell = |cx: &mut VisualTestContext, events: Vec<Event>| {
            wall.update(cx, |wall, cx| {
                events.into_iter().for_each(|event| wall.handle(event));
                cx.notify();
                wall.open_clients().collect::<Vec<_>>()
            })
        };
        // In no order, and with client 1 started elsewhere.
        let first = vec![
            launched(20, "mule10", "9000"),
            launched(90, "Mule2", "9000"),
            launched(50, "zoe", "9000"),
            Event::Appeared(50),
            Event::Appeared(20),
            Event::Appeared(90),
        ];
        assert_eq!(tell(cx, first), [90, 20, 50, 1]);

        // A client isn't on the wall until its window is.
        assert_eq!(tell(cx, vec![launched(70, "ann", "9001")]), [90, 20, 50, 1]);
        assert_eq!(tell(cx, vec![Event::Appeared(70)]), [70, 90, 20, 50, 1]);
        // The same name on another server.
        let same = vec![launched(80, "ann", "9000"), Event::Appeared(80)];
        assert_eq!(tell(cx, same), [80, 70, 90, 20, 50, 1]);

        // We can see its window before we hear whose it is.
        let order = tell(cx, vec![Event::Appeared(10), Event::Appeared(5)]);
        assert_eq!(order, [80, 70, 90, 20, 50, 1, 5, 10]);
        let order = tell(cx, vec![launched(10, "bob", "9000")]);
        assert_eq!(order, [80, 70, 10, 90, 20, 50, 1, 5]);

        // Nothing else moves them.
        let state = ClientState {
            screen: Screen::World,
            ..ClientState::default()
        };
        let news = vec![
            Event::Resized(50, (800.0, 600.0)),
            Event::Focused(Some(20)),
            Event::State(5, state),
            Event::ReportsStarted(90, 1),
            Event::Appeared(1),
            Event::Frame,
        ];
        assert_eq!(tell(cx, news), order);
        assert_eq!(tell(cx, vec![Event::Gone(10)]), [80, 70, 90, 20, 50, 1, 5]);
    }

    #[gpui::test]
    fn the_client_played_stays_when_others_move(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, _| wall.handle(launched(1, "mule", "9000")));
        log.borrow_mut().clear();
        wall.update(cx, |wall, cx| {
            wall.handle(launched(7, "ann", "9000"));
            wall.handle(Event::Appeared(7));
            wall.handle(launched(3, "zoe", "9000"));
            wall.handle(Event::Appeared(3));
            assert_eq!(wall.open_clients().collect::<Vec<_>>(), [7, 1, 3]);
            assert_eq!(wall.playing, Some(1));
            assert_eq!(wall.numbered_name(1), "2  mule");
            // The next and previous ones are those beside it.
            wall.step(1);
            assert_eq!(wall.playing, Some(3));
            wall.step(1);
            assert_eq!(wall.playing, Some(7));
            wall.step(1);
            assert_eq!(wall.playing, Some(1));
            wall.play(None);
            wall.end_zoom();
            cx.notify();
        });
        cx.run_until_parked();

        // The tiles are where their numbers say, and so are the shortcuts.
        let x = |cx: &mut VisualTestContext, tile| {
            let at = cx.debug_bounds(tile).unwrap().origin;
            (at.y, at.x)
        };
        assert!(x(cx, "tile-7") < x(cx, "tile-1"));
        assert!(x(cx, "tile-1") < x(cx, "tile-3"));
        for (i, pid) in [7, 1, 3].into_iter().enumerate() {
            cx.dispatch_action(PlayClient(i));
            wall.update(cx, |wall, _| assert_eq!(wall.playing, Some(pid)));
        }
    }

    #[gpui::test]
    fn clients_are_forgotten_once_they_close(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        wall.update(cx, |wall, _| {
            let account = AccountKey {
                hostname: "localhost".into(),
                port: "9000".into(),
                username: "Ann".into(),
            };
            let status = || Event::Report(1, Report::Status(Some(Status::default())));
            // A new relay finds it again, and it's still Ann's.
            wall.handle(Event::Launched(1, account.clone()));
            wall.handle(status());
            wall.handle(Event::Disconnected { retrying: true });
            assert_eq!(wall.open_clients().count(), 0);
            wall.handle(Event::Appeared(1));
            assert_eq!(wall.name(1), "Ann");
            assert!(wall.clients[&1].status.is_some());

            // The DLL can leave a client that stays open, which keeps its chat.
            wall.handle(Event::ReportsStarted(1, 0));
            let text = "Hi".into();
            wall.handle(Event::Report(1, Report::Chat { kind: 0, text }));
            assert!(!wall.clients[&1].links.is_empty());
            wall.toggle_dll(1);
            assert!(wall.clients[&1].injecting);
            wall.handle(Event::ReportsEnded(1, 0));
            let client = &wall.clients[&1];
            assert!(client.links.is_empty() && !client.injecting && client.status.is_none());
            assert!(wall.chat.has(1));
            // An old connection can end after the next has started.
            wall.handle(Event::ReportsStarted(1, 2));
            wall.handle(Event::ReportsStarted(1, 1));
            wall.handle(Event::ReportsEnded(1, 1));
            assert!(!wall.clients[&1].links.is_empty());
            wall.handle(Event::ReportsEnded(1, 2));
            assert!(wall.clients[&1].links.is_empty());
            wall.toggle_dll(1);
            wall.handle(Event::InjectFailed(1, "no room".into()));
            assert!(!wall.clients[&1].injecting);
            assert_eq!(wall.error.as_deref(), Some("Ann: no room"));

            // Without a relay, its DLL leaving could mean that it closed, or that another
            // launcher has it now.
            wall.handle(Event::ReportsStarted(1, 0));
            wall.handle(Event::Disconnected { retrying: true });
            wall.handle(Event::Scanned);
            assert!(wall.clients.contains_key(&1));
            wall.handle(Event::ReportsEnded(1, 0));
            assert!(!wall.chat.has(1));
            wall.handle(Event::Launched(2, AccountKey::clone(&account)));
            wall.handle(Event::Appeared(1));
            wall.handle(Event::Scanned);
            assert_eq!(wall.name(1), "Ann");
            // Ejected, and closed while there was no relay.
            wall.handle(Event::Disconnected { retrying: true });
            wall.handle(Event::Scanned);
            assert!(!wall.clients.contains_key(&1));
            // This one is only starting.
            assert!(wall.clients.remove(&2).is_some());

            wall.handle(Event::Relay(RelayStatus::Connected));
            wall.handle(Event::Appeared(1));
            // Another prefix can have clients with the same PIDs.
            wall.handle(Event::Launched(1, account));
            wall.handle(Event::Disconnected { retrying: false });
            wall.handle(Event::ClientChanged);
            wall.handle(Event::ReportsEnded(1, 0));
            assert!(wall.clients.is_empty());
            wall.handle(Event::Appeared(1));
            wall.handle(Event::Relay(RelayStatus::Connected));
            // The relay and the DLL can say that it closed in either order.
            wall.handle(Event::Gone(1));
            wall.handle(status());
            wall.handle(Event::ReportsEnded(1, 0));
            assert!(wall.clients.is_empty());
            assert!(!wall.chat.has(1));
            wall.handle(Event::Appeared(1));
            wall.handle(Event::ReportsEnded(1, 0));
            assert_eq!(wall.open_clients().count(), 1);
            wall.handle(Event::Gone(1));
            assert!(wall.clients.is_empty());
        });
    }

    #[gpui::test]
    fn pages_open_from_the_title_bar(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        let watched = Watched::default();
        let sent = watched.clone();
        wall.update(cx, |wall, _| {
            wall.watch = Box::new(move |pid| sent.borrow_mut().push(pid));
            let text = "Hi".into();
            wall.handle(Event::Report(1, Report::Chat { kind: 0, text }));
        });

        // From a client, without zooming out to a tile that isn't there.
        click(cx, "vitals-tab");
        wall.read_with(cx, |wall, _| {
            assert_eq!((wall.playing, wall.page), (None, Page::Vitals));
            assert!(wall.zoom.is_none());
        });
        assert_eq!(*watched.borrow(), [None]);
        click(cx, "vitals-1");
        wall.read_with(cx, |wall, _| {
            assert_eq!(wall.playing, Some(1));
            assert!(wall.zoom.is_none());
        });

        click(cx, "chat-tab");
        assert!(cx.debug_bounds("chat-of-1").is_some());
        click(cx, "chat-of-1");
        let tell = |cx: &mut VisualTestContext, event| {
            wall.update(cx, |wall, cx| {
                wall.handle(event);
                cx.notify();
            });
            cx.run_until_parked();
        };
        // Losing the relay doesn't lose the chat.
        tell(cx, Event::Disconnected { retrying: false });
        assert!(cx.debug_bounds("chat-of-1").is_some());
        // Nor the way to see that a silent client is the one picked.
        wall.update(cx, |wall, _| wall.handle(Event::Appeared(3)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        click(cx, "chat-of-3");
        tell(cx, Event::Disconnected { retrying: false });
        assert!(cx.debug_bounds("chat-of-3").is_some());
        click(cx, "chat-of-1");
        // But a client closing does, even with no relay to say so.
        tell(cx, Event::ReportsEnded(1, 0));
        assert!(cx.debug_bounds("chat-of-1").is_none());
        wall.read_with(cx, |wall, _| assert_eq!(wall.page, Page::Chat));

        // Back to the wall first, and not straight into a client.
        wall.update(cx, |wall, _| wall.handle(Event::Appeared(2)));
        cx.dispatch_action(ShowWall);
        wall.read_with(cx, |wall, _| {
            assert_eq!((wall.playing, wall.page), (None, Page::Clients))
        });
    }

    #[gpui::test]
    fn parts_are_hidden_in_one_client_or_all(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        let showed = Rc::new(RefCell::new(Vec::new()));
        let log = showed.clone();
        let all = Shown { ui: true, world: true };
        wall.update(cx, |wall, cx| {
            wall.show_part = Box::new(move |pid, part, on| {
                anyhow::ensure!(pid != 4, "can't be reached");
                log.borrow_mut().push((pid, part, on));
                Ok(())
            });
            for pid in [1, 2, 3] {
                wall.handle(Event::Appeared(pid));
                wall.handle(Event::ReportsStarted(pid, pid as usize));
            }
            cx.notify();
        });
        cx.run_until_parked();
        // Their DLLs are too old.
        assert!(cx.debug_bounds("show-part-0").is_none());
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Report(1, Report::Shown(all)));
            wall.handle(Event::Report(2, Report::Shown(all)));
            cx.notify();
        });
        cx.run_until_parked();

        // Only the one being played.
        click(cx, "show-part-0");
        assert_eq!(showed.take(), [(1, Part::Ui, false)]);
        // All that can, on the wall. As one has it hidden, it's shown again first.
        cx.dispatch_action(ShowWall);
        cx.simulate_keystrokes(shortcut!("u"));
        assert_eq!(showed.take(), [(1, Part::Ui, true)]);
        click(cx, "show-part-0");
        assert_eq!(showed.take(), [(1, Part::Ui, false), (2, Part::Ui, false)]);
        click(cx, "show-part-1");
        assert_eq!(showed.take(), [(1, Part::World, false), (2, Part::World, false)]);

        // Only in the world is there nothing to see.
        assert!(cx.debug_bounds("draws-nothing-1").is_none());
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Report(1, Report::Status(Some(Status::default()))));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("draws-nothing-1").is_some());
        assert!(cx.debug_bounds("draws-nothing-2").is_none());

        // The switch for the world says that they differ.
        assert!(cx.debug_bounds("mixed-part-1").is_none());
        wall.update(cx, |wall, cx| {
            wall.show_part_of(2, Part::World, true);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("mixed-part-1").is_some());
        assert!(cx.debug_bounds("mixed-part-0").is_none());

        // What a client says itself counts, and nothing is known once its DLL is out.
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Report(1, Report::Shown(all)));
            assert_eq!(wall.clients[&1].shown, Some(all));
            wall.handle(Event::ReportsEnded(1, 1));
            wall.handle(Event::ReportsEnded(2, 2));
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("show-part-0").is_none());

        wall.update(cx, |wall, _| {
            wall.handle(Event::Appeared(4));
            wall.handle(Event::Report(4, Report::Shown(all)));
            wall.toggle_part(Part::Ui);
            assert_eq!(wall.clients[&4].shown, Some(all));
            assert_eq!(wall.error.as_deref(), Some("Client 4: can't be reached"));
            // It's about the last try only.
            wall.show_part = Box::new(|_, _, _| Ok(()));
            wall.toggle_part(Part::Ui);
            assert!(wall.error.is_none() && !wall.clients[&4].shown.unwrap().ui);
        });
    }

    #[gpui::test]
    fn commands_are_typed_into_the_client_picked(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        let typed = Rc::new(RefCell::new(Vec::new()));
        let lines = typed.clone();
        wall.update(cx, |wall, _| {
            wall.type_line = Box::new(move |pid, line| {
                anyhow::ensure!(!line.contains("lost"), "can't be reached");
                lines.borrow_mut().push((pid, line));
                Ok(())
            });
            wall.handle(Event::Appeared(2));
            wall.handle(Event::ReportsStarted(1, 0));
            wall.handle(Event::ReportsStarted(2, 1));
        });
        let enter_world = |cx: &mut VisualTestContext, pid| {
            wall.update(cx, |wall, cx| {
                wall.handle(Event::Report(pid, Report::Status(Some(Status::default()))));
                cx.notify();
            });
            cx.run_until_parked();
        };
        click(cx, "chat-tab");
        // There has to be a client to type into.
        assert!(cx.debug_bounds("recall-0").is_none());
        click(cx, "chat-of-2");
        click(cx, "recall-0");
        wall.read_with(cx, |wall, _| {
            let error = wall.error.as_deref().unwrap();
            assert!(error.contains("isn't in the world"), "{error}");
        });
        enter_world(cx, 2);
        click(cx, "recall-0");
        assert_eq!(*typed.borrow(), [(2, "@lifestone".to_string())]);
        wall.read_with(cx, |wall, _| assert!(wall.error.is_none()));
        typed.borrow_mut().clear();

        // Answering a tell picks who got it, from anywhere on the page.
        enter_world(cx, 1);
        click(cx, "chat-of-0");
        wall.update(cx, |wall, cx| {
            let creature = tell::tests::tell("Crier", 0x7000_0001, "Hi");
            for message in [tell::tests::tell("Bob", 0x5000_0001, "Hi"), creature] {
                wall.handle(Event::Report(1, Report::Message(message)));
            }
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "reply-1");
        cx.simulate_input("hey");
        cx.simulate_keystrokes("enter");
        assert_eq!(*typed.borrow(), [(1, "@tell Bob, hey".to_string())]);
        // The game would say this out loud. It stays, to be corrected.
        cx.simulate_input("lifestone");
        cx.simulate_keystrokes("enter");
        assert_eq!(typed.borrow().len(), 1);
        wall.read_with(cx, |wall, cx| {
            assert!(wall.error.is_some());
            assert_eq!(wall.line.read(cx).text(), "lifestone");
        });
        // So does what couldn't be sent.
        wall.update(cx, |wall, cx| wall.line.update(cx, |line, cx| line.set_text("", cx)));
        cx.simulate_input("@lost");
        cx.simulate_keystrokes("enter");
        wall.read_with(cx, |wall, cx| {
            assert_eq!(wall.error.as_deref(), Some("Client 1: can't be reached"));
            assert_eq!(wall.line.read(cx).text(), "@lost");
        });
        // It isn't for another client.
        click(cx, "chat-of-2");
        wall.read_with(cx, |wall, cx| assert_eq!(wall.line.read(cx).text(), ""));

        // Leaving gives the keys back.
        let typing = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| wall.read(cx).line.read(cx).is_focused(window))
        };
        click(cx, "chat-of-1");
        click(cx, "reply-1");
        assert!(typing(cx));
        click(cx, "vitals-tab");
        assert!(!typing(cx));
        cx.dispatch_action(ShowWall);
        wall.read_with(cx, |wall, _| assert_eq!(wall.page, Page::Clients));

        // The next character doesn't answer for this one.
        click(cx, "chat-tab");
        click(cx, "reply-1");
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Report(1, Report::Status(None)));
            cx.notify();
        });
        enter_world(cx, 1);
        assert!(cx.debug_bounds("reply-1").is_none());
        wall.read_with(cx, |wall, cx| assert_eq!(wall.line.read(cx).text(), ""));
    }

    #[gpui::test]
    fn losing_touch_for_a_moment_keeps_what_is_typed(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        let in_world = || Event::Report(1, Report::Status(Some(Status::default())));
        wall.update(cx, |wall, _| {
            wall.handle(Event::ReportsStarted(1, 0));
            wall.handle(in_world());
            let message = tell::tests::tell("Bob", 0x5000_0001, "Hi");
            wall.handle(Event::Report(1, Report::Message(message)));
        });
        click(cx, "chat-tab");
        click(cx, "chat-of-1");
        click(cx, "reply-1");
        cx.simulate_input("hey");
        let handle = |cx: &mut VisualTestContext, events: Vec<Event>| {
            wall.update(cx, |wall, cx| {
                events.into_iter().for_each(|event| wall.handle(event));
                cx.notify();
            });
            cx.run_until_parked();
        };
        let text = |cx: &mut VisualTestContext| {
            wall.read_with(cx, |wall, cx| wall.line.read(cx).text().to_string())
        };
        // The relay says who's in the world too.
        let playing = |selected| {
            let screen = Screen::World;
            Event::State(1, ClientState { screen, selected, ..Default::default() })
        };
        handle(cx, vec![playing(Some(7))]);
        // As when a line can't be sent.
        handle(cx, vec![Event::ReportsEnded(1, 0)]);
        assert_eq!(text(cx), "@tell Bob, hey");
        handle(cx, vec![Event::ReportsStarted(1, 1), in_world()]);
        assert_eq!(text(cx), "@tell Bob, hey");
        assert!(cx.debug_bounds("reply-1").is_some());

        handle(cx, vec![Event::ReportsEnded(1, 1), playing(Some(7))]);
        assert_eq!(text(cx), "@tell Bob, hey");
        // Another character shouldn't answer for this one.
        handle(cx, vec![Event::State(1, ClientState::default())]);
        assert_eq!(text(cx), "");
        assert!(cx.debug_bounds("reply-1").is_none());

        // It can be behind the DLL, but what's new stays.
        cx.simulate_input("@loc");
        let message = tell::tests::tell("Ann", 0x5000_0002, "Hi");
        let told = Event::Report(1, Report::Message(message));
        handle(cx, vec![Event::ReportsStarted(1, 2), told, in_world(), playing(Some(8))]);
        assert_eq!(text(cx), "@loc");
        assert!(cx.debug_bounds("reply-1").is_some());
        // Without the relay, the DLL still says if the character leaves.
        let down = || Event::Disconnected { retrying: true };
        let up = |selected| vec![Event::Appeared(1), playing(Some(selected)), Event::Scanned];
        handle(cx, vec![down()]);
        handle(cx, up(9));
        assert_eq!(text(cx), "@loc");
        assert!(cx.debug_bounds("reply-1").is_some());
        // Without either, nothing does.
        handle(cx, vec![Event::ReportsEnded(1, 2)]);
        assert_eq!(text(cx), "@loc");
        handle(cx, vec![down()]);
        assert_eq!(text(cx), "");
        // Nor if the relay can't see who it is.
        cx.simulate_input("@age");
        handle(cx, vec![Event::Appeared(1), Event::ReportsStarted(1, 3), in_world()]);
        assert_eq!(text(cx), "@age");
        handle(cx, vec![Event::ReportsEnded(1, 3)]);
        assert_eq!(text(cx), "");
    }

    #[gpui::test]
    fn vitals_fit_in_narrow_windows(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        wall.update(cx, |wall, _| {
            let vital = libalembic::link::Vital { now: 100, max: 100 };
            let status = Status {
                health: vital,
                stamina: vital,
                mana: vital,
                place: None,
                position: None,
            };
            wall.handle(Event::Report(1, Report::Status(Some(status))));
        });
        click(cx, "vitals-tab");
        assert!(cx.debug_bounds("dll-of-1").is_none());
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Relay(RelayStatus::Connected));
            cx.notify();
        });
        cx.run_until_parked();
        // The button doesn't play the client, as the rest of the row does.
        click(cx, "dll-of-1");
        wall.read_with(cx, |wall, _| {
            assert!(wall.clients[&1].injecting);
            assert_eq!(wall.playing, None);
        });
        for (width, wrapped) in [(1200.0, false), (700.0, true)] {
            cx.simulate_resize(size(px(width), px(600.0)));
            cx.run_until_parked();
            let row = cx.debug_bounds("vitals-1").unwrap();
            let bars = cx.debug_bounds("vital-bars-1").unwrap();
            assert!(row.right() <= px(width));
            assert!(bars.right() <= row.right() && bars.bottom() <= row.bottom());
            assert_eq!(bars.left() < row.left() + px(100.0), wrapped, "{width}");
        }
    }

    #[gpui::test]
    fn the_map_follows_characters_into_dungeons(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        decorate(cx);
        let tell = |cx: &mut VisualTestContext, pid: u32, client: u32| {
            wall.update(cx, |wall, cx| {
                let mut status = Status::default();
                demo::places::put(&mut status, client * 40, (0.0, 0.0), 0.0);
                wall.handle(Event::Report(pid, Report::Status(Some(status))));
                cx.notify();
            });
            // The files, the rooms and the picture come one after another.
            cx.run_until_parked();
        };
        wall.update(cx, |wall, _| wall.handle(Event::Appeared(2)));
        tell(cx, 1, 1);
        tell(cx, 2, 3);
        click(cx, "map-tab");
        assert!(cx.debug_bounds("marker-1").is_some());
        assert!(cx.debug_bounds("marker-2").is_none());

        click(cx, "on-map-2");
        assert!(cx.debug_bounds("marker-1").is_none());
        assert!(cx.debug_bounds("marker-2").is_some());
        assert!(cx.debug_bounds("map-level-1").is_some());
        // Following one onto the land, in the middle of the map.
        tell(cx, 2, 2);
        assert!(cx.debug_bounds("map-level-1").is_none());
        let (map, marker) = ("map", "marker-2");
        let middle = |cx: &mut VisualTestContext, id| cx.debug_bounds(id).unwrap().center();
        let apart = middle(cx, map) - middle(cx, marker);
        assert!(apart.x.abs() < px(1.0) && apart.y.abs() < px(1.0), "{apart:?}");
        // Dragging leaves it behind, and closer clients share a label's place.
        let from = middle(cx, map) + gpui::point(px(100.0), px(100.0));
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::default());
        let to = from + gpui::point(px(50.0), px(0.0));
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        let moved = middle(cx, marker) - middle(cx, map);
        assert!((moved.x - px(50.0)).abs() < px(1.0), "{moved:?}");
        click(cx, "map-reset-0");
        // Also by its arrow, which isn't a click.
        let from = middle(cx, marker);
        let to = from + gpui::point(px(50.0), px(0.0));
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
        assert_eq!(middle(cx, marker), to);
        click(cx, "map-reset-0");

        // In a portal, the map stays where it was.
        let view = |cx: &mut VisualTestContext| {
            wall.read_with(cx, |wall, _| format!("{:?}", wall.map_camera()))
        };
        let portal = |cx: &mut VisualTestContext, pid| {
            wall.update(cx, |wall, cx| {
                let report = Report::Status(Some(Status::default()));
                wall.handle(Event::Report(pid, report));
                cx.notify();
            });
            cx.run_until_parked();
        };
        let before = view(cx);
        portal(cx, 2);
        assert!(cx.debug_bounds(marker).is_none());
        assert_eq!(view(cx), before);
        // Also in a dungeon, but not for someone else.
        tell(cx, 2, 4);
        let before = view(cx);
        portal(cx, 2);
        assert_eq!(view(cx), before);
        assert!(cx.debug_bounds("map-level-1").is_some());
        portal(cx, 1);
        click(cx, "on-map-1");
        assert!(cx.debug_bounds("map-level-1").is_none());

        // Resetting also goes back to the character's level.
        tell(cx, 2, 4);
        click(cx, "on-map-2");
        assert!(cx.debug_bounds("map-reset-0").is_none());
        click(cx, "map-level-0");
        click(cx, "map-reset-0");
        assert!(cx.debug_bounds("map-reset-0").is_none());

        // All of a tall dungeon's levels can be reached.
        wall.update(cx, |wall, cx| {
            let mut status = Status::default();
            demo::places::put_in_tower(&mut status);
            wall.handle(Event::Report(2, Report::Status(Some(status))));
            cx.notify();
        });
        cx.run_until_parked();
        let levels = cx.debug_bounds("map-levels").unwrap();
        let zoom = cx.debug_bounds("map-zoom-0").unwrap();
        assert!(levels.bottom() < zoom.top(), "{levels:?} {zoom:?}");
        let before = view(cx);
        cx.simulate_event(gpui::ScrollEvent {
            position: levels.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-5000.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(view(cx), before);
        let lowest = cx.debug_bounds("map-level-0").unwrap();
        assert!(levels.contains(&lowest.center()), "{levels:?} {lowest:?}");

        // Inside, DLLs from before positions say nothing, so there's nothing to follow.
        let old = |cx: &mut VisualTestContext, place| {
            wall.update(cx, |wall, cx| {
                let status = Status { place, ..Status::default() };
                wall.handle(Event::Report(2, Report::Status(Some(status))));
                cx.notify();
            });
            cx.run_until_parked();
        };
        click(cx, "on-map-0");
        let whole = view(cx);
        old(cx, Some(libalembic::link::Place { north: 10.0, east: 10.0 }));
        click(cx, "on-map-2");
        assert_ne!(view(cx), whole);
        // Its view stays while it connects again, but not when it goes inside.
        click(cx, "map-zoom-1");
        let before = view(cx);
        let handle = |cx: &mut VisualTestContext, event| {
            wall.update(cx, |wall, cx| {
                wall.handle(event);
                cx.notify();
            });
            cx.run_until_parked();
        };
        let world = |screen| Event::State(2, ClientState { screen, ..Default::default() });
        handle(cx, world(Screen::World));
        handle(cx, Event::ReportsStarted(2, 9));
        handle(cx, Event::ReportsEnded(2, 9));
        assert_eq!(view(cx), before);
        old(cx, None);
        assert_eq!(view(cx), whole);

        // It can go elsewhere while another page is open.
        tell(cx, 2, 4);
        assert!(cx.debug_bounds("map-level-1").is_some());
        click(cx, "vitals-tab");
        tell(cx, 2, 2);
        portal(cx, 2);
        click(cx, "map-tab");
        assert!(cx.debug_bounds("map-level-1").is_none());
        assert_ne!(view(cx), whole);

        // The DLL can lose touch for a moment, unlike when the character leaves.
        tell(cx, 2, 4);
        click(cx, "map-level-0");
        click(cx, "map-zoom-1");
        let before = view(cx);
        handle(cx, Event::ReportsStarted(2, 1));
        handle(cx, Event::ReportsEnded(2, 1));
        assert_eq!(view(cx), before);
        handle(cx, Event::ReportsStarted(2, 2));
        assert_eq!(view(cx), before);
        tell(cx, 2, 4);
        assert_eq!(view(cx), before);
        assert!(cx.debug_bounds("map-reset-0").is_some());
        tell(cx, 2, 2);
        click(cx, "map-zoom-1");
        handle(cx, Event::Report(2, Report::Status(None)));
        assert_eq!(view(cx), whole);

        // Without the DLL, the relay says that.
        tell(cx, 2, 4);
        assert_ne!(view(cx), whole);
        handle(cx, Event::ReportsEnded(2, 2));
        assert_ne!(view(cx), whole);
        handle(cx, world(Screen::default()));
        assert_eq!(view(cx), whole);

        // Dragging keeps the scale, also once there's nobody to follow.
        tell(cx, 2, 2);
        let from = middle(cx, map);
        let to = from + gpui::point(px(50.0), px(0.0));
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        let before = view(cx);
        handle(cx, Event::Report(2, Report::Status(None)));
        assert_eq!(view(cx), before);
        click(cx, "map-reset-0");
        assert_eq!(view(cx), whole);

        // A drag ends wherever the button is let go.
        let row = middle(cx, "on-map-1");
        let inside = middle(cx, map);
        cx.simulate_mouse_down(inside, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(row, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_down(row, gpui::MouseButton::Left, Modifiers::default());
        let to = inside + gpui::point(px(90.0), px(0.0));
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(view(cx), whole);

        // Another client can get the PID of one that's gone.
        tell(cx, 2, 2);
        wall.update(cx, |wall, _| {
            wall.handle(Event::Gone(2));
            wall.handle(Event::Appeared(2));
        });
        tell(cx, 2, 2);
        assert_eq!(view(cx), whole);

        click(cx, "on-map-2");
        click(cx, marker);
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(2)));
    }

    #[gpui::test]
    fn fullscreen_has_no_title_bar(cx: &mut TestAppContext) {
        let (_wall, _, cx) = walking(cx);
        decorate(cx);
        cx.update(|window, _| {
            window.toggle_fullscreen();
            window.refresh();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("title-bar").is_none());
        // It moves to the status bar.
        assert!(cx.debug_bounds("expose").is_some());
    }

    /// Press a key, or let it repeat on X11, where every repeat has the modifiers held now.
    #[cfg(target_os = "linux")]
    fn press(wall: &Entity<Wall>, cx: &mut VisualTestContext, code: u32, keystrokes: &str) {
        for (i, keystroke) in keystrokes.split(' ').enumerate() {
            wall.read_with(cx, |wall, _| match i {
                0 => wall.input.hear_key(code, true),
                _ => wall.input.hear_repeat(code),
            });
            cx.simulate_keystrokes(keystroke);
        }
    }

    #[cfg(target_os = "linux")]
    fn let_go(wall: &Entity<Wall>, cx: &mut VisualTestContext, code: u32) {
        wall.read_with(cx, |wall, _| wall.input.hear_key(code, false));
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::default(),
        });
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn keys_let_go_of_during_setup_can_be_pressed_again(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        press(&wall, cx, 18, "e");
        wall.update_in(cx, |wall, window, cx| wall.open_setup(window, cx));
        cx.run_until_parked();
        let_go(&wall, cx, 18);
        wall.update_in(cx, |wall, window, cx| {
            wall.setup = None;
            wall.focus.focus(window, cx);
            wall.play(Some(1));
            cx.notify();
        });
        cx.run_until_parked();
        log.borrow_mut().clear();
        press(&wall, cx, 18, "e");
        assert_eq!(
            *log.borrow(),
            [WM_KEYDOWN, WM_CHAR].map(|id| format!("{id:#x}"))
        );
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn keys_go_to_the_client_and_shortcuts_do_not(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        press(&wall, cx, 30, "a");
        let sent = std::mem::take(&mut *log.borrow_mut());
        assert_eq!(
            sent[..2],
            [WM_KEYDOWN, WM_CHAR].map(|id| format!("{id:#x}"))
        );
        press(&wall, cx, 18, "ctrl-alt-e");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
        assert!(!log.borrow().contains(&format!("{WM_CHAR:#x}")));
        cx.simulate_keystrokes("ctrl-alt-1");
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn holding_a_shortcut_runs_it_once(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        let playing = |cx: &mut VisualTestContext| wall.read_with(cx, |wall, _| wall.playing);
        press(&wall, cx, 18, "ctrl-alt-e ctrl-alt-e ctrl-alt-e ctrl-alt-e");
        assert_eq!(playing(cx), None);
        let_go(&wall, cx, 18);
        press(&wall, cx, 18, "ctrl-alt-e");
        assert_eq!(playing(cx), Some(1));
    }

    #[gpui::test]
    fn keeps_saying_that_clients_cannot_be_shown(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        wall.update(cx, |wall, _| {
            wall.handle(Event::CantShow("no GPU".into()));
            wall.handle(Event::Failed("no room".into()));
            assert_eq!(wall.shown_error().as_deref(), Some("no room"));
            // As launching another client does.
            wall.error = None;
            assert_eq!(wall.shown_error().as_deref(), Some("no GPU"));
        });
    }

    #[cfg(target_os = "windows")]
    #[gpui::test]
    fn alt_gr_types_in_the_client(cx: &mut TestAppContext) {
        use ::windows::Win32::UI::Input::KeyboardAndMouse::{
            SetKeyboardState, VK_CONTROL, VK_LMENU, VK_MENU, VK_RMENU,
        };
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        // Returns whether Windows gets to say what it types.
        let press = |cx: &mut VisualTestContext, alt, key: &'static str, types: Option<&str>| {
            let mut keys = [0; 256];
            for key in [VK_CONTROL, VK_MENU, alt] {
                keys[usize::from(key.0)] = 0x80;
            }
            // Only for this thread.
            unsafe { SetKeyboardState(&keys) }.unwrap();
            let mut keystroke = gpui::Keystroke::parse(key).unwrap();
            keystroke.key_char = types.map(Into::into);
            let event = gpui::KeyDownEvent {
                keystroke,
                is_held: false,
                prefer_character_input: types.is_some(),
            };
            cx.update(|window, cx| {
                window
                    .dispatch_event(gpui::PlatformInput::KeyDown(event), cx)
                    .propagate
            })
        };
        let playing = |cx: &mut VisualTestContext| wall.read_with(cx, |wall, _| wall.playing);
        for _ in 0..2 {
            assert!(press(cx, VK_RMENU, "ctrl-alt-e", Some("€")));
            assert_eq!(playing(cx), Some(1));
        }
        // The same keys, but with the left Alt.
        assert!(!press(cx, VK_LMENU, "ctrl-alt-e", Some("€")));
        assert_eq!(playing(cx), None);
        // The right one types nothing on a US keyboard.
        assert!(!press(cx, VK_RMENU, "ctrl-alt-1", None));
        assert_eq!(playing(cx), Some(1));
    }

    /// gpui is all there is if the desktop won't say which keys are pressed.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn shortcuts_work_without_hearing_about_keys(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        wall.read_with(cx, |wall, _| {
            wall.input.stop_hearing();
            assert!(wall.shown_error().is_some());
        });
        for playing in [None, Some(1), None] {
            // The second is a repeat.
            cx.simulate_keystrokes("ctrl-alt-e ctrl-alt-e");
            wall.read_with(cx, |wall, _| assert_eq!(wall.playing, playing));
            cx.simulate_event(gpui::KeyUpEvent {
                keystroke: gpui::Keystroke::default(),
            });
        }
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn walking_into_a_shortcut_does_not_close_the_client(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        let close = format!("{WM_CLOSE:#x}");
        press(&wall, cx, 17, "w w ctrl-alt-w ctrl-alt-w");
        assert!(!asks(cx));
        let_go(&wall, cx, 17);
        press(&wall, cx, 17, "ctrl-alt-w");
        assert!(asks(cx));
        assert!(!log.borrow().contains(&close));
    }

    fn asks(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.debug_bounds("close-prompt").is_some()
    }

    /// Ask about client 1 in `walking`, as the shortcut does.
    fn ask(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.dispatch_action(CloseClient);
        assert!(asks(cx));
    }

    fn names(ids: &[u32]) -> Vec<String> {
        ids.iter().map(|id| format!("{id:#x}")).collect()
    }

    #[gpui::test]
    fn settings_wait_for_an_answer(cx: &mut TestAppContext) {
        let (_, _, cx) = walking(cx);
        cx.update(|_, cx| {
            platform::init_menu(cx);
            bind_shortcuts(cx);
        });
        let windows = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|_, cx| cx.windows().len())
        };
        ask(cx);
        cx.simulate_keystrokes(shortcut!(","));
        assert_eq!(windows(cx), 1);
        cx.dispatch_action(OpenSettings);
        assert_eq!(windows(cx), 1);
        if cfg!(target_os = "linux") {
            click(cx, "settings");
            assert_eq!(windows(cx), 1);
            // Our own title bar isn't under the prompt.
            decorate(cx);
            click(cx, "settings");
            assert_eq!(windows(cx), 1);
        }
        click(cx, "cancel-close");
        // It was held until now.
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::default(),
        });
        cx.simulate_keystrokes(shortcut!(","));
        assert_eq!(windows(cx), 2);
    }

    #[gpui::test]
    fn closing_a_client_asks_first(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        ask(cx);
        // It lets go of W, but stays active.
        assert_eq!(*log.borrow(), names(&[WM_KEYUP]));
        log.borrow_mut().clear();
        // Another doesn't stack, and other shortcuts wait.
        cx.dispatch_action(CloseClient);
        cx.dispatch_action(ShowWall);
        assert!(asks(cx));
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));

        click(cx, "cancel-close");
        assert!(!asks(cx));
        assert!(!log.borrow().contains(&format!("{WM_CLOSE:#x}")));

        ask(cx);
        log.borrow_mut().clear();
        click(cx, "confirm-close");
        assert!(!asks(cx));
        assert_eq!(*log.borrow(), names(&[WM_CLOSE]));
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
    }

    #[gpui::test]
    fn keys_answer_whether_to_close(cx: &mut TestAppContext) {
        // Return cancels, unless Close Client was chosen.
        for (keys, closes) in [
            ("escape", false),
            ("enter", false),
            ("space", false),
            ("tab escape", false),
            ("tab enter", true),
            ("right space", true),
            ("tab left enter", false),
        ] {
            let (wall, log, cx) = walking(cx);
            ask(cx);
            log.borrow_mut().clear();
            cx.simulate_keystrokes("a ctrl-enter 1");
            assert!(asks(cx), "{keys}");
            cx.simulate_keystrokes(keys);
            assert!(!asks(cx), "{keys}");
            let expected = if closes { names(&[WM_CLOSE]) } else { vec![] };
            assert_eq!(*log.borrow(), expected, "{keys}");
            wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
        }
    }

    #[gpui::test]
    fn asking_ends_with_the_client(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        let handle = |cx: &mut VisualTestContext, events: Vec<Event>| {
            wall.update(cx, |wall, cx| {
                for event in events {
                    wall.handle(event);
                }
                cx.notify();
            });
        };
        let endings: [fn() -> Event; 3] = [
            || Event::Gone(1),
            || Event::Disconnected { retrying: true },
            || Event::ClientChanged,
        ];
        for end in endings {
            // Not for another one.
            handle(cx, vec![Event::Appeared(2), Event::Gone(2)]);
            assert!(!asks(cx));
            wall.update(cx, |wall, cx| {
                wall.play(Some(1));
                cx.notify();
            });
            ask(cx);
            handle(cx, vec![Event::Appeared(2), Event::Gone(2)]);
            assert!(asks(cx));
            // Another client can get the same PID before we draw.
            handle(cx, vec![end(), Event::Appeared(1)]);
            assert!(!asks(cx));
        }
        assert!(!log.borrow().contains(&format!("{WM_CLOSE:#x}")));
    }

    #[gpui::test]
    fn asking_says_who_is_in_the_world(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let text = |wall: &Wall| wall.closing_text(1);
        wall.update(cx, |wall, _| {
            let of = |question: &str, detail: &str| (question.to_string(), detail.to_string());
            assert_eq!(text(wall), of("Close Client 1?", "A character may be in the world."));
            wall.handle(Event::Report(1, Report::Status(Some(Status::default()))));
            assert_eq!(text(wall), of("Close Client 1?", "Its character is in the world."));
            wall.handle(Event::Report(1, Report::Status(None)));
            let key = AccountKey::new(&wall.servers[0], &wall.accounts[0]);
            wall.handle(Event::Launched(1, key));
            let mut state = ClientState {
                characters: vec![libalembic::characters::Character {
                    id: 5,
                    name: "Bob".into(),
                    deleting: false,
                }],
                selected: Some(5),
                ..Default::default()
            };
            wall.handle(Event::State(1, state.clone()));
            assert_eq!(text(wall), of("Close Fake 1?", "Bob may be in the world."));
            state.screen = Screen::Login;
            wall.handle(Event::State(1, state.clone()));
            assert_eq!(text(wall), of("Close Fake 1?", "Bob isn't in the world."));
            state.screen = Screen::World;
            wall.handle(Event::State(1, state));
            assert_eq!(text(wall), of("Close Fake 1?", "Bob is in the world."));
        });
    }

    #[gpui::test]
    fn asking_stops_mouse_look(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let looks = |cx: &mut VisualTestContext| wall.read_with(cx, |wall, _| wall.input.looks());
        wall.update(cx, |wall, _| {
            wall.handle(Event::Report(1, Report::MouseLook(true)));
        });
        assert!(looks(cx));
        ask(cx);
        assert!(!looks(cx));
        wall.update(cx, |wall, _| wall.look());
        assert!(!looks(cx));
        click(cx, "cancel-close");
        assert!(looks(cx));
    }

    fn quits(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.debug_bounds("quit-prompt").is_some()
    }

    /// Ask whether to quit in `walking`, where client 1 is connected.
    fn ask_quit(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.dispatch_action(settings::CloseWindow);
        assert!(quits(cx));
    }

    #[gpui::test]
    fn closing_the_window_asks_when_clients_are_connected(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        assert!(!cx.simulate_close());
        assert!(quits(cx));
        wall.read_with(cx, |wall, _| {
            assert_eq!(
                wall.quitting_text(),
                (
                    "Quit Alembic?".into(),
                    "1 client is still connected.".into()
                )
            );
        });
        click(cx, "cancel-quit");
        assert!(!quits(cx));

        // Once no clients are left, closing the window is allowed.
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Gone(1));
            cx.notify();
        });
        cx.run_until_parked();
        log.borrow_mut().clear();
        assert!(cx.simulate_close());
        assert!(!quits(cx));
    }

    #[gpui::test]
    fn quitting_asks_first_and_can_leave_clients_running(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        ask_quit(cx);
        wall.read_with(cx, |wall, _| {
            assert_eq!(
                wall.quitting_text(),
                (
                    "Quit Alembic?".into(),
                    "1 client is still connected.".into()
                )
            );
        });
        // It lets go of W, but stays active.
        assert_eq!(*log.borrow(), names(&[WM_KEYUP]));
        log.borrow_mut().clear();
        // Other shortcuts wait, and another question doesn't stack.
        cx.dispatch_action(CloseClient);
        cx.dispatch_action(ShowWall);
        cx.dispatch_action(OpenSettings);
        assert!(quits(cx));
        assert!(cx.debug_bounds("close-prompt").is_none());
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));

        click(cx, "quit-now");
        assert!(!quits(cx));
        assert!(!log.borrow().contains(&format!("{WM_CLOSE:#x}")));
    }

    #[gpui::test]
    fn quitting_can_close_all_clients(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Appeared(2));
            wall.handle(Event::Appeared(3));
            cx.notify();
        });
        ask_quit(cx);
        wall.read_with(cx, |wall, _| {
            assert_eq!(wall.quitting_text().1, "3 clients are still connected.");
        });
        log.borrow_mut().clear();
        click(cx, "close-all-clients");
        assert!(!quits(cx));
        assert_eq!(*log.borrow(), names(&[WM_CLOSE, WM_CLOSE, WM_CLOSE]));
    }

    #[gpui::test]
    fn keys_answer_whether_to_quit(cx: &mut TestAppContext) {
        // Return cancels unless another choice is highlighted.
        for (keys, closes) in [
            ("escape", false),
            ("enter", false),
            ("space", false),
            ("tab escape", false),
            ("tab enter", false),
            ("tab tab enter", true),
            ("right right space", true),
            ("tab left enter", false),
            ("left enter", true),
        ] {
            let (wall, log, cx) = walking(cx);
            ask_quit(cx);
            log.borrow_mut().clear();
            // On Linux, releasing a key is what tells the next press from a repeat.
            let type_keys = |cx: &mut VisualTestContext, keys: &str| {
                for key in keys.split(' ') {
                    cx.simulate_keystrokes(key);
                    cx.simulate_event(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::default(),
                    });
                }
            };
            type_keys(cx, "a ctrl-enter 1");
            assert!(quits(cx), "{keys}");
            type_keys(cx, keys);
            assert!(!quits(cx), "{keys}");
            let expected = if closes { names(&[WM_CLOSE]) } else { vec![] };
            assert_eq!(*log.borrow(), expected, "{keys}");
            wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
        }
    }

    #[gpui::test]
    fn quitting_stops_asking_when_the_clients_go(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let ended: [fn() -> Event; 2] = [
            || Event::Gone(2),
            || Event::ClientChanged,
        ];
        for end in ended {
            ask_quit(cx);
            wall.update(cx, |wall, cx| {
                wall.handle(Event::Appeared(2));
                wall.handle(Event::Gone(1));
                cx.notify();
            });
            assert!(quits(cx));
            wall.update(cx, |wall, cx| {
                wall.handle(end());
                wall.handle(Event::Appeared(1));
                cx.notify();
            });
            assert!(!quits(cx));
        }
    }

    #[gpui::test]
    fn the_title_bar_close_button_asks_when_clients_are_connected(cx: &mut TestAppContext) {
        let (_wall, _, cx) = walking(cx);
        decorate(cx);
        click(cx, "close");
        assert!(quits(cx));
        click(cx, "cancel-quit");
        assert!(!quits(cx));
    }

    /// Holding the shortcut, or what answers, does nothing more in either.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn held_keys_do_not_answer_or_reach_the_client(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        cx.update(|_, cx| bind_shortcuts(cx));
        press(&wall, cx, 28, "enter");
        press(&wall, cx, 17, "ctrl-alt-w ctrl-alt-w w");
        assert!(asks(cx));
        let_go(&wall, cx, 17);
        log.borrow_mut().clear();
        // Tab moves once, and Return closes once.
        press(&wall, cx, 15, "tab tab tab");
        let_go(&wall, cx, 15);
        press(&wall, cx, 28, "enter enter enter");
        let_go(&wall, cx, 28);
        assert_eq!(*log.borrow(), names(&[WM_CLOSE]));

        press(&wall, cx, 17, "ctrl-alt-w");
        let_go(&wall, cx, 17);
        log.borrow_mut().clear();
        press(&wall, cx, 1, "escape escape escape");
        let_go(&wall, cx, 1);
        assert!(!asks(cx) && log.borrow().is_empty());
        // From here on, it's the client's again.
        press(&wall, cx, 1, "escape");
        let_go(&wall, cx, 1);
        assert_eq!(*log.borrow(), names(&[WM_KEYDOWN, WM_CHAR, WM_KEYUP]));

        // Even if the desktop doesn't say which keys are pressed.
        wall.read_with(cx, |wall, _| wall.input.stop_hearing());
        ask(cx);
        log.borrow_mut().clear();
        cx.simulate_keystrokes("escape escape escape");
        assert!(!asks(cx) && log.borrow().is_empty());
    }

    /// Press a button in the window, as part of a click or of a double click.
    #[cfg(target_os = "linux")]
    fn click_again(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>, click_count: usize) {
        cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            click_count,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            click_count,
            ..Default::default()
        });
        cx.run_until_parked();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn double_clicking_an_answer_does_nothing_more(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, _| wall.zoom = None);
        let button = format!("{WM_LBUTTONDOWN:#x}");
        ask(cx);
        let at = cx.debug_bounds("cancel-close").unwrap().center();
        click_again(cx, at, 1);
        click_again(cx, at, 2);
        assert!(!asks(cx) && !log.borrow().contains(&button));
        // Another double click is the client's.
        click_again(cx, at, 1);
        click_again(cx, at, 2);
        assert_eq!(log.borrow().iter().filter(|id| **id == button).count(), 2);

        // Nor does it play a client on the wall.
        wall.update(cx, |wall, cx| {
            wall.show(Page::Clients);
            wall.end_zoom();
            wall.ask_to_close(1, cx);
        });
        assert!(asks(cx));
        // The tile isn't behind the button, but it could be.
        let at = cx.debug_bounds("cancel-close").unwrap().center();
        click_again(cx, at, 1);
        let tile = cx.debug_bounds("tile-1").unwrap().center();
        click_again(cx, tile, 2);
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, None));
        click_again(cx, tile, 1);
        wall.read_with(cx, |wall, _| assert_eq!(wall.playing, Some(1)));
    }

    /// The client is all around the question.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn the_mouse_does_not_reach_the_client_while_asking(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, cx| {
            wall.zoom = None;
            cx.notify();
        });
        ask(cx);
        log.borrow_mut().clear();
        let beside = cx.debug_bounds("close-prompt").unwrap().origin - gpui::point(px(9.0), px(9.0));
        cx.simulate_mouse_move(beside, None, Modifiers::default());
        cx.simulate_click(beside, Modifiers::default());
        assert!(asks(cx));
        click(cx, "cancel-close");
        assert!(!asks(cx) && log.borrow().is_empty());
        cx.simulate_click(beside, Modifiers::default());
        assert_eq!(*log.borrow(), names(&[WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP]));
    }

    #[gpui::test]
    fn title_bar_closes_the_window(cx: &mut TestAppContext) {
        let (wall, log, cx) = walking(cx);
        wall.update(cx, |wall, cx| {
            wall.handle(Event::Gone(1));
            cx.notify();
        });
        drop(wall);
        decorate(cx);
        click(cx, "close");
        assert_let_go(&log);
    }

    /// Clicks in the client would be off by the height of the title bar otherwise.
    #[gpui::test]
    fn input_goes_where_the_client_is_drawn(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        for decorated in [false, true] {
            if decorated {
                decorate(cx);
            }
            // Cut the zoom short.
            wall.update(cx, |wall, cx| {
                wall.zoom = None;
                cx.notify();
            });
            cx.run_until_parked();
            let drawn = cx.debug_bounds("played").unwrap();
            let viewport = wall.read_with(cx, |wall, _| wall.input.viewport());
            let close = |a: gpui::Pixels, b: f64| (f64::from(a) - b).abs() < 1.0;
            assert!(close(drawn.origin.x, viewport.x), "{decorated}");
            assert!(close(drawn.origin.y, viewport.y), "{decorated}");
            assert!(close(drawn.size.width, viewport.width), "{decorated}");
            assert!(close(drawn.size.height, viewport.height), "{decorated}");
        }
    }

    #[gpui::test]
    fn the_mouse_uses_the_pixels_of_the_client(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let mut after = |event: Option<Event>| {
            wall.update(cx, |wall, cx| {
                wall.zoom = None;
                event.into_iter().for_each(|event| wall.handle(event));
                cx.notify();
            });
            cx.run_until_parked();
            let viewport = wall.read_with(cx, |wall, _| wall.input.viewport());
            ((viewport.width, viewport.height), viewport.client)
        };
        // Older versions of cork don't say, so it's the size of the window.
        let (drawn, client) = after(None);
        assert_eq!(client, (800.0, 600.0));

        // Neither another client's size nor being enlarged changes where it's drawn.
        assert_eq!(after(Some(Event::Resized(2, (640.0, 480.0)))), (drawn, client));
        assert_eq!(after(Some(Event::Resized(1, (400.0, 300.0)))), (drawn, (400.0, 300.0)));
        assert_eq!(after(Some(Event::Resized(1, (512.0, 384.0)))), (drawn, (512.0, 384.0)));

        // This may be another client, from a relay that doesn't say.
        assert_eq!(after(Some(Event::Appeared(1))), (drawn, client));
    }

    #[test]
    fn parses_demos() {
        let parse = |args: &[&str]| parse_args(args.iter().map(|arg| arg.to_string()));
        assert_eq!(parse(&[]).unwrap(), None);
        let demo = |count, setup| Some(Mode::Demo(Demo { count, setup }));
        assert_eq!(parse(&["--demo"]).unwrap(), demo(6, false));
        assert_eq!(parse(&["--demo", "12"]).unwrap(), demo(12, false));
        assert_eq!(parse(&["--demo", "setup"]).unwrap(), demo(6, true));
        assert!(parse(&["--demo", "many"]).is_err());
        assert!(parse(&["--real"]).is_err());
        assert_eq!(
            parse(&["--demo-clients", "2", "/tmp/demo.exe"]).unwrap(),
            Some(Mode::DemoClients(DemoClients {
                count: 2,
                exe: PathBuf::from("/tmp/demo.exe"),
            }))
        );
        assert!(parse(&["--demo-clients", "2"]).is_err());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn demo_clients_keep_fake_settings_and_use_real_wine() {
        use libalembic::client_config::{LaunchCommand, WineClientConfig};

        let real = ClientConfigType::Wine(WineClientConfig {
            name: "Wine: Real".into(),
            client_path: r"C:\AC\acclient.exe".into(),
            launch_command: LaunchCommand::new("/real/wine64")
                .arg("--real")
                .env("WINEPREFIX", "/real/prefix"),
            dlls: vec![],
            selected_dll: None,
        });
        let config = demo::config_with(true, Some(&real));
        assert!(config.settings.servers.iter().all(|server| server.hostname == "fake"));
        assert_eq!(config.settings.accounts[0].username, "Fake 1");
        let Some(ClientConfigType::Wine(client)) = config.settings.get_selected_client() else {
            panic!("no demo client");
        };
        assert_eq!(client.name, "Wine: /fake/ac");
        assert_eq!(client.launch_command.program, PathBuf::from("/real/wine64"));
        assert_eq!(client.launch_command.args, ["--real"]);
        assert_eq!(
            client.launch_command.env.get("WINEPREFIX").map(String::as_str),
            Some("/real/prefix")
        );
    }

    #[test]
    fn demo_clients_launch_through_cork() {
        let exe = Path::new("/tmp/demo with space.exe");
        let path = if cfg!(target_os = "windows") {
            exe.to_string_lossy().into_owned()
        } else {
            r"Z:\tmp\demo with space.exe".into()
        };
        let flag = if cfg!(target_os = "macos") {
            "--background"
        } else {
            "--inactive"
        };
        assert_eq!(
            demo_cork_args(exe, 3),
            [
                std::ffi::OsString::from("launch-demo"),
                "--client".into(),
                path.into(),
                "--name".into(),
                "demo3".into(),
                flag.into(),
            ]
        );
    }

    #[gpui::test]
    fn demo_mode_refuses_account_launches(cx: &mut TestAppContext) {
        let (wall, _, cx) = walking(cx);
        let launched = Rc::new(RefCell::new(Vec::new()));
        let record = launched.clone();
        wall.update(cx, |wall, cx| {
            wall.demo_mode = true;
            wall.launch = Box::new(move |accounts, _| {
                record
                    .borrow_mut()
                    .extend(accounts.into_iter().map(|start| start.account.username));
            });
            wall.launch_accounts(vec![0], Default::default());
            assert_eq!(
                wall.error.as_ref().unwrap().as_ref(),
                "Accounts can't be launched in the demo"
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(launched.borrow().is_empty());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn picks_the_first_runnable_client_when_none_is_selected() {
        use libalembic::client_config::{LaunchCommand, WineClientConfig};

        let wine = |name: &str| {
            ClientConfigType::Wine(WineClientConfig {
                name: name.into(),
                client_path: r"C:\AC\acclient.exe".into(),
                launch_command: LaunchCommand::new("wine64"),
                dlls: vec![],
                selected_dll: None,
            })
        };
        let mut settings = AlembicSettings::new();
        assert!(runnable_client(&settings).is_none());
        settings.clients.push(wine("A"));
        assert_eq!(runnable_client(&settings).unwrap().name(), "A");
    }

    #[test]
    fn tiles_stay_inside_without_overlapping() {
        let area = Rect {
            x: 220.0,
            y: 40.0,
            w: 1060.0,
            h: 820.0,
        };
        for count in 1..=60 {
            let tiles = tile(area, count, 4.0 / 3.0);
            assert_eq!(tiles.len(), count);
            for (i, a) in tiles.iter().enumerate() {
                assert!(a.x >= area.x && a.x + a.w <= area.x + area.w, "{count}");
                let bottom = a.y + a.h + LABEL;
                assert!(a.y >= area.y && bottom <= area.y + area.h, "{count}");
                assert!(a.w <= TILE_WIDTH, "{count}");
                for b in &tiles[i + 1..] {
                    let apart = a.x + a.w <= b.x || a.y + a.h + LABEL <= b.y || b.x + b.w <= a.x;
                    assert!(apart, "{count}");
                }
            }
        }
    }

    /// What's left for tiles in a window of the default size.
    const DEFAULT_AREA: Rect = Rect {
        x: SIDEBAR,
        y: 0.0,
        w: 1280.0 - SIDEBAR,
        h: 860.0 - STATUS_BAR,
    };

    #[test]
    fn one_tile_stays_small_in_a_big_window() {
        let area = Rect {
            w: 3000.0,
            h: 2000.0,
            ..DEFAULT_AREA
        };
        for area in [DEFAULT_AREA, area] {
            let at = tile(area, 1, 4.0 / 3.0)[0];
            assert_eq!((at.x, at.y), (area.x + GAP, area.y + GAP));
            assert_eq!(at.w, TILE_WIDTH);
            assert!((at.h - TILE_WIDTH * 0.75).abs() < 0.01);
        }
    }

    #[test]
    fn small_tiles_fill_rows_and_stay_put() {
        let six = tile(DEFAULT_AREA, 6, 4.0 / 3.0);
        assert!(six.iter().all(|at| at.w == TILE_WIDTH));
        assert!(six[..3].iter().all(|at| at.y == six[0].y));
        assert!(six[3].y > six[0].y && six[3].x == six[0].x);
        for count in 1..6 {
            for (a, b) in tile(DEFAULT_AREA, count, 4.0 / 3.0).iter().zip(&six) {
                assert_eq!((a.x, a.y, a.w, a.h), (b.x, b.y, b.w, b.h), "{count}");
            }
        }
    }

    #[test]
    fn many_tiles_shrink_to_fit() {
        let tiles = tile(DEFAULT_AREA, 40, 4.0 / 3.0);
        let last = tiles[39];
        assert!(last.w < TILE_WIDTH && last.w > 100.0);
        assert!(last.y + last.h + LABEL <= DEFAULT_AREA.y + DEFAULT_AREA.h);
    }
}
