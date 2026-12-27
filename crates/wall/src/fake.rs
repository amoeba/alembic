//! Pretend clients, for working on the launcher without Wine, a server, or
//! permission to record the screen.
//!
//! They answer the same window messages as the game, and draw what they were sent, so
//! that input can be checked by looking. They also copy the game's habits that the
//! launcher has to cope with: slowing down while inactive, changing size on entering
//! the world, taking a while to launch, and sometimes failing to.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::characters::{AccountKey, Character, ClientState, Screen};
use libalembic::client_config::{LaunchCommand, WineClientConfig};
use libalembic::community::CommunityServer;
use libalembic::link::{Place, Report, Status, Vital};
use libalembic::scanner::{Discovery, Found};
use libalembic::settings::{Account, AlembicSettings, ClientConfigType, ServerInfo};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSGraphicsContext,
    NSStringDrawing,
};
use objc2_core_foundation::{CFDictionary, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSString};

use crate::Event;
use crate::backend::Backend;
use crate::capture::{self, Captured, Frame, Frames};
use crate::config::{Config, Sources};
use crate::login::{self, ENTER};
use crate::message::*;

const ACTIVE_FRAME: Duration = Duration::from_micros(16_667);
/// As the game does. See the README.
const IDLE_FRAME: Duration = Duration::from_millis(100);
/// From launching to having a PID, and from there to having a window.
const LAUNCH_TIME: Duration = Duration::from_millis(700);
const WINDOW_TIME: Duration = Duration::from_millis(900);

const LOGIN_SIZE: (f64, f64) = (800.0, 600.0);
const WORLD_SIZE: (f64, f64) = (1024.0, 768.0);
const ENTER_RADIUS: f64 = 78.0;
/// From pressing Enter to being in the world.
const ENTER_TIME: Duration = Duration::from_millis(1200);

/// The account that never launches.
const BROKEN: &str = "Broken account";

/// Servers and accounts to show in the sidebar.
pub fn settings() -> (Vec<ServerInfo>, Vec<Account>) {
    let servers =
        [("Fake server", "9000"), ("Another fake server", "9001")].map(|(name, port)| ServerInfo {
            name: name.into(),
            hostname: "fake".into(),
            port: port.into(),
        });
    let account = |server_index, username: String| Account {
        server_index,
        username,
        password: String::new(),
    };
    let mut accounts: Vec<Account> = (1..=12).map(|i| account(0, format!("Fake {i}"))).collect();
    accounts.push(account(0, BROKEN.into()));
    accounts.extend((1..=3).map(|i| account(1, format!("Other {i}"))));
    (servers.into(), accounts)
}

/// Alembic's settings, either with those servers and accounts, or never set up.
pub fn config(configured: bool) -> Config {
    let mut settings = AlembicSettings::new();
    if configured {
        (settings.servers, settings.accounts) = self::settings();
        settings.is_configured = true;
        let client = found("/fake/ac", true).config;
        settings.use_client(client);
    }
    let sources = Sources {
        discover: || {
            std::thread::sleep(Duration::from_secs(1));
            Discovery {
                clients: vec![
                    found("/fake/ac", true),
                    found("/fake/another", true),
                    found("/fake/old", false),
                ],
                ..Discovery::default()
            }
        },
        locate: |path| Ok(found(&path.display().to_string(), true)),
        community: || {
            std::thread::sleep(Duration::from_secs(1));
            let servers = (1..=8).map(|i| CommunityServer {
                name: format!("Community {i}"),
                description: "A pretend server, for looking at.".into(),
                server_host: format!("community{i}.fake"),
                server_port: "9000".into(),
                r#type: if i % 3 == 0 { "PvP" } else { "PvE" }.into(),
                emu: "ACE".into(),
                status: "Stable".into(),
                website_url: None,
                discord_url: None,
            });
            Ok(servers.collect())
        },
        can_record: || CAN_RECORD.load(Ordering::Relaxed),
        ask_to_record: || CAN_RECORD.store(true, Ordering::Relaxed),
    };
    Config::unsaved(settings, sources)
}

static CAN_RECORD: AtomicBool = AtomicBool::new(false);

