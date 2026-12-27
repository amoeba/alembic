//! Finds clients in Wine prefixes, and the Wine that runs each prefix.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use super::lutris::{self, Game};
use super::unix_to_windows_path;
use super::{CLIENT_FOLDERS, Discovery, EXE, Found, dlls_on_drive, has_data, is_final_build};
use crate::client_config::{LaunchCommand, WineClientConfig};
use crate::settings::ClientConfigType;

/// How far into a drive to look for the client, and at how many folders.
const DEPTH: usize = 5;
const MAX_FOLDERS: usize = 20_000;

/// Look for the best client in each prefix, everywhere that prefixes are usually kept.
/// On macOS, also look anywhere that Spotlight knows about.
pub fn discover() -> Discovery {
    let places = Places::system();
    let mut found = spotlight();
    found.extend(std::env::var_os("WINEPREFIX").map(PathBuf::from));

    let mut discovery = Discovery {
        searched: places.prefixes(&found),
        ..Discovery::default()
    };
    for prefix in &discovery.searched {
        let Some(exe) = best_exe(prefix) else {
            continue;
        };
        match places.found(prefix, &exe) {
            Some(found) => discovery.clients.push(found),
            None => discovery.without_wine.push(prefix.clone()),
        }
    }
    discovery
}

/// See `super::locate`.
pub fn locate(path: &Path) -> Result<Found> {
    let prefix = prefix_of(path).with_context(|| {
        format!(
            "{} isn't in a Wine prefix. Pick a folder that has a drive_c folder in it.",
            path.display()
        )
    })?;
    let exe = if path.is_file() {
        let name = path.file_name().unwrap_or_default();
        anyhow::ensure!(is_exe(&name.to_string_lossy()), "Pick {EXE}, or a folder.");
        path.to_path_buf()
    } else {
        let here = Some(path.join(EXE)).filter(|exe| exe.is_file());
        here.or_else(|| best_exe(&prefix))
            .with_context(|| format!("There's no {EXE} in {}.", prefix.display()))?
    };
    Places::system().found(&prefix, &exe).context(
        "Found the client, but not the Wine that runs it. Install that Wine, then try again.",
    )
}

/// Where to look. Separate from the system so that it can be tested.
struct Places {
    home: PathBuf,
    /// Where apps are installed.
    applications: Vec<PathBuf>,
    /// The Wine for prefixes that don't come with one.
    wine: Option<PathBuf>,
    lutris: Vec<Game>,
}

