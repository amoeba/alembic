use std::ffi::OsString;
use std::path::Path;

use anyhow::Result;
use clap::ValueEnum;

use crate::{cargo, run, wall, win32};

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Package {
    Cork,
    Dll,
    Desktop,
    Cli,
    /// A stand-in for the game
    Testclient,
    /// The gpui launcher, with the cork and dll it needs
    Wall,
}

impl Package {
    /// The ones that are part of Alembic, except wall. On macOS and Windows, its program
    /// would replace the CLI's, as their names differ only in case.
    pub const RELEASED: &[Package] = &[Package::Cork, Package::Dll, Package::Desktop, Package::Cli];

    fn name(self) -> &'static str {
        match self {
            Package::Cork => "cork",
            Package::Dll => "dll",
            Package::Desktop => "desktop",
            Package::Cli => "cli",
            Package::Testclient => "testclient",
            Package::Wall => "wall",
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
    let packages = with_needed(packages);
    let (win32, native): (Vec<Package>, Vec<Package>) = packages
        .iter()
        .filter(|&&package| package != Package::Wall)
        .partition(|package| package.is_win32());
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
    if packages.contains(&Package::Wall) {
        println!("Building wall...");
        run(wall::cargo_build(release, target_dir).args(args))?;
    }
    Ok(())
}

/// Add cork and the DLL if wall is there, as it can't launch the game without them.
fn with_needed(packages: &[Package]) -> Vec<Package> {
    let mut packages = packages.to_vec();
    if packages.contains(&Package::Wall) {
        for needed in [Package::Cork, Package::Dll] {
            if !packages.contains(&needed) {
                packages.push(needed);
            }
        }
    }
    packages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_cork_and_dll_with_wall() {
        use Package::*;
        assert_eq!(with_needed(&[Wall]), [Wall, Cork, Dll]);
        assert_eq!(with_needed(&[Dll, Wall]), [Dll, Wall, Cork]);
        assert_eq!(with_needed(&[Cli]), [Cli]);
    }
}
