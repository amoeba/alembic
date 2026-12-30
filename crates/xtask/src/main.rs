//! Development tasks for Alembic. Run with `cargo xtask <task>`.

mod build;
#[cfg(target_os = "macos")]
mod bundle;
mod dist;
mod install;
mod mingw;
mod wall;
mod win32;

use std::env;
use std::ffi::OsString;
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
        /// Build only this package; can be repeated [default: all but demo and wall]
        #[arg(short, long = "package", value_name = "PACKAGE", value_enum)]
        packages: Vec<build::Package>,

        /// Make release builds instead of debug builds
        #[arg(short, long)]
        release: bool,

        /// More arguments for `cargo build`
        #[arg(last = true)]
        args: Vec<OsString>,
    },

    /// Build and run wall, the gpui launcher, with cork and dll
    Wall {
        /// Make release builds instead of debug builds
        #[arg(short, long)]
        release: bool,

        /// Build and run DirectX demo clients before starting wall
        #[arg(long, value_name = "COUNT", num_args = 0..=1, default_missing_value = "6")]
        demo: Option<u32>,

        /// Arguments for wall itself
        #[arg(last = true)]
        args: Vec<OsString>,
    },

    /// Make release builds of everything we ship, and put them in one directory
    Dist {
        /// Directory to put them in [default: target/dist]
        #[arg(long)]
        dir: Option<PathBuf>,
    },

    /// Run a program built in crates/wall, once cork and dll are up to date. `cargo run`
    /// uses this there
    #[command(hide = true)]
    Run {
        program: PathBuf,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

fn main() -> Result<()> {
    match Args::parse().task {
        Task::Install { dir, debug } => install::install(dir, debug),
        Task::Build {
            packages,
            release,
            args,
        } => build::build(&packages, release, None, &args),
        Task::Wall {
            release,
            demo,
            args,
        } => wall::start(release, demo, &args),
        Task::Dist { dir } => dist::dist(dir),
        Task::Run { program, args } => wall::run(&program, &args),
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