fn found(prefix: &str, final_build: bool) -> Found {
    Found {
        config: ClientConfigType::Wine(WineClientConfig {
            name: format!("Wine: {prefix}"),
            client_path: r"C:\Turbine\Asheron's Call\acclient.exe".into(),
            launch_command: LaunchCommand::new("wine64").env("WINEPREFIX", prefix),
            dlls: vec![],
            selected_dll: None,
        }),
        final_build,
        has_data: true,
    }
}

enum Command {
    Message(Message),
    Watch(Option<u32>),
    Launch(Vec<(ServerInfo, Account)>),
}

/// Start with `count` clients already running.
pub fn start(count: u32, frames: Frames, events: UnboundedSender<Event>) -> Backend {
    let (sender, commands) = mpsc::channel();
    std::thread::spawn(move || {
        let mut world = World {
            clients: BTreeMap::new(),
            starting: Vec::new(),
            next_pid: 100,
            watched: None,
            frames,
            events,
        };
        let (servers, _) = settings();
        for i in 1..=count {
            // Put a few on the other server.
            let (server, username) = match i {
                5 | 10 | 15 => (&servers[1], format!("Other {}", i / 5)),
                _ => (&servers[0], format!("Fake {i}")),
            };
            let pid = world.add(AccountKey {
                hostname: server.hostname.clone(),
                port: server.port.clone(),
                username,
            });
            // Leave some at the login screen, to see both.
            if i % 4 != 0
                && let Some(client) = world.clients.get_mut(&pid)
            {
                client.enter_world();
                client.next_frame = Instant::now();
            }
        }
        world.run(commands);
    });

    let (send, watch, launch) = (sender.clone(), sender.clone(), sender);
    Backend {
        send: Box::new(move |message| {
            let _ = send.send(Command::Message(message));
        }),
        watch: Box::new(move |pid| {
            let _ = watch.send(Command::Watch(pid));
        }),
        configure: Box::new(|_| {}),
        reconnect: Box::new(|| {}),
        launch: Box::new(move |accounts| {
            let _ = launch.send(Command::Launch(accounts));
        }),
    }
}

struct World {
    clients: BTreeMap<u32, Client>,
    /// Accounts being launched, and when each gets its PID.
    starting: Vec<(Instant, AccountKey)>,
    next_pid: u32,
    watched: Option<u32>,
    frames: Frames,
    events: UnboundedSender<Event>,
}

impl World {
    fn run(&mut self, commands: mpsc::Receiver<Command>) {
        loop {
            let now = Instant::now();
            for (_, account) in self
                .starting
                .extract_if(.., |(due, _)| *due <= now)
                .collect::<Vec<_>>()
            {
                if account.username == BROKEN {
                    self.report(Event::Failed(format!("{BROKEN}: this one always fails")));
                } else {
                    let pid = self.add(account);
                    if let Some(client) = self.clients.get_mut(&pid) {
                        client.next_frame = now + WINDOW_TIME;
                    }
                }
            }
            for client in self.clients.values_mut().filter(|c| c.next_frame <= now) {
                if !client.appeared {
                    client.appeared = true;
                    let _ = self.events.unbounded_send(Event::Appeared(client.pid));
                }
                client.step(now);
                let state = client.state();
                if client.reported.as_ref() != Some(&state) {
                    client.reported = Some(state.clone());
                    let _ = self.events.unbounded_send(Event::State(client.pid, state));
                }
                let status = client.status();
                if client.reported_status != status {
                    client.reported_status = status.clone();
                    client.reports.push(Report::Status(status));
                }
                for report in client.reports.drain(..) {
                    let _ = self
                        .events
                        .unbounded_send(Event::Report(client.pid, report));
                }
                let watched = self.watched == Some(client.pid);
                match autoreleasepool(|_| client.draw(watched)) {
                    Ok(buffer) => {
                        let frame = Frame {
                            buffer,
                            time: capture::now(),
                        };
                        self.frames.lock().unwrap().insert(
                            client.pid,
                            Captured {
                                frame: Some(frame),
                                size: client.size,
                            },
                        );
                        let _ = self.events.unbounded_send(Event::Frame);
                    }
                    Err(error) => {
                        let _ = self
                            .events
                            .unbounded_send(Event::Failed(format!("Drawing failed: {error:#}")));
                    }
                }
            }

            let due = self.clients.values().map(|client| client.next_frame);
            let due = due.chain(self.starting.iter().map(|(due, _)| *due)).min();
            let command = match due {
                Some(due) => {
                    match commands.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Ok(command) => command,
                    }
                }
                None => match commands.recv() {
                    Ok(command) => command,
                    Err(_) => return,
                },
            };
            match command {
                Command::Message(message) => self.deliver(message),
                Command::Watch(pid) => self.watched = pid,
                Command::Launch(accounts) => {
                    for (i, (server, account)) in accounts.into_iter().enumerate() {
                        let due = Instant::now() + LAUNCH_TIME * (i as u32 + 1);
                        self.starting
                            .push((due, AccountKey::new(&server, &account)));
                    }
                }
            }
        }
    }

    fn report(&self, event: Event) {
        let _ = self.events.unbounded_send(event);
    }

    fn add(&mut self, account: AccountKey) -> u32 {
        // Wine's PIDs aren't consecutive either.
        self.next_pid += 40;
        let pid = self.next_pid;
        self.report(Event::Launched(pid, account.clone()));
        self.clients.insert(pid, Client::new(pid, account.username));
        pid
    }

    fn deliver(&mut self, message: Message) {
        let Some(client) = self.clients.get_mut(&message.pid) else {
            return;
        };
        if message.id == WM_CLOSE {
            self.clients.remove(&message.pid);
            self.frames.lock().unwrap().remove(&message.pid);
            self.report(Event::Gone(message.pid));
            return;
        }
        client.receive(message);
    }
}

