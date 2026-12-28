#![cfg(target_os = "windows")]

//! Native Rust implementation of DLL injection functionality
//! Based on Mag-ACClientLauncher's Injector.cs
//! https://github.com/Mag-nus/Mag-ACClientLauncher/blob/master/Source/Win32/Injector.cs

use anyhow::{Context, Result};
use std::ffi::CString;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, WAIT_OBJECT_0};
use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, PROCESSENTRY32W,
    Process32FirstW, Process32NextW, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAllocEx,
    VirtualFreeEx,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, CreateRemoteThread, GetExitCodeThread, INFINITE, OpenProcess,
    PROCESS_CREATE_THREAD, PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION, PROCESS_VM_OPERATION,
    PROCESS_VM_READ, PROCESS_VM_WRITE, ResumeThread, STARTUPINFOW, TerminateProcess,
    WaitForSingleObject,
};
use windows::core::{HSTRING, PCSTR, PCWSTR, PWSTR};

use crate::command_line::{quote, to_windows_1252};

/// MemoryGuard automatically calls VirtualFreeEx on Drop
struct MemoryGuard {
    process_handle: HANDLE,
    address: *mut std::ffi::c_void,
    #[allow(dead_code)]
    size: usize,
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        unsafe {
            // When using MEM_RELEASE, the size parameter must be 0 per Microsoft documentation
            VirtualFreeEx(self.process_handle, self.address, 0, MEM_RELEASE).ok();
        }
    }
}

/// HandleGuard automatically calls FreeLibrary on Drop
struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0).ok();
        }
    }
}

/// Guard to automatically free loaded libraries
struct LibraryGuard(HMODULE);

impl Drop for LibraryGuard {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0).ok();
        }
    }
}

/// Launch a process in suspended state, inject a DLL, optionally call a function, and resume the process
///
/// # Arguments
/// * `executable_path` - Absolute path to the executable to launch
/// * `executable_args` - Command line arguments for the executable
/// * `dll_path` - Absolute path to the DLL to inject
/// * `dll_function` - Optional name of a function to execute in the DLL after injection
///
/// # Returns
/// * `Ok(pid)` with the new process's ID if successful
/// * `Err` with details if any step fails
pub fn launch_suspended_inject_and_resume(
    executable_path: &str,
    executable_args: &str,
    dll_path: &str,
    dll_function: Option<&str>,
) -> Result<u32> {
    launch_suspended(executable_path, executable_args, |process| {
        inject_into_process(process, dll_path, dll_function)
    })
}

/// Launch a process without DLL injection
pub fn launch_without_injection(executable_path: &str, executable_args: &str) -> Result<u32> {
    launch_suspended(executable_path, executable_args, |_| Ok(()))
}

/// The client asks Windows for its command line in the system's own encoding, whichever
/// that is, and takes it for Windows-1252. So this finds the text that Windows turns into
/// the right bytes. Where the system uses Windows-1252 too, that's the same text.
fn client_arguments(arguments: &str) -> Result<Vec<u16>> {
    let bytes = to_windows_1252(arguments).context("The client can't read its arguments")?;
    if bytes.is_empty() {
        return Ok(vec![]);
    }
    // It never takes more characters than bytes.
    let mut text = vec![0; bytes.len()];
    let length =
        unsafe { MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, &bytes, Some(&mut text)) };
    anyhow::ensure!(
        length > 0,
        "Windows can't pass these login details to the game in this system's language"
    );
    text.truncate(length as usize);
    Ok(text)
}

