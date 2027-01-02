//! Checks that the game's settings suit Alembic, and puts them right when asked to.
//!
//! All of this can be slow, as reading a file can make macOS fetch it from iCloud.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use libalembic::settings::ClientConfigType;

use crate::map::in_folder;
use crate::preferences::{self, Place, documents};

/// How long to wait for iCloud to bring back each file.
const DOWNLOAD_TIME: Duration = Duration::from_secs(60);
const GAME_FOLDER: &str = "Asheron's Call";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Check {
    /// The settings aren't in iCloud. Only on macOS.
    Folder,
    /// They're there, and can be read.
    File,
    FullScreen,
    Ports,
}

impl Check {
    pub fn title(self) -> &'static str {
        match self {
            Check::Folder => "Settings aren't in iCloud",
            Check::File => "Settings can be read",
            Check::FullScreen => "Full screen is off",
            Check::Ports => "Each client uses its own port",
        }
    }

    /// The section, key and value that it wants, if it's about one.
    fn setting(self) -> Option<(&'static str, &'static str, &'static str)> {
        match self {
            Check::Folder | Check::File => None,
            Check::FullScreen => Some(("Display", "FullScreen", "False")),
            Check::Ports => Some(("Net", "ComputeUniquePort", "True")),
        }
    }

    /// What the status bar says if it fails. It has to fit in two lines there.
    fn warning(self) -> &'static str {
        match self {
            Check::Folder => {
                "The game's settings are in iCloud, which can take them off this Mac. Click to fix it"
            }
            Check::File => {
                "The game's settings can't be read, so it may open in full screen. Click to fix it"
            }
            Check::FullScreen => {
                "The game may open in full screen, where Alembic can't show it. Click to fix it"
            }
            Check::Ports => {
                "Clients may use the same port, so they can't run side by side. Click to fix it"
            }
        }
    }
}

/// How a check went.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub check: Check,
    /// What's wrong, if anything.
    pub problem: Option<String>,
    /// Whether `fix` can do something about it now.
    pub fixable: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// The settings that were checked.
    pub file: Option<PathBuf>,
    /// Whether the game waits for the display's refresh, which only matters on Linux.
    pub waits_for_refresh: bool,
}

impl Report {
    /// What to say about the first problem.
    pub fn warning(&self) -> Option<&'static str> {
        let mut findings = self.findings.iter();
        let failed = findings.find(|finding| finding.problem.is_some())?;
        Some(failed.check.warning())
    }

    pub fn is_good(&self) -> bool {
        self.warning().is_none()
    }
}

pub fn look(client: &ClientConfigType) -> Report {
    look_at(
        Place::find(client),
        cfg!(target_os = "macos"),
        &is_in_icloud,
    )
}

/// Put one thing right. Fails if a client is running that uses the settings, since the game
/// saves its own copy of them.
pub fn fix(client: &ClientConfigType, check: Check) -> Result<()> {
    let place = Place::find(client).context("Couldn't find the game's settings")?;
    fix_at(&place, check, &|| running(&place), &download)
}

