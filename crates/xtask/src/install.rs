use std::env::{self, consts::EXE_SUFFIX};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::{run, win32, workspace_root};

pub fn install(dir: Option<PathBuf>, debug: bool) -> Result<()> {
    let dir = match dir {
        Some(dir) => std::path::absolute(dir)?,
        None => cargo_bin_dir()?,
    };
    let target_dir = workspace_root().join("target");
    let profile = if debug { "debug" } else { "release" };

    // Configured first so that a missing toolchain is reported before building.
    let mut cork = cargo_build("cork", debug, &target_dir);
    win32::configure(&mut cork)?;

    println!("Building alembic ({profile})...");
    run(&mut cargo_build("cli", debug, &target_dir))?;

    println!("Building cork ({profile}, {})...", win32::TARGET);
    run(&mut cork)?;

    let alembic = format!("alembic{EXE_SUFFIX}");
    let built = target_dir.join(profile);
    let built_cork = target_dir.join(win32::TARGET).join(profile);

    fs::create_dir_all(&dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    // Alembic looks for cork.exe next to itself, so they always go together.
    install_file(&built_cork.join("cork.exe"), &dir.join("cork.exe"))?;
    install_file(&built.join(&alembic), &dir.join(&alembic))?;

    print_path_hint(&dir, &alembic);
    Ok(())
}

fn cargo_build(package: &str, debug: bool, target_dir: &Path) -> Command {
    let mut cmd = crate::cargo();
    cmd.args(["build", "--locked", "--package", package, "--target-dir"])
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

/// Copy to a temporary name and rename, rather than writing over the old file:
/// macOS kills signed binaries that were modified in place.
pub fn install_file(from: &Path, to: &Path) -> Result<()> {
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