/// Launch a process in suspended state, run `before_resume` on it, and resume it.
/// If `before_resume` fails, the process is ended without having run. Returns the
/// process ID.
pub fn launch_suspended(
    executable_path: &str,
    executable_args: &str,
    before_resume: impl FnOnce(HANDLE) -> Result<()>,
) -> Result<u32> {
    // Combine filename and executable_args into command line
    let mut command_line: Vec<u16> = format!("{} ", quote(executable_path))
        .encode_utf16()
        .collect();
    command_line.extend(client_arguments(executable_args)?);
    command_line.push(0);

    // Get working directory from the executable path
    let working_dir = Path::new(executable_path)
        .parent()
        .and_then(|p| p.to_str())
        .context("Failed to get working directory from file path")?;
    let working_dir = HSTRING::from(working_dir);

    let mut startup_info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup_info.cb = std::mem::size_of::<STARTUPINFOW>() as u32;

    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    // Create the process in suspended state
    let success = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_SUSPENDED,
            None,
            &working_dir,
            &startup_info,
            &mut process_info,
        )
    };

    if success.is_err() {
        return Err(anyhow::anyhow!("CreateProcessW failed"));
    }

    let result = before_resume(process_info.hProcess);

    unsafe {
        if result.is_ok() {
            ResumeThread(process_info.hThread);
        } else {
            TerminateProcess(process_info.hProcess, 1).ok();
        }
        CloseHandle(process_info.hThread).ok();
        CloseHandle(process_info.hProcess).ok();
    }

    result.map(|()| process_info.dwProcessId)
}

/// Where `Client::IsAlreadyRunning` compares the last error with
/// ERROR_ALREADY_EXISTS, in the final (2016) acclient.exe.
const INSTANCE_CHECK_ADDRESS: usize = 0x004122c0;
/// `cmp eax, 0xb7` and `jne`, which skips the "already running" error.
const INSTANCE_CHECK: [u8; 7] = [0x3d, 0xb7, 0x00, 0x00, 0x00, 0x75, 0x3a];

/// Whether a process is the client build that our addresses are for. True whether or
/// not `allow_multiple_clients` has patched it.
pub fn is_known_client(process_handle: HANDLE) -> bool {
    // The comparison before the instruction that gets patched.
    let mut found = [0u8; 5];
    let read = unsafe {
        ReadProcessMemory(
            process_handle,
            INSTANCE_CHECK_ADDRESS as *const _,
            found.as_mut_ptr() as *mut _,
            found.len(),
            None,
        )
    };
    read.is_ok() && found == INSTANCE_CHECK[..5]
}

/// Let a suspended client start while others are running, by always skipping its
/// "There is a client already running" error. Fails without changing anything if
/// the client isn't the build we know.
pub fn allow_multiple_clients(process_handle: HANDLE) -> Result<()> {
    let mut found = [0u8; INSTANCE_CHECK.len()];
    unsafe {
        ReadProcessMemory(
            process_handle,
            INSTANCE_CHECK_ADDRESS as *const _,
            found.as_mut_ptr() as *mut _,
            found.len(),
            None,
        )
    }
    .context("Failed to read the client's instance check")?;
    anyhow::ensure!(
        found == INSTANCE_CHECK,
        "Unknown acclient.exe build: can't allow multiple clients"
    );

    // jne -> jmp. WriteProcessMemory makes the page writable and flushes the
    // instruction cache itself.
    let jmp = [0xebu8];
    unsafe {
        WriteProcessMemory(
            process_handle,
            (INSTANCE_CHECK_ADDRESS + 5) as *const _,
            jmp.as_ptr() as *const _,
            jmp.len(),
            None,
        )
    }
    .context("Failed to patch the client's instance check")
}

/// Where the client makes its window, in the final (2016) acclient.exe.
const CREATE_WINDOW_ADDRESS: usize = 0x0043_bd2e;
/// `push 0`, which is the extended style, and `call [CreateWindowExA]`.
const CREATE_WINDOW: [u8; 8] = [0x6a, 0x00, 0xff, 0x15, 0xe0, 0x34, 0x79, 0x00];
/// `call`s what `SHOW_IN_BACKGROUND` has at 28, and `nop`s.
const CREATE_IN_BACKGROUND: [u8; 8] = [0xe8, 0x9f, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90];

