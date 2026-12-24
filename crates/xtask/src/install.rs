use std::env::{self, consts::EXE_SUFFIX};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::{mingw, output, run, workspace_root};

/// cork has to be 32-bit to inject into the 32-bit game client.
const CORK_TARGET: &str = if cfg!(windows) {
    "i686-pc-windows-msvc"
} else {
    "i686-pc-windows-gnu"
};

pub fn install(dir: Option<PathBuf>, debug: bool) -> Result<()> {
    let dir = match dir {
        Some(dir) => std::path::absolute(dir)?,
        None => cargo_bin_dir()?,
    };
    let target_dir = workspace_root().join("target");
    let profile = if debug { "debug" } else { "release" };

    ensure_cork_target()?;
    let cork_rustflags = if cfg!(windows) {
        None
    } else {
        mingw::rustflags(&target_dir)?
    };

    println!("Building alembic ({profile})...");
    run(&mut cargo_build("cli", debug, &target_dir))?;

    println!("Building cork ({profile}, {CORK_TARGET})...");
    let mut cork = cargo_build("cork", debug, &target_dir);
    cork.args(["--target", CORK_TARGET]);
    if let Some(flags) = cork_rustflags {
        // Unlike RUSTFLAGS, this form allows spaces in paths.
        cork.env("CARGO_ENCODED_RUSTFLAGS", flags);
    }
    run(&mut cork)?;

    let alembic = format!("alembic{EXE_SUFFIX}");
    let built = target_dir.join(profile);
    let built_cork = target_dir.join(CORK_TARGET).join(profile);

    fs::create_dir_all(&dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    // Alembic looks for cork.exe next to itself, so they always go together.
    install_file(&built_cork.join("cork.exe"), &dir.join("cork.exe"))?;
    install_file(&built.join(&alembic), &dir.join(&alembic))?;

    print_path_hint(&dir, &alembic);
    Ok(())
}

fn cargo_build(package: &str, debug: bool, target_dir: &Path) -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(workspace_root())
        .args(["build", "--locked", "--package", package, "--target-dir"])
        .arg(target_dir);
    if !debug {
        cmd.arg("--release");
    }
    cmd
}

fn cargo_bin_dir() -> Result<PathBuf> {
    let cargo_home = match env::var_os("CARGO_HOME") {
        Some(home) => PathBuf::from(home),
        None => env::home_dir()
            .context("Could not find your home directory; pass --dir")?
            .join(".cargo"),
    };
    Ok(cargo_home.join("bin"))
}

/// Make sure the standard library for cork's target is installed.
fn ensure_cork_target() -> Result<()> {
    let libdir =
        output(Command::new("rustc").args(["--print", "target-libdir", "--target", CORK_TARGET]))?;
    if Path::new(libdir.trim()).is_dir() {
        return Ok(());
    }
    println!("Adding Rust target {CORK_TARGET}...");
    run(Command::new("rustup").args(["target", "add", CORK_TARGET]))
        .with_context(|| format!("cork needs the {CORK_TARGET} Rust target"))
}

/// Copy to a temporary name and rename, rather than writing over the old file:
/// macOS kills signed binaries that were modified in place.
fn install_file(from: &Path, to: &Path) -> Result<()> {
    let mut temp = OsString::from(to);
    temp.push(".new");
    fs::copy(from, &temp)
        .with_context(|| format!("Failed to copy {} to {}", from.display(), to.display()))?;
    if let Err(error) = fs::rename(&temp, to) {
        fs::remove_file(&temp).ok();
        return Err(error).with_context(|| {
            format!(
                "Failed to replace {}. If it's running, close it and try again",
                to.display()
            )
        });
    }
    println!("Installed {}", to.display());
    Ok(())
}

/// Tell the user if typing `alembic` won't run what we just installed.
fn print_path_hint(dir: &Path, alembic: &str) {
    let path = env::var_os("PATH").unwrap_or_default();
    let first = env::split_paths(&path)
        .map(|entry| entry.join(alembic))
        .find(|candidate| candidate.is_file());
    let installed = dir.join(alembic);

    match first {
        None => println!(
            "\nTo run `alembic` by name, add this to your PATH: {}",
            dir.display()
        ),
        Some(first) if fs::canonicalize(&first).ok() != fs::canonicalize(&installed).ok() => {
            println!(
                "\nWarning: `alembic` on your PATH is {}, not the one just installed",
                first.display()
            );
        }
        Some(_) => println!("\nRun `alembic --help` to get started."),
    }
}