fn look_at(place: Option<Place>, on_mac: bool, in_icloud: &dyn Fn(&Path) -> bool) -> Report {
    let mut findings = Vec::new();
    let mut add = |check, problem: Option<String>, fixable| {
        findings.push(Finding {
            check,
            fixable: fixable && problem.is_some(),
            problem,
        });
    };
    let Some(place) = place else {
        let problem = "Couldn't find the folder that the game keeps them in. Start the game once, then check again.";
        add(Check::File, Some(problem.into()), false);
        for check in [Check::FullScreen, Check::Ports] {
            add(check, Some(UNKNOWN.into()), false);
        }
        return Report {
            findings,
            ..Report::default()
        };
    };

    // Everything else can wait until they're out of iCloud, so that nothing there is changed.
    let mut wait = false;
    if on_mac {
        let mut folders = place
            .documents
            .iter()
            .map(PathBuf::as_path)
            .chain(place.file.parent());
        let synced = folders.any(in_icloud);
        let link = link_out(&place);
        wait = synced && link.is_some();
        let problem = match (synced, &link) {
            (false, _) => None,
            (true, Some(_)) => Some(
                "This prefix uses your Mac's Documents folder. iCloud can take the game's settings off this Mac to save space, and then the game starts without them. Fix gives the prefix a Documents folder of its own, with a copy of the game's folder. Nothing in iCloud changes, but other programs in this prefix stop seeing your Mac's Documents.",
            ),
            (true, None) => Some(
                "iCloud can take them off this Mac to save space, and then the game starts without them. Alembic can't fix this here. In Finder, choose Keep Downloaded for their folder.",
            ),
        };
        add(Check::Folder, problem.map(Into::into), wait);
    }

    let text = read(&place.file);
    let problem = match &text {
        Ok(_) => None,
        Err(Unread::Missing) => Some("There's no settings file yet, so the game would open in full screen. Fix makes one.".into()),
        Err(Unread::Evicted) => Some("iCloud has taken them off this Mac, so the game may start without them. Fix downloads them.".into()),
        Err(Unread::Failed(error)) => Some(format!("Couldn't read them: {error}")),
    };
    let fixable = !wait && !matches!(text, Err(Unread::Failed(_)));
    add(Check::File, problem, fixable);

    for check in [Check::FullScreen, Check::Ports] {
        let (section, key, value) = check.setting().expect("these are settings");
        let problem = match &text {
            Err(_) => Some(UNKNOWN.to_string()),
            Ok(text) if preferences::has(text, section, key, value) => None,
            Ok(_) => Some(match check {
                Check::FullScreen => format!(
                    "Alembic can only show clients that run in a window. Fix sets {key}={value}."
                ),
                _ => format!(
                    "Clients that run side by side each need their own. Fix sets {key}={value}."
                ),
            }),
        };
        add(check, problem, !wait && text.is_ok());
    }
    Report {
        findings,
        file: Some(place.file),
        waits_for_refresh: text.is_ok_and(|text| preferences::waits_for_refresh(&text)),
    }
}

const UNKNOWN: &str = "Can't tell until the settings can be read.";

enum Unread {
    Missing,
    /// It's only in iCloud. Reading it could take long, or fail.
    Evicted,
    Failed(String),
}

fn read(file: &Path) -> Result<Vec<u8>, Unread> {
    let failed = |error: std::io::Error| {
        match error.kind() {
        std::io::ErrorKind::NotFound => Unread::Missing,
        std::io::ErrorKind::PermissionDenied if cfg!(target_os = "macos") => Unread::Failed(
            "macOS doesn't let Alembic. Allow it in System Settings → Privacy & Security → Files & Folders.".into(),
        ),
        _ => Unread::Failed(error.to_string()),
    }
    };
    if file.parent().is_some_and(is_evicted) || is_evicted(file) {
        return Err(Unread::Evicted);
    }
    // Anything else, like a pipe, could keep us waiting.
    if !fs::metadata(file).map_err(failed)?.is_file() {
        return Err(Unread::Failed("it isn't a file".into()));
    }
    fs::read(file).map_err(failed)
}

/// Whether macOS keeps a file or folder only in iCloud for now. Doesn't fetch it.
#[cfg(target_os = "macos")]
fn is_evicted(path: &Path) -> bool {
    use std::os::macos::fs::MetadataExt as _;

    /// From sys/stat.h.
    const SF_DATALESS: u32 = 0x4000_0000;
    fs::metadata(path).is_ok_and(|metadata| metadata.st_flags() & SF_DATALESS != 0)
}