/// Where it shows the window, soon after.
const SHOW_WINDOW_ADDRESS: usize = 0x0043_bdb6;
/// `ShowWindow(window, SW_SHOWNORMAL)`, `UpdateWindow(window)`,
/// `SetForegroundWindow(window)` and `SetActiveWindow(window)`.
const SHOW_WINDOW: [u8; 47] = [
    0x6a, 0x01, 0x52, 0xff, 0x15, 0xdc, 0x34, 0x79, 0x00, 0xa1, 0xa4, 0x81, 0x83, 0x00, 0x50, 0xff,
    0x15, 0xd8, 0x34, 0x79, 0x00, 0x8b, 0x0d, 0xa4, 0x81, 0x83, 0x00, 0x51, 0xff, 0x15, 0xc8, 0x34,
    0x79, 0x00, 0x8b, 0x15, 0xa4, 0x81, 0x83, 0x00, 0x52, 0xff, 0x15, 0xc4, 0x34, 0x79, 0x00,
];
/// `ShowWindow(window, SW_SHOWNOACTIVATE)`. Then it calls the client's own window procedure
/// with WM_SETFOCUS, as the client ignores typed text until it has had that.
///
/// The rest is jumped over. It's for `CREATE_IN_BACKGROUND`, to call `CreateWindowExA`
/// with WS_EX_NOACTIVATE: `pop eax`, `push 0x08000000`, `push eax`, `jmp [CreateWindowExA]`.
const SHOW_IN_BACKGROUND: [u8; 47] = [
    0x6a, 0x04, 0x52, 0xff, 0x15, 0xdc, 0x34, 0x79, 0x00, 0x6a, 0x00, 0x6a, 0x00, 0x6a, 0x07, 0xff,
    0x35, 0xa4, 0x81, 0x83, 0x00, 0xe8, 0x90, 0xda, 0xff, 0xff, 0xeb, 0x13, 0x58, 0x68, 0x00, 0x00,
    0x00, 0x08, 0x50, 0xff, 0x25, 0xe0, 0x34, 0x79, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
];

/// Make a suspended client open its window without bringing it to the front. Fails
/// without changing anything if the client isn't the build we know.
///
/// The window can't become active later, either, not even when it's clicked.
pub fn open_in_background(process_handle: HANDLE) -> Result<()> {
    patch_opening(
        process_handle,
        &[
            (SHOW_WINDOW_ADDRESS, &SHOW_WINDOW, &SHOW_IN_BACKGROUND),
            (CREATE_WINDOW_ADDRESS, &CREATE_WINDOW, &CREATE_IN_BACKGROUND),
        ],
    )
}

/// Where it adds WS_VISIBLE to its new window's style, soon before it makes it.
const ADD_VISIBLE_ADDRESS: usize = 0x0043_bc21;
/// `or eax, WS_VISIBLE`.
const ADD_VISIBLE: [u8; 5] = [0x0d, 0x00, 0x00, 0x00, 0x10];
/// `or eax, WS_DISABLED`.
const ADD_DISABLED: [u8; 5] = [0x0d, 0x00, 0x00, 0x00, 0x08];

/// Where it updates its window's frame when it changes size, such as when a character
/// enters the world.
const UPDATE_FRAME_ADDRESS: usize = 0x0043_a591;
/// `push SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE`, for `SetWindowPos`.
const UPDATE_FRAME: [u8; 2] = [0x6a, 0x27];
/// The same with SWP_NOACTIVATE.
const UPDATE_FRAME_INACTIVE: [u8; 2] = [0x6a, 0x37];
/// Where it then gives the window its new size.
const RESIZE_ADDRESS: usize = 0x0043_a6f5;
/// `push SWP_NOCOPYBITS`, for `SetWindowPos`.
const RESIZE: [u8; 5] = [0x68, 0x00, 0x01, 0x00, 0x00];
/// The same with SWP_NOACTIVATE.
const RESIZE_INACTIVE: [u8; 5] = [0x68, 0x10, 0x01, 0x00, 0x00];

/// Where it focuses its window when a mouse button goes down there.
const FOCUS_ADDRESS: usize = 0x0043_9ab4;
/// `SetFocus(window)`.
const FOCUS: [u8; 12] = [
    0xa1, 0xa4, 0x81, 0x83, 0x00, 0x50, 0xff, 0x15, 0x54, 0x34, 0x79, 0x00,
];
/// A `jmp` past it.
const SKIP_FOCUS: [u8; 12] = [
    0xeb, 0x0a, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
];

