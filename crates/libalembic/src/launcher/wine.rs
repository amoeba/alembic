#![cfg(not(all(target_os = "windows", target_env = "msvc")))]

use std::{
    num::NonZero,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::{
    client_config::{ClientConfig, WineClientConfig},
    command_line::login_arguments,
    inject_config::InjectConfig,
    launcher::traits::ClientLauncher,
    scanner::windows_to_unix_path,
    settings::{Account, ClientConfigType, ServerInfo},
};

/// Find cork.exe - try multiple locations for dev vs release
pub fn find_cork() -> Result<PathBuf, std::io::Error> {
    std::env::current_exe()
        .ok()
        .and_then(|exe_path| {
            let parent = exe_path.parent()?;

            // Strategy 1: Same directory as executable (release/installed)
            let same_dir = parent.join("cork.exe");
            if same_dir.exists() {
                return Some(same_dir);
            }

            // Strategy 2: Development mode - look in cargo target directory
            // e.g., if exe is at target/debug/desktop, look for target/i686-pc-windows-gnu/debug/cork.exe
            // Try matching build type first (debug/release), then try the other
            if let Some(target_dir) = parent.parent() {
                let build_type = parent.file_name()?; // "debug" or "release"

                // Try same build type first
                let same_type_path = target_dir
                    .join("i686-pc-windows-gnu")
                    .join(build_type)
                    .join("cork.exe");
                if same_type_path.exists() {
                    return Some(same_type_path);
                }

                // Fall back to opposite build type
                let other_type = if build_type == "debug" { "release" } else { "debug" };
                let other_type_path = target_dir
                    .join("i686-pc-windows-gnu")
                    .join(other_type)
                    .join("cork.exe");
                if other_type_path.exists() {
                    return Some(other_type_path);
                }
            }

            None
        })
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cork.exe not found. Expected in same directory as executable or target/i686-pc-windows-gnu/[debug|release]/",
            )
        })
}

/// A command that runs cork in a client's Wine prefix. Add cork's arguments to it.
pub fn cork_command(client: &WineClientConfig) -> Result<Command, std::io::Error> {
    let mut command = wine_command(client);
    command.arg(find_cork()?);
    Ok(command)
}

/// A command that runs a program in a client's Wine prefix. Add the program to it.
pub fn wine_command(client: &WineClientConfig) -> Command {
    let launch = &client.launch_command;
    let mut command = Command::new(&launch.program);
    command.args(&launch.args).envs(&launch.env);
    if !launch.env.contains_key("WINEDEBUG") {
        command.env("WINEDEBUG", "-all");
    }
    command
}

pub struct WineLauncherImpl {
    config: WineClientConfig,
    inject_config: Option<InjectConfig>,
    server_info: ServerInfo,
    account_info: Account,
}

impl ClientLauncher for WineLauncherImpl {
    fn new(
        client_config: ClientConfigType,
        inject_config: Option<InjectConfig>,
        server_info: ServerInfo,
        account_info: Account,
    ) -> Self {
        let config = match client_config {
            ClientConfigType::Wine(wine_config) => wine_config,
            _ => panic!("Wine launcher requires a Wine client configuration"),
        };

        Self {
            config,
            inject_config,
            server_info,
            account_info,
        }
    }

