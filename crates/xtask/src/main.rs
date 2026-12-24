//! Development tasks for Alembic. Run with `cargo xtask <task>`.

mod build;
mod install;
mod mingw;
mod win32;

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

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

    /// Build Alembic: cork and dll for 32-bit Windows, the rest for this machine
    Build {
        /// Build only this package; can be repeated [default: all of them]
        #[arg(short, long = "package", value_name = "PACKAGE", value_enum)]
        packages: Vec<build::Package>,

        /// Make release builds instead of debug builds
        #[arg(short, long)]
        release: bool,
    },
}

fn main() -> Result<()> {
    match Args::parse().task {
        Task::Install { dir, debug } => install::install(dir, debug),
        Task::Build { packages, release } => build::build(&packages, release),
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
