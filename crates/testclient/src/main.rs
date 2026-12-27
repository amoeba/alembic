//! A stand-in for the game client: a real Direct3D 9 window that needs no game files,
//! server or injection. See the README.
//!
//! Cork's relay and the launchers know clients by their window title, so having the
//! game's title is all it takes to be found, captured and sent input like one.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(target_os = "windows"))]
compile_error!("testclient can only be built for Windows targets");

#[cfg(target_os = "windows")]
mod options;
#[cfg(target_os = "windows")]
mod renderer;
#[cfg(target_os = "windows")]
mod window;

#[cfg(target_os = "windows")]
fn main() -> anyhow::Result<()> {
    let options = options::Options::parse(std::env::args().skip(1))?;
    window::run(options)
}
