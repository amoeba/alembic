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
use std::path::Path;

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
        #[arg(long, allow_hyphen_values = true)]
        password: String,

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
    },

    /// Pass input to running clients, whether or not they're focused. See relay.rs.
    #[cfg(target_os = "windows")]
    Relay,
}

#[cfg(target_os = "windows")]
fn launch_client_with_injection(
    client_path: &str,
    hostname: &str,
    port: &str,
    account: &str,
    password: &str,
    dll_path: Option<&str>,
    dll_function: Option<&str>,
    rodat: bool,
    multi: bool,
    alembic_dll: bool,
    background: bool,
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
    let mut arguments =
        libalembic::command_line::login_arguments(hostname, port, account, password)?;
    if rodat || multi {
        // A bare flag: the client only opens the files read-only if it has no value,
        // so "-rodat on" would turn it off.
        arguments.push_str(" -rodat");
    }

    println!("\nStarting process...");

    let pid = libalembic::injector::launch_suspended(client_path, &arguments, |process| {
        if multi {
            libalembic::injector::allow_multiple_clients(process)?;
        }
        // Coming to the front is a nuisance, but no reason not to start.
        if background && let Err(error) = libalembic::injector::open_in_background(process) {
            println!("Warning: {error:#}");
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

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn launch_client_with_injection(
    _client_path: &str,
    _hostname: &str,
    _port: &str,
    _account: &str,
    _password: &str,
    _dll_path: Option<&str>,
    _dll_function: Option<&str>,
    _rodat: bool,
    _multi: bool,
    _alembic_dll: bool,
    _background: bool,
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
            dll,
            function,
            rodat,
            multi,
            alembic_dll,
            background,
        } => launch_client_with_injection(
            &client,
            &hostname,
            &port,
            &account,
            &password,
            dll.as_deref(),
            function.as_deref(),
            rodat,
            multi,
            alembic_dll,
            background,
        ),
        #[cfg(target_os = "windows")]
        Commands::Relay => relay::run(),
    }
}
