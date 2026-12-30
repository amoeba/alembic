// Cork is a Windows executable that can be built for either:
// - i686-pc-windows-msvc (32-bit MSVC, native Windows build)
// - x86_64-pc-windows-gnu (64-bit MinGW, cross-compile from Linux/macOS)
// - i686-pc-windows-gnu (32-bit MinGW, cross-compile from Linux/macOS)
#[cfg(not(target_os = "windows"))]
compile_error!("cork can only be built for Windows targets");

#[cfg(target_os = "windows")]
mod dll;
#[cfg(target_os = "windows")]
mod memory;
#[cfg(target_os = "windows")]
mod relay;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use libalembic::command_line::Login;
use std::path::Path;
#[cfg(target_os = "windows")]
use std::time::Duration;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;

#[cfg(not(all(target_os = "windows", target_env = "msvc")))]
#[allow(unused_imports)]
use std::process::Command;

#[derive(Parser)]
#[command(name = "cork")]
#[command(about = "AC client launcher utility for Alembic", long_about = None)]
struct Args {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch a new AC client with optional DLL injection
    Launch {
        /// Path to acclient.exe
        #[arg(long)]
        client: String,

        /// Server hostname
        #[arg(long)]
        hostname: String,

        /// Server port
        #[arg(long)]
        port: String,

        /// Account username
        #[arg(long, allow_hyphen_values = true)]
        account: String,

        /// Account password
        #[arg(
            long,
            allow_hyphen_values = true,
            required_unless_present = "ticket",
            conflicts_with = "ticket"
        )]
        password: Option<String>,

        /// Login ticket, instead of a password. Only for servers that take tickets
        #[arg(long, allow_hyphen_values = true)]
        ticket: Option<String>,

        /// Path to DLL to inject (e.g., C:\\Program Files (x86)\\Decal 3.0\\Inject.dll)
        #[arg(long)]
        dll: Option<String>,

        /// Optional function name to execute in the DLL after injection (e.g., "DecalStartup")
        #[arg(long)]
        function: Option<String>,

        /// Open the DAT files read-only, so several clients can share one install
        #[arg(long)]
        rodat: bool,

        /// Allow this client to start while others are running. Implies --rodat.
        #[arg(long)]
        multi: bool,

        /// Also inject Alembic's own DLL, alembic.dll, from the folder cork is in
        #[arg(long)]
        alembic_dll: bool,

        /// Don't bring the client to the front when it opens
        #[arg(long)]
        background: bool,

        /// Open the client without taking the keyboard from the window that has it. Unlike
        /// with --background, clicking the client activates it as usual.
        #[arg(long, conflicts_with = "background")]
        inactive: bool,
    },

    /// Launch a DirectX demo client without the game's login or patches
    LaunchDemo {
        /// Path to demo.exe
        #[arg(long)]
        client: String,

        /// Name to show in the demo panel
        #[arg(long)]
        name: Option<String>,

        /// Don't bring the demo to the front when it opens
        #[arg(long)]
        background: bool,

        /// Open the demo without taking the keyboard from the window that has it
        #[arg(long, conflicts_with = "background")]
        inactive: bool,
    },

    /// Pass input to running clients, whether or not they're focused. See relay.rs.
    #[cfg(target_os = "windows")]
    Relay,

    /// Inject a DLL into the AC client that's already running
    Inject {
        /// Path to DLL to inject (e.g., C:\\Program Files (x86)\\Decal 3.0\\Inject.dll)
        #[arg(long)]
        dll: String,

        /// Optional function name to execute in the DLL after injection (e.g., "DecalStartup")
        #[arg(long)]
        function: Option<String>,
    },
}

