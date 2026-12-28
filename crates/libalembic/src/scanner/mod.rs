//! Finds Asheron's Call, and the DLLs that can be loaded into it.

mod lutris;
mod wine;

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::client_config::WindowsClientConfig;
use crate::inject_config::{DllType, InjectConfig};
use crate::settings::ClientConfigType;

const EXE: &str = "acclient.exe";
/// When the final (2016) acclient.exe was built, from its PE header.
const FINAL_BUILD: u32 = 0x557a_956c;

/// Where the client is usually installed on a C: drive.
const CLIENT_FOLDERS: [&str; 5] = [
    "Turbine/Asheron's Call",
    "Program Files/Turbine/Asheron's Call",
    "Program Files (x86)/Turbine/Asheron's Call",
    "AC",
    "Games/AC",
];
const DECAL_FOLDERS: [&str; 6] = [
    "Decal",
    "Decal 3.0",
    "Program Files/Decal",
    "Program Files/Decal 3.0",
    "Program Files (x86)/Decal",
    "Program Files (x86)/Decal 3.0",
];

/// A client that was found.
#[derive(Clone, Debug)]
pub struct Found {
    pub config: ClientConfigType,
    /// Whether it's the final build, which is the one Alembic is made for.
    pub final_build: bool,
    /// Whether the game's data files are next to it.
    pub has_data: bool,
}

impl Found {
    fn new(exe: &Path, config: ClientConfigType) -> Self {
        Self {
            config,
            final_build: is_final_build(exe),
            has_data: has_data(exe),
        }
    }