impl Places {
    fn system() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let applications = if cfg!(target_os = "macos") {
            vec!["/Applications".into(), home.join("Applications")]
        } else {
            vec![]
        };
        Self {
            wine: find_wine(&applications),
            lutris: lutris::games(&home),
            home,
            applications,
        }
    }

    /// Every prefix in the usual places, then those of any other paths.
    fn prefixes(&self, others: &[PathBuf]) -> Vec<PathBuf> {
        let mut candidates = vec![self.home.join(".wine")];
        // These come from different apps, but all hold prefixes.
        for folder in [
            ".local/share/wineprefixes",
            "Library/Application Support/CrossOver/Bottles",
            ".cxoffice",
            "Library/PlayOnMac/wineprefix",
            ".PlayOnLinux/wineprefix",
            "Games",
            "Games/Heroic/Prefixes",
            "Games/Heroic/Prefixes/default",
            "Wine",
            "wineprefixes",
        ] {
            candidates.extend(children(&self.home.join(folder)));
        }
        // macOS asks before letting us into another app's container, so don't look
        // unless the app is there.
        if self.app("Whisky").is_some() {
            candidates.extend(children(&self.home.join(WHISKY_BOTTLES)));
        }
        candidates.extend(self.wrappers().iter().map(|app| app.join(WRAPPER_PREFIX)));
        // Likewise, macOS asks before letting us into some of these.
        const PRIVATE: [&str; 7] = [
            "Desktop",
            "Documents",
            "Downloads",
            "Library",
            "Movies",
            "Music",
            "Pictures",
        ];
        candidates.extend(children(&self.home).into_iter().filter(|path| {
            let name = path.file_name().unwrap_or_default();
            !PRIVATE.iter().any(|private| name == *private)
        }));
        candidates.extend(self.lutris.iter().map(|game| game.prefix.clone()));
        candidates.extend(others.iter().filter_map(|path| prefix_of(path)));

        let mut seen = HashSet::new();
        candidates.retain(|prefix| {
            prefix.join("drive_c").is_dir()
                && seen.insert(prefix.canonicalize().unwrap_or_else(|_| prefix.clone()))
        });
        candidates
    }

    fn app(&self, name: &str) -> Option<PathBuf> {
        let mut paths = self
            .applications
            .iter()
            .map(|dir| dir.join(format!("{name}.app")));
        paths.find(|path| path.is_dir())
    }

    /// Apps that have a prefix and Wine inside, as made by Sikarugir, Kegworks and
    /// Wineskin.
    fn wrappers(&self) -> Vec<PathBuf> {
        let mut apps = Vec::new();
        for applications in &self.applications {
            apps.extend(children(applications));
            for folder in ["Sikarugir", "Kegworks", "Wineskin"] {
                apps.extend(children(&applications.join(folder)));
            }
        }
        apps.retain(|app| app.join(WRAPPER_PREFIX).is_dir());
        apps
    }

    fn found(&self, prefix: &Path, exe: &Path) -> Option<Found> {
        let (name, launch_command) = self.command(prefix)?;
        let dlls = dlls_on_drive(&prefix.join("drive_c"));
        let config = WineClientConfig {
            name,
            client_path: unix_to_windows_path(prefix, exe)?,
            launch_command,
            selected_dll: (!dlls.is_empty()).then_some(0),
            dlls,
        };
        Some(Found::new(exe, ClientConfigType::Wine(config)))
    }

    /// What to call a prefix, and how to run things in it. A prefix made by one Wine may
    /// not work with another, so use the one it came with.
    fn command(&self, prefix: &Path) -> Option<(String, LaunchCommand)> {
        let path = prefix.display().to_string();
        let folder = prefix.file_name().unwrap_or_default().to_string_lossy();
        let with_prefix = |wine: PathBuf| LaunchCommand::new(wine).env("WINEPREFIX", &path);

        if let Some(app) = wrapper_of(prefix) {
            let wine = wine_in(&app.join("Contents/SharedSupport/wine/bin"))?;
            let app = app.file_stem().unwrap_or_default().to_string_lossy();
            return Some((app.into_owned(), with_prefix(wine)));
        }
        if path.contains("/CrossOver/Bottles/") {
            let wine = self
                .app("CrossOver")?
                .join("Contents/SharedSupport/CrossOver/bin/wine");
            let command = with_prefix(wine.is_file().then_some(wine)?)
                .arg("--bottle")
                .arg(folder.clone());
            return Some((format!("CrossOver: {folder}"), command));
        }
        // Likewise on Linux, where it's installed in one place.
        if path.contains("/.cxoffice/") {
            let wine = wine_in(Path::new("/opt/cxoffice/bin"))?;
            let command = with_prefix(wine).arg("--bottle").arg(folder.clone());
            return Some((format!("CrossOver: {folder}"), command));
        }
        if path.contains(WHISKY_BOTTLES) {
            let wine = wine_in(&self.home.join(WHISKY_WINE))?;
            // The folder's name is only a UUID.
            let name = whisky_name(prefix).unwrap_or(folder.into_owned());
            return Some((format!("Whisky: {name}"), with_prefix(wine)));
        }
        if let Some(game) = self.lutris.iter().find(|game| game.prefix == prefix) {
            let command = with_prefix("flatpak".into())
                .arg("run")
                .arg("--command=wine")
                .arg("net.lutris.Lutris");
            return Some((format!("Lutris: {}", game.name), command));
        }
        Some((format!("Wine: {path}"), with_prefix(self.wine.clone()?)))
    }
}

const WRAPPER_PREFIX: &str = "Contents/SharedSupport/prefix";
const WHISKY_BOTTLES: &str = "Library/Containers/com.isaacmarovitz.Whisky/Bottles";
const WHISKY_WINE: &str = "Library/Application Support/com.isaacmarovitz.Whisky/Libraries/Wine/bin";

fn whisky_name(bottle: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", "info.name", "raw", "-o", "-"])
        .arg(bottle.join("Metadata.plist"))
        .output()
        .ok()?;
    let name = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (output.status.success() && !name.is_empty()).then_some(name)
}

fn wrapper_of(prefix: &Path) -> Option<&Path> {
    prefix
        .ends_with(WRAPPER_PREFIX)
        .then(|| prefix.ancestors().nth(3))?
}

/// The prefix that a path is in, or is, or contains if it's an app.
fn prefix_of(path: &Path) -> Option<PathBuf> {
    let wrapped = path.join(WRAPPER_PREFIX);
    if wrapped.join("drive_c").is_dir() {
        return Some(wrapped);
    }
    path.ancestors()
        .find(|ancestor| ancestor.join("drive_c").is_dir())
        .map(Path::to_path_buf)
        // Otherwise, everything in a folder with a prefix in it would count.
        .filter(|prefix| path == prefix || path.starts_with(prefix.join("drive_c")))
}