struct Client {
    pid: u32,
    name: String,
    appeared: bool,
    size: (f64, f64),
    characters: Vec<Character>,
    selected: u32,
    /// When a character that's logging in gets into the world.
    entering: Option<Instant>,
    /// The state that the launcher was last told about.
    reported: Option<ClientState>,
    reported_status: Option<Status>,
    /// What Alembic's DLL would send.
    reports: Vec<Report>,
    active: bool,
    focused: bool,

    /// Scan codes of keys that are down.
    held: BTreeSet<u32>,
    mouse: (f64, f64),
    left: bool,
    right: bool,
    /// Where the left button last went down, and when.
    click: Option<((f64, f64), Instant)>,
    /// What's being typed, if the chat box is open.
    typing: Option<String>,
    chat: VecDeque<String>,
    log: VecDeque<String>,

    position: (f64, f64),
    heading: f64,
    distance: f64,
    /// From 0 to 1. Walking uses it up.
    stamina: f64,
    frame: u64,
    last_step: Instant,
    next_frame: Instant,
}

impl Client {
    fn new(pid: u32, name: String) -> Self {
        let now = Instant::now();
        // The same for an account every time it's launched.
        let characters: Vec<Character> = ["Archer", "Mage", "Mule", "Old mule"]
            .iter()
            .zip(1..)
            .map(|(role, id)| Character {
                id,
                name: format!("{name} {role}"),
                deleting: id == 4,
            })
            .collect();
        Self {
            pid,
            name,
            appeared: false,
            size: LOGIN_SIZE,
            characters,
            selected: 1,
            entering: None,
            reported: None,
            reported_status: None,
            reports: Vec::new(),
            // The game starts out active, until it's told otherwise.
            active: true,
            focused: false,
            held: BTreeSet::new(),
            mouse: (0.0, 0.0),
            left: false,
            right: false,
            click: None,
            typing: None,
            chat: VecDeque::new(),
            log: VecDeque::new(),
            position: (0.0, 0.0),
            heading: pid as f64,
            distance: 4.0,
            stamina: 1.0,
            frame: 0,
            last_step: now,
            next_frame: now,
        }
    }

    fn in_world(&self) -> bool {
        self.size == WORLD_SIZE
    }

    fn enter_world(&mut self) {
        self.size = WORLD_SIZE;
        self.say("Welcome to the fake world.".into());
    }