#[cfg(target_os = "windows")]
fn verify_dll(dll: &str) -> Result<()> {
    let dll_file = Path::new(dll);
    if !dll_file.exists() {
        anyhow::bail!(
            "ERROR: DLL not found at path: {}\nPlease verify the --dll path is correct.",
            dll
        );
    }
    if !dll_file.is_file() {
        anyhow::bail!(
            "ERROR: DLL path exists but is not a file: {}\nPlease provide a path to a valid DLL file.",
            dll
        );
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn launch_client_with_injection(
    client_path: &str,
    hostname: &str,
    port: &str,
    account: &str,
    login: Login<'_>,
    dll_path: Option<&str>,
    dll_function: Option<&str>,
    rodat: bool,
    multi: bool,
    alembic_dll: bool,
    background: bool,
    inactive: bool,
) -> Result<()> {
    if dll_path.is_some() || alembic_dll {
        println!("Cork: Launching AC client with DLL injection");
    } else {
        println!("Cork: Launching AC client (no DLL injection)");
    }
    println!("  Client: {}", client_path);
    println!("  Server: {}:{}", hostname, port);
    println!("  Account: {}", account);

    if let Some(dll) = dll_path {
        println!("  DLL: {}", dll);
        if let Some(func) = dll_function {
            println!("  Function: {}", func);
        }
    }

    // Verify that acclient.exe exists
    let client_file = Path::new(client_path);
    if !client_file.exists() {
        anyhow::bail!(
            "ERROR: AC client executable not found at path: {}\nPlease verify the --client path is correct.",
            client_path
        );
    }
    if !client_file.is_file() {
        anyhow::bail!(
            "ERROR: AC client path exists but is not a file: {}\nPlease provide a path to acclient.exe",
            client_path
        );
    }

    // Verify that the DLL exists (if provided)
    if let Some(dll) = dll_path {
        verify_dll(dll)?;
    }

    let alembic_dll = if alembic_dll {
        let path = std::env::current_exe()?.with_file_name("alembic.dll");
        anyhow::ensure!(path.exists(), "DLL not found at path: {}", path.display());
        println!("  Alembic's DLL: {}", path.display());
        Some(path)
    } else {
        None
    };

    // Build the command line arguments
    let mut arguments = libalembic::command_line::arguments_for(hostname, port, account, login)?;
    if rodat || multi {
        // A bare flag: the client only opens the files read-only if it has no value,
        // so "-rodat on" would turn it off.
        arguments.push_str(" -rodat");
    }

    println!("\nStarting process...");

    let mut disabled = false;
    let pid = libalembic::injector::launch_suspended(client_path, &arguments, |process| {
        if multi {
            libalembic::injector::allow_multiple_clients(process)?;
        }
        // Coming to the front is a nuisance, but no reason not to start.
        if background && let Err(error) = libalembic::injector::open_in_background(process) {
            println!("Warning: {error:#}");
        }
        if inactive {
            match libalembic::injector::open_inactive(process) {
                Ok(()) => disabled = true,
                Err(error) => println!("Warning: {error:#}"),
            }
        }
        if let Some(dll) = &alembic_dll {
            let dll = dll.to_str().context("Path to alembic.dll isn't Unicode")?;
            libalembic::injector::inject_into_process(process, dll, None)?;
        }
        if let Some(dll) = dll_path {
            libalembic::injector::inject_into_process(process, dll, dll_function)?;
        }
        Ok(())
    })?;
    println!("Client launched successfully!");
    // Read by the wall launcher, to match clients with accounts.
    println!("PID {pid}");

    if disabled {
        enable_when_open(pid)?;
    }
    Ok(())
}

/// Launch a DirectX demo client, optionally in the background or inactive.
#[cfg(target_os = "windows")]
fn launch_demo(
    client_path: &str,
    name: Option<&str>,
    background: bool,
    inactive: bool,
) -> Result<()> {
    let client_file = Path::new(client_path);
    anyhow::ensure!(
        client_file.is_file(),
        "ERROR: demo executable not found at path: {client_path}"
    );

    let mut arguments = String::new();
    if let Some(name) = name {
        arguments.push_str("-a ");
        arguments.push_str(&libalembic::command_line::quote(name));
    }
    if background {
        arguments.push_str(" -background");
    }
    if inactive {
        arguments.push_str(" -inactive");
    }

    let pid =
        libalembic::injector::launch_suspended_wide(client_path, arguments.trim_start(), |_| {
            Ok(())
        })?;
    println!("Client launched successfully!");
    println!("PID {pid}");
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch_demo(
    _client_path: &str,
    _name: Option<&str>,
    _background: bool,
    _inactive: bool,
) -> Result<()> {
    anyhow::bail!("Cork client launching is only supported on Windows");
}

/// How long a client's window stays disabled once it's open: enough for the window manager
/// to have decided not to focus it, even when it's busy.
#[cfg(target_os = "windows")]
const DISABLED_TIME: Duration = Duration::from_secs(2);

/// Wait for a client started with `open_inactive` to open its window, and enable that.
///
/// Prints nothing, as whoever launched the client may have gone by now. Ctrl-C in a terminal
/// doesn't leave the window disabled: under Wine it ends the client along with us.
#[cfg(target_os = "windows")]
fn enable_when_open(pid: u32) -> Result<()> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsWindowVisible};

    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
        .context("Failed to wait for the client's window")?;
    // Until it exits, however long it takes.
    while unsafe { WaitForSingleObject(process, 100) } == WAIT_TIMEOUT {
        let window = relay::client_windows().get(&pid).copied();
        let Some(window) = window.map(|window| HWND(window as *mut _)) else {
            continue;
        };
        // Not any message box it shows first.
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(window, &mut class) } as usize;
        let is_game = String::from_utf16_lossy(&class[..length]) == "Turbine Device Class";
        if is_game && unsafe { IsWindowVisible(window) }.as_bool() {
            std::thread::sleep(DISABLED_TIME);
            let _ = unsafe { EnableWindow(window, true) };
            break;
        }
    }
    unsafe { CloseHandle(process) }.ok();
    Ok(())
}

