use std::process::Command;

use anyhow::Result;
use clap::ValueEnum;

use crate::{cargo, run, win32};

#[derive(Clone, Copy, ValueEnum)]
pub enum Package {
    Cork,
    Dll,
    Desktop,
    Cli,
}

impl Package {
    fn name(self) -> &'static str {
        match self {
            Package::Cork => "cork",
            Package::Dll => "dll",
            Package::Desktop => "desktop",
            Package::Cli => "cli",
        }
    }

    /// Whether this always builds for 32-bit Windows, to match the game client.
    fn is_win32(self) -> bool {
        matches!(self, Package::Cork | Package::Dll)
    }
}

/// Build the given packages, or all of them if none are given.
pub fn build(packages: &[Package], release: bool) -> Result<()> {
    let packages = if packages.is_empty() {
        Package::value_variants()
    } else {
        packages
    };
    let (win32, native): (Vec<Package>, Vec<Package>) =
        packages.iter().partition(|package| package.is_win32());

    if !win32.is_empty() {
        println!("Building 32-bit Windows components ({})...", win32::TARGET);
        let mut cmd = cargo_build(&win32, release);
        win32::configure(&mut cmd)?;
        run(&mut cmd)?;
    }
    if !native.is_empty() {
        println!("Building native components...");
        run(&mut cargo_build(&native, release))?;
    }
    Ok(())
}

fn cargo_build(packages: &[Package], release: bool) -> Command {
    let mut cmd = cargo();
    cmd.arg("build");
    for package in packages {
        cmd.args(["--package", package.name()]);
    }
    if release {
        cmd.arg("--release");
    }
    cmd
}
