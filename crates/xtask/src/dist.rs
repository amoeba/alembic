//! Puts everything that a release contains into one directory.

use std::env::consts::EXE_SUFFIX;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::build::{self, Package};
use crate::install::install_file;
use crate::{run, wall, win32, workspace_root};

pub fn dist(dir: Option<PathBuf>) -> Result<()> {
    let root = workspace_root();
    let dir = match dir {
        Some(dir) => std::path::absolute(dir)?,
        None => root.join("target/dist"),
    };
    fs::create_dir_all(&dir).with_context(|| format!("Failed to create {}", dir.display()))?;

    // Given to each build, so that these are the files copied, whatever Cargo is set to use.
    let target_dir = root.join("target");
    build::build(Package::RELEASED, true, Some(&target_dir), &[])?;
    let native = target_dir.join("release");
    let win32 = target_dir.join(win32::TARGET).join("release");
    for name in ["desktop", "alembic"] {
        let name = format!("{name}{EXE_SUFFIX}");
        install_file(&native.join(&name), &dir.join(&name))?;
    }
    // The launchers look for these next to themselves.
    for name in ["cork.exe", "alembic.dll"] {
        install_file(&win32.join(name), &dir.join(name))?;
    }

    // It isn't released for Windows yet. On macOS, its name is the CLI's, as case doesn't
    // matter there. So it's built once that has been copied, and gets another name.
    if cfg!(unix) {
        println!("Building wall...");
        run(wall::cargo_build(true, Some(&target_dir)).arg("--locked"))?;
        install_file(&native.join(wall::NAME), &dir.join("alembic-wall"))?;
    }

    for name in ["README.md", "LICENSE"] {
        install_file(&root.join(name), &dir.join(name))?;
    }
    Ok(())
}