    /// Why this client might not work.
    pub fn warning(&self) -> Option<&'static str> {
        if !self.final_build {
            Some("Not the final version of the client, which Alembic is made for.")
        } else if !self.has_data {
            Some("The game's data files aren't next to it.")
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Discovery {
    /// The best ones are first.
    pub clients: Vec<Found>,
    /// Wine prefixes that have the client, but whose Wine is missing.
    pub without_wine: Vec<PathBuf>,
    /// The Wine prefixes that were checked for a client. On Windows, the folders.
    pub searched: Vec<PathBuf>,
}

/// Look for clients. This can take a few seconds.
pub fn discover() -> Discovery {
    let mut discovery = if cfg!(target_os = "windows") {
        discover_on_windows()
    } else {
        wine::discover()
    };
    // Otherwise, this keeps the order they were found in.
    discovery
        .clients
        .sort_by_key(|found| (!found.final_build, !found.has_data));
    discovery
}

/// The client at a path that someone picked: the client itself, its folder, a Wine
/// prefix, or an app with a prefix inside. It has to be in a Wine prefix, except on
/// Windows.
pub fn locate(path: &Path) -> Result<Found> {
    if cfg!(target_os = "windows") {
        locate_on_windows(path)
    } else {
        wine::locate(path)
    }
}

fn locate_on_windows(path: &Path) -> Result<Found> {
    let exe = if path.is_file() {
        let name = path.file_name().unwrap_or_default();
        anyhow::ensure!(name.eq_ignore_ascii_case(EXE), "Pick {EXE}, or its folder.");
        path.to_path_buf()
    } else {
        path.join(EXE)
    };
    anyhow::ensure!(exe.is_file(), "There's no {EXE} in {}.", path.display());
    Ok(windows_client(&exe))
}

/// A client that's installed on this Windows computer.
fn windows_client(exe: &Path) -> Found {
    let dlls = dlls_on_drive(Path::new("C:\\"));
    let folder = exe.parent().unwrap_or(exe);
    let config = ClientConfigType::Windows(WindowsClientConfig {
        name: format!("Asheron's Call - {}", folder.display()),
        client_path: exe.into(),
        selected_dll: (!dlls.is_empty()).then_some(0),
        dlls,
    });
    Found::new(exe, config)
}

fn discover_on_windows() -> Discovery {
    let searched = CLIENT_FOLDERS.map(|folder| PathBuf::from(on_c_drive(folder)));
    let clients = searched.iter().filter_map(|folder| {
        let exe = folder.join(EXE);
        exe.is_file().then(|| windows_client(&exe))
    });
    Discovery {
        clients: clients.collect(),
        without_wine: vec![],
        searched: searched.to_vec(),
    }
}

/// The DLLs that are installed alongside a client, in the same Wine prefix if it has one.
pub fn find_dlls(client: &ClientConfigType) -> Vec<InjectConfig> {
    match client {
        ClientConfigType::Windows(_) => dlls_on_drive(Path::new("C:\\")),
        ClientConfigType::Wine(_) => client
            .wine_prefix()
            .map(|prefix| dlls_on_drive(&prefix.join("drive_c")))
            .unwrap_or_default(),
    }
}

/// DLLs on a C: drive, given where the drive really is.
fn dlls_on_drive(drive: &Path) -> Vec<InjectConfig> {
    let mut dlls = Vec::new();
    let mut find = |path: String, dll_type: DllType, startup_function: Option<&str>| {
        if drive.join(&path).is_file() {
            dlls.push(InjectConfig {
                dll_type,
                dll_path: on_c_drive(&path).into(),
                startup_function: startup_function.map(Into::into),
            });
        }
    };
    find("Alembic.dll".into(), DllType::Alembic, None);
    for folder in CLIENT_FOLDERS {
        find(format!("{folder}/Alembic.dll"), DllType::Alembic, None);
    }
    for folder in DECAL_FOLDERS {
        let startup = Some("DecalStartup");
        find(format!("{folder}/Inject.dll"), DllType::Decal, startup);
    }
    dlls
}

/// The Windows path of a relative path on the C: drive.
fn on_c_drive(path: &str) -> String {
    format!("C:\\{}", path.replace('/', "\\"))
}

/// Convert a path on a Wine prefix's C: drive to a Windows path.
fn unix_to_windows_path(prefix: &Path, path: &Path) -> Option<PathBuf> {
    let path = path.strip_prefix(prefix.join("drive_c")).ok()?;
    Some(on_c_drive(&path.to_string_lossy()).into())
}

/// Convert a Windows-style path back to a Unix path within a Wine prefix
pub fn windows_to_unix_path(prefix: &Path, windows_path: &Path) -> Result<PathBuf> {
    let path = windows_path.to_string_lossy();
    let Some(path) = path.strip_prefix("C:\\").or(path.strip_prefix("c:\\")) else {
        anyhow::bail!("Path isn't on the C: drive: {}", windows_path.display());
    };
    Ok(prefix.join("drive_c").join(path.replace('\\', "/")))
}

fn is_final_build(exe: &Path) -> bool {
    build_time(exe).is_ok_and(|time| time == FINAL_BUILD)
}

/// The timestamp in an exe's PE header.
fn build_time(exe: &Path) -> std::io::Result<u32> {
    let mut file = std::fs::File::open(exe)?;
    let mut read = |at: u64| {
        let mut bytes = [0; 4];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut bytes)?;
        std::io::Result::Ok(u32::from_le_bytes(bytes))
    };
    let header = read(0x3c)?;
    read(u64::from(header) + 8)
}

fn has_data(exe: &Path) -> bool {
    let files = ["client_portal.dat", "client_cell_1.dat"];
    files.iter().all(|file| exe.with_file_name(file).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_a_client_on_windows() {
        let folder = std::env::temp_dir().join(format!("alembic-locate-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(locate_on_windows(&folder).is_err());
        let exe = folder.join(EXE);
        std::fs::write(&exe, "").unwrap();
        let other = folder.join("other.exe");
        std::fs::write(&other, "").unwrap();
        for path in [&folder, &exe] {
            let found = locate_on_windows(path).unwrap();
            assert!(found.config.is_windows());
            assert_eq!(found.config.client_path(), exe);
        }
        assert!(locate_on_windows(&other).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn converts_paths_both_ways() {
        let prefix = Path::new("/home/me/.wine");
        let unix = prefix.join("drive_c/Turbine/Asheron's Call/acclient.exe");
        let windows = unix_to_windows_path(prefix, &unix).unwrap();
        assert_eq!(
            windows.to_str(),
            Some(r"C:\Turbine\Asheron's Call\acclient.exe")
        );
        assert_eq!(windows_to_unix_path(prefix, &windows).unwrap(), unix);

        assert_eq!(unix_to_windows_path(prefix, Path::new("/etc/hosts")), None);
        assert!(windows_to_unix_path(prefix, Path::new("/etc/hosts")).is_err());
    }
}