/// Show the window without activating it, and don't activate it later, except when it's
/// clicked, which Wine does itself. The client would also do it when it changes size and, with
/// newer versions of Wine, when it's sent a click by the launcher.
const STAY_INACTIVE: [Patch; 4] = [
    (SHOW_WINDOW_ADDRESS, &SHOW_WINDOW, &SHOW_IN_BACKGROUND),
    (UPDATE_FRAME_ADDRESS, &UPDATE_FRAME, &UPDATE_FRAME_INACTIVE),
    (RESIZE_ADDRESS, &RESIZE, &RESIZE_INACTIVE),
    (FOCUS_ADDRESS, &FOCUS, &SKIP_FOCUS),
];

/// Make a suspended client open its window without taking the keyboard, in a way that lets
/// it become active later. Its window is disabled, so the caller has to enable it once it
/// has been open for a moment. Fails without changing anything if the client isn't the build
/// we know.
///
/// Not activating the window isn't enough under Wine on Linux. Window managers focus new
/// windows themselves, and older versions of Wine don't tell them not to. But they leave
/// disabled windows alone, as Wine says those don't take input.
pub fn open_inactive(process_handle: HANDLE) -> Result<()> {
    let mut patches = STAY_INACTIVE.to_vec();
    // Last, so that the window is only disabled if all of this worked.
    patches.push((ADD_VISIBLE_ADDRESS, &ADD_VISIBLE, &ADD_DISABLED));
    patch_opening(process_handle, &patches)
}

/// Make a suspended client open its window without taking the keyboard or coming to the
/// front, under Wine on macOS, in a way that lets it become active later. Fails without
/// changing the client's code if it isn't the build we know.
///
/// Wine makes a program a Mac app when it first shows a window, and brings it to the front
/// then, unless that window has WS_EX_NOACTIVATE. So first show one that does, for a moment.
/// The game's own window can't have that style, even if it's removed later: until then, the
/// window takes the keyboard without the client being in front.
pub fn open_inactive_on_mac(process_handle: HANDLE) -> Result<()> {
    let code = unsafe {
        VirtualAllocEx(
            process_handle,
            None,
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    };
    anyhow::ensure!(!code.is_null(), "VirtualAllocEx failed");
    let address = code as u32;
    let bytes = create_after_another(address);
    unsafe {
        WriteProcessMemory(
            process_handle,
            code,
            bytes.as_ptr() as *const _,
            bytes.len(),
            None,
        )
    }
    .context("Failed to write how the client opens its window")?;

    // `call` it, and `nop`s.
    let mut create = [0xe8, 0, 0, 0, 0, 0x90, 0x90, 0x90];
    let next = CREATE_WINDOW_ADDRESS as u32 + 5;
    create[1..5].copy_from_slice(&address.wrapping_sub(next).to_le_bytes());
    let mut patches = STAY_INACTIVE.to_vec();
    patches.push((CREATE_WINDOW_ADDRESS, &CREATE_WINDOW, &create));
    patch_opening(process_handle, &patches)
}

/// Code for `address` that shows and closes a window that can't become active, and then does
/// what `CREATE_WINDOW` does.
fn create_after_another(address: u32) -> Vec<u8> {
    #[rustfmt::skip]
    let mut code = vec![
        // `CreateWindowExA(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, "STATIC", null, WS_POPUP,
        // 0, 0, 1, 1, null, null, null, null)`
        0x6a, 0x00, 0x6a, 0x00, 0x6a, 0x00, 0x6a, 0x00,
        0x6a, 0x01, 0x6a, 0x01, 0x6a, 0x00, 0x6a, 0x00,
        0x68, 0x00, 0x00, 0x00, 0x80,
        0x6a, 0x00,
        0x68, 0x00, 0x00, 0x00, 0x00, // The class, filled in below.
        0x68, 0x80, 0x00, 0x00, 0x08,
        0xff, 0x15, 0xe0, 0x34, 0x79, 0x00,
        // `push eax`, `ShowWindow(eax, SW_SHOWNOACTIVATE)` and `call [DestroyWindow]`
        0x50, 0x6a, 0x04, 0x50, 0xff, 0x15, 0xdc, 0x34, 0x79, 0x00,
        0xff, 0x15, 0xcc, 0x34, 0x79, 0x00,
        // `pop eax`, `push 0`, `push eax` and `jmp [CreateWindowExA]`
        0x58, 0x6a, 0x00, 0x50, 0xff, 0x25, 0xe0, 0x34, 0x79, 0x00,
    ];
    let class = address + code.len() as u32;
    code[24..28].copy_from_slice(&class.to_le_bytes());
    code.extend(b"STATIC\0");
    code
}

/// An address, what's there, and what to put there.
type Patch<'a> = (usize, &'a [u8], &'a [u8]);

/// Replace code in how the client opens its window. Changes nothing unless all of it is as
/// expected.
fn patch_opening(process_handle: HANDLE, patches: &[Patch]) -> Result<()> {
    for &(address, original, _) in patches {
        let mut found = vec![0u8; original.len()];
        unsafe {
            ReadProcessMemory(
                process_handle,
                address as *const _,
                found.as_mut_ptr() as *mut _,
                found.len(),
                None,
            )
        }
        .context("Failed to read how the client opens its window")?;
        anyhow::ensure!(
            found == original,
            "Unknown acclient.exe build: can't open it in the background"
        );
    }
    for &(address, _, patched) in patches {
        unsafe {
            WriteProcessMemory(
                process_handle,
                address as *const _,
                patched.as_ptr() as *const _,
                patched.len(),
                None,
            )
        }
        .context("Failed to patch how the client opens its window")?;
    }
    Ok(())
}

/// Find the IDs of all running processes with the given executable name, ignoring case
pub fn find_processes(executable_name: &str) -> Result<Vec<u32>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .context("Failed to list processes")?;
    let _guard = HandleGuard(snapshot);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut pids = vec![];
    let mut next = unsafe { Process32FirstW(snapshot, &mut entry) };
    while next.is_ok() {
        if wide_to_string(&entry.szExeFile).eq_ignore_ascii_case(executable_name) {
            pids.push(entry.th32ProcessID);
        }
        next = unsafe { Process32NextW(snapshot, &mut entry) };
    }

    Ok(pids)
}

