//! The game's own settings: which `UserPreferences.ini` it uses, and what's in it.

use std::path::{Path, PathBuf};

use libalembic::settings::ClientConfigType;

use crate::map::{in_folder, in_prefix};

const NAME: &str = "UserPreferences.ini";

/// The settings that a client uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// `UserPreferences.ini`, which may not be there yet.
    pub file: PathBuf,
    /// The Documents folder it's under, as the prefix has it: often a link. None if it's
    /// next to the game instead.
    pub documents: Option<PathBuf>,
    /// None if it isn't under Wine.
    pub prefix: Option<PathBuf>,
}

impl Place {
    /// Look where the game does: in its own folder, which we start it in, and then in
    /// Documents. Can be slow, as folders may have to come from iCloud.
    pub fn find(client: &ClientConfigType) -> Option<Self> {
        match client {
            ClientConfigType::Wine(client) => {
                let prefix = client.prefix();
                // Wine names the user in the prefix after ours.
                let user = client.launch_command.env.get("USER").cloned();
                let user = user.or_else(|| std::env::var("USER").ok());
                let game = in_prefix(&prefix, &client.client_path);
                let game = game.unwrap_or_else(|_| client.client_path.clone());
                Self::in_folders(
                    game.parent(),
                    documents(&prefix, user.as_deref()),
                    Some(prefix),
                )
            }
            ClientConfigType::Windows(client) => {
                Self::in_folders(client.client_path.parent(), windows_documents(), None)
            }
        }
    }

    pub fn in_folders(
        game: Option<&Path>,
        documents: Option<PathBuf>,
        prefix: Option<PathBuf>,
    ) -> Option<Self> {
        let beside = game.map(|game| in_folder(game, NAME));
        if let Some(file) = beside.filter(|file| file.exists()) {
            return Some(Self {
                file,
                documents: None,
                prefix,
            });
        }
        let documents = documents?;
        Some(Self {
            file: in_folder(&in_folder(&documents, "Asheron's Call"), NAME),
            documents: Some(documents),
            prefix,
        })
    }
}

/// The user's Documents folder, from the function that the game asks.
#[cfg(target_os = "windows")]
fn windows_documents() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{CSIDL_PERSONAL, SHGetFolderPathW};

    let mut path = [0; 260];
    unsafe { SHGetFolderPathW(None, CSIDL_PERSONAL as i32, None, 0, &mut path) }.ok()?;
    let length = path.iter().position(|unit| *unit == 0)?;
    Some(String::from_utf16(&path[..length]).ok()?.into())
}

#[cfg(not(target_os = "windows"))]
fn windows_documents() -> Option<PathBuf> {
    None
}

