use std::ffi::OsString;
use std::path::Path;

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

/// Build the given packages, or all that are released if none are given. They go in
/// Cargo's usual target directory unless another is given.
pub fn build(
    packages: &[Package],
    release: bool,
    target_dir: Option<&Path>,
    args: &[OsString],
) -> Result<()> {
    let packages = if packages.is_empty() {
        Package::RELEASED
    } else {
        packages
    };
    let (win32, native): (Vec<Package>, Vec<Package>) =
        packages.iter().partition(|package| package.is_win32());
    let cargo_build = |packages: &[Package]| {
        let mut cmd = cargo();
        cmd.arg("build");
        for package in packages {
            cmd.args(["--package", package.name()]);
        }
        if release {
            cmd.arg("--release");
        }
        if let Some(dir) = target_dir {
            cmd.arg("--target-dir").arg(dir);
        }
        cmd.args(args);
        cmd
    };

    if !win32.is_empty() {
        println!("Building 32-bit Windows components ({})...", win32::TARGET);
        let mut cmd = cargo_build(&win32);
        win32::configure(&mut cmd)?;
        run(&mut cmd)?;
    }
    if !native.is_empty() {
        println!("Building native components...");
        run(&mut cargo_build(&native))?;
    }
    Ok(())
}
