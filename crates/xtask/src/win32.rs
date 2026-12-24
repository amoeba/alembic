//! Sets up builds of the components that work with the 32-bit game client.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::{mingw, output, run, workspace_root};

/// These have to be 32-bit because the game client is.
pub const TARGET: &str = if cfg!(windows) {
    "i686-pc-windows-msvc"
} else {
    "i686-pc-windows-gnu"
};

/// Point a `cargo build` command at the 32-bit target, with whatever the
/// installed toolchain needs to link for it.
pub fn configure(cmd: &mut Command) -> Result<()> {
    ensure_target()?;
    cmd.args(["--target", TARGET]);
    if !cfg!(windows)
        && let Some(flags) = mingw::rustflags(&workspace_root().join("target"))?
    {
        // Unlike RUSTFLAGS, this form allows spaces in paths.
        cmd.env("CARGO_ENCODED_RUSTFLAGS", flags);
    }
    Ok(())
}

/// Make sure the standard library for the target is installed.
fn ensure_target() -> Result<()> {
    let libdir =
        output(Command::new("rustc").args(["--print", "target-libdir", "--target", TARGET]))?;
    if Path::new(libdir.trim()).is_dir() {
        return Ok(());
    }
    println!("Adding Rust target {TARGET}...");
    run(Command::new("rustup").args(["target", "add", TARGET]))
        .with_context(|| format!("cork and dll need the {TARGET} Rust target"))
}