#[cfg(not(target_os = "macos"))]
fn is_evicted(_: &Path) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn is_in_icloud(path: &Path) -> bool {
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    // It doesn't follow links itself.
    let Some(path) = path.canonicalize().ok() else {
        return false;
    };
    let Some(path) = path.to_str() else {
        return false;
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager().isUbiquitousItemAtURL(&url)
}

#[cfg(not(target_os = "macos"))]
fn is_in_icloud(_: &Path) -> bool {
    false
}

/// Bring back a file or folder, and what's in it, from iCloud.
fn download(path: &Path) -> Result<()> {
    if is_evicted(path) {
        let status = std::process::Command::new("/usr/bin/brctl")
            .arg("download")
            .arg(path)
            .stdout(std::process::Stdio::null())
            .status();
        ensure!(
            status.context("Couldn't ask iCloud for a file")?.success(),
            "iCloud wouldn't download {}",
            path.display()
        );
        let start = Instant::now();
        while is_evicted(path) {
            ensure!(
                start.elapsed() < DOWNLOAD_TIME,
                "iCloud is taking too long to download {}. Check your connection, then try again",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            download(&entry?.path())?;
        }
    }
    Ok(())
}

/// How many clients are running that use these settings, whoever started them.
fn running(place: &Place) -> Result<usize> {
    let Some(prefix) = &place.prefix else {
        return running_on_windows();
    };
    let clients = libalembic::running::processes().context("Couldn't check for running clients")?;
    let prefix = prefix.canonicalize().unwrap_or_else(|_| prefix.clone());
    let folders = clients.iter().map(|client| client.folder.as_path());
    Ok(folders
        .filter(|folder| shares(folder, &prefix, &place.file))
        .count())
}

/// Whether a client in this folder could use the settings: it's in the same prefix, in
/// another one that uses the same file, or we can't tell.
fn shares(folder: &Path, prefix: &Path, file: &Path) -> bool {
    let mut above = folder.ancestors();
    let Some(other) = above.find(|folder| folder.join("drive_c").is_dir()) else {
        return true;
    };
    if resolved(other) == resolved(prefix) {
        return true;
    }
    let user = std::env::var("USER").ok();
    let theirs = Place::in_folders(Some(folder), documents(other, user.as_deref()), None);
    theirs.is_some_and(|theirs| resolved(&theirs.file) == resolved(file))
}

/// A path with its existing ancestors resolved through links, even when the path itself
/// isn't there yet.
fn resolved(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut current = path;
    loop {
        if let Ok(mut found) = current.canonicalize() {
            for part in missing.iter().rev() {
                found.push(part);
            }
            return found;
        }
        let Some(name) = current.file_name() else {
            return path.to_path_buf();
        };
        missing.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return path.to_path_buf();
        };
        current = parent;
    }
}

/// Every client on this computer.
fn running_on_windows() -> Result<usize> {
    let list = std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq acclient.exe", "/FO", "CSV", "/NH"])
        .output()
        .context("Couldn't check for running clients")?;
    ensure!(list.status.success(), "Couldn't check for running clients");
    let list = String::from_utf8_lossy(&list.stdout).to_ascii_lowercase();
    // Without any, it says so instead.
    Ok(list
        .lines()
        .filter(|line| line.starts_with("\"acclient.exe\""))
        .count())
}

type Running<'a> = &'a dyn Fn() -> Result<usize>;
type Download<'a> = &'a dyn Fn(&Path) -> Result<()>;

fn fix_at(place: &Place, check: Check, running: Running, download: Download) -> Result<()> {
    fix_at_with(place, check, running, download, &|path| is_evicted(path))
}

fn fix_at_with(
    place: &Place,
    check: Check,
    running: Running,
    download: Download,
    evicted: &dyn Fn(&Path) -> bool,
) -> Result<()> {
    ensure_closed(running)?;
    if let Some((section, key, value)) = check.setting() {
        download(&place.file)?;
        let old = fs::read(&place.file).context("Couldn't read the game's settings")?;
        let new = preferences::set(&old, section, key, value);
        return replace(&place.file, &old, &new, running);
    }
    match check {
        Check::Folder => {
            let link = link_out(place).context("Documents isn't a link to outside the prefix")?;
            give_own_folder(&link, running, download)
        }
        Check::File => {
            let folder = place.file.parent().context("The settings have no folder")?;
            if evicted(folder) {
                download(folder)?;
            }
            if place.file.exists() {
                download(&place.file)
            } else {
                create(&place.file)
            }
        }
        _ => unreachable!("settings were handled above"),
    }
}

fn ensure_closed(running: Running) -> Result<()> {
    match running()? {
        0 => Ok(()),
        1 => bail!("A game client that uses these settings is running. Close it first"),
        n => bail!("{n} game clients that use these settings are running. Close them first"),
    }
}

/// Make a settings file. The game adds everything else to it.
fn create(file: &Path) -> Result<()> {
    let mut text = Vec::new();
    for check in [Check::Ports, Check::FullScreen] {
        let (section, key, value) = check.setting().expect("these are settings");
        text = preferences::set(&text, section, key, value);
    }
    let folder = file.parent().context("The settings have no folder")?;
    fs::create_dir_all(folder).with_context(|| format!("Couldn't create {}", folder.display()))?;
    let new = File::create_new(file).and_then(|mut new| new.write_all(&text));
    new.with_context(|| format!("Couldn't create {}", file.display()))
}

/// Replace a file at once, so that nobody sees half of it and it's never left that way.
fn replace(file: &Path, old: &[u8], new: &[u8], running: Running) -> Result<()> {
    // If it's a link, change what it leads to.
    let file = file.canonicalize()?;
    let part = beside(&file)?;
    let write = || -> Result<()> {
        let mut to = File::create_new(&part)?;
        to.write_all(new)?;
        to.set_permissions(fs::metadata(&file)?.permissions())?;
        to.sync_all()?;
        drop(to);
        // The game may have been started, or have saved them, since.
        ensure_closed(running)?;
        ensure!(
            fs::read(&file)? == old,
            "the game's settings just changed. Try again"
        );
        Ok(fs::rename(&part, &file)?)
    };
    write()
        .inspect_err(|_| {
            let _ = fs::remove_file(&part);
        })
        .with_context(|| format!("Couldn't change {}", file.display()))
}

/// A name for something that's about to take this one's place.
fn beside(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .context("It has no name")?
        .to_string_lossy();
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    Ok(path.with_file_name(format!(".{name}.alembic-{}", time.as_nanos())))
}

/// The prefix's Documents, if that's a link in the prefix to somewhere outside it.
fn link_out(place: &Place) -> Option<PathBuf> {
    let (link, prefix) = (place.documents.as_ref()?, place.prefix.as_ref()?);
    let prefix = prefix.canonicalize().ok()?;
    let is_link = fs::symlink_metadata(link).is_ok_and(|link| link.is_symlink());
    let ours = link.parent()?.canonicalize().ok()?.starts_with(&prefix);
    let leaves = !link.canonicalize().ok()?.starts_with(&prefix);
    (is_link && ours && leaves).then(|| link.clone())
}

/// Replace a link to the user's Documents with a folder, with a copy of the game's folder in
/// it. That's what turning the link off in winecfg does, except for the copy. What the link
/// leads to is only read.
fn give_own_folder(link: &Path, running: Running, download: Download) -> Result<()> {
    let target = link.canonicalize()?;
    let game = in_folder(&target, GAME_FOLDER);
    let new = beside(link)?;
    let prepare = || -> Result<()> {
        fs::create_dir(&new)?;
        if game.exists() {
            download(&game)?;
            let copied = new.join(GAME_FOLDER);
            copy(&game, &copied)?;
            ensure!(
                same(&game, &copied)?,
                "the copy of the game's settings isn't the same. Try again"
            );
        }
        // One may have been started since.
        ensure_closed(running)?;
        ensure!(
            fs::read_link(link).is_ok() && link.canonicalize()? == target,
            "Documents just changed. Try again"
        );
        swap(link, &new)
    };
    prepare()
        .inspect_err(|_| {
            // Only what we just made.
            let _ = fs::remove_dir_all(&new);
        })
        .context("Couldn't give the prefix its own Documents folder")
}

/// Put a folder where a link is. The link comes back if that fails.
fn swap(link: &Path, new: &Path) -> Result<()> {
    let old = beside(link)?;
    fs::rename(link, &old)?;
    if let Err(error) = fs::rename(new, link) {
        fs::rename(&old, link)
            .with_context(|| format!("The link to Documents is now {}", old.display()))?;
        return Err(error.into());
    }
    // This removes the link, not what it leads to. It would do no harm if it stayed.
    let _ = fs::remove_file(&old);
    Ok(())
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let from = entry?.path();
        let to = to.join(from.file_name().context("It has no name")?);
        let kind =
            fs::metadata(&from).with_context(|| format!("Couldn't read {}", from.display()))?;
        let is_link = fs::symlink_metadata(&from)?.is_symlink();
        if kind.is_file() {
            // This follows links.
            fs::copy(&from, &to).with_context(|| format!("Couldn't copy {}", from.display()))?;
        } else if kind.is_dir() && !is_link {
            copy(&from, &to)?;
        } else {
            bail!("{} isn't a file or a folder", from.display());
        }
    }
    Ok(())
}

