use std::ffi::OsString;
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
    /// A stand-in for the game
    Testclient,
}

impl Package {
    /// The ones that are part of Alembic.
    pub const RELEASED: &[Package] = &[Package::Cork, Package::Dll, Package::Desktop, Package::Cli];

    fn name(self) -> &'static str {
        match self {
            Package::Cork => "cork",
            Package::Dll => "dll",
            Package::Desktop => "desktop",
            Package::Cli => "cli",
            Package::Testclient => "testclient",
        }
    }

    /// Whether this always builds for 32-bit Windows, to match the game client.
    fn is_win32(self) -> bool {
        matches!(self, Package::Cork | Package::Dll | Package::Testclient)
    }
}

/// Build the given packages, or all that are released if none are given.
pub fn build(packages: &[Package], release: bool, args: &[OsString]) -> Result<()> {
    let packages = if packages.is_empty() {
        Package::RELEASED
    } else {
        packages
    };
    let (win32, native): (Vec<Package>, Vec<Package>) =
        packages.iter().partition(|package| package.is_win32());

    if !win32.is_empty() {
        println!("Building 32-bit Windows components ({})...", win32::TARGET);
        let mut cmd = cargo_build(&win32, release, args);
        win32::configure(&mut cmd)?;
        run(&mut cmd)?;
    }
    if !native.is_empty() {
        println!("Building native components...");
        run(&mut cargo_build(&native, release, args))?;
    }
    Ok(())
}

fn cargo_build(packages: &[Package], release: bool, args: &[OsString]) -> Command {
    let mut cmd = cargo();
    cmd.arg("build");
    for package in packages {
        cmd.args(["--package", package.name()]);
    }
    if release {
        cmd.arg("--release");
    }
    cmd.args(args);
    cmd
}
