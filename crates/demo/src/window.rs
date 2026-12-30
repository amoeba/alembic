//! The window: its messages, and when to draw.

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use libalembic::input_log;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

use crate::options::Options;
use crate::renderer::Renderer;

/// What F2 switches between: the game's login screen, and a size it might play at.
const SIZES: [(u32, u32); 2] = [(800, 600), (1024, 768)];
const VK_BACK: u16 = 0x08;
const VK_F2: u32 = 0x71;
const MAX_TYPED: usize = 40;
/// How many clicks to mark, and how many messages to list.
const MAX_CLICKS: usize = 8;
const MAX_RECENT: usize = 8;
/// How far a pixel of dragging turns the cube, in radians.
const TURN: f32 = 0.01;

/// Where a button went down, and up again if it has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    /// The message it went down with, which says which button it is.
    pub message: u32,
    /// Which side button it is, as they share a message. Zero for other buttons.
    pub side: u32,
    pub down: (i32, i32),
    pub up: Option<(i32, i32)>,
}

/// Everything that messages change.
#[derive(Clone, Default)]
pub struct Input {
    pub active: bool,
    pub mouse: (i32, i32),
    /// Buttons that are down, as in a mouse message's WPARAM.
    pub buttons: u32,
    pub wheel: i32,
    pub turned: (f32, f32),
    pub keys: BTreeSet<u32>,
    pub typed: VecDeque<char>,
    /// The latest clicks, oldest first.
    pub clicks: VecDeque<Click>,
    /// The latest messages in words, oldest first, except for the mouse moving.
    pub recent: VecDeque<String>,
    /// How many input messages there have been.
    pub messages: u32,
    /// Set by F2 until the window has changed size.
    resize: bool,
}

thread_local! {
    // Only borrowed briefly, and never while calling into Windows, which can call
    // `window_proc` again before it returns.
    static INPUT: RefCell<Input> = RefCell::default();
}

pub fn run(options: Options) -> Result<()> {
    let window = open(options.size, options.background, options.inactive)?;
    let mut renderer = Renderer::new(window, options.log_fps)?;
    let title = match &options.account {
        Some(account) => format!("Demo {}: {account}", std::process::id()),
        None => format!("Demo {}", std::process::id()),
    };
    let mut enable_inactive = options
        .inactive
        .then(|| Instant::now() + Duration::from_secs(2));

    let mut next_frame = Instant::now();
    loop {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_QUIT {
                return Ok(());
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if enable_inactive.is_some_and(|when| Instant::now() >= when) {
            let _ = unsafe { EnableWindow(window, true) };
            enable_inactive = None;
        }

        if INPUT.with_borrow_mut(|input| std::mem::take(&mut input.resize)) {
            let next = SIZES[usize::from(client_size(window)? == SIZES[0])];
            resize(window, next)?;
        }

        let now = Instant::now();
        if now < next_frame {
            // Rounded up, so as not to spin for the last millisecond.
            let wait = (next_frame - now).as_millis() as u32 + 1;
            unsafe { MsgWaitForMultipleObjects(None, false, wait, QS_ALLINPUT) };
            continue;
        }
        let input = INPUT.with_borrow(Input::clone);
        let fps = if input.active {
            options.fps
        } else {
            options.idle_fps
        };
        let interval = Duration::from_secs(1) / fps;
        // Keep to the beat, but don't rush to make up for lost time.
        next_frame = (next_frame + interval).max(now);
        renderer.draw(&title, client_size(window)?, &input)?;
    }
}

const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;

fn open(size: (u32, u32), background: bool, inactive: bool) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("AlembicDemo"),
            ..Default::default()
        };
        anyhow::ensure!(RegisterClassW(&class) != 0, "RegisterClassW failed");
        let (width, height) = outer_size(size)?;
        let ex_style = if background {
            WS_EX_NOACTIVATE
        } else {
            WINDOW_EX_STYLE(0)
        };
        let style = if inactive { STYLE | WS_DISABLED } else { STYLE };
        let window = CreateWindowExW(
            ex_style,
            class.lpszClassName,
            // What cork's relay looks for. It adds our PID.
            &HSTRING::from("Asheron's Call"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )
        .context("Failed to open the window")?;
        let show = if background || inactive {
            SW_SHOWNOACTIVATE
        } else {
            SW_SHOWNORMAL
        };
        let _ = ShowWindow(window, show);
        Ok(window)
    }
}