/// Whether two folders have the same files in them.
fn same(a: &Path, b: &Path) -> Result<bool> {
    let names = |folder: &Path| -> Result<Vec<_>> {
        let entries = fs::read_dir(folder)?.map(|entry| Ok(entry?.file_name()));
        let mut names = entries.collect::<Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    };
    let all = names(a)?;
    if all != names(b)? {
        return Ok(false);
    }
    for name in all {
        let (a, b) = (a.join(&name), b.join(&name));
        let equal = if a.is_dir() {
            same(&a, &b)?
        } else {
            fs::read(&a)? == fs::read(&b)?
        };
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::preferences::tests::Prefix;

    const GOOD: &str = "[Net]\r\nComputeUniquePort=True\r\n[Display]\r\nFullScreen=False\r\n";
    const BAD: &str = "[Net]\r\nComputeUniquePort=False\r\nA=\r\n[Display]\r\nFullScreen=True\r\n";

    /// A prefix, with the folder outside it that its Documents is a link to.
    struct Linked {
        prefix: Prefix,
        outside: Prefix,
    }

    impl Linked {
        fn new(name: &str) -> Self {
            let prefix = Prefix::new(name);
            let outside = Prefix::new(&format!("{name}-outside"));
            outside.preferences("Documents", GOOD);
            fs::write(outside.0.join("Documents/private.txt"), "mine").unwrap();
            fs::create_dir(outside.0.join("Documents/Asheron's Call/more")).unwrap();
            fs::write(
                outside.0.join("Documents/Asheron's Call/more/a.keymap"),
                "keys",
            )
            .unwrap();
            let home = prefix.0.join("drive_c/users/ann");
            fs::create_dir_all(&home).unwrap();
            symlink(outside.0.join("Documents"), home.join("Documents")).unwrap();
            Self { prefix, outside }
        }

        fn link(&self) -> PathBuf {
            self.prefix.0.join("drive_c/users/ann/Documents")
        }

        fn place(&self) -> Place {
            place(&self.prefix)
        }

        /// Nothing has changed outside, and nothing's left over next to the link.
        fn check_outside(&self) {
            let real = self.outside.0.join("Documents");
            assert_eq!(
                fs::read_to_string(real.join("private.txt")).unwrap(),
                "mine"
            );
            let file = real.join("Asheron's Call/UserPreferences.ini");
            assert_eq!(fs::read_to_string(file).unwrap(), GOOD);
            assert_eq!(
                fs::read_dir(real.join("Asheron's Call")).unwrap().count(),
                2
            );
            assert_eq!(
                fs::read_dir(self.link().parent().unwrap()).unwrap().count(),
                1
            );
        }
    }

    fn place(prefix: &Prefix) -> Place {
        let documents = documents(&prefix.0, Some("ann"));
        Place::in_folders(None, documents, Some(prefix.0.clone())).unwrap()
    }

    fn failed(report: &Report) -> Vec<(Check, bool)> {
        let failed = report.findings.iter().filter(|it| it.problem.is_some());
        failed.map(|it| (it.check, it.fixable)).collect()
    }

    fn none() -> Result<usize> {
        Ok(0)
    }

    fn nothing(_: &Path) -> Result<()> {
        Ok(())
    }

    #[test]
    fn finds_and_fixes_settings() {
        let prefix = Prefix::new("settings");
        prefix.preferences("drive_c/users/ann/Documents", BAD);
        let place = place(&prefix);
        fs::set_permissions(&place.file, fs::Permissions::from_mode(0o640)).unwrap();
        let look = || look_at(Some(place.clone()), true, &|_| false);
        assert_eq!(
            failed(&look()),
            [(Check::FullScreen, true), (Check::Ports, true)]
        );
        assert_eq!(look().warning(), Some(Check::FullScreen.warning()));

        fix_at(&place, Check::FullScreen, &none, &nothing).unwrap();
        assert_eq!(failed(&look()), [(Check::Ports, true)]);
        fix_at(&place, Check::Ports, &none, &nothing).unwrap();
        assert!(look().is_good());
        assert_eq!(
            fs::read_to_string(&place.file).unwrap(),
            "[Net]\r\nComputeUniquePort=True\r\nA=\r\n[Display]\r\nFullScreen=False\r\n"
        );
        let mode = fs::metadata(&place.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(
            fs::read_dir(place.file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn a_missing_setting_fails() {
        let prefix = Prefix::new("no-setting");
        prefix.preferences("drive_c/users/ann/Documents", "[Display]\r\n");
        let report = look_at(Some(place(&prefix)), false, &|_| true);
        // iCloud only matters on macOS.
        assert_eq!(
            failed(&report),
            [(Check::FullScreen, true), (Check::Ports, true)]
        );
    }

    #[test]
    fn makes_missing_settings() {
        let prefix = Prefix::new("missing");
        fs::create_dir_all(prefix.0.join("drive_c/users/ann/Documents")).unwrap();
        let look = || look_at(Some(place(&prefix)), true, &|_| false);
        let expected = [
            (Check::File, true),
            (Check::FullScreen, false),
            (Check::Ports, false),
        ];
        assert_eq!(failed(&look()), expected);
        fix_at(&place(&prefix), Check::File, &none, &nothing).unwrap();
        assert!(look().is_good());
        assert_eq!(fs::read_to_string(place(&prefix).file).unwrap(), GOOD);

        let report = look_at(None, true, &|_| false);
        assert!(failed(&report).iter().all(|(_, fixable)| !fixable));
        assert!(!report.is_good());
    }

    #[test]
    fn downloads_an_evicted_folder_before_making_settings() {
        let prefix = Prefix::new("evicted-folder");
        let folder = prefix.0.join("drive_c/users/ann/Documents/Asheron's Call");
        fs::create_dir_all(&folder).unwrap();
        let place = place(&prefix);
        let evicted = Cell::new(true);
        let asked = Cell::new(None);
        let download = |path: &Path| {
            asked.set(Some(path.to_path_buf()));
            if path == folder {
                evicted.set(false);
            }
            Ok(())
        };
        let is_evicted = |path: &Path| evicted.get() && path == folder;
        fix_at_with(&place, Check::File, &none, &download, &is_evicted).unwrap();
        assert_eq!(asked.take(), Some(folder));
        assert!(!evicted.get());
        assert_eq!(fs::read_to_string(&place.file).unwrap(), GOOD);
    }

    #[test]
    fn doesnt_wait_for_what_isnt_a_file() {
        let prefix = Prefix::new("pipe");
        let folder = prefix.0.join("drive_c/users/ann/Documents/Asheron's Call");
        fs::create_dir_all(&folder).unwrap();
        let pipe = folder.join("UserPreferences.ini");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(pipe)
                .status()
                .unwrap()
                .success()
        );
        let report = look_at(Some(place(&prefix)), false, &|_| false);
        assert_eq!(failed(&report)[0], (Check::File, false));
    }

    #[test]
    fn leaves_settings_alone_while_theyre_used() {
        let prefix = Prefix::new("used");
        prefix.preferences("drive_c/users/ann/Documents", BAD);
        let place = place(&prefix);
        let fix = |running: Running| fix_at(&place, Check::Ports, running, &nothing);
        assert!(format!("{:#}", fix(&|| Ok(1)).unwrap_err()).contains("Close it first"));
        assert!(fix(&|| bail!("no ps")).is_err());
        // One that starts just before the end counts too, and so does a change.
        let calls = Cell::new(0);
        let late = || Ok(calls.replace(calls.get() + 1));
        assert!(format!("{:#}", fix(&late).unwrap_err()).contains("Close it first"));
        assert_eq!(calls.get(), 2);
        assert_eq!(fs::read_to_string(&place.file).unwrap(), BAD);
        calls.set(0);
        let saves = || {
            if calls.replace(1) == 1 {
                fs::write(&place.file, "[Net]\r\n")?;
            }
            Ok(0)
        };
        assert!(format!("{:#}", fix(&saves).unwrap_err()).contains("just changed"));
        assert_eq!(fs::read_to_string(&place.file).unwrap(), "[Net]\r\n");
        assert_eq!(
            fs::read_dir(place.file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn takes_documents_out_of_icloud() {
        let linked = Linked::new("icloud");
        let real = linked.outside.0.canonicalize().unwrap();
        let in_icloud = |path: &Path| {
            path.canonicalize()
                .is_ok_and(|path| path.starts_with(&real))
        };
        let look = || look_at(Some(linked.place()), true, &in_icloud);
        fs::write(&linked.place().file, BAD).unwrap();
        // Nothing in iCloud is changed, so the rest has to wait.
        let expected = [
            (Check::Folder, true),
            (Check::FullScreen, false),
            (Check::Ports, false),
        ];
        assert_eq!(failed(&look()), expected);
        fs::write(&linked.place().file, GOOD).unwrap();

        let asked = Cell::new(None);
        let download = |path: &Path| {
            asked.set(Some(path.to_path_buf()));
            Ok(())
        };
        fix_at(&linked.place(), Check::Folder, &none, &download).unwrap();
        assert_eq!(asked.take(), Some(real.join("Documents/Asheron's Call")));
        assert!(look().is_good());
        assert!(fs::symlink_metadata(linked.link()).unwrap().is_dir());
        // Only the game's folder is copied.
        assert_eq!(fs::read_dir(linked.link()).unwrap().count(), 1);
        let keys = linked.link().join("Asheron's Call/more/a.keymap");
        assert_eq!(fs::read_to_string(keys).unwrap(), "keys");
        linked.check_outside();
        // There's no link to replace any more.
        assert!(fix_at(&linked.place(), Check::Folder, &none, &nothing).is_err());
    }

    #[test]
    fn makes_an_empty_folder_if_the_game_has_none() {
        let linked = Linked::new("never-run");
        fs::remove_dir_all(linked.outside.0.join("Documents/Asheron's Call")).unwrap();
        fix_at(&linked.place(), Check::Folder, &none, &nothing).unwrap();
        assert_eq!(fs::read_dir(linked.link()).unwrap().count(), 0);
        assert!(!fs::symlink_metadata(linked.link()).unwrap().is_symlink());
    }

    #[test]
    fn keeps_the_link_if_anything_fails() {
        let linked = Linked::new("failing");
        let real = linked.outside.0.join("Documents/Asheron's Call");
        let fix = |running: Running, download: Download| {
            assert!(fix_at(&linked.place(), Check::Folder, running, download).is_err());
            assert_eq!(
                fs::read_link(linked.link()).unwrap(),
                linked.outside.0.join("Documents")
            );
            linked.check_outside();
        };
        fix(&|| Ok(2), &nothing);
        fix(&none, &|_| bail!("offline"));
        let calls = Cell::new(0);
        fix(&|| Ok(calls.replace(calls.get() + 1)), &nothing);
        assert_eq!(calls.get(), 2);
        // A file that can't be read.
        let keys = real.join("more/a.keymap");
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o000)).unwrap();
        // Root can read everything.
        if fs::read(&keys).is_err() {
            fix(&none, &nothing);
        }
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o644)).unwrap();

        // The folder can't take the link's place.
        assert!(swap(&linked.link(), &linked.prefix.0.join("gone")).is_err());
        assert!(fs::read_link(linked.link()).is_ok());
        linked.check_outside();
    }

    #[test]
    fn only_replaces_links_out_of_the_prefix() {
        let prefix = Prefix::new("inside");
        prefix.preferences("drive_c/Mine", GOOD);
        let home = prefix.0.join("drive_c/users/ann");
        fs::create_dir_all(&home).unwrap();
        symlink(prefix.0.join("drive_c/Mine"), home.join("Documents")).unwrap();
        assert_eq!(link_out(&place(&prefix)), None);
        // The whole prefix could be in iCloud. That's for them to sort out.
        let report = look_at(Some(place(&prefix)), true, &|_| true);
        assert_eq!(failed(&report), [(Check::Folder, false)]);
        assert!(fix_at(&place(&prefix), Check::Folder, &none, &nothing).is_err());
        assert!(fs::read_link(home.join("Documents")).is_ok());
    }

    #[test]
    fn notices_a_bad_copy() {
        let (a, b) = (Prefix::new("same-a"), Prefix::new("same-b"));
        for folder in [&a, &b] {
            folder.preferences("x", GOOD);
        }
        assert!(same(&a.0, &b.0).unwrap());
        b.preferences("x", BAD);
        assert!(!same(&a.0, &b.0).unwrap());
        b.preferences("x", GOOD);
        fs::write(b.0.join("x/more"), "").unwrap();
        assert!(!same(&a.0, &b.0).unwrap());
    }

    #[test]
    fn knows_which_clients_share_settings() {
        let linked = Linked::new("shares");
        let prefix = linked.prefix.0.canonicalize().unwrap();
        let file = linked.place().file;
        assert!(shares(&prefix.join("drive_c/AC"), &prefix, &file));
        // We can't tell what this one uses.
        assert!(shares(Path::new("/games/ac"), &prefix, &file));

        let other = Prefix::new("shares-other");
        let home = other.0.join("drive_c/users/crossover");
        fs::create_dir_all(&home).unwrap();
        let game = other.0.join("drive_c/AC");
        assert!(!shares(&game, &prefix, &file));
        symlink(linked.outside.0.join("Documents"), home.join("Documents")).unwrap();
        assert!(shares(&game, &prefix, &file));
        // Still shared when the settings file doesn't exist yet.
        fs::remove_file(&file).unwrap();
        assert!(shares(&game, &prefix, &file));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn temporary_files_arent_in_icloud() {
        let prefix = Prefix::new("local");
        assert!(!is_in_icloud(&prefix.0) && !is_evicted(&prefix.0));
        assert!(!is_in_icloud(Path::new("/nowhere")));
        download(&prefix.0).unwrap();
    }
}