#[cfg(target_os = "windows")]
fn inject_into_running_client(dll_path: &str, dll_function: Option<&str>) -> Result<()> {
    const CLIENT_EXE: &str = "acclient.exe";

    verify_dll(dll_path)?;
    // The client loads the DLL, and its working directory differs from ours.
    let dll_path = std::path::absolute(dll_path)?;
    let dll_path = dll_path.to_str().context("DLL path is not valid UTF-8")?;

    let pids = libalembic::injector::find_processes(CLIENT_EXE)?;
    let pid = match pids[..] {
        [pid] => pid,
        [] => anyhow::bail!("{CLIENT_EXE} is not running. Launch the client first."),
        _ => anyhow::bail!(
            "{} copies of {CLIENT_EXE} are running (process IDs {}). \
             Close all but the one to inject into.",
            pids.len(),
            pids.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };

    println!("Cork: Injecting into {CLIENT_EXE} (process ID {pid})");
    libalembic::injector::inject_into_pid(pid, dll_path, dll_function)?;
    println!("DLL injected successfully!");

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn inject_into_running_client(_dll_path: &str, _dll_function: Option<&str>) -> Result<()> {
    anyhow::bail!("Cork injection is only supported on Windows");
}

#[cfg(not(target_os = "windows"))]
fn launch_client_with_injection(
    _client_path: &str,
    _hostname: &str,
    _port: &str,
    _account: &str,
    _login: Login<'_>,
    _dll_path: Option<&str>,
    _dll_function: Option<&str>,
    _rodat: bool,
    _multi: bool,
    _alembic_dll: bool,
    _background: bool,
    _inactive: bool,
) -> Result<()> {
    anyhow::bail!("Cork client launching is only supported on Windows");
}

fn main() -> Result<()> {
    let args = Args::parse();

    match args.command {
        Commands::Launch {
            client,
            hostname,
            port,
            account,
            password,
            ticket,
            dll,
            function,
            rodat,
            multi,
            alembic_dll,
            background,
            inactive,
        } => launch_client_with_injection(
            &client,
            &hostname,
            &port,
            &account,
            match (&password, &ticket) {
                (_, Some(ticket)) => Login::Ticket(ticket),
                (password, None) => Login::Password(password.as_deref().unwrap_or_default()),
            },
            dll.as_deref(),
            function.as_deref(),
            rodat,
            multi,
            alembic_dll,
            background,
            inactive,
        ),
        Commands::LaunchDemo {
            client,
            name,
            background,
            inactive,
        } => launch_demo(&client, name.as_deref(), background, inactive),
        Commands::Inject { dll, function } => inject_into_running_client(&dll, function.as_deref()),
        #[cfg(target_os = "windows")]
        Commands::Relay => relay::run(),
    }
}