/// Check whether a process has already loaded the DLL at the given absolute path
fn is_dll_loaded(pid: u32, dll_path: &str) -> Result<bool> {
    let snapshot =
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }
            .with_context(|| format!("Failed to list the DLLs loaded in process {pid}"))?;
    let _guard = HandleGuard(snapshot);

    let mut entry = MODULEENTRY32W {
        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    let mut next = unsafe { Module32FirstW(snapshot, &mut entry) };
    while next.is_ok() {
        if wide_to_string(&entry.szExePath).eq_ignore_ascii_case(dll_path) {
            return Ok(true);
        }
        next = unsafe { Module32NextW(snapshot, &mut entry) };
    }

    Ok(false)
}

/// Convert a null-terminated UTF-16 buffer to a string
fn wide_to_string(buffer: &[u16]) -> String {
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

/// Inject a DLL into a running process, given its ID
///
/// Fails if the process already loaded the DLL: Windows wouldn't load it again,
/// and calling its startup function twice may not be safe.
///
/// # Arguments
/// * `pid` - ID of the target process
/// * `dll_path` - Absolute path to the DLL to inject
/// * `dll_function` - Optional name of a function to execute in the DLL after injection
pub fn inject_into_pid(pid: u32, dll_path: &str, dll_function: Option<&str>) -> Result<()> {
    if is_dll_loaded(pid, dll_path)? {
        anyhow::bail!("Process {pid} has already loaded {dll_path}");
    }

    let process_handle = unsafe {
        OpenProcess(
            PROCESS_CREATE_THREAD
                | PROCESS_QUERY_INFORMATION
                | PROCESS_VM_OPERATION
                | PROCESS_VM_READ
                | PROCESS_VM_WRITE,
            false,
            pid,
        )
    }
    .with_context(|| format!("Failed to open process {pid}"))?;
    let _guard = HandleGuard(process_handle);

    inject_into_process(process_handle, dll_path, dll_function)
}

/// It didn't load the DLL in time, but still could.
#[derive(Debug)]
pub struct LoadTimeout {
    /// A handle to the thread that's loading it, for the caller to close.
    pub thread: isize,
}

impl std::fmt::Display for LoadTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "The client is taking too long to load the DLL")
    }
}