    fn state(&self) -> ClientState {
        ClientState {
            screen: if self.in_world() {
                Screen::World
            } else {
                Screen::Login
            },
            characters: self.characters.clone(),
            slots: 5,
            selected: Some(self.selected),
        }
    }

    fn status(&self) -> Option<Status> {
        self.in_world().then(|| {
            let vital = |fraction: f64, max: u32| Vital {
                now: (fraction * f64::from(max)).round() as u32,
                max,
            };
            // Coordinates have one decimal place in the game too.
            let round = |value: f64| (value * 10.0).round() / 10.0;
            Status {
                // Different for each client, to have something to look at.
                health: vital(1.0 - f64::from(self.pid / 40 % 5) * 0.2, 250),
                stamina: vital(self.stamina, 300),
                mana: vital(1.0 - f64::from(self.pid / 40 % 3) * 0.3, 200),
                place: Some(Place {
                    north: round(42.1 + self.position.1 / 24.0),
                    east: round(-33.6 + self.position.0 / 24.0),
                }),
            }
        })
    }

    /// Click on the login screen.
    fn click_login(&mut self) {
        let (x, y) = self.mouse;
        let state = self.state();
        for (i, character) in login::rows(&state).into_iter().enumerate() {
            let (center, middle) = login::row_center(&state, i);
            if (x - center).abs() < 80.0 && (y - middle).abs() < login::row_height(&state) / 2.0 {
                self.selected = character.id;
            }
        }
        let deleting = state.selected().is_some_and(|c| c.deleting);
        if (x - ENTER.0).hypot(y - ENTER.1) < ENTER_RADIUS && !deleting {
            self.entering = Some(Instant::now() + ENTER_TIME);
        }
    }

    fn say(&mut self, line: String) {
        self.reports.push(Report::Chat {
            kind: 0,
            text: line.clone(),
        });
        self.chat.push_back(line);
        if self.chat.len() > 5 {
            self.chat.pop_front();
        }
    }

    fn receive(&mut self, message: Message) {
        let scan = message.lparam >> 16 & 0x1ff;
        let point = (
            f64::from(message.lparam as u16 as i16),
            f64::from((message.lparam >> 16) as u16 as i16),
        );
        let entry = match message.id {
            WM_ACTIVATE => {
                self.active = message.wparam & 0xffff != 0;
                if self.active {
                    self.next_frame = Instant::now();
                }
                format!("active {}", self.active)
            }
            WM_SETFOCUS => {
                self.focused = true;
                "focus".into()
            }
            WM_KILLFOCUS => {
                self.focused = false;
                self.held.clear();
                (self.left, self.right) = (false, false);
                "lost focus".into()
            }
            WM_KEYDOWN => {
                self.held.insert(scan);
                format!("down {}", key_name(scan))
            }
            WM_KEYUP => {
                self.held.remove(&scan);
                format!("up {}", key_name(scan))
            }
            // The game ignores text unless it has focus.
            WM_CHAR if self.focused => {
                let c = char::from_u32(message.wparam).unwrap_or('?');
                self.type_char(c);
                format!("char {c:?}")
            }
            WM_CHAR => "char ignored: no focus".into(),
            WM_MOUSEMOVE => {
                if self.right {
                    self.heading += (point.0 - self.mouse.0) * 0.006;
                }
                self.mouse = point;
                return;
            }
            WM_LBUTTONDOWN => {
                self.left = true;
                self.click = Some((self.mouse, Instant::now()));
                format!("left down {:.0},{:.0}", point.0, point.1)
            }
            WM_LBUTTONUP => {
                self.left = false;
                if !self.in_world() {
                    self.click_login();
                }
                "left up".into()
            }
            WM_RBUTTONDOWN => {
                self.right = true;
                format!("right down {:.0},{:.0}", point.0, point.1)
            }
            WM_RBUTTONUP => {
                self.right = false;
                "right up".into()
            }
            WM_MBUTTONDOWN => "middle down".into(),
            WM_MBUTTONUP => "middle up".into(),
            WM_XBUTTONDOWN => format!("side button {} down", message.wparam >> 16),
            WM_XBUTTONUP => format!("side button {} up", message.wparam >> 16),
            WM_MOUSEWHEEL => {
                let delta = f64::from((message.wparam >> 16) as u16 as i16);
                self.distance = (self.distance - delta / 240.0).clamp(2.0, 10.0);
                format!("wheel {delta}")
            }
            id => format!("message {id:#x}"),
        };
        self.log.push_back(entry);
        if self.log.len() > 8 {
            self.log.pop_front();
        }
    }

