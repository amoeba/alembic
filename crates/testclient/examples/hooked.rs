//! A stand-in for the game with just enough of it to put Alembic's DLL in: functions that
//! do nothing at the addresses the DLL hooks, called as the game would call them. See the
//! README.
//!
//! Every frame it adds a line of chat, which says what it drew. It's in mouse look every other second. A character is
//! in the world, without any vitals. When it's made to type something, it says so in chat, and
//! the server sends it back as a tell.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(all(target_os = "windows", target_arch = "x86")))]
fn main() {}

#[cfg(all(target_os = "windows", target_arch = "x86"))]
fn main() -> anyhow::Result<()> {
    game::run()
}

#[cfg(all(target_os = "windows", target_arch = "x86"))]
mod game {
    use std::ffi::c_void;
    use std::mem::transmute;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::{Duration, Instant};

    use anyhow::{Result, ensure};
    use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAllocEx,
    };
    use windows::Win32::System::Threading::{
        CREATE_SUSPENDED, CreateProcessW, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
        TerminateProcess,
    };
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{BOOL, HSTRING, PCWSTR, s};

    // These have to match the DLL's.
    const INSTANCE_CHECK: usize = 0x0041_22c0;
    const CLIENT_USE_TIME: usize = 0x0041_1FA0;
    const INPUT_USE_TIME: usize = 0x0068_ABB0;
    const WINDOW_PROC: usize = 0x0043_9860;
    const ADD_TEXT_TO_SCROLL: usize = 0x0056_49F0;
    const PROCESS_MESSAGE: usize = 0x0055_BCD0;
    const DRAW: usize = 0x0045_5610;
    const RENDER_UI: usize = 0x0081_8C0C;
    const GET_INTERFACES: usize = 0x0040_6D10;
    const GET_COMMUNICATION_SYSTEM: usize = 0x0056_F230;
    const ON_CHAT_COMMAND: usize = 0x0058_21A0;
    const NEW_TEXT: usize = 0x0040_2730;
    const SET_CURSOR_POS: usize = 0x0079_345C;
    const GET_CURSOR_POS: usize = 0x0079_349C;
    const WINDOW: usize = 0x0083_81A4;
    const PLAYER_SYSTEM: usize = 0x0087_119C;
    const PLAYER_INITIALIZED: usize = 0x215;

    /// Unused, near the hooked functions.
    const SPARE: usize = 0x0041_2800;
    const JUMP: u8 = 0xe9;

    /// A message to hook a function too if WPARAM isn't 0, or undo that. If Alembic's DLL
    /// isn't here, it makes the function too short to hook instead.
    const HOOK_TOO: u32 = WM_APP;

    const FRAME: Duration = Duration::from_millis(16);

    /// Set in the process that has the memory.
    const READY: &str = "HOOKED_READY";

    /// Start again, with memory at these addresses. By the time we run, Windows has put
    /// something else there.
    unsafe fn restart() -> Result<()> {
        // Inherited by the process.
        unsafe { std::env::set_var(READY, "1") };
        let program = HSTRING::from(std::env::current_exe()?.as_path());
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                &program,
                None,
                None,
                None,
                false,
                CREATE_SUSPENDED,
                None,
                None,
                &startup,
                &mut process,
            )?;
            if let Err(error) = reserve(process.hProcess) {
                let _ = TerminateProcess(process.hProcess, 1);
                return Err(error);
            }
            ResumeThread(process.hThread);
        }
        Ok(())
    }

    unsafe fn reserve(process: HANDLE) -> Result<()> {
        let mut addresses = [
            INSTANCE_CHECK,
            CLIENT_USE_TIME,
            INPUT_USE_TIME,
            WINDOW_PROC,
            ADD_TEXT_TO_SCROLL,
            PROCESS_MESSAGE,
            DRAW,
            RENDER_UI,
            ON_CHAT_COMMAND,
            NEW_TEXT,
            SET_CURSOR_POS,
            WINDOW,
            PLAYER_SYSTEM,
        ]
        .map(|address| address & !0xffff);
        addresses.sort();
        let mut last = 0;
        for address in addresses {
            if address != last {
                let kind = MEM_RESERVE | MEM_COMMIT;
                let at = Some(address as *const c_void);
                let got =
                    unsafe { VirtualAllocEx(process, at, 0x10000, kind, PAGE_EXECUTE_READWRITE) };
                ensure!(got as usize == address, "{address:#x} is taken");
                last = address;
            }
        }
        Ok(())
    }

    /// A function that begins like most of the game's do, and goes on to `function`:
    /// `push ebp`, `mov ebp, esp`, `sub esp, 0`, `pop ebp`, `jmp function`.
    unsafe fn place(address: usize, function: usize) {
        let mut code = vec![0x55, 0x8b, 0xec, 0x83, 0xec, 0x00, 0x5d];
        code.extend(jump(address + code.len(), function));
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), address as *mut u8, code.len()) };
    }

    extern "thiscall" fn client_use_time(_: *mut c_void) -> bool {
        true
    }

    extern "thiscall" fn input_use_time(_: *mut c_void) {}

    /// How often the world was drawn.
    static DRAWN: AtomicI32 = AtomicI32::new(0);

    extern "thiscall" fn draw(_: *mut c_void) {
        DRAWN.fetch_add(1, Ordering::Relaxed);
    }

    extern "thiscall" fn add_text(_: *mut c_void, _: *mut c_void, _: u32, _: u8, _: u32) -> i32 {
        0
    }

    /// Nothing, so there are no vitals.
    extern "cdecl" fn get_interfaces() -> *mut c_void {
        std::ptr::null_mut()
    }

    extern "cdecl" fn get_communication_system() -> *mut c_void {
        COMMUNICATION_SYSTEM as *mut c_void
    }

    /// Anything, to tell whether we get it back.
    const COMMUNICATION_SYSTEM: usize = 0x1234;

    /// The game's strings point at their text, which comes after this.
    #[repr(C)]
    struct TextBuffer {
        methods: *const extern "thiscall" fn(*mut TextBuffer, u32) -> *mut c_void,
        references: i32,
        sizes: [u32; 3],
        text: [u16; 512],
    }

    /// How many strings there are.
    static TEXTS: AtomicI32 = AtomicI32::new(0);
    static TEXT_METHODS: [extern "thiscall" fn(*mut TextBuffer, u32) -> *mut c_void; 1] =
        [free_text];

    extern "thiscall" fn free_text(buffer: *mut TextBuffer, _: u32) -> *mut c_void {
        drop(unsafe { Box::from_raw(buffer) });
        TEXTS.fetch_sub(1, Ordering::Relaxed);
        std::ptr::null_mut()
    }

    extern "thiscall" fn new_text(new: *mut *mut u16, text: *const u16) -> *mut *mut u16 {
        let mut buffer = Box::new(TextBuffer {
            methods: TEXT_METHODS.as_ptr(),
            references: 1,
            sizes: [0; 3],
            text: [0; 512],
        });
        unsafe {
            let text = PCWSTR(text);
            let text = text.as_wide();
            buffer.text[..text.len()].copy_from_slice(text);
            *new = (&raw mut (*Box::into_raw(buffer)).text).cast();
        }
        TEXTS.fetch_add(1, Ordering::Relaxed);
        new
    }

    extern "thiscall" fn on_chat_command(this: *mut c_void, line: *const PCWSTR, _: u32) -> bool {
        let line = unsafe { (*line).to_string() }.unwrap();
        let texts = TEXTS.load(Ordering::Relaxed);
        let right = this as usize == COMMUNICATION_SYSTEM && texts == 1;
        let result = if right { "Typed" } else { "Wrongly typed" };
        unsafe {
            say(this, &format!("{result} {line}"));
            hear(&line);
        }
        true
    }

    extern "thiscall" fn process_message(_: *mut c_void, _: *const u8, _: u32) -> u32 {
        0
    }

    /// Get a tell from the server, and another message.
    unsafe fn hear(text: &str) {
        let string = |text: &str| {
            let mut bytes = (text.len() as u16).to_le_bytes().to_vec();
            bytes.extend(text.as_bytes());
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            bytes
        };
        let numbers = |numbers: [u32; 4]| numbers.map(u32::to_le_bytes).concat();
        let mut tell = 0x2bd_u32.to_le_bytes().to_vec();
        tell.extend(string(text));
        tell.extend(string("Bob"));
        tell.extend(numbers([0x5000_0001, 0x5000_0002, 3, 0]));
        type Process = extern "thiscall" fn(*mut c_void, *const u8, u32) -> u32;
        for message in [tell, numbers([0x2c7, 0, 0, 0])] {
            let process = unsafe { at::<Process>(PROCESS_MESSAGE) };
            process(std::ptr::null_mut(), message.as_ptr(), message.len() as u32);
        }
    }

    extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_DESTROY => unsafe { PostQuitMessage(0) },
            HOOK_TOO => unsafe { hook_too(wparam.0 != 0) },
            _ => {}
        }
        unsafe { DefWindowProcA(window, message, wparam, lparam) }
    }

    /// Hook a function that Alembic's DLL has hooked, as another DLL might, or undo it. With
    /// that in place, Alembic's DLL can't unload.
    unsafe fn hook_too(hook: bool) {
        static BEFORE: Mutex<Option<[u8; 5]>> = Mutex::new(None);
        let target = CLIENT_USE_TIME as *mut [u8; 5];
        let mut before = BEFORE.lock().unwrap();
        unsafe {
            if !hook {
                if let Some(code) = before.take() {
                    *target = code;
                }
                return;
            }
            let code = *target;
            if before.is_some() {
                return;
            }
            *before = Some(code);
            if code[0] != JUMP {
                const RETURN: u8 = 0xc3;
                (*target)[0] = RETURN;
                return;
            }
            // Jump to a jump to where it jumped.
            let offset = u32::from_le_bytes([code[1], code[2], code[3], code[4]]);
            let to = (CLIENT_USE_TIME + 5).wrapping_add(offset as usize);
            *(SPARE as *mut [u8; 5]) = jump(SPARE, to);
            *target = jump(CLIENT_USE_TIME, SPARE);
        }
    }

    fn jump(from: usize, to: usize) -> [u8; 5] {
        let [a, b, c, d] = (to.wrapping_sub(from + 5) as u32).to_le_bytes();
        [JUMP, a, b, c, d]
    }

    /// As the game does, call functions through their addresses.
    unsafe fn at<T: Copy>(address: usize) -> T {
        unsafe { std::mem::transmute_copy(&address) }
    }

    pub fn run() -> Result<()> {
        if std::env::var_os(READY).is_none() {
            return unsafe { restart() };
        }
        unsafe {
            let check = [0x3d, 0xb7, 0x00, 0x00, 0x00, 0x75, 0x3a];
            std::ptr::copy_nonoverlapping(check.as_ptr(), INSTANCE_CHECK as *mut u8, check.len());
            place(CLIENT_USE_TIME, client_use_time as *const () as usize);
            place(INPUT_USE_TIME, input_use_time as *const () as usize);
            place(ADD_TEXT_TO_SCROLL, add_text as *const () as usize);
            place(WINDOW_PROC, window_proc as *const () as usize);
            place(PROCESS_MESSAGE, process_message as *const () as usize);
            place(DRAW, draw as *const () as usize);
            *(RENDER_UI as *mut u8) = 1;
            place(GET_INTERFACES, get_interfaces as *const () as usize);
            let get = get_communication_system as *const () as usize;
            place(GET_COMMUNICATION_SYSTEM, get);
            place(ON_CHAT_COMMAND, on_chat_command as *const () as usize);
            place(NEW_TEXT, new_text as *const () as usize);
            let mut player = [0u8; PLAYER_INITIALIZED + 1];
            player[PLAYER_INITIALIZED] = 1;
            *(PLAYER_SYSTEM as *mut *mut u8) = player.as_mut_ptr();
            // The real ones, since the `windows` crate's have another calling convention.
            let user = GetModuleHandleA(s!("user32.dll"))?;
            *(SET_CURSOR_POS as *mut _) = GetProcAddress(user, s!("SetCursorPos"));
            *(GET_CURSOR_POS as *mut _) = GetProcAddress(user, s!("GetCursorPos"));

            let class = WNDCLASSA {
                lpfnWndProc: transmute::<usize, WNDPROC>(WINDOW_PROC),
                lpszClassName: s!("Hooked"),
                ..Default::default()
            };
            ensure!(RegisterClassA(&class) != 0, "no window class");
            let window = CreateWindowExA(
                WS_EX_NOACTIVATE,
                s!("Hooked"),
                s!("Asheron's Call"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                240,
                None,
                None,
                None,
                None,
            )?;
            *(WINDOW as *mut HWND) = window;
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);

            // An `InputManager`, with its mouse look and window.
            let mut input = vec![0u32; 0x110 / 4];
            input[0x10c / 4] = window.0 as u32;
            let input = input.as_mut_ptr();
            let mut client = [0u32; 4];
            let client: *mut c_void = client.as_mut_ptr().cast();

            let started = Instant::now();
            let mut frame = 0u32;
            // Whether the UI was drawn when nothing was last hooked.
            let mut alone = 1;
            loop {
                let mut message = MSG::default();
                while PeekMessageA(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_QUIT {
                        return Ok(());
                    }
                    DispatchMessageA(&message);
                }
                let looking = started.elapsed().as_secs() % 2 == 1;
                *input.byte_add(0x19).cast::<u8>() = looking.into();
                at::<extern "thiscall" fn(*mut c_void) -> bool>(CLIENT_USE_TIME)(client);
                at::<extern "thiscall" fn(*mut c_void)>(INPUT_USE_TIME)(input.cast());
                let mut point = POINT::default();
                let get = *(GET_CURSOR_POS as *const extern "system" fn(*mut POINT) -> BOOL);
                let _ = get(&mut point);
                at::<extern "thiscall" fn(*mut c_void)>(DRAW)(client);
                let world = DRAWN.swap(0, Ordering::Relaxed);
                let ui = *(RENDER_UI as *const u8);
                if *(CLIENT_USE_TIME as *const u8) != JUMP {
                    alone = ui;
                }
                say(
                    client,
                    &format!("Frame {frame}: ui {ui}, world {world}, alone {alone}"),
                );
                frame += 1;
                std::thread::sleep(FRAME);
            }
        }
    }

    unsafe fn say(client: *mut c_void, text: &str) {
        type AddText = extern "thiscall" fn(*mut c_void, *mut c_void, u32, u8, u32) -> i32;
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut start = text.as_ptr();
        unsafe { at::<AddText>(ADD_TEXT_TO_SCROLL)(client, (&raw mut start).cast(), 0, 0, 0) };
    }
}
