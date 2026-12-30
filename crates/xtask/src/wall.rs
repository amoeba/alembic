//! Builds and runs wall, the gpui launcher, which has a workspace of its own.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::build::{self, Package};
use crate::{cargo, win32, workspace_root};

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
        .context("Can't build cork and dll. To try wall without them, pass -- --demo")?;
    }
    #[cfg(target_os = "macos")]
    if is_wall(program) {
        let program = crate::bundle::bundle(program)?;
        return replace_with(Command::new(program).args(args));
    }
    replace_with(Command::new(program).args(args))
}

/// Build wall and run it. With `demo`, build the DirectX demo too and have wall launch
/// those clients itself once it has started, with a fake/demo config.
pub fn start(release: bool, demo: Option<u32>, args: &[OsString]) -> Result<()> {
    let mut wall_args = Vec::new();
    if let Some(count) = demo {
        build::build(
            &[Package::Cork, Package::Dll, Package::Demo],
            release,
            None,
            &[],
        )
        .context("Can't build cork, dll and demo. To try wall without them, pass -- --demo")?;
        wall_args.push("--demo-clients".into());
        wall_args.push(count.to_string().into());
        wall_args.push(demo_exe(release).into_os_string());
    } else if cfg!(not(unix)) && !is_demo(args) {
        // Elsewhere, Cargo is set to run wall through `run`, which does this.
        build::build(&[Package::Cork, Package::Dll], release, None, &[])?;
    }
    wall_args.extend(args.iter().cloned());
    let mut cmd = wall_cargo("run", release);
    cmd.arg("--").args(wall_args);
    replace_with(&mut cmd)
}

fn demo_exe(release: bool) -> PathBuf {
    let profile = if release { "release" } else { "debug" };
    workspace_root()
        .join("target")
        .join(win32::TARGET)
        .join(profile)
        .join("demo.exe")
}

/// A build of wall alone, in Cargo's usual target directory unless another is given.
pub fn cargo_build(release: bool, target_dir: Option<&Path>) -> Command {
    let mut cmd = wall_cargo("build", release);
    if let Some(dir) = target_dir {
        cmd.arg("--target-dir").arg(dir);
    }
    cmd
}

/// Cargo, set to run in wall's own workspace, where it finds wall's settings.
fn wall_cargo(subcommand: &str, release: bool) -> Command {
    let mut cmd = cargo();
    cmd.current_dir(workspace_root().join("crates/wall"))
        .arg(subcommand);
    if release {
        cmd.arg("--release");
    }
    cmd
}

fn is_wall(program: &Path) -> bool {
    program.file_name().is_some_and(|name| name == NAME)
}

fn needs_cork(program: &Path, args: &[OsString]) -> bool {
    is_wall(program) && !is_demo(args)
}

fn is_demo(args: &[OsString]) -> bool {
    args.iter().any(|arg| arg == "--demo")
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
        assert!(!needs("/target/debug/Alembic", &["--demo"]));
        assert!(!needs("/target/debug/Alembic", &["--demo", "12"]));
        assert!(!needs("/target/debug/deps/Alembic-0123456789abcdef", &[]));
    }

    #[test]
    fn matches_the_profile() {
        assert!(is_release(Path::new("/target/release/Alembic")));
        assert!(!is_release(Path::new("/target/debug/Alembic")));
    }

    #[test]
    fn finds_the_demo_for_this_build() {
        let exe = demo_exe(true);
        assert!(
            exe.ends_with(
                Path::new("target")
                    .join(win32::TARGET)
                    .join("release")
                    .join("demo.exe")
            )
        );
    }
}
