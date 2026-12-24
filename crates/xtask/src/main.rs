//! Development tasks for Alembic. Run with `cargo xtask <task>`.

mod install;
mod mingw;
mod win32;

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(name = "cargo xtask", about = "Development tasks for Alembic")]
struct Args {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Build alembic and cork and install them side by side
    Install {
        /// Directory to install into [default: Cargo's bin directory]
        #[arg(long)]
        dir: Option<PathBuf>,

        /// Install debug builds instead of release builds
        #[arg(long)]
        debug: bool,
    },

    /// Build cork and dll for 32-bit Windows
    BuildWin32 {
        /// Build only this package [default: both]
        #[arg(short, long = "package", value_enum)]
        packages: Vec<win32::Package>,

        /// Cargo profile to build with
        #[arg(long, default_value = "dev")]
        profile: String,

        /// Same as --profile release
        #[arg(short, long, conflicts_with = "profile")]
        release: bool,
    },
}

fn main() -> Result<()> {
    match Args::parse().task {
        Task::Install { dir, debug } => install::install(dir, debug),
        Task::BuildWin32 {
            packages,
            profile,
            release,
        } => {
            let packages = if packages.is_empty() {
                win32::Package::value_variants()
            } else {
                &packages
            };
            win32::build_win32(packages, if release { "release" } else { &profile })
        }
    }
}

fn workspace_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("xtask lives two levels below the workspace root")
}

/// The Cargo that's running this task, set to run in the workspace root.
fn cargo() -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.current_dir(workspace_root());
    cmd
}

/// Run a command, failing if it can't start or exits unsuccessfully.
fn run(cmd: &mut Command) -> Result<()> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let status = cmd
        .status()
        .with_context(|| format!("Failed to run {program}"))?;
    if !status.success() {
        bail!("{program} failed ({status})");
    }
    Ok(())
}

/// Run a command and return its stdout.
fn output(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let output = cmd
        .output()
        .with_context(|| format!("Failed to run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}