    fn type_char(&mut self, c: char) {
        let in_world = self.in_world();
        match (c, self.typing.as_mut()) {
            ('\r', Some(_)) => {
                let text = self.typing.take().unwrap_or_default();
                if !text.is_empty() {
                    self.say(format!("You say, \"{text}\""));
                }
            }
            ('\r', None) if in_world => self.typing = Some(String::new()),
            ('\u{8}', Some(text)) => {
                text.pop();
            }
            ('\u{1b}', Some(_)) => self.typing = None,
            (c, Some(text)) if !c.is_control() => text.push(c),
            _ => {}
        }
    }

    /// Move for the time since the last frame, and schedule the next.
    fn step(&mut self, now: Instant) {
        let elapsed = (now - self.last_step).as_secs_f64().min(0.2);
        self.last_step = now;
        self.frame += 1;
        if self.entering.take_if(|due| *due <= now).is_some() {
            self.enter_world();
        }
        self.next_frame = now
            + if self.active {
                ACTIVE_FRAME
            } else {
                IDLE_FRAME
            };

        if self.typing.is_none() {
            let down = |scan| f64::from(self.held.contains(&scan));
            let turn = down(0x20) + down(0x14d) - down(0x1e) - down(0x14b);
            let walk = down(0x11) + down(0x148) - down(0x1f) - down(0x150);
            let effort = if walk == 0.0 { 0.1 } else { -0.05 };
            self.stamina = (self.stamina + effort * elapsed).clamp(0.0, 1.0);
            self.heading += turn * elapsed * 1.8;
            self.position.0 += self.heading.sin() * walk * elapsed * 5.0;
            self.position.1 += self.heading.cos() * walk * elapsed * 5.0;
        }
    }

