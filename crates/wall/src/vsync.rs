//! Whether the game waits for the display's refresh, from its `SyncToRefresh` setting.
//!
//! Xwayland slows a window that does to about a frame a second while others cover it, as
//! ours usually do, so its tile looks frozen. The game's settings are only read.

use std::path::{Path, PathBuf};

use libalembic::client_config::WineClientConfig;

use crate::map::{in_folder, in_prefix};

/// What to say if it does. It has to fit in two lines of the status bar.
pub const WARNING: &str = "Clients behind other windows nearly stop. Turn off SyncToRefresh \
    (game options or UserPreferences.ini) and restart them";

/// Whether the settings of the game in this client's prefix have it on. Not if we can't
/// tell.
pub fn is_on(client: &WineClientConfig) -> bool {
    // Wine names the user in the prefix after ours.
    let user = client.launch_command.env.get("USER").cloned();
    let user = user.or_else(|| std::env::var("USER").ok());
    set_in(&client.prefix(), user.as_deref())
}

fn set_in(prefix: &Path, user: Option<&str>) -> bool {
    let Some(documents) = documents(prefix, user) else {
        return false;
    };
    let file = in_folder(
        &in_folder(&documents, "Asheron's Call"),
        "UserPreferences.ini",
    );
    // Anything else, like a pipe, could keep us waiting.
    file.is_file() && std::fs::read(file).is_ok_and(|text| says_on(&String::from_utf8_lossy(&text)))
}

/// The prefix's Documents folder: where its registry says, or else where it usually is.
fn documents(prefix: &Path, user: Option<&str>) -> Option<PathBuf> {
    let registry = std::fs::read(prefix.join("user.reg")).unwrap_or_default();
    if let Some(path) = in_registry(&String::from_utf8_lossy(&registry))
        && let Ok(folder) = in_prefix(prefix, Path::new(&path))
        && folder.is_dir()
    {
        return Some(folder);
    }
    let users = in_folder(&prefix.join("drive_c"), "users");
    // Proton calls its user steamuser.
    user.into_iter().chain(["steamuser"]).find_map(|user| {
        let home = in_folder(&users, user);
        // Older prefixes have the second one.
        ["Documents", "My Documents"]
            .map(|name| in_folder(&home, name))
            .into_iter()
            .find(|folder| folder.is_dir())
    })
}

/// The path of Documents in `user.reg`. `User Shell Folders` is what counts, but it usually
/// has a variable in it, and then `Shell Folders` has what that came to.
fn in_registry(registry: &str) -> Option<String> {
    ["user shell folders", "shell folders"]
        .into_iter()
        .find_map(|key| {
            let section =
                format!(r"[software\\microsoft\\windows\\currentversion\\explorer\\{key}]");
            let mut lines = registry.lines();
            lines.find(|line| line.to_ascii_lowercase().starts_with(&section))?;
            let value = lines
                .take_while(|line| !line.starts_with('['))
                .find_map(|line| {
                    let (name, value) = line.split_once('=')?;
                    name.eq_ignore_ascii_case("\"Personal\"").then_some(value)
                })?;
            // A value with variables is written as `str(2):"..."`.
            let value = value.strip_prefix("str(2):").unwrap_or(value);
            let path = value.trim_end().strip_prefix('"')?.strip_suffix('"')?;
            (!path.contains('%')).then(|| path.replace(r"\\", r"\"))
        })
}

/// Whether `UserPreferences.ini` turns it on. Its section doesn't matter.
fn says_on(preferences: &str) -> bool {
    preferences
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("SyncToRefresh"))
        .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("True"))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder that's deleted when dropped.
    pub struct Prefix(pub PathBuf);

    impl Prefix {
        pub fn new(name: &str) -> Self {
            let name = format!("wall-vsync-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("drive_c")).unwrap();
            Self(path)
        }

        /// Write the game's settings into this Documents folder.
        pub fn preferences(&self, documents: &str, text: &str) {
            let folder = self.0.join(documents).join("Asheron's Call");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("UserPreferences.ini"), text).unwrap();
        }

        fn registry(&self, key: &str, value: &str) {
            let key = format!(
                r"[Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\{key}] 1768091685"
            );
            let registry = format!("{key}\n#time=1dc\n\"Personal\"={value}\n\n[Other] 1\n");
            std::fs::write(self.0.join("user.reg"), registry).unwrap();
        }
    }

    impl Drop for Prefix {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const ON: &str = "[Display]\r\nFullScreen=False\r\nSyncToRefresh=True\r\n";
    const OFF: &str = "[Display]\r\nSyncToRefresh=False\r\n";

    #[test]
    fn reads_the_setting() {
        assert!(says_on(ON));
        assert!(says_on(" synctorefresh = TRUE \n"));
        assert!(!says_on(OFF));
        assert!(!says_on("[Display]\nFullScreen=True\n"));
        assert!(!says_on(";SyncToRefresh=True\n"));
        assert!(!says_on(""));
    }

    #[test]
    fn finds_the_usual_documents() {
        let prefix = Prefix::new("usual");
        let on = |user| set_in(&prefix.0, user);
        assert!(!on(Some("ann")));
        prefix.preferences("drive_c/users/steamuser/Documents", ON);
        assert!(on(Some("ann")) && on(None));
        // The user's own comes first.
        prefix.preferences("drive_c/users/Ann/My Documents", OFF);
        assert!(!on(Some("ann")));
    }

    #[test]
    fn minds_neither_capitals_nor_links() {
        let prefix = Prefix::new("links");
        prefix.preferences("elsewhere", ON);
        let home = prefix.0.join("drive_c/Users/ann");
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(prefix.0.join("elsewhere"), home.join("documents")).unwrap();
        assert!(set_in(&prefix.0, Some("ann")));
        let folder = prefix.0.join("elsewhere/Asheron's Call");
        std::fs::rename(
            folder.join("UserPreferences.ini"),
            folder.join("userpreferences.INI"),
        )
        .unwrap();
        assert!(set_in(&prefix.0, Some("ann")));
    }

    #[test]
    fn follows_the_registry() {
        let prefix = Prefix::new("registry");
        prefix.preferences("drive_c/users/ann/Documents", OFF);
        prefix.preferences("drive_c/Mine", ON);
        let on = || set_in(&prefix.0, Some("ann"));
        for key in ["Shell Folders", "User Shell Folders"] {
            prefix.registry(key, r#""C:\\Mine""#);
            assert!(on(), "{key}");
        }
        // Another drive.
        std::fs::create_dir_all(prefix.0.join("dosdevices")).unwrap();
        std::os::unix::fs::symlink(&prefix.0, prefix.0.join("dosdevices/z:")).unwrap();
        prefix.registry("Shell Folders", r#""Z:\\drive_c\\Mine""#);
        assert!(on());
        // What we can't follow leaves the usual place.
        for value in [
            r#"str(2):"%USERPROFILE%\\Mine""#,
            r#""C:\\Gone""#,
            "dword:1",
        ] {
            prefix.registry("User Shell Folders", value);
            assert!(!on(), "{value}");
        }
    }
}
