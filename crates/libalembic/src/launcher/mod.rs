use std::process::Command;

use crate::settings::ClientConfigType;

mod launch;
pub mod traits;

pub use launch::{Launch, Launched};

#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub mod windows;

#[cfg(not(all(target_os = "windows", target_env = "msvc")))]
pub mod wine;

#[cfg(all(target_os = "windows", target_env = "msvc"))]
pub type Launcher = windows::WindowsLauncherImpl;

#[cfg(not(all(target_os = "windows", target_env = "msvc")))]
pub type Launcher = wine::WineLauncherImpl;

/// A command that runs cork where this client runs: in its Wine prefix, or right here on
/// Windows. Add cork's arguments to it.
pub fn cork_command(client: &ClientConfigType) -> Result<Command, std::io::Error> {
    match client {
        #[cfg(all(target_os = "windows", target_env = "msvc"))]
        ClientConfigType::Windows(_) => Ok(Command::new(crate::cork::find_cork()?)),
        #[cfg(not(all(target_os = "windows", target_env = "msvc")))]
        ClientConfigType::Wine(client) => wine::cork_command(client),
        _ => Err(std::io::Error::other(format!(
            "{} can't run on this system",
            client.name()
        ))),
    }
}