    /// Draw a frame like the ones ScreenCaptureKit delivers. Shapes and text go in the
    /// luma plane, as grayscale. The chroma plane just tints the sky and the ground.
    fn draw(&self, watched: bool) -> Result<CFRetained<CVPixelBuffer>> {
        let (width, height) = capture::output_size(self.size, watched);
        let buffer = create_buffer(width, height)?;
        unsafe {
            let locked = CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
            anyhow::ensure!(locked == kCVReturnSuccess, "locking the buffer: {locked}");
        }
        let drawn = self.draw_luma(&buffer, width as f64 / self.size.0);
        self.tint(&buffer);
        unsafe { CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0)) };
        drawn.map(|()| buffer)
    }

    fn tint(&self, buffer: &CVPixelBuffer) {
        let hue = f64::from(self.pid) * 0.7;
        let chroma = |amount: f64| {
            [
                (128.0 + amount * hue.cos()) as u8,
                (128.0 + amount * hue.sin()) as u8,
            ]
        };
        let (sky, ground) = (chroma(14.0), chroma(44.0));
        let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 1).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1);
        let (columns, rows) = (
            CVPixelBufferGetWidthOfPlane(buffer, 1),
            CVPixelBufferGetHeightOfPlane(buffer, 1),
        );
        for y in 0..rows {
            let color = if self.in_world() && y < rows * 2 / 5 {
                sky
            } else {
                ground
            };
            // SAFETY: The plane is locked, and has `rows` rows of `columns` pairs.
            let row = unsafe { std::slice::from_raw_parts_mut(base.add(y * stride), columns * 2) };
            for pair in row.as_chunks_mut::<2>().0 {
                *pair = color;
            }
        }
    }

    fn draw_luma(&self, buffer: &CVPixelBuffer, scale: f64) -> Result<()> {
        let space = CGColorSpace::new_device_gray().context("No gray color space")?;
        // SAFETY: The plane is locked, and outlives the context.
        let context = unsafe {
            CGBitmapContextCreate(
                CVPixelBufferGetBaseAddressOfPlane(buffer, 0),
                CVPixelBufferGetWidthOfPlane(buffer, 0),
                CVPixelBufferGetHeightOfPlane(buffer, 0),
                8,
                CVPixelBufferGetBytesPerRowOfPlane(buffer, 0),
                Some(&space),
                CGImageAlphaInfo::None.0,
            )
        }
        .context("Couldn't draw into the buffer")?;
        // Use the client's own coordinates, from the top left.
        CGContext::scale_ctm(Some(&context), scale, -scale);
        CGContext::translate_ctm(Some(&context), 0.0, -self.size.1);

        NSGraphicsContext::saveGraphicsState_class();
        let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, true);
        NSGraphicsContext::setCurrentContext(Some(&graphics));
        let canvas = Canvas(&context);
        if self.in_world() {
            self.draw_world(&canvas);
        } else {
            self.draw_login(&canvas);
        }
        self.draw_overlay(&canvas);
        NSGraphicsContext::restoreGraphicsState_class();
        Ok(())
    }

    fn draw_login(&self, canvas: &Canvas) {
        let (width, height) = self.size;
        canvas.fill(0.0, 0.0, width, height, 0.16);
        canvas.text(&self.name, 60.0, 90.0, 44.0, 0.95);
        canvas.text("Character select", 60.0, 150.0, 20.0, 0.6);
        let state = self.state();
        let height = login::row_height(&state);
        for (i, character) in login::rows(&state).into_iter().enumerate() {
            let (x, y) = login::row_center(&state, i);
            let shade = if character.id == self.selected {
                0.45
            } else {
                0.24
            };
            canvas.fill(x - 80.0, y - height / 2.0 + 2.0, 160.0, height - 4.0, shade);
            let shade = if character.deleting { 0.4 } else { 0.95 };
            canvas.text(&character.name, x - 72.0, y - 10.0, 15.0, shade);
        }
        let (x, y) = ENTER;
        let over = (self.mouse.0 - x).hypot(self.mouse.1 - y) < ENTER_RADIUS;
        canvas.circle(x, y, ENTER_RADIUS, if over { 0.5 } else { 0.35 });
        let label = if self.entering.is_some() {
            "WAIT…"
        } else {
            "ENTER"
        };
        canvas.text(label, x - 47.0, y - 18.0, 28.0, 0.95);
    }

    /// Posts on a plain, which make turning, moving and lag easy to see.
    fn draw_world(&self, canvas: &Canvas) {
        let (width, height) = self.size;
        let horizon = height * 0.4;
        canvas.fill(0.0, 0.0, width, horizon, 0.78);
        canvas.fill(0.0, horizon, width, height - horizon, 0.42);

        let (sin, cos) = self.heading.sin_cos();
        let camera = (
            self.position.0 - sin * self.distance,
            self.position.1 - cos * self.distance,
        );
        let mut posts = Vec::new();
        for i in -10..=10 {
            for j in -10..=10 {
                // Keep the posts around the camera, so the plain never ends.
                let x = f64::from(i) * 6.0 + (camera.0 / 6.0).round() * 6.0 + 3.0;
                let y = f64::from(j) * 6.0 + (camera.1 / 6.0).round() * 6.0 + 3.0;
                let (dx, dy) = (x - camera.0, y - camera.1);
                let depth = dx * sin + dy * cos;
                if depth > 1.0 {
                    posts.push((depth, dx * cos - dy * sin));
                }
            }
        }
        posts.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (depth, across) in posts {
            let size = height * 0.9 / depth;
            let x = width / 2.0 + across * size;
            let shade = (0.12 + depth * 0.006).min(0.42);
            canvas.fill(x - size * 0.12, horizon, size * 0.24, size * 1.6, shade);
        }

        // The character.
        let size = height * 0.9 / self.distance;
        let feet = horizon + size * 1.6;
        let x = width / 2.0;
        canvas.fill(
            x - size * 0.2,
            feet - size * 1.2,
            size * 0.4,
            size * 1.2,
            0.9,
        );
        canvas.circle(x, feet - size * 1.4, size * 0.2, 0.9);
    }

    fn draw_overlay(&self, canvas: &Canvas) {
        let (width, height) = self.size;
        let state = match (self.active, self.focused) {
            (true, true) => "playing",
            (true, false) => "active, no focus",
            (false, _) => "idle",
        };
        canvas.fill(0.0, 0.0, width, 34.0, 0.08);
        canvas.text(
            &format!(
                "{}  #{}  {state}  frame {}",
                self.name, self.pid, self.frame
            ),
            12.0,
            6.0,
            18.0,
            0.95,
        );

        let mut held: Vec<String> = self.held.iter().map(|scan| key_name(*scan)).collect();
        held.extend(self.left.then(|| "left button".into()));
        held.extend(self.right.then(|| "right button".into()));
        let right = width - 230.0;
        canvas.fill(right, 44.0, 220.0, 226.0, 0.1);
        let mouse = format!("mouse {:.0}, {:.0}", self.mouse.0, self.mouse.1);
        canvas.text(&mouse, right + 10.0, 50.0, 15.0, 0.95);
        let held = format!("held: {}", held.join(" "));
        canvas.text(&held, right + 10.0, 72.0, 15.0, 0.95);
        for (i, line) in self.log.iter().enumerate() {
            canvas.text(line, right + 10.0, 100.0 + i as f64 * 20.0, 14.0, 0.65);
        }

        if self.in_world() {
            canvas.fill(0.0, height - 150.0, 420.0, 150.0, 0.1);
            for (i, line) in self.chat.iter().enumerate() {
                let y = height - 144.0 + i as f64 * 22.0;
                canvas.text(line, 10.0, y, 16.0, 0.8);
            }
            if let Some(text) = &self.typing {
                canvas.fill(0.0, height - 32.0, 420.0, 32.0, 0.25);
                canvas.text(&format!("> {text}|"), 10.0, height - 28.0, 17.0, 1.0);
            }
        }

        // Where this client thinks the mouse is. The real cursor should cover it.
        let (x, y) = self.mouse;
        if let Some(((x, y), at)) = self.click {
            let age = at.elapsed().as_secs_f64();
            if age < 0.4 {
                canvas.circle(x, y, 8.0 + age * 80.0, 1.0 - age);
            }
        }
        for (reach, shade) in [(3.0, 0.0), (1.0, 1.0)] {
            canvas.fill(x - 14.0, y - reach, 28.0, reach * 2.0, shade);
            canvas.fill(x - reach, y - 14.0, reach * 2.0, 28.0, shade);
        }
    }
}