pub fn children(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut paths: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

/// Clients in Spotlight's index, which leaves out hidden folders.
fn spotlight() -> Vec<PathBuf> {
    if !cfg!(target_os = "macos") {
        return vec![];
    }
    let output = Command::new("/usr/bin/mdfind")
        .arg(format!("kMDItemFSName == '{EXE}'c"))
        .output();
    let output = output.map(|output| output.stdout).unwrap_or_default();
    let mut paths: Vec<PathBuf> = String::from_utf8_lossy(&output)
        .lines()
        .map(PathBuf::from)
        .collect();
    paths.sort();
    paths
}

fn is_exe(name: &str) -> bool {
    name.eq_ignore_ascii_case(EXE)
}

/// The client in a prefix that's most likely to work.
fn best_exe(prefix: &Path) -> Option<PathBuf> {
    let drive = prefix.join("drive_c");
    // These may be symlinks, which the search below doesn't follow.
    let usual = CLIENT_FOLDERS.map(|folder| drive.join(folder).join(EXE));
    let mut exes: Vec<PathBuf> = usual.into_iter().filter(|exe| exe.is_file()).collect();

    let mut folders = VecDeque::from([(drive.clone(), 0)]);
    let mut visited = 0;
    while let Some((folder, depth)) = folders.pop_front() {
        visited += 1;
        if visited > MAX_FOLDERS {
            break;
        }
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            // Don't follow symlinks. Wine makes some that go to the home folder.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if kind.is_file() && is_exe(&name.to_string_lossy()) {
                exes.push(entry.path());
            } else if kind.is_dir() && depth < DEPTH && !(depth == 0 && name == "windows") {
                folders.push_back((entry.path(), depth + 1));
            }
        }
    }
    exes.into_iter()
        .min_by_key(|exe| (!is_final_build(exe), !has_data(exe)))
}

fn wine_in(bin: &Path) -> Option<PathBuf> {
    let names = ["wine64", "wine"];
    names
        .map(|name| bin.join(name))
        .into_iter()
        .find(|wine| wine.is_file())
}

