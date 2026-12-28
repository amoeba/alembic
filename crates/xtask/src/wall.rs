//! Builds and runs wall, the gpui launcher, which has a workspace of its own.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::build::{self, Package};
use crate::{cargo, workspace_root};

/// The name of wall's program. Its tests are run through us too, but not named this.
pub const NAME: &str = "Alembic";

/// Run a program that Cargo built in wall's workspace. If it's wall itself, bring cork and
/// the DLL up to date first, as wall uses whichever it finds. On macOS, run it from an app.
pub fn run(program: &Path, args: &[OsString]) -> Result<()> {
    if needs_cork(program, args) {
        let program = std::path::absolute(program)?;
        // Wall looks for them in the target directory it's in itself.
        let target_dir = program.ancestors().nth(2);
        build::build(
            &[Package::Cork, Package::Dll],
            is_release(&program),
            target_dir,
            &[],
        )
        .context("Can't build cork and dll. To try wall without them, pass --fake")?;
    }
    #[cfg(target_os = "macos")]
    if is_wall(program) {
        let program = crate::bundle::bundle(program)?;
        return replace_with(Command::new(program).args(args));
    }
    replace_with(Command::new(program).args(args))
}

/// A release build of wall, in its own workspace.
pub fn cargo_build(target_dir: &Path) -> Command {
    let mut cmd = cargo();
    cmd.current_dir(workspace_root().join("crates/wall"))
        .args(["build", "--locked", "--release", "--target-dir"])
        .arg(target_dir);
    cmd
}

fn is_wall(program: &Path) -> bool {
    program.file_name().is_some_and(|name| name == NAME)
}

fn needs_cork(program: &Path, args: &[OsString]) -> bool {
    is_wall(program) && !args.iter().any(|arg| arg == "--fake")
}

fn is_release(program: &Path) -> bool {
    program
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|profile| profile == "release")
}

/// Become the command, so that signals and its exit status are its own.
#[cfg(unix)]
fn replace_with(cmd: &mut Command) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let error = cmd.exec();
    Err(error).with_context(|| format!("Failed to run {}", cmd.get_program().display()))
}

#[cfg(not(unix))]
fn replace_with(cmd: &mut Command) -> Result<()> {
    crate::run(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_cork_only_for_real_clients() {
        let needs = |program: &str, args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            needs_cork(Path::new(program), &args)
        };
        assert!(needs("/target/debug/Alembic", &[]));
        assert!(!needs("/target/debug/Alembic", &["--fake", "12"]));
        assert!(!needs("/target/debug/deps/Alembic-0123456789abcdef", &[]));
    }

    #[test]
    fn matches_the_profile() {
        assert!(is_release(Path::new("/target/release/Alembic")));
        assert!(!is_release(Path::new("/target/debug/Alembic")));
    }
}
