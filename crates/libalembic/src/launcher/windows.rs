#![cfg(all(target_os = "windows", target_env = "msvc"))]

use std::{
    num::NonZero,
    process::{Child, Command, Stdio},
};

use crate::{
    client_config::WindowsClientConfig,
    command_line::login_arguments,
    cork::find_cork,
    inject_config::InjectConfig,
    launcher::traits::ClientLauncher,
    settings::{Account, ClientConfigType, ServerInfo},
};

pub struct WindowsLauncherImpl {
    config: WindowsClientConfig,
    inject_config: Option<InjectConfig>,
    server_info: ServerInfo,
    account_info: Account,
    child: Option<Child>,
}

impl ClientLauncher for WindowsLauncherImpl {
    fn new(
        client_config: ClientConfigType,
        inject_config: Option<InjectConfig>,
        server_info: ServerInfo,
        account_info: Account,
    ) -> Self {
        let config = match client_config {
            ClientConfigType::Windows(windows_config) => windows_config,
            _ => panic!("Windows launcher requires a Windows client configuration"),
        };

        Self {
            config,
            inject_config,
            server_info,
            account_info,
            child: None,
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

        let cork_path = find_cork()?;

        println!("Using cork: {}", cork_path.display());

        let mut cmd = Command::new(&cork_path);

        cmd.arg("launch")
            .arg("--client")
            .arg(self.config.client_path.display().to_string())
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

        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        // Print launch info
        println!("Launching via cork...");
        println!("  Cork: {}", cork_path.display());
        println!("  Client: {}", self.config.client_path.display());
        println!(
            "  Server: {}:{}",
            self.server_info.hostname, self.server_info.port
        );
        println!("  Account: {}", self.account_info.username);
        if let Some(inject_config) = &self.inject_config {
            println!(
                "  DLL: {} ({})",
                inject_config.dll_path.display(),
                inject_config.dll_type
            );
            if let Some(func) = &inject_config.startup_function {
                println!("  Function: {}", func);
            }
        }

        let child = cmd.spawn()?;
        let pid = child.id();
        self.child = Some(child);

        Ok(NonZero::new(pid).unwrap())
    }

    fn find_or_launch(&mut self) -> Result<NonZero<u32>, std::io::Error> {
        // Cork handles process creation, so just launch
        self.launch()
    }

    fn inject(&mut self) -> Result<(), anyhow::Error> {
        println!("Windows DLL injection is handled via cork during launch");
        Ok(())
    }

    fn eject(&mut self) -> Result<(), anyhow::Error> {
        println!("DLL ejection not yet implemented for Windows cork mode");
        Ok(())
    }
}