/// The prefix's Documents folder: where its registry says, or else where it usually is.
pub fn documents(prefix: &Path, user: Option<&str>) -> Option<PathBuf> {
    let registry = std::fs::read(prefix.join("user.reg")).unwrap_or_default();
    if let Some(path) = in_registry(&String::from_utf8_lossy(&registry))
        && let Ok(folder) = in_prefix(prefix, Path::new(&path))
        && folder.is_dir()
    {
        return Some(folder);
    }
    let users = in_folder(&prefix.join("drive_c"), "users");
    // Proton calls its user steamuser. CrossOver and Game Porting Toolkit call it crossover.
    user.into_iter()
        .chain(["steamuser", "crossover"])
        .find_map(|user| {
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

/// Whether the game waits for the display's refresh. Xwayland slows a window that does to
/// about a frame a second while others cover it, as ours usually do, so its tile looks
/// frozen. Its section doesn't matter.
pub fn waits_for_refresh(preferences: &[u8]) -> bool {
    lines(preferences)
        .find_map(|line| value_of(line, "SyncToRefresh"))
        .is_some_and(|value| is(&preferences[value], "True"))
}

/// Whether a setting has this value, everywhere that its section has it.
pub fn has(preferences: &[u8], section: &str, key: &str, value: &str) -> bool {
    let found = values(preferences, section, key).0;
    !found.is_empty() && found.into_iter().all(|at| is(&preferences[at], value))
}

/// Change a setting and nothing else, or add it if it isn't there.
pub fn set(preferences: &[u8], section: &str, key: &str, value: &str) -> Vec<u8> {
    let end = if preferences.contains(&b'\n') && !preferences.windows(2).any(|w| w == b"\r\n") {
        "\n"
    } else {
        "\r\n"
    };
    let (found, header) = values(preferences, section, key);
    let mut new = preferences.to_vec();
    if !found.is_empty() {
        // From the last, so that the others stay where they are.
        for at in found.into_iter().rev() {
            new.splice(at, value.bytes());
        }
        return new;
    }
    let at = header.unwrap_or(new.len());
    let mut added = String::new();
    if at > 0 && new[at - 1] != b'\n' {
        added.push_str(end);
    }
    if header.is_none() {
        added.push_str(&format!("[{section}]{end}"));
    }
    added.push_str(&format!("{key}={value}{end}"));
    new.splice(at..at, added.into_bytes());
    new
}

type Span = std::ops::Range<usize>;

/// Where the values of a key in a section are, and the end of the section's first line.
fn values(preferences: &[u8], section: &str, key: &str) -> (Vec<Span>, Option<usize>) {
    let (mut found, mut header, mut inside) = (Vec::new(), None, false);
    for (line, text) in lines(preferences) {
        let trimmed = text.trim_ascii();
        if let Some(name) = trimmed.strip_prefix(b"[") {
            let name = name.strip_suffix(b"]").unwrap_or(name);
            inside = is(name, section);
            if inside && header.is_none() {
                header = Some(line.end);
            }
        } else if inside && let Some(value) = value_of((line, text), key) {
            found.push(value);
        }
    }
    (found, header)
}

/// Each line, with where it is, including its ending.
fn lines(text: &[u8]) -> impl Iterator<Item = (Span, &[u8])> {
    let mut start = 0;
    text.split_inclusive(|byte| *byte == b'\n')
        .map(move |line| {
            let span = start..start + line.len();
            start = span.end;
            (span, line)
        })
}

/// Where a line's value is, without the spaces around it, if it's this key's.
fn value_of((span, line): (Span, &[u8]), key: &str) -> Option<Span> {
    let equals = line.iter().position(|byte| *byte == b'=')?;
    if !is(&line[..equals], key) {
        return None;
    }
    let value = &line[equals + 1..];
    let start = span.start + equals + 1 + (value.len() - value.trim_ascii_start().len());
    // An empty value goes right after the equals sign, not after the line's ending.
    match value.trim_ascii().len() {
        0 => Some(span.start + equals + 1..span.start + equals + 1),
        length => Some(start..start + length),
    }
}

fn is(text: &[u8], expected: &str) -> bool {
    text.trim_ascii().eq_ignore_ascii_case(expected.as_bytes())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Whether the settings that are found for this user have it on.
    fn set_in(prefix: &Path, user: Option<&str>) -> bool {
        let place = Place::in_folders(None, documents(prefix, user), None);
        place.is_some_and(|place| {
            std::fs::read(place.file).is_ok_and(|text| waits_for_refresh(&text))
        })
    }

    /// A folder that's deleted when dropped.
    pub struct Prefix(pub PathBuf);

    impl Prefix {
        pub fn new(name: &str) -> Self {
            let name = format!("wall-preferences-{name}-{}", std::process::id());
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
        assert!(waits_for_refresh(ON.as_bytes()));
        assert!(waits_for_refresh(b" synctorefresh = TRUE \n"));
        assert!(!waits_for_refresh(OFF.as_bytes()));
        assert!(!waits_for_refresh(b"[Display]\nFullScreen=True\n"));
        assert!(!waits_for_refresh(b";SyncToRefresh=True\n"));
        assert!(!waits_for_refresh(b""));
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

    #[cfg(unix)]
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
        #[cfg(unix)]
        {
            std::fs::create_dir_all(prefix.0.join("dosdevices")).unwrap();
            std::os::unix::fs::symlink(&prefix.0, prefix.0.join("dosdevices/z:")).unwrap();
            prefix.registry("Shell Folders", r#""Z:\\drive_c\\Mine""#);
            assert!(on());
        }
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

    #[test]
    fn finds_the_users_of_other_wines() {
        for user in ["steamuser", "crossover"] {
            let prefix = Prefix::new(user);
            // The registry doesn't settle it.
            prefix.registry("User Shell Folders", r#"str(2):"%USERPROFILE%\\Documents""#);
            prefix.preferences(&format!("drive_c/users/{user}/Documents"), ON);
            assert!(set_in(&prefix.0, Some("ann")), "{user}");
        }
    }

    #[test]
    fn prefers_the_games_own_folder() {
        let prefix = Prefix::new("beside");
        let game = prefix.0.join("drive_c/AC");
        std::fs::create_dir_all(&game).unwrap();
        let documents = prefix.0.join("Documents");
        let find = || Place::in_folders(Some(&game), Some(documents.clone()), None).unwrap();
        assert_eq!(
            find().file,
            documents.join("Asheron's Call/UserPreferences.ini")
        );
        std::fs::write(game.join(NAME), ON).unwrap();
        assert_eq!((find().file, find().documents), (game.join(NAME), None));
    }

    #[test]
    fn minds_the_section() {
        let text = b"[Net]\r\nFullScreen=False\r\n[ display ]\r\n fullscreen = FALSE \r\n";
        assert!(has(text, "Display", "FullScreen", "False"));
        assert!(!has(text, "Render", "FullScreen", "False"));
        assert!(!has(
            b"FullScreen=False\n",
            "Display",
            "FullScreen",
            "False"
        ));
        assert!(!has(
            b"[Display]\n;FullScreen=False\n",
            "Display",
            "FullScreen",
            "False"
        ));
        // We can't tell which one the game would take.
        let twice = b"[Display]\nFullScreen=False\nFullScreen=True\n";
        assert!(!has(twice, "Display", "FullScreen", "False"));
        assert!(!has(b"", "Display", "FullScreen", "False"));
    }

    #[test]
    fn changes_only_the_setting() {
        let change = |text: &[u8]| {
            let new = set(text, "Display", "FullScreen", "False");
            assert!(has(&new, "Display", "FullScreen", "False"));
            assert_eq!(set(&new, "Display", "FullScreen", "False"), new);
            new
        };
        for (before, after) in [
            // Bytes that aren't UTF-8, other sections and the ending stay.
            (
                &b"[UI]\r\nFont=\xe9\r\nFullScreen=True\r\n[Display]\r\nfullscreen = True \r\nA=1"
                    [..],
                &b"[UI]\r\nFont=\xe9\r\nFullScreen=True\r\n[Display]\r\nfullscreen = False \r\nA=1"
                    [..],
            ),
            (
                b"[Display]\nFullScreen=\n",
                b"[Display]\nFullScreen=False\n",
            ),
            (
                b"[Display]\nFullScreen=True\nFullScreen=1\n",
                b"[Display]\nFullScreen=False\nFullScreen=False\n",
            ),
            // Added where it belongs.
            (
                b"[Display]\r\nA=1\r\n[Net]\r\n",
                b"[Display]\r\nFullScreen=False\r\nA=1\r\n[Net]\r\n",
            ),
            (b"[Display]", b"[Display]\r\nFullScreen=False\r\n"),
            (b"[Net]\nA=1", b"[Net]\nA=1\n[Display]\nFullScreen=False\n"),
            (b"", b"[Display]\r\nFullScreen=False\r\n"),
        ] {
            assert_eq!(change(before), after, "{}", String::from_utf8_lossy(before));
        }
    }
}
