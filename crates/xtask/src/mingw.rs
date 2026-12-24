//! Works around MinGW builds that can't link Rust's i686-pc-windows-gnu target.
//!
//! Rust's standard library for that target uses DWARF exception handling. Some
//! MinGW packages, Homebrew's included, are built for SJLJ instead, and linking
//! fails with undefined references to `_Unwind_Resume`. Rust publishes a matching
//! libgcc_eh in its rust-mingw component, so we link that one when needed.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::{output, run};

const GCC: &str = "i686-w64-mingw32-gcc";
const TARGET: &str = "i686-pc-windows-gnu";

/// Extra flags for building with the installed MinGW, encoded for
/// `CARGO_ENCODED_RUSTFLAGS`, or `None` if it works as is.
pub fn rustflags(target_dir: &Path) -> Result<Option<String>> {
    let macros = output(Command::new(GCC).args(["-dM", "-E", "-x", "c", "/dev/null"]))
        .with_context(|| {
            let hint = if cfg!(target_os = "macos") {
                "brew install mingw-w64"
            } else {
                "sudo apt-get install gcc-mingw-w64-i686 (Debian/Ubuntu)"
            };
            format!("cork needs the 32-bit MinGW compiler. Try: {hint}")
        })?;
    if !macros.contains("__USING_SJLJ_EXCEPTIONS__") {
        return Ok(None);
    }

    let lib_dir = fetch_libgcc_eh(target_dir)?;
    let mut flags = inherited_rustflags();
    flags.push(format!("-Lnative={}", lib_dir.display()));
    Ok(Some(flags.join("\x1f")))
}

/// Flags the user already set, which CARGO_ENCODED_RUSTFLAGS would replace.
fn inherited_rustflags() -> Vec<String> {
    if let Ok(flags) = env::var("CARGO_ENCODED_RUSTFLAGS") {
        flags
            .split('\x1f')
            .filter(|flag| !flag.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        env::var("RUSTFLAGS")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }
}

/// Download libgcc_eh.a for the current Rust version, returning a directory that
/// contains only that file so nothing else from MinGW gets overridden.
fn fetch_libgcc_eh(target_dir: &Path) -> Result<PathBuf> {
    let version = rustc_release()?;
    if version.contains('-') {
        bail!(
            "Your MinGW needs a libgcc_eh matching Rust {version}, which is only \
             available for stable releases. Try: cargo +stable xtask install"
        );
    }

    let cache = target_dir
        .join("xtask")
        .join(format!("rust-mingw-{version}"));
    let lib_dir = cache.join("lib");
    let lib = lib_dir.join("libgcc_eh.a");
    if lib.is_file() {
        return Ok(lib_dir);
    }

    println!("Downloading libgcc_eh for Rust {version} (your MinGW uses SJLJ exceptions)...");
    fs::create_dir_all(&lib_dir)?;
    let name = format!("rust-mingw-{version}-{TARGET}");
    let url = format!("https://static.rust-lang.org/dist/{name}.tar.gz");
    let archive = cache.join("rust-mingw.tar.gz");
    run(Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o"])
        .arg(&archive)
        .arg(&url))?;

    let expected =
        output(Command::new("curl").args(["-fsSL", "--retry", "3", &format!("{url}.sha256")]))?;
    let actual = sha256(&archive)?;
    if expected.split_whitespace().next() != Some(actual.as_str()) {
        bail!("Checksum mismatch for {url}");
    }

    let member = format!("{name}/rust-mingw/lib/rustlib/{TARGET}/lib/self-contained/libgcc_eh.a");
    run(Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&cache)
        .arg(&member))?;
    fs::rename(cache.join(&member), &lib)?;
    fs::remove_dir_all(cache.join(&name)).ok();
    fs::remove_file(&archive).ok();
    Ok(lib_dir)
}

fn rustc_release() -> Result<String> {
    output(Command::new("rustc").arg("-vV"))?
        .lines()
        .find_map(|line| line.strip_prefix("release: "))
        .map(str::to_owned)
        .context("Could not determine the Rust version")
}

fn sha256(path: &Path) -> Result<String> {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("shasum");
        cmd.args(["-a", "256"]);
        cmd
    } else {
        Command::new("sha256sum")
    };
    output(cmd.arg(path))?
        .split_whitespace()
        .next()
        .map(str::to_owned)
        .context("No checksum in output")
}