/// The window size that gives this client area.
fn outer_size((width, height): (u32, u32)) -> Result<(i32, i32)> {
    let mut rect = RECT {
        right: width as i32,
        bottom: height as i32,
        ..Default::default()
    };
    unsafe { AdjustWindowRect(&mut rect, STYLE, false) }?;
    Ok((rect.right - rect.left, rect.bottom - rect.top))
}

fn resize(window: HWND, size: (u32, u32)) -> Result<()> {
    let (width, height) = outer_size(size)?;
    let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
    unsafe { SetWindowPos(window, None, 0, 0, width, height, flags) }?;
    Ok(())
}

/// Zero while minimized.
fn client_size(window: HWND) -> Result<(u32, u32)> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(window, &mut rect) }?;
    Ok((rect.right as u32, rect.bottom as u32))
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_DESTROY {
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    let (w, l) = (wparam.0 as u32, lparam.0 as u32);
    INPUT.with_borrow_mut(|input| input.handle(message, w, l));
    if let Some(line) = input_log::line(std::process::id(), message, w, l) {
        // Nobody has to be listening.
        let _ = writeln!(std::io::stdout(), "{line}");
    }
    if message == WM_SIZE {
        let _ = writeln!(std::io::stdout(), "size {} {}", l & 0xffff, l >> 16);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

impl Input {
    fn handle(&mut self, message: u32, wparam: u32, lparam: u32) {
        let low = |value: u32| i32::from(value as u16 as i16);
        let high = |value: u32| low(value >> 16);
        if message != WM_MOUSEMOVE
            && let Some(recent) = input_log::describe(message, wparam, lparam)
        {
            push(&mut self.recent, recent, MAX_RECENT);
        }
        match message {
            WM_ACTIVATE => self.active = wparam & 0xffff != 0,
            WM_KILLFOCUS => self.keys.clear(),
            WM_KEYDOWN => {
                // The high bit of a repeat's previous state is set.
                if wparam == VK_F2 && lparam & (1 << 30) == 0 {
                    self.resize = true;
                }
                self.keys.insert(wparam);
            }
            WM_KEYUP => {
                self.keys.remove(&wparam);
            }
            WM_CHAR if wparam as u16 == VK_BACK => {
                self.typed.pop_back();
            }
            WM_CHAR => {
                let typed = char::from_u32(wparam).filter(|c| !c.is_control());
                self.typed.extend(typed);
                if self.typed.len() > MAX_TYPED {
                    self.typed.pop_front();
                }
            }
            WM_MOUSEWHEEL => {
                self.wheel += high(wparam) / WHEEL_DELTA as i32;
                self.buttons = wparam & 0xffff;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
            | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let mouse = (low(lparam), high(lparam));
                self.buttons = wparam & 0xffff;
                if self.right_button() {
                    self.turned.0 += (mouse.0 - self.mouse.0) as f32 * TURN;
                    self.turned.1 += (mouse.1 - self.mouse.1) as f32 * TURN;
                }
                self.mouse = mouse;
                self.click(message, wparam >> 16, mouse);
            }
            _ => return,
        }
        self.messages += 1;
    }

    /// Keep track of clicks, if this message is part of one.
    fn click(&mut self, message: u32, side: u32, at: (i32, i32)) {
        match message {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                let click = Click {
                    message,
                    side,
                    down: at,
                    up: None,
                };
                push(&mut self.clicks, click, MAX_CLICKS);
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                // Each comes right after its button's down.
                let down = message - 1;
                let mut clicks = self.clicks.iter_mut().rev();
                if let Some(click) = clicks.find(|c| (c.message, c.side) == (down, side)) {
                    click.up.get_or_insert(at);
                }
            }
            _ => {}
        }
    }

    fn right_button(&self) -> bool {
        self.buttons & 0x2 != 0
    }

    /// The buttons and modifiers that are down, by name.
    pub fn button_names(&self) -> String {
        let names = [
            (0x01, "left"),
            (0x02, "right"),
            (0x10, "middle"),
            (0x20, "back"),
            (0x40, "forward"),
            (0x04, "shift"),
            (0x08, "ctrl"),
        ];
        let down = names.iter().filter(|(bit, _)| self.buttons & bit != 0);
        down.map(|(_, name)| *name).collect::<Vec<_>>().join(" ")
    }

    /// The keys that are down: letters and digits as themselves, others by code.
    pub fn key_names(&self) -> String {
        let name = |key: &u32| match char::from_u32(*key) {
            Some(c) if c.is_ascii_uppercase() || c.is_ascii_digit() => c.to_string(),
            _ => format!("0x{key:02x}"),
        };
        self.keys.iter().map(name).collect::<Vec<_>>().join(" ")
    }
}

/// Add to the end, and make room at the start.
fn push<T>(queue: &mut VecDeque<T>, item: T, most: usize) {
    if queue.len() == most {
        queue.pop_front();
    }
    queue.push_back(item);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_clicks() {
        let mut input = Input::default();
        input.handle(WM_LBUTTONDOWN, 0x1, 0x0014_000a);
        input.handle(WM_MOUSEMOVE, 0x1, 0x0016_000c);
        input.handle(WM_RBUTTONDOWN, 0x3, 0x0016_000c);
        input.handle(WM_LBUTTONUP, 0x2, 0x0018_000e);
        let click = |message, down, up| Click {
            message,
            side: 0,
            down,
            up,
        };
        assert_eq!(
            input.clicks,
            [
                click(WM_LBUTTONDOWN, (10, 20), Some((14, 24))),
                click(WM_RBUTTONDOWN, (12, 22), None),
            ]
        );
        // Without the mouse moving, which would push out everything else.
        assert_eq!(
            input.recent,
            ["left down 10,20", "right down 12,22", "left up 14,24"]
        );
        for _ in 0..20 {
            input.handle(WM_LBUTTONDOWN, 0x1, 0);
        }
        assert_eq!(input.clicks.len(), MAX_CLICKS);
        assert_eq!(input.recent.len(), MAX_RECENT);
    }

    #[test]
    fn tells_side_buttons_apart() {
        let mut input = Input::default();
        input.handle(WM_XBUTTONDOWN, 0x0001_0020, 0x0001_0001);
        input.handle(WM_XBUTTONDOWN, 0x0002_0060, 0x0002_0002);
        input.handle(WM_XBUTTONUP, 0x0001_0040, 0x0003_0003);
        input.handle(WM_XBUTTONUP, 0x0002_0000, 0x0004_0004);
        let clicks: Vec<_> = input.clicks.iter().map(|c| (c.down, c.up)).collect();
        assert_eq!(clicks, [((1, 1), Some((3, 3))), ((2, 2), Some((4, 4)))]);
    }

    #[test]
    fn tracks_input() {
        let mut input = Input::default();
        input.handle(WM_MOUSEMOVE, 0, 0x0014_000a);
        assert_eq!((input.mouse, input.turned), ((10, 20), (0.0, 0.0)));
        input.handle(WM_MOUSEMOVE, 0x2, 0x0014_fffe);
        assert_eq!(input.mouse, (-2, 20));
        assert!(input.turned.0 < 0.0);
        assert_eq!(input.button_names(), "right");

        input.handle(WM_MOUSEWHEEL, (-120i32 as u32) << 16, 0);
        assert_eq!(input.wheel, -1);

        input.handle(WM_KEYDOWN, 'W'.into(), 1);
        input.handle(WM_KEYDOWN, 0x10, 1);
        assert_eq!(input.key_names(), "0x10 W");
        input.handle(WM_KILLFOCUS, 0, 0);
        assert_eq!(input.key_names(), "");

        for c in "hi!\u{8}".chars() {
            input.handle(WM_CHAR, c.into(), 1);
        }
        assert_eq!(input.typed.iter().collect::<String>(), "hi");
    }

    #[test]
    fn resizes_once_per_press() {
        let mut input = Input::default();
        input.handle(WM_KEYDOWN, VK_F2, 1);
        assert!(std::mem::take(&mut input.resize));
        input.handle(WM_KEYDOWN, VK_F2, 1 << 30 | 1);
        assert!(!input.resize);
    }
}
