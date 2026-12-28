//! A stand-in for how the game opens and resizes its window. It has the game's own code for
//! that, at the same addresses, so `cork launch` can patch it as it does the game. See the
//! README.
//!
//! It prints the input it gets, as the test client does, and its frame rate once a second. It
//! only draws a background. F2 resizes it, as entering the world does the game.

#![cfg_attr(windows, windows_subsystem = "windows")]

// Other linkers can't put code at these addresses.
#[cfg(not(all(target_os = "windows", target_arch = "x86", target_env = "gnu")))]
fn main() {}

#[cfg(all(target_os = "windows", target_arch = "x86", target_env = "gnu"))]
fn main() -> anyhow::Result<()> {
    game::run()
}

#[cfg(all(target_os = "windows", target_arch = "x86", target_env = "gnu"))]
mod game {
    use std::cell::Cell;
    use std::fs::File;
    use std::io::Write;
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, ensure};
    use libalembic::input_log;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCSTR, s};

    // The linker puts programs where the game's is, with `.init` first, at 0x401000. `.org`
    // counts from there.
    std::arch::global_asm!(
        ".section .init,\"x\"",
        ".globl _client_start",
        "_client_start:",
        ".macro at address",
        ".org \\address - 0x401000, 0xcc",
        ".endm",
        // Whether the game is running already.
        "at 0x4122c0",
        "cmp eax, 0xb7",
        ".byte 0x75, 0x3a",
        "at 0x439860",
        "jmp {window_proc}",
        // Focus the window.
        "at 0x439ab4",
        ".byte 0xa1, 0xa4, 0x81, 0x83, 0x00, 0x50, 0xff, 0x15, 0x54, 0x34, 0x79, 0x00",
        "ret",
        // Update the frame.
        "at 0x43a58b",
        ".byte 0x8b, 0x15, 0xa4, 0x81, 0x83, 0x00", // mov edx, [window]
        ".byte 0x6a, 0x27",
        ".byte 0x6a, 0, 0x6a, 0, 0x6a, 0, 0x6a, 0, 0x6a, 0xfe, 0x52",
        ".byte 0xff, 0x15, 0x84, 0x34, 0x79, 0x00", // call [SetWindowPos]
        "ret",
        // Resize: `eax` by `edi`.
        "at 0x43a6ef",
        ".byte 0x8b, 0x15, 0xa4, 0x81, 0x83, 0x00",
        ".byte 0x68, 0x00, 0x01, 0x00, 0x00",
        "push eax",
        "push edi",
        ".byte 0x6a, 0x40, 0x6a, 0x40, 0x6a, 0xfe", // Not the game's: where to, and HWND_NOTOPMOST.
        "push edx",
        ".byte 0xff, 0x15, 0x84, 0x34, 0x79, 0x00",
        "ret",
        // Make the window visible, if `al` isn't 0. The style is in `edx`.
        "at 0x43bc17",
        ".byte 0x84, 0xc0, 0x89, 0x54, 0x24, 0x10, 0x74, 0x0b",
        ".byte 0x8b, 0xc2, 0x0d, 0x00, 0x00, 0x00, 0x10, 0x89, 0x44, 0x24, 0x10",
        ".byte 0xe9, 0xdc, 0x00, 0x00, 0x00", // jmp 0x43bd0b
        // Open it.
        "at 0x43bd0b",
        ".byte 0x8b, 0x4c, 0x24, 0x2c, 0x8b, 0x54, 0x24, 0x10",
        ".byte 0x8b, 0x84, 0x24, 0x10, 0x01, 0x00, 0x00",
        ".byte 0x6a, 0x00, 0x51, 0x8b, 0x08, 0x6a, 0x00, 0x6a, 0x00",
        ".byte 0x55, 0x53, 0x57, 0x56, 0x52, 0x51, 0x68, 0x80, 0x9f, 0x79, 0x00",
        ".byte 0x6a, 0x00, 0xff, 0x15, 0xe0, 0x34, 0x79, 0x00", // CreateWindowExA
        ".byte 0xa3, 0xa4, 0x81, 0x83, 0x00", // mov [window], eax
        "jmp 2f",
        // Show it.
        "at 0x43bdb0",
        "2:",
        ".byte 0x8b, 0x15, 0xa4, 0x81, 0x83, 0x00",
        ".byte 0x6a, 0x01, 0x52, 0xff, 0x15, 0xdc, 0x34, 0x79, 0x00", // ShowWindow
        ".byte 0xa1, 0xa4, 0x81, 0x83, 0x00, 0x50, 0xff, 0x15, 0xd8, 0x34, 0x79, 0x00", // UpdateWindow
        ".byte 0x8b, 0x0d, 0xa4, 0x81, 0x83, 0x00, 0x51, 0xff, 0x15, 0xc8, 0x34, 0x79, 0x00", // SetForegroundWindow
        ".byte 0x8b, 0x15, 0xa4, 0x81, 0x83, 0x00, 0x52, 0xff, 0x15, 0xc4, 0x34, 0x79, 0x00", // SetActiveWindow
        ".byte 0x68, 0x53, 0x01, 0x00, 0x00, 0x6a, 0, 0x6a, 0, 0x6a, 0, 0x6a, 0, 0x6a, 0xfe",
        ".byte 0xa1, 0xa4, 0x81, 0x83, 0x00, 0x50, 0xff, 0x15, 0x84, 0x34, 0x79, 0x00", // SetWindowPos
        "add esp, 0x140",
        "pop edi",
        "pop esi",
        "pop ebx",
        "pop ebp",
        "ret",
        // Not the game's: `extern "C" fn(title: *const PCSTR, instance: HINSTANCE)`.
        ".globl _open_as_game",
        "_open_as_game:",
        "push ebp",
        "push ebx",
        "push esi",
        "push edi",
        "mov eax, [esp + 0x14]",
        "mov ecx, [esp + 0x18]",
        "sub esp, 0x140",
        "mov [esp + 0x110], eax",
        "mov [esp + 0x2c], ecx",
        "mov esi, 60", // Left, top, width and height.
        "mov edi, 60",
        "mov ebx, 806",
        "mov ebp, 629",
        "mov edx, 0x02ca0000",
        "mov al, 1",
        ".byte 0xe9", // jmp 0x43bc17
        ".long 0x43bc17 - 0x401000 - (. - _client_start) - 4",
        // What the game's import table has: see `IMPORTS`.
        "at 0x793454",
        ".space 0x100",
        "at 0x799f80",
        ".asciz \"Turbine Device Class\"",
        "at 0x8381a4",
        ".long 0",
        ".text",
        window_proc = sym window_proc,
    );

    /// Where the game keeps its window.
    const WINDOW: usize = 0x0083_81a4;
    const WINDOW_PROC: usize = 0x0043_9860;
    const FOCUS: usize = 0x0043_9ab4;
    const UPDATE_FRAME: usize = 0x0043_a58b;
    const RESIZE: usize = 0x0043_a6ef;
    const CLASS: PCSTR = PCSTR(0x0079_9f80 as *const u8);
    const IMPORTS: [(usize, PCSTR); 8] = [
        (0x0079_3454, s!("SetFocus")),
        (0x0079_3484, s!("SetWindowPos")),
        (0x0079_34c4, s!("SetActiveWindow")),
        (0x0079_34c8, s!("SetForegroundWindow")),
        (0x0079_34cc, s!("DestroyWindow")),
        (0x0079_34d8, s!("UpdateWindow")),
        (0x0079_34dc, s!("ShowWindow")),
        (0x0079_34e0, s!("CreateWindowExA")),
    ];

    unsafe extern "C" {
        static client_start: u8;
        fn open_as_game(title: *const PCSTR, instance: HINSTANCE);
    }

    thread_local! {
        static ACTIVE: Cell<bool> = const { Cell::new(false) };
        static RESIZING: Cell<bool> = const { Cell::new(false) };
    }

    extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        const VK_F2: usize = 0x71;
        match message {
            WM_DESTROY => unsafe { PostQuitMessage(0) },
            WM_ACTIVATE => ACTIVE.set(wparam.0 & 0xffff != 0),
            WM_KEYDOWN if wparam.0 == VK_F2 => RESIZING.set(true),
            WM_LBUTTONDOWN => unsafe { std::mem::transmute::<usize, extern "C" fn()>(FOCUS)() },
            _ => {}
        }
        let (w, l) = (wparam.0 as u32, lparam.0 as u32);
        if let Some(line) = input_log::line(std::process::id(), message, w, l) {
            print(&line);
        }
        // The game keeps this to itself, so Windows doesn't focus the window for it.
        if message == WM_ACTIVATE {
            return LRESULT(0);
        }
        unsafe { DefWindowProcA(window, message, wparam, lparam) }
    }

    /// To a file if there's one to log to, since newer versions of Wine don't pass on what
    /// clients started by cork print.
    fn print(line: &str) {
        static LOG: LazyLock<Option<File>> = LazyLock::new(|| {
            let path = std::env::var_os("OPENING_LOG")?;
            Some(File::create(path).expect("can't write to OPENING_LOG"))
        });
        // Nobody has to be listening.
        let _ = match &*LOG {
            Some(log) => writeln!(&mut &*log, "{line}"),
            None => writeln!(std::io::stdout(), "{line}"),
        };
    }

    pub fn run() -> Result<()> {
        ensure!(
            &raw const client_start as usize == 0x0040_1000,
            "badly linked"
        );
        unsafe {
            let data = IMPORTS[0].0 as *const _;
            let (size, mut before) = (WINDOW + 4 - IMPORTS[0].0, Default::default());
            VirtualProtect(data, size, PAGE_EXECUTE_READWRITE, &mut before)?;
            let user = GetModuleHandleA(s!("user32.dll"))?;
            for (address, name) in IMPORTS {
                let function = GetProcAddress(user, name).context("missing from user32")?;
                *(address as *mut usize) = function as usize;
            }
            let instance = GetModuleHandleA(None)?.into();
            let class = WNDCLASSA {
                lpfnWndProc: std::mem::transmute::<usize, WNDPROC>(WINDOW_PROC),
                hInstance: instance,
                // On macOS, clicks go through windows that nothing was drawn in.
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
                lpszClassName: CLASS,
                ..Default::default()
            };
            ensure!(RegisterClassA(&class) != 0, "no window class");
            open_as_game(&s!("Asheron's Call"), instance);
            ensure!(!(*(WINDOW as *const HWND)).is_invalid(), "no window");
        }

        let mut second = Instant::now();
        let mut frames = 0;
        loop {
            let mut message = MSG::default();
            while unsafe { PeekMessageA(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                if message.message == WM_QUIT {
                    return Ok(());
                }
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageA(&message);
                }
            }
            if RESIZING.take() {
                unsafe { resize() };
                print("resized");
            }
            frames += 1;
            if second.elapsed() >= Duration::from_secs(1) {
                print(&format!("fps {} {frames}", std::process::id()));
                second = Instant::now();
                frames = 0;
            }
            // The game slows down too, if less smoothly.
            let frame = if ACTIVE.get() { 16 } else { 100 };
            std::thread::sleep(Duration::from_millis(frame));
        }
    }

    unsafe fn resize() {
        unsafe {
            std::arch::asm!(
                "call {update}",
                "mov eax, 797",
                "mov edi, 1030",
                "call {resize}",
                update = in(reg) UPDATE_FRAME,
                resize = in(reg) RESIZE,
                out("eax") _,
                out("ecx") _,
                out("edx") _,
                out("edi") _,
            );
        }
    }
}