impl std::error::Error for LoadTimeout {}

/// How long a process gets to load a DLL, in milliseconds.
const LOAD_TIME: u32 = 60_000;

/// Inject a DLL into an existing process
///
/// # Arguments
/// * `process_handle` - Handle to the target process
/// * `dll_path` - Absolute path to the DLL to inject
/// * `dll_function` - Optional name of a function to execute in the DLL after injection
///
/// # Returns
/// * `Ok(())` if successful
/// * `Err` with details if any step fails
pub fn inject_into_process(
    process_handle: HANDLE,
    dll_path: &str,
    dll_function: Option<&str>,
) -> Result<()> {
    let dll_path_cstring = CString::new(dll_path).context("Failed to create DLL path CString")?;
    let dll_path_bytes = dll_path_cstring.as_bytes_with_nul();
    let dll_path_size = dll_path_bytes.len();

    println!("DLL path: {:?}", dll_path);
    println!("DLL path bytes: {:?}", dll_path_bytes);
    println!("DLL path size: {}", dll_path_size);

    // Allocate memory in the target process for the DLL path
    let alloc_mem_address = unsafe {
        VirtualAllocEx(
            process_handle,
            None,
            dll_path_size,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };

    if alloc_mem_address.is_null() {
        return Err(anyhow::anyhow!("VirtualAllocEx failed"));
    }

    // Ensure we free the memory even if subsequent operations fail
    let guard = MemoryGuard {
        process_handle,
        address: alloc_mem_address,
        size: dll_path_size,
    };

    // Write the DLL path to the allocated memory
    let mut bytes_written = 0;
    let success = unsafe {
        WriteProcessMemory(
            process_handle,
            alloc_mem_address,
            dll_path_bytes.as_ptr() as *const _,
            dll_path_size,
            Some(&mut bytes_written),
        )
    };

    if success.is_err() {
        return Err(anyhow::anyhow!("WriteProcessMemory failed"));
    }

    // Get the address of LoadLibraryA from kernel32.dll
    let kernel32_cstring = CString::new("kernel32.dll")?;
    let kernel32_handle =
        unsafe { GetModuleHandleA(PCSTR(kernel32_cstring.as_ptr() as *const u8)) }
            .context("GetModuleHandleA failed for kernel32.dll")?;

    let load_library_cstring = CString::new("LoadLibraryA")?;
    let load_library_addr = unsafe {
        GetProcAddress(
            kernel32_handle,
            PCSTR(load_library_cstring.as_ptr() as *const u8),
        )
    }
    .context("GetProcAddress failed for LoadLibraryA")?;

    // Create a remote thread that calls LoadLibraryA with the DLL path
    let remote_thread_handle = unsafe {
        CreateRemoteThread(
            process_handle,
            None,
            0,
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
            >(load_library_addr)),
            Some(alloc_mem_address),
            0,
            None,
        )
    }
    .context("CreateRemoteThread failed")?;

    // Ensure we close the thread handle
    let thread_guard = HandleGuard(remote_thread_handle);

    // A client that's running can be stuck, and then this never ends.
    let waited = unsafe { WaitForSingleObject(remote_thread_handle, LOAD_TIME) };
    if waited != WAIT_OBJECT_0 {
        // The thread may still read it.
        std::mem::forget(guard);
        let thread = remote_thread_handle.0 as isize;
        std::mem::forget(thread_guard);
        return Err(LoadTimeout { thread }.into());
    }

    // Get the exit code (which is the base address of the loaded DLL)
    let mut injected_dll_address: u32 = 0;
    let success = unsafe { GetExitCodeThread(remote_thread_handle, &mut injected_dll_address) };

    if success.is_err() {
        return Err(anyhow::anyhow!("GetExitCodeThread failed"));
    }

    println!("Injected DLL base address: 0x{:X}", injected_dll_address);

    if injected_dll_address == 0 {
        return Err(anyhow::anyhow!(
            "DLL injection failed - LoadLibraryA returned 0"
        ));
    }

    // If we have a function to execute, call it
    if let Some(function_name) = dll_function {
        execute_function(
            process_handle,
            injected_dll_address,
            dll_path,
            function_name,
        )?;
    }

    Ok(())
}

