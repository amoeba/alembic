//! Puts wall in an app bundle on macOS, which only lists apps under Screen Recording.
//!
//! Wall then has macOS ask for Alembic instead of the terminal: see `own_permissions` in
//! crates/wall/src/platform/macos.rs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::output;
use crate::wall::NAME;

const ID: &str = "io.github.amoeba.alembic.wall";

/// Copy the program into an app next to it, and return the program in there.
///
/// Only for development: see the requirement below.
pub fn bundle(program: &Path) -> Result<PathBuf> {
    let app = program.with_file_name(format!("{NAME}.app"));
    let contents = app.join("Contents");
    let bundled = contents.join("MacOS").join(NAME);

    // Start over, since macOS kills signed programs that were modified in place. This must
    // be a copy, as Cargo also builds the CLI to this name: case doesn't matter here.
    if app.exists() {
        fs::remove_dir_all(&app).with_context(|| format!("Failed to remove {}", app.display()))?;
    }
    fs::create_dir_all(contents.join("MacOS"))
        .with_context(|| format!("Failed to create {}", app.display()))?;
    fs::create_dir_all(contents.join("Resources"))
        .with_context(|| format!("Failed to create {}", app.display()))?;
    fs::copy(program, &bundled).with_context(|| format!("Failed to copy {}", program.display()))?;
    let icon = crate::workspace_root().join("crates/wall/assets/AppIcon.icns");
    fs::copy(&icon, contents.join("Resources/AppIcon.icns"))
        .with_context(|| format!("Failed to copy {}", icon.display()))?;
    fs::write(contents.join("Info.plist"), info_plist())?;

    // macOS remembers a permission along with the app's signing requirement. By default
    // that's the hash of this exact build, so every rebuild would lose the permission. Any
    // program can claim this one, so it's not for apps that we give out.
    output(
        Command::new("codesign")
            .args(["--force", "--sign", "-", "--identifier", ID])
            .arg("--requirements")
            .arg(format!("=designated => identifier \"{ID}\""))
            .arg(&app),
    )?;
    Ok(bundled)
}

fn info_plist() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>{ID}</string>
    <key>CFBundleName</key>
    <string>{NAME}</string>
    <key>CFBundleExecutable</key>
    <string>{NAME}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>net.treestats.ac</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_the_app_icon() {
        assert!(
            crate::workspace_root()
                .join("crates/wall/assets/AppIcon.icns")
                .is_file()
        );
        assert!(info_plist().contains("<key>CFBundleIconFile</key>"));
    }

    #[test]
    fn the_app_can_be_opened_with_the_oauth_scheme() {
        // The OAuth callback lands at net.treestats.ac:/callback; the app
        // must claim that scheme or the browser has nowhere to send it.
        assert!(info_plist().contains("net.treestats.ac"));
    }
}