    fn launch(&mut self) -> Result<NonZero<u32>, std::io::Error> {
        // Cork checks this too, but only we can tell the user.
        login_arguments(
            &self.server_info.hostname,
            &self.server_info.port,
            &self.account_info.username,
            &self.account_info.password,
        )
        .map_err(std::io::Error::other)?;

        println!("Launching new client via Wine...");

        let cork_path = find_cork()?;

        let client_exe = self.config.client_path().display().to_string();
        let launch_cmd = &self.config.launch_command;

        // Verify paths exist on the host filesystem before launching
        if let Some(prefix_str) = launch_cmd.env.get("WINEPREFIX") {
            let prefix = std::path::Path::new(prefix_str);

            if let Ok(unix_client) = windows_to_unix_path(prefix, self.config.client_path())
                && !unix_client.exists()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "Client executable not found in wine prefix: {}",
                        unix_client.display()
                    ),
                ));
            }

            if let Some(inject_config) = &self.inject_config
                && let Ok(unix_dll) = windows_to_unix_path(prefix, &inject_config.dll_path)
                && !unix_dll.exists()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("DLL not found in wine prefix: {}", unix_dll.display()),
                ));
            }
        }

        // Build command: program + pre-args + cork + cork-args
        let mut cmd = Command::new(&launch_cmd.program);

        // Add pre-args (e.g., "run", "--command=wine", "net.lutris.Lutris" for flatpak)
        for arg in &launch_cmd.args {
            cmd.arg(arg);
        }

        // Set environment variables on the process
        for (key, value) in &launch_cmd.env {
            cmd.env(key, value);
        }

        // Suppress Wine fixme debug spam unless the user explicitly set WINEDEBUG
        if !launch_cmd.env.contains_key("WINEDEBUG") {
            cmd.env("WINEDEBUG", "-fixme");
        }

        // Add cork.exe path
        cmd.arg(cork_path.to_str().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid cork path")
        })?);

        // Add cork subcommand and arguments
        cmd.arg("launch")
            .arg("--client")
            .arg(&client_exe)
            .arg("--hostname")
            .arg(&self.server_info.hostname)
            .arg("--port")
            .arg(&self.server_info.port)
            .arg("--account")
            .arg(&self.account_info.username)
            .arg("--password")
            .arg(&self.account_info.password);

        // Add DLL injection parameters if configured
        if let Some(inject_config) = &self.inject_config {
            cmd.arg("--dll")
                .arg(inject_config.dll_path.display().to_string());

            if let Some(func) = &inject_config.startup_function {
                cmd.arg("--function").arg(func);
            }
        }

        // For debugging: inherit stdout/stderr so we can see cork's output
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        // Print launch info
        println!("Launching...");
        println!("  Program: {}", launch_cmd.program.display());
        if !launch_cmd.args.is_empty() {
            println!("  Args: {}", launch_cmd.args.join(" "));
        }
        println!("  Cork: {}", cork_path.display());
        println!("  Client: {}", client_exe);
        println!(
            "  Server: {}:{}",
            self.server_info.hostname, self.server_info.port
        );
        println!("  Account: {}", self.account_info.username);
        if !launch_cmd.env.is_empty() {
            println!("  Environment:");
            for (key, value) in &launch_cmd.env {
                println!("    {}={}", key, value);
            }
        }
        if let Some(inject_config) = &self.inject_config {
            println!("  DLL: {}", inject_config.dll_path.display());
            if let Some(func) = &inject_config.startup_function {
                println!("  Function: {}", func);
            }
        }

        // Print full debug command for troubleshooting
        println!();
        println!("=== Debug: Full Command ===");

        // Print environment variables
        if !launch_cmd.env.is_empty() {
            print!("env ");
            for (key, value) in &launch_cmd.env {
                if value.contains(' ') || value.contains('$') {
                    print!("{}=\"{}\" ", key, value);
                } else {
                    print!("{}={} ", key, value);
                }
            }
        }

        // Print program
        print!("\"{}\" ", launch_cmd.program.display());

        // Print pre-args
        for arg in &launch_cmd.args {
            if arg.contains(' ') {
                print!("\"{}\" ", arg);
            } else {
                print!("{} ", arg);
            }
        }

        // Print cork.exe path and arguments
        print!("\"{}\" ", cork_path.display());
        print!("launch ");
        print!("--client \"{}\" ", client_exe);
        print!("--hostname {} ", self.server_info.hostname);
        print!("--port {} ", self.server_info.port);
        print!("--account {} ", self.account_info.username);
        print!("--password <hidden> ");

        if let Some(inject_config) = &self.inject_config {
            print!("--dll \"{}\" ", inject_config.dll_path.display());
            if let Some(func) = &inject_config.startup_function {
                print!("--function {} ", func);
            }
        }
        println!();
        println!("===========================");
        println!();

        let mut child = cmd.spawn()?;
        let unix_pid = child.id();
        // It stays around as a zombie until somebody waits for it.
        std::thread::spawn(move || child.wait());

        Ok(NonZero::new(unix_pid).unwrap())
    }

    fn find_or_launch(&mut self) -> Result<NonZero<u32>, std::io::Error> {
        println!("find_or_launch not implemented in Wine mode, just calling launch() instead");
        self.launch()
    }

    fn inject(&mut self) -> Result<(), anyhow::Error> {
        println!("Wine DLL injection is handled via cork during launch");
        Ok(())
    }

    fn eject(&mut self) -> Result<(), anyhow::Error> {
        println!("DLL ejection not implemented in Wine mode");
        Ok(())
    }
}