fn find_wine(applications: &[PathBuf]) -> Option<PathBuf> {
    let mut folders: Vec<PathBuf> = ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"]
        .map(PathBuf::from)
        .into();
    for applications in applications {
        for app in [
            "Game Porting Toolkit",
            "Wine Stable",
            "Wine Staging",
            "Wine Devel",
        ] {
            folders.push(applications.join(format!("{app}.app/Contents/Resources/wine/bin")));
        }
    }
    // Apps on macOS don't get the PATH that a shell does, so this comes last.
    let path = std::env::var_os("PATH").unwrap_or_default();
    folders.extend(std::env::split_paths(&path));
    folders.iter().find_map(|folder| wine_in(folder))
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;

    use super::super::FINAL_BUILD;
    use super::*;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("prefixes-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn write(&self, path: &str, contents: &[u8]) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }

        fn client(&self, folder: &str, build: u32, data: bool) -> PathBuf {
            let mut exe = vec![0; 0x100];
            exe[0x3c] = 0x80;
            exe[0x88..0x8c].copy_from_slice(&build.to_le_bytes());
            if data {
                self.write(&format!("{folder}/client_portal.dat"), b"");
                self.write(&format!("{folder}/client_cell_1.dat"), b"");
            }
            self.write(&format!("{folder}/acclient.exe"), &exe)
        }

        fn places(&self) -> Places {
            Places {
                home: self.0.clone(),
                applications: vec![self.0.join("Applications")],
                wine: Some("/wine".into()),
                lutris: vec![Game {
                    name: "AC".into(),
                    prefix: self.0.join("elsewhere/lutris"),
                }],
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn finds_prefixes_wherever_they_are_kept() {
        let home = Home::new("kept");
        let expected = [
            ".wine",
            ".local/share/wineprefixes/ac",
            "Library/Application Support/CrossOver/Bottles/AC",
            "Games/ac",
            "Applications/Sikarugir/AC.app/Contents/SharedSupport/prefix",
            "my-prefix",
            "elsewhere/lutris",
            "elsewhere/deep/prefix",
        ];
        for prefix in expected {
            fs::create_dir_all(home.0.join(prefix).join("drive_c")).unwrap();
        }
        fs::create_dir_all(home.0.join("Documents/drive_c")).unwrap();
        let other = home.0.join("elsewhere/deep/prefix/drive_c/AC");
        // The same prefix again.
        std::os::unix::fs::symlink(home.0.join(".wine"), home.0.join("link")).unwrap();
        let expected = expected.map(|prefix| home.0.join(prefix));
        assert_eq!(home.places().prefixes(&[other]), expected);
    }

    #[test]
    fn picks_the_final_build_with_data() {
        let home = Home::new("best");
        let prefix = home.0.join("p");
        assert_eq!(best_exe(&prefix), None);

        let old = home.client("p/drive_c/Turbine/Asheron's Call", 1, true);
        assert_eq!(best_exe(&prefix), Some(old));
        let bare = home.client("p/drive_c/Copy", FINAL_BUILD, false);
        assert_eq!(best_exe(&prefix), Some(bare));
        let best = home.client("p/drive_c/Games/Asheron", FINAL_BUILD, true);
        assert_eq!(best_exe(&prefix), Some(best.clone()));

        let found = home.places().found(&prefix, &best).unwrap();
        assert!(found.final_build && found.has_data);
        let path = found.config.client_path();
        assert_eq!(path.to_str(), Some(r"C:\Games\Asheron\acclient.exe"));
    }

    #[test]
    fn runs_each_prefix_with_its_own_wine() {
        let home = Home::new("wine");
        let places = home.places();
        let command = |prefix: &str| places.command(&home.0.join(prefix));

        let (_, plain) = command(".wine").unwrap();
        assert_eq!(plain.program, Path::new("/wine"));
        let prefix = home.0.join(".wine").display().to_string();
        assert_eq!(plain.env.get("WINEPREFIX"), Some(&prefix));

        // Without its app, a bottle can't be run.
        let bottle = "Library/Application Support/CrossOver/Bottles/AC";
        assert!(command(bottle).is_none());
        let wine = "Applications/CrossOver.app/Contents/SharedSupport/CrossOver/bin/wine";
        let wine = home.write(wine, b"");
        let (name, crossover) = command(bottle).unwrap();
        assert_eq!(name, "CrossOver: AC");
        assert_eq!(crossover.program, wine);
        assert_eq!(crossover.args, ["--bottle", "AC"]);

        let wine = "Applications/AC.app/Contents/SharedSupport/wine/bin/wine64";
        let wine = home.write(wine, b"");
        let (name, wrapper) = command("Applications/AC.app/Contents/SharedSupport/prefix").unwrap();
        assert_eq!(name, "AC");
        assert_eq!(wrapper.program, wine);

        let (name, lutris) = command("elsewhere/lutris").unwrap();
        assert_eq!(name, "Lutris: AC");
        assert_eq!(lutris.program, Path::new("flatpak"));
    }

    #[test]
    fn finds_dlls_in_the_same_prefix_only() {
        let home = Home::new("dlls");
        let client = |prefix: &str| {
            let exe = home.client(&format!("{prefix}/drive_c/AC"), FINAL_BUILD, true);
            let found = home.places().found(&home.0.join(prefix), &exe);
            found.unwrap().config
        };
        home.write("a/drive_c/Program Files (x86)/Decal 3.0/Inject.dll", b"");
        let (a, b) = (client("a"), client("b"));
        assert_eq!(a.selected_dll(), Some(0));
        let dlls = super::super::find_dlls(&a);
        let path = r"C:\Program Files (x86)\Decal 3.0\Inject.dll";
        assert_eq!(dlls[0].dll_path.to_str(), Some(path));
        assert_eq!(dlls[0].startup_function.as_deref(), Some("DecalStartup"));
        assert!(super::super::find_dlls(&b).is_empty());
    }

    #[test]
    fn finds_the_prefix_of_a_picked_path() {
        let home = Home::new("picked");
        let exe = home.client("p/drive_c/AC", FINAL_BUILD, true);
        let prefix = home.0.join("p");
        for path in [
            &exe,
            exe.parent().unwrap(),
            &prefix.join("drive_c"),
            &prefix,
        ] {
            assert_eq!(
                prefix_of(path).as_ref(),
                Some(&prefix),
                "{}",
                path.display()
            );
        }
        assert_eq!(prefix_of(&home.0), None);

        let app = home.0.join("AC.app");
        let wrapped = app.join(WRAPPER_PREFIX);
        fs::create_dir_all(wrapped.join("drive_c")).unwrap();
        assert_eq!(prefix_of(&app), Some(wrapped));
    }
}