struct Canvas<'a>(&'a CGContext);

impl Canvas<'_> {
    fn fill(&self, x: f64, y: f64, width: f64, height: f64, shade: f64) {
        CGContext::set_gray_fill_color(Some(self.0), shade, 1.0);
        let rect = CGRect::new(CGPoint::new(x, y), CGSize::new(width, height));
        CGContext::fill_rect(Some(self.0), rect);
    }

    fn circle(&self, x: f64, y: f64, radius: f64, shade: f64) {
        CGContext::set_gray_fill_color(Some(self.0), shade, 1.0);
        let corner = CGPoint::new(x - radius, y - radius);
        let rect = CGRect::new(corner, CGSize::new(radius * 2.0, radius * 2.0));
        CGContext::fill_ellipse_in_rect(Some(self.0), rect);
    }

    fn text(&self, text: &str, x: f64, y: f64, size: f64, shade: f64) {
        let font: Retained<AnyObject> = NSFont::systemFontOfSize(size).into();
        let color: Retained<AnyObject> = NSColor::colorWithWhite_alpha(shade, 1.0).into();
        unsafe {
            let attributes = NSDictionary::from_retained_objects(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font, color],
            );
            NSString::from_str(text)
                .drawAtPoint_withAttributes(CGPoint::new(x, y), Some(&attributes));
        }
    }
}

/// A buffer that Metal can read, in the only format gpui draws.
fn create_buffer(width: usize, height: usize) -> Result<CFRetained<CVPixelBuffer>> {
    let mut buffer = null_mut();
    unsafe {
        let surface =
            CFDictionary::<objc2_core_foundation::CFString, objc2_core_foundation::CFType>::empty();
        let attributes =
            CFDictionary::from_slices(&[kCVPixelBufferIOSurfacePropertiesKey], &[&*surface]);
        let status = CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            Some(attributes.as_opaque()),
            NonNull::from(&mut buffer),
        );
        anyhow::ensure!(status == kCVReturnSuccess, "creating a buffer: {status}");
        let buffer = NonNull::new(buffer).context("No buffer")?;
        Ok(CFRetained::from_raw(buffer))
    }
}