/// Execute a function in an injected DLL
///
/// # Arguments
/// * `process_handle` - Handle to the target process
/// * `injected_dll_address` - Base address of the injected DLL in the target process
/// * `dll_path` - Absolute path to the DLL (used to load it locally to find the function)
/// * `function_name` - Name of the function to execute
///
/// # Returns
/// * `Ok(())` if successful
/// * `Err` with details if any step fails
fn execute_function(
    process_handle: HANDLE,
    injected_dll_address: u32,
    dll_path: &str,
    function_name: &str,
) -> Result<()> {
    let dll_path_cstring = CString::new(dll_path)?;
    let function_name_cstring = CString::new(function_name)?;

    // Load the DLL locally to get the function address
    let library_address = unsafe { LoadLibraryA(PCSTR(dll_path_cstring.as_ptr() as *const u8)) }
        .context("LoadLibraryA failed when loading DLL locally")?;

    // Ensure we free the library
    let _lib_guard = LibraryGuard(library_address);

    // Get the function address
    let function_address = unsafe {
        GetProcAddress(
            library_address,
            PCSTR(function_name_cstring.as_ptr() as *const u8),
        )
    }
    .context(format!(
        "GetProcAddress failed for function '{}'",
        function_name
    ))?;

    println!("Local library base: 0x{:X}", library_address.0 as usize);
    println!(
        "Function address (local): 0x{:X}",
        function_address as usize
    );

    // Calculate the offset of the function from the DLL base
    let function_offset = function_address as usize - library_address.0 as usize;

    // Calculate the address to execute in the target process
    let address_to_execute = injected_dll_address as usize + function_offset;

    println!(
        "DLL injection summary: function='{}' local_base=0x{:X} func_addr=0x{:X} offset=0x{:X} remote_base=0x{:X} remote_addr=0x{:X}",
        function_name,
        library_address.0 as usize,
        function_address as usize,
        function_offset,
        injected_dll_address,
        address_to_execute
    );

    // Execute the function in the remote process
    execute_at_address(process_handle, address_to_execute as *const ())?;

    Ok(())
}

/// Execute code at a specific address in a remote process
///
/// # Arguments
/// * `process_handle` - Handle to the target process
/// * `address_to_execute` - Address of the code to execute
///
/// # Returns
/// * `Ok(())` if successful
/// * `Err` with details if any step fails
fn execute_at_address(process_handle: HANDLE, address_to_execute: *const ()) -> Result<()> {
    // Create a remote thread at the specified address
    let remote_thread_handle = unsafe {
        CreateRemoteThread(
            process_handle,
            None,
            0,
            Some(std::mem::transmute::<
                *const (),
                unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
            >(address_to_execute)),
            None,
            0,
            None,
        )
    }
    .context("CreateRemoteThread failed for function execution")?;

    // Ensure we close the thread handle
    let _thread_guard = HandleGuard(remote_thread_handle);

    // Wait for the thread to complete
    let wait_result = unsafe { WaitForSingleObject(remote_thread_handle, INFINITE) };

    if wait_result != WAIT_OBJECT_0 {
        return Err(anyhow::anyhow!("WaitForSingleObject failed"));
    }

    // Get the exit code
    let mut exit_code: u32 = 0;
    let success = unsafe { GetExitCodeThread(remote_thread_handle, &mut exit_code) };

    if success.is_err() {
        return Err(anyhow::anyhow!(
            "GetExitCodeThread failed for function execution"
        ));
    }

    println!(
        "Remote thread exit code: 0x{:X} (decimal: {})",
        exit_code, exit_code
    );

    // Mag-ACClientLauncher takes 0 as failure. We don't know that every DLL does, and
    // an error here would stop the client from starting, so only warn.
    if exit_code == 0 {
        println!("Warning: the function returned 0, which may mean that it failed");
    }

    Ok(())
}