fn key_name(scan: u32) -> String {
    const ROWS: [(u32, &str); 4] = [
        (0x02, "1234567890-="),
        (0x10, "QWERTYUIOP[]"),
        (0x1e, "ASDFGHJKL;'`"),
        (0x2b, "\\ZXCVBNM,./"),
    ];
    let named = match scan {
        0x01 => "Esc",
        0x0e => "Backspace",
        0x0f => "Tab",
        0x1c => "Enter",
        0x1d | 0x11d => "Ctrl",
        0x2a | 0x36 => "Shift",
        0x38 | 0x138 => "Alt",
        0x39 => "Space",
        0x148 => "Up",
        0x14b => "Left",
        0x14d => "Right",
        0x150 => "Down",
        _ => "",
    };
    if !named.is_empty() {
        return named.into();
    }
    ROWS.iter()
        .find_map(|(first, keys)| keys.chars().nth(scan.checked_sub(*first)? as usize))
        .map_or_else(|| format!("{scan:#x}"), String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(client: &mut Client, id: u32, wparam: u32, lparam: u32) {
        let pid = client.pid;
        client.receive(Message {
            pid,
            id,
            wparam,
            lparam,
        });
    }

    /// The launcher's login clicks against the fake login screen.
    #[test]
    fn logs_in_the_chosen_character() {
        let mut client = Client::new(1, "Test".into());
        let mule = client.characters[2].clone();
        let mut now = Instant::now();
        let mut login = login::Login::new(mule.clone(), now);
        for _ in 0..40 {
            now += login::STEP;
            client.step(now);
            match login.step(&client.state(), now) {
                login::Step::Send(id, wparam, lparam) => send(&mut client, id, wparam, lparam),
                login::Step::Wait => {}
                login::Step::Done => {
                    assert_eq!(client.size, WORLD_SIZE);
                    assert_eq!(client.state().selected(), Some(&mule));
                    return;
                }
                login::Step::Failed(error) => panic!("{error}"),
            }
        }
        panic!("never got into the world");
    }

    #[test]
    fn text_needs_focus() {
        let mut client = Client::new(1, "Test".into());
        client.enter_world();
        let type_text = |client: &mut Client, text: &str| {
            for c in text.chars() {
                send(client, WM_CHAR, c as u32, 1);
            }
        };
        type_text(&mut client, "\rlost");
        assert_eq!(client.typing, None);
        send(&mut client, WM_SETFOCUS, 0, 0);
        type_text(&mut client, "\rHix\u{8}!");
        assert_eq!(client.typing.as_deref(), Some("Hi!"));
        type_text(&mut client, "\r");
        assert_eq!(client.chat.back().unwrap(), "You say, \"Hi!\"");
    }

    #[test]
    fn losing_focus_releases_keys_and_idling_slows_down() {
        let mut client = Client::new(1, "Test".into());
        send(&mut client, WM_KEYDOWN, 0x57, 0x0011_0001);
        assert_eq!(client.held.len(), 1);
        send(&mut client, WM_KILLFOCUS, 0, 0);
        assert!(client.held.is_empty());

        send(&mut client, WM_ACTIVATE, 0, 0);
        let now = Instant::now();
        client.step(now);
        assert_eq!(client.next_frame - now, IDLE_FRAME);
    }

    #[test]
    fn draws_tiles_and_full_frames() {
        let mut client = Client::new(1, "Test".into());
        client.enter_world();
        for (watched, size) in [(false, (640, 480)), (true, (1024, 768))] {
            let buffer = client.draw(watched).unwrap();
            assert_eq!(CVPixelBufferGetWidthOfPlane(&buffer, 0), size.0);
            assert_eq!(CVPixelBufferGetHeightOfPlane(&buffer, 0), size.1);
        }
    }
}
