#[cfg(target_os = "macos")]
use std::ffi::OsString;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::bail;
use directories::BaseDirs;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

use crate::client_config::{ClientConfig, LaunchCommand, WindowsClientConfig, WineClientConfig};
use crate::inject_config::InjectConfig;
use crate::validation::ValidationResult;

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClientConfigType {
    Windows(WindowsClientConfig),
    Wine(WineClientConfig),
}

impl ClientConfigType {
    pub fn name(&self) -> &str {
        match self {
            ClientConfigType::Windows(c) => &c.name,
            ClientConfigType::Wine(c) => &c.name,
        }
    }

    pub fn name_mut(&mut self) -> &mut String {
        match self {
            ClientConfigType::Windows(c) => &mut c.name,
            ClientConfigType::Wine(c) => &mut c.name,
        }
    }

    pub fn client_path(&self) -> &std::path::Path {
        match self {
            ClientConfigType::Windows(c) => &c.client_path,
            ClientConfigType::Wine(c) => &c.client_path,
        }
    }

    pub fn client_path_mut(&mut self) -> &mut std::path::PathBuf {
        match self {
            ClientConfigType::Windows(c) => &mut c.client_path,
            ClientConfigType::Wine(c) => &mut c.client_path,
        }
    }

    pub fn launch_command(&self) -> Option<&LaunchCommand> {
        match self {
            ClientConfigType::Windows(_) => None,
            ClientConfigType::Wine(c) => Some(&c.launch_command),
        }
    }

    pub fn launch_command_mut(&mut self) -> Option<&mut LaunchCommand> {
        match self {
            ClientConfigType::Windows(_) => None,
            ClientConfigType::Wine(c) => Some(&mut c.launch_command),
        }
    }

    /// None for a client that doesn't use Wine.
    pub fn wine_prefix(&self) -> Option<PathBuf> {
        match self {
            ClientConfigType::Windows(_) => None,
            ClientConfigType::Wine(client) => Some(client.prefix()),
        }
    }

    /// Whether this is the same installation as another, however each is set up.
    pub fn is_same(&self, other: &Self) -> bool {
        self.client_path() == other.client_path() && self.wine_prefix() == other.wine_prefix()
    }

    pub fn install_path(&self) -> std::path::PathBuf {
        crate::client_config::windows_path_parent(self.client_path())
    }

    pub fn is_wine(&self) -> bool {
        matches!(self, ClientConfigType::Wine(_))
    }

    pub fn is_windows(&self) -> bool {
        matches!(self, ClientConfigType::Windows(_))
    }

    /// Whether it's the kind of client that this system runs.
    pub fn runs_here(&self) -> bool {
        self.is_windows() == cfg!(target_os = "windows")
    }

    pub fn dlls(&self) -> &Vec<InjectConfig> {
        match self {
            ClientConfigType::Windows(c) => &c.dlls,
            ClientConfigType::Wine(c) => &c.dlls,
        }
    }

    pub fn dlls_mut(&mut self) -> &mut Vec<InjectConfig> {
        match self {
            ClientConfigType::Windows(c) => &mut c.dlls,
            ClientConfigType::Wine(c) => &mut c.dlls,
        }
    }

    pub fn selected_dll(&self) -> Option<usize> {
        match self {
            ClientConfigType::Windows(c) => c.selected_dll,
            ClientConfigType::Wine(c) => c.selected_dll,
        }
    }

    pub fn selected_dll_mut(&mut self) -> &mut Option<usize> {
        match self {
            ClientConfigType::Windows(c) => &mut c.selected_dll,
            ClientConfigType::Wine(c) => &mut c.selected_dll,
        }
    }

    pub fn validate(&self, inject_config: Option<&InjectConfig>) -> ValidationResult {
        match self {
            ClientConfigType::Windows(c) => c.validate(inject_config),
            ClientConfigType::Wine(c) => c.validate(inject_config),
        }
    }
}

impl std::fmt::Display for ClientConfigType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::client_config::ClientConfig;

        match self {
            ClientConfigType::Windows(c) => ClientConfig::fmt_display(c, f),
            ClientConfigType::Wine(c) => ClientConfig::fmt_display(c, f),
        }
    }
}

const SETTINGS_VERSION: u32 = 1;
const SETTINGS_DIR_NAME: &str = "Alembic";
const SETTINGS_FILE_NAME: &str = "config.json";
const STATE_VERSION: u32 = 1;
const STATE_FILE_NAME: &str = "state.json";
#[allow(dead_code)]
const ENV_PREFIX: &str = "ALEMBIC";

#[allow(dead_code)]
pub struct SettingsManager {
    pub settings: Arc<RwLock<AlembicSettings>>,
}

static SETTINGS: Lazy<SettingsManager> =
    Lazy::new(|| SettingsManager::new().expect("Failed to initialize settings"));

impl SettingsManager {
    pub fn new() -> anyhow::Result<Self> {
        let mut loaded_settings = AlembicSettings::new();
        loaded_settings.load()?;

        Ok(Self {
            settings: Arc::new(RwLock::new(loaded_settings)),
        })
    }

    pub fn save() -> anyhow::Result<()> {
        SETTINGS.settings.read().unwrap().save()
    }

    pub fn get<T, F>(f: F) -> T
    where
        F: Fn(&AlembicSettings) -> T,
        T: Clone,
    {
        let settings = SETTINGS.settings.read().unwrap();
        f(&settings)
    }

    pub fn modify<F>(f: F) -> anyhow::Result<()>
    where
        F: FnOnce(&mut AlembicSettings),
    {
        let mut settings = SETTINGS.settings.write().unwrap();
        f(&mut settings);
        settings.save()
    }

    pub fn to_string() -> Result<std::string::String, serde_json::Error> {
        let settings = SETTINGS.settings.read().unwrap();
        serde_json::to_string_pretty(&*settings)
    }
}

/// All settings, as used in memory. On disk these are split into [`ConfigFile`]
/// and [`StateFile`].
#[derive(Serialize, Deserialize, Debug)]
pub struct AlembicSettings {
    pub version: u32,
    pub is_configured: bool,

    /// All discovered/configured client installations
    #[serde(default)]
    pub clients: Vec<ClientConfigType>,

    /// Index of the currently selected client
    #[serde(default)]
    pub selected_client: Option<usize>,

    pub selected_server: Option<usize>,
    pub selected_account: Option<usize>,
    pub accounts: Vec<Account>,
    pub servers: Vec<ServerInfo>,
}

impl Default for AlembicSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl AlembicSettings {
    pub fn new() -> AlembicSettings {
        AlembicSettings {
            version: SETTINGS_VERSION,
            is_configured: false,
            clients: vec![],
            selected_client: None,
            selected_account: None,
            selected_server: None,
            accounts: vec![],
            servers: vec![],
        }
    }

    /// Get the currently selected client config
    pub fn get_selected_client(&self) -> Option<&ClientConfigType> {
        self.selected_client.and_then(|idx| self.clients.get(idx))
    }

    /// Get mutable reference to selected client
    pub fn get_selected_client_mut(&mut self) -> Option<&mut ClientConfigType> {
        self.selected_client
            .and_then(|idx| self.clients.get_mut(idx))
    }

    /// Add a new client config and optionally select it
    pub fn add_client(&mut self, config: ClientConfigType, select: bool) {
        self.clients.push(config);
        if select || self.selected_client.is_none() {
            self.selected_client = Some(self.clients.len() - 1);
        }
    }

    /// The index of a client that's the same installation as this one
    pub fn find_client(&self, client: &ClientConfigType) -> Option<usize> {
        self.clients.iter().position(|known| known.is_same(client))
    }

    /// Select a client, adding it first if it's new
    pub fn use_client(&mut self, client: ClientConfigType) {
        match self.find_client(&client) {
            Some(index) => self.selected_client = Some(index),
            None => self.add_client(client, true),
        }
    }

    /// Remove a client config by index
    pub fn remove_client(&mut self, index: usize) -> Option<ClientConfigType> {
        if index < self.clients.len() {
            let removed = self.clients.remove(index);

            // Adjust selected_client if needed
            if let Some(selected) = self.selected_client {
                if selected == index {
                    // Removed the selected client
                    self.selected_client = if self.clients.is_empty() {
                        None
                    } else {
                        Some(0) // Select first remaining
                    };
                } else if selected > index {
                    // Adjust index after removal
                    self.selected_client = Some(selected - 1);
                }
            }

            Some(removed)
        } else {
            None
        }
    }

    /// Remove a server, and its accounts, by index
    pub fn remove_server(&mut self, index: usize) {
        if index >= self.servers.len() {
            return;
        }
        self.servers.remove(index);
        self.selected_server = index_after_removal(self.selected_server, index);
        for i in (0..self.accounts.len()).rev() {
            if self.accounts[i].server_index == index {
                self.remove_account(i);
            } else if self.accounts[i].server_index > index {
                self.accounts[i].server_index -= 1;
            }
        }
    }

    /// Remove an account by index
    pub fn remove_account(&mut self, index: usize) {
        if index < self.accounts.len() {
            self.accounts.remove(index);
            self.selected_account = index_after_removal(self.selected_account, index);
        }
    }

    /// Get the selected server
    pub fn get_selected_server(&self) -> Option<&ServerInfo> {
        self.selected_server.and_then(|idx| self.servers.get(idx))
    }

    /// Get the selected account
    pub fn get_selected_account(&self) -> Option<&Account> {
        self.selected_account.and_then(|idx| self.accounts.get(idx))
    }

    /// The accounts on a server, with their indices among all of them.
    pub fn accounts_on(&self, server: usize) -> impl Iterator<Item = (usize, &Account)> {
        let accounts = self.accounts.iter().enumerate();
        accounts.filter(move |(_, account)| account.server_index == server)
    }

    /// The selected account, if it's on the selected server. Its password is none of another
    /// server's business.
    pub fn get_selected_account_there(&self) -> Option<&Account> {
        let account = self.get_selected_account()?;
        (Some(account.server_index) == self.selected_server).then_some(account)
    }

    /// Get the selected DLL for the selected client
    pub fn get_selected_dll(&self) -> Option<&InjectConfig> {
        self.get_selected_client()
            .and_then(|client| client.selected_dll().and_then(|idx| client.dlls().get(idx)))
    }

    /// Get mutable reference to DLLs for a specific client
    pub fn get_client_dlls_mut(&mut self, client_idx: usize) -> Option<&mut Vec<InjectConfig>> {
        self.clients.get_mut(client_idx).map(|c| c.dlls_mut())
    }

    /// Get immutable reference to DLLs for a specific client
    pub fn get_client_dlls(&self, client_idx: usize) -> Option<&Vec<InjectConfig>> {
        self.clients.get(client_idx).map(|c| c.dlls())
    }

    /// Get selected DLL for a specific client
    pub fn get_client_selected_dll(&self, client_idx: usize) -> Option<&InjectConfig> {
        self.clients
            .get(client_idx)
            .and_then(|client| client.selected_dll().and_then(|idx| client.dlls().get(idx)))
    }

    /// Add a DLL to a specific client, skipping if a DLL with the same path already exists
    pub fn add_dll_to_client(&mut self, client_idx: usize, inject_config: InjectConfig) -> bool {
        if let Some(client) = self.clients.get_mut(client_idx) {
            let already_exists = client
                .dlls()
                .iter()
                .any(|existing| existing.dll_path == inject_config.dll_path);
            if already_exists {
                return false;
            }
            client.dlls_mut().push(inject_config);
            true
        } else {
            false
        }
    }

    /// Look for DLLs that are installed alongside a client, and add any that are new.
    /// Selects the first if the client had none. Returns how many there were.
    pub fn find_dlls_for_client(&mut self, client_idx: usize) -> usize {
        let Some(client) = self.clients.get(client_idx) else {
            return 0;
        };
        let had_none = client.dlls().is_empty();
        let dlls = crate::scanner::find_dlls(client);
        let found = dlls.len();
        for dll in dlls {
            self.add_dll_to_client(client_idx, dll);
        }
        if had_none && found > 0 {
            self.select_dll_for_client(client_idx, Some(0));
        }
        found
    }

    /// Remove a DLL from a specific client by index
    pub fn remove_dll_from_client(&mut self, client_idx: usize, dll_idx: usize) -> bool {
        if let Some(client) = self.clients.get_mut(client_idx) {
            let dlls = client.dlls_mut();
            if dll_idx < dlls.len() {
                dlls.remove(dll_idx);
                // Adjust selected_dll if needed
                let selected_dll = client.selected_dll_mut();
                if let Some(selected) = *selected_dll {
                    if selected == dll_idx {
                        *selected_dll = None;
                    } else if selected > dll_idx {
                        *selected_dll = Some(selected - 1);
                    }
                }
                true
            } else {
                false
            }
        } else {
            false
        }
    }

    /// Set the selected DLL for a specific client
    pub fn select_dll_for_client(&mut self, client_idx: usize, dll_idx: Option<usize>) {
        if let Some(client) = self.clients.get_mut(client_idx) {
            *client.selected_dll_mut() = dll_idx;
        }
    }
}

/// What the user set up. Stored in the config directory.
#[derive(Serialize, Deserialize, Debug)]
struct ConfigFile {
    version: u32,
    #[serde(default)]
    clients: Vec<ClientConfigType>,
    #[serde(default)]
    servers: Vec<ServerInfo>,
    #[serde(default)]
    accounts: Vec<Account>,
}

/// What the app remembers between runs. Stored in the state directory and safe
/// to delete.
#[derive(Serialize, Deserialize, Debug)]
struct StateFile {
    version: u32,
    is_configured: bool,
    #[serde(default)]
    selected_client: Option<usize>,
    #[serde(default)]
    selected_server: Option<usize>,
    #[serde(default)]
    selected_account: Option<usize>,
    /// Selected DLL of each client, in the same order as the config's clients
    #[serde(default)]
    selected_dlls: Vec<DllSelection>,
}

/// Includes which client it's for, so a selection is never applied to a
/// different client after the config was edited by hand. That could launch the
/// client with the wrong DLL.
#[derive(Serialize, Deserialize, Debug)]
struct DllSelection {
    client_name: String,
    client_path: PathBuf,
    selected_dll: Option<usize>,
}

impl DllSelection {
    fn new(client: &ClientConfigType) -> Self {
        Self {
            client_name: client.name().to_string(),
            client_path: client.client_path().to_path_buf(),
            selected_dll: client.selected_dll(),
        }
    }

    fn is_for(&self, client: &ClientConfigType) -> bool {
        self.client_name == client.name() && self.client_path == client.client_path()
    }
}

impl AlembicSettings {
    /// Load from disk, creating the files with defaults if there's no config yet
    pub fn load(&mut self) -> anyhow::Result<()> {
        *self = Self::load_or_create(
            &get_settings_dir()?.join(SETTINGS_FILE_NAME),
            &get_state_dir()?.join(STATE_FILE_NAME),
        )?;

        Ok(())
    }

    fn load_or_create(config_path: &Path, state_path: &Path) -> anyhow::Result<Self> {
        let settings = Self::load_from(config_path, state_path)?;

        if !fs::exists(config_path)? {
            settings.save_to(config_path, state_path)?;
        } else if let Err(error) = restrict_to_owner(config_path) {
            // Not fatal, since the config may be on a read-only file system
            eprintln!(
                "Failed to restrict access to {}: {error}",
                config_path.display()
            );
        }

        Ok(settings)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(
            &get_settings_dir()?.join(SETTINGS_FILE_NAME),
            &get_state_dir()?.join(STATE_FILE_NAME),
        )
    }

    fn load_from(config_path: &Path, state_path: &Path) -> anyhow::Result<Self> {
        let config = match read_if_exists(config_path)? {
            Some(contents) => serde_json::from_str(&contents)?,
            None => ConfigFile {
                version: SETTINGS_VERSION,
                clients: vec![],
                servers: vec![],
                accounts: vec![],
            },
        };

        // State is disposable, so an unreadable file shouldn't stop us starting
        let state = read_if_exists(state_path)
            .and_then(|contents| Ok(contents.map(|c| serde_json::from_str(&c)).transpose()?))
            .unwrap_or_else(|error| {
                eprintln!(
                    "Ignoring invalid state file {}: {error}",
                    state_path.display()
                );
                None
            });

        Ok(Self::from_files(config, state))
    }

    fn save_to(&self, config_path: &Path, state_path: &Path) -> anyhow::Result<()> {
        let config = ConfigFile {
            version: self.version,
            clients: self.clients.clone(),
            servers: self.servers.clone(),
            accounts: self.accounts.clone(),
        };
        let state = StateFile {
            version: STATE_VERSION,
            is_configured: self.is_configured,
            selected_client: self.selected_client,
            selected_server: self.selected_server,
            selected_account: self.selected_account,
            selected_dlls: self.clients.iter().map(DllSelection::new).collect(),
        };

        write_private(config_path, &serde_json::to_string_pretty(&config)?)?;

        // State is disposable, so failing to save it isn't fatal
        if let Err(error) = write_private(state_path, &serde_json::to_string_pretty(&state)?) {
            eprintln!("Failed to save state to {}: {error}", state_path.display());
        }

        Ok(())
    }

    fn from_files(config: ConfigFile, state: Option<StateFile>) -> Self {
        let state = state.unwrap_or_else(|| StateFile {
            version: STATE_VERSION,
            is_configured: !config.clients.is_empty(),
            selected_client: None,
            selected_server: None,
            selected_account: None,
            selected_dlls: vec![],
        });

        // The files can change independently, so drop selections that no longer
        // point at anything.
        let valid = |index: Option<usize>, len: usize| index.filter(|i| *i < len);

        let mut clients = config.clients;
        for (client, selection) in clients.iter_mut().zip(state.selected_dlls) {
            if selection.is_for(client) {
                *client.selected_dll_mut() = valid(selection.selected_dll, client.dlls().len());
            }
        }

        AlembicSettings {
            version: config.version,
            is_configured: state.is_configured,
            selected_client: valid(state.selected_client, clients.len()),
            selected_server: valid(state.selected_server, config.servers.len()),
            selected_account: valid(state.selected_account, config.accounts.len()),
            clients,
            servers: config.servers,
            accounts: config.accounts,
        }
    }
}

fn index_after_removal(index: Option<usize>, removed: usize) -> Option<usize> {
    match index? {
        i if i == removed => None,
        i if i > removed => Some(i - 1),
        i => Some(i),
    }
}

pub(crate) fn read_if_exists(path: &Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Atomically write a file only its owner can access on Unix, creating parent
/// directories as needed. The config holds plaintext account passwords.
///
/// The contents go to a temporary file that then replaces the original, so a
/// failed or interrupted write leaves the original intact.
pub fn write_private(path: &Path, contents: &str) -> anyhow::Result<()> {
    let path = resolve_symlinks(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let temp_path = path.with_extension(format!("json.{}.tmp", std::process::id()));

    let result =
        write_new_private(&temp_path, contents).and_then(|_| fs::rename(&temp_path, &path));
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }

    Ok(result?)
}

/// Tighten a config that was created by hand or by an older version
#[cfg(unix)]
fn restrict_to_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Find the file to write to, so that saving goes through symlinks instead of
/// replacing them. Config files are often linked into a dotfiles repo.
fn resolve_symlinks(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        result => return result,
    }

    // The file doesn't exist yet, but there may still be links pointing to where
    // it should be. This ends because canonicalize fails differently for cycles.
    let mut path = path.to_path_buf();
    while let Ok(target) = fs::read_link(&path) {
        path = match path.parent() {
            Some(parent) => parent.join(target),
            None => target,
        };
    }

    Ok(path)
}

fn write_new_private(path: &Path, contents: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let mut file = options.open(path)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct ServerInfo {
    pub name: String,
    pub hostname: String,
    pub port: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize, Debug)]
pub struct Account {
    pub server_index: usize,
    pub username: String,
    pub password: String,
}

fn get_base_dirs() -> anyhow::Result<BaseDirs> {
    match BaseDirs::new() {
        Some(dirs) => Ok(dirs),
        None => bail!("Failed to get BaseDirs. Can't locate settings."),
    }
}

// `directories` maps everything to ~/Library/Application Support on macOS. We
// follow the XDG Base Directory spec there instead, same as on Linux.

pub fn get_settings_dir() -> anyhow::Result<PathBuf> {
    let base_dirs = get_base_dirs()?;

    #[cfg(target_os = "macos")]
    let dir = xdg_config_dir(|var| std::env::var_os(var), base_dirs.home_dir());
    #[cfg(not(target_os = "macos"))]
    let dir = base_dirs.config_dir();

    Ok(dir.join(SETTINGS_DIR_NAME))
}

pub fn get_state_dir() -> anyhow::Result<PathBuf> {
    let base_dirs = get_base_dirs()?;

    #[cfg(target_os = "macos")]
    let dir = xdg_state_dir(|var| std::env::var_os(var), base_dirs.home_dir());
    // Windows has no state directory, so use %LOCALAPPDATA%
    #[cfg(not(target_os = "macos"))]
    let dir = base_dirs
        .state_dir()
        .unwrap_or_else(|| base_dirs.data_local_dir());

    Ok(dir.join(SETTINGS_DIR_NAME))
}

#[cfg(target_os = "macos")]
fn xdg_config_dir(env: impl Fn(&str) -> Option<OsString>, home: &Path) -> PathBuf {
    resolve_xdg_dir(env("XDG_CONFIG_HOME"), home, ".config")
}

#[cfg(target_os = "macos")]
fn xdg_state_dir(env: impl Fn(&str) -> Option<OsString>, home: &Path) -> PathBuf {
    resolve_xdg_dir(env("XDG_STATE_HOME"), home, ".local/state")
}

/// Per the spec, an unset, empty, or relative value falls back to the default.
#[cfg(target_os = "macos")]
fn resolve_xdg_dir(value: Option<OsString>, home: &Path, default: &str) -> PathBuf {
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(default))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temp directory that's removed on drop
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("alembic-settings-{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn config(&self) -> PathBuf {
            self.0.join("config/config.json")
        }

        fn state(&self) -> PathBuf {
            self.0.join("state/state.json")
        }

        fn load(&self) -> AlembicSettings {
            AlembicSettings::load_from(&self.config(), &self.state()).unwrap()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample() -> AlembicSettings {
        let config: ConfigFile = serde_json::from_value(serde_json::json!({
            "version": 1,
            "clients": [{
                "type": "windows",
                "name": "AC",
                "client_path": "C:\\AC\\acclient.exe",
            }],
            "servers": [{ "name": "s", "hostname": "h", "port": "9000" }],
            "accounts": [{ "server_index": 0, "username": "u", "password": "p" }],
        }))
        .unwrap();

        let mut settings = AlembicSettings::from_files(config, None);
        settings.selected_client = Some(0);
        settings.selected_server = Some(0);
        settings.selected_account = Some(0);
        settings
    }

    #[test]
    fn round_trip_keeps_state_out_of_config() {
        let dir = TestDir::new("round-trip");
        sample().save_to(&dir.config(), &dir.state()).unwrap();

        let config = fs::read_to_string(dir.config()).unwrap();
        assert!(!config.contains("selected") && !config.contains("is_configured"));
        assert!(
            !fs::read_to_string(dir.state())
                .unwrap()
                .contains("password")
        );

        let loaded = dir.load();
        assert!(loaded.is_configured);
        assert_eq!(loaded.selected_client, Some(0));
        assert_eq!(loaded.selected_server, Some(0));
        assert_eq!(loaded.selected_account, Some(0));
        assert_eq!(loaded.accounts[0].password, "p");
    }

    #[test]
    fn missing_or_invalid_state_resets_selections() {
        let dir = TestDir::new("bad-state");
        sample().save_to(&dir.config(), &dir.state()).unwrap();

        fs::write(dir.state(), "not json").unwrap();
        let invalid = dir.load();
        fs::remove_file(dir.state()).unwrap();
        let missing = dir.load();

        for loaded in [invalid, missing] {
            assert!(loaded.is_configured);
            assert_eq!(loaded.selected_client, None);
            assert_eq!(loaded.servers.len(), 1);
        }
    }

    #[test]
    fn missing_files_load_as_unconfigured() {
        let loaded = TestDir::new("missing").load();
        assert!(!loaded.is_configured);
        assert!(loaded.clients.is_empty());
    }

    #[test]
    fn out_of_range_selections_are_dropped() {
        let dir = TestDir::new("stale");
        let mut settings = sample();
        settings.selected_client = Some(1);
        settings.selected_server = Some(1);
        settings.selected_account = Some(1);
        // The sample client has no DLLs
        *settings.clients[0].selected_dll_mut() = Some(0);
        settings.save_to(&dir.config(), &dir.state()).unwrap();

        let loaded = dir.load();
        assert_eq!(loaded.selected_client, None);
        assert_eq!(loaded.selected_server, None);
        assert_eq!(loaded.selected_account, None);
        assert_eq!(loaded.clients[0].selected_dll(), None);
    }

    #[test]
    fn selected_dll_round_trips_unless_client_changed() {
        let dir = TestDir::new("dll");
        let mut settings = sample();
        settings.add_dll_to_client(
            0,
            InjectConfig {
                dll_path: "Alembic.dll".into(),
                dll_type: crate::inject_config::DllType::Alembic,
                startup_function: None,
            },
        );
        settings.select_dll_for_client(0, Some(0));
        settings.save_to(&dir.config(), &dir.state()).unwrap();

        assert_eq!(dir.load().clients[0].selected_dll(), Some(0));

        // Replacing the client in the config alone must not transfer its selection
        let mut config: ConfigFile =
            serde_json::from_str(&fs::read_to_string(dir.config()).unwrap()).unwrap();
        *config.clients[0].name_mut() = "Other".to_string();
        fs::write(dir.config(), serde_json::to_string(&config).unwrap()).unwrap();

        assert_eq!(dir.load().clients[0].selected_dll(), None);
    }

    #[cfg(unix)]
    #[test]
    fn existing_config_is_restricted_to_owner() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new("mode");
        let set_mode = || fs::set_permissions(dir.config(), PermissionsExt::from_mode(0o644));
        let mode = || fs::metadata(dir.config()).unwrap().permissions().mode() & 0o777;

        sample().save_to(&dir.config(), &dir.state()).unwrap();
        set_mode().unwrap();
        AlembicSettings::load_or_create(&dir.config(), &dir.state()).unwrap();
        assert_eq!(mode(), 0o600);

        set_mode().unwrap();
        sample().save_to(&dir.config(), &dir.state()).unwrap();
        assert_eq!(mode(), 0o600);
    }

    #[test]
    fn first_load_creates_both_files() {
        let dir = TestDir::new("first-load");
        AlembicSettings::load_or_create(&dir.config(), &dir.state()).unwrap();

        assert!(dir.config().exists());
        assert!(dir.state().exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_writes_through_symlinks() {
        let dir = TestDir::new("symlink");
        let target = dir.0.join("dotfiles.json");
        fs::write(&target, "{}").unwrap();
        fs::create_dir_all(dir.config().parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, dir.config()).unwrap();
        sample().save_to(&dir.config(), &dir.state()).unwrap();

        assert!(fs::symlink_metadata(dir.config()).unwrap().is_symlink());
        assert!(fs::read_to_string(&target).unwrap().contains("acclient"));

        // Also when the link's target doesn't exist yet
        fs::remove_file(&target).unwrap();
        sample().save_to(&dir.config(), &dir.state()).unwrap();

        assert!(fs::symlink_metadata(dir.config()).unwrap().is_symlink());
        assert!(fs::read_to_string(&target).unwrap().contains("acclient"));
    }

    #[test]
    fn unwritable_state_does_not_fail_save() {
        let dir = TestDir::new("unwritable-state");
        // A file where the state directory should be
        fs::write(dir.0.join("state"), "").unwrap();
        sample().save_to(&dir.config(), &dir.state()).unwrap();

        assert_eq!(dir.load().servers.len(), 1);
    }

    #[test]
    fn failed_save_keeps_existing_config() {
        let dir = TestDir::new("failed-save");
        sample().save_to(&dir.config(), &dir.state()).unwrap();
        let before = fs::read_to_string(dir.config()).unwrap();

        // Block the temporary file by putting a directory in its place
        let temp_path = fs::canonicalize(dir.config())
            .unwrap()
            .with_extension(format!("json.{}.tmp", std::process::id()));
        fs::create_dir(&temp_path).unwrap();

        assert!(
            AlembicSettings::new()
                .save_to(&dir.config(), &dir.state())
                .is_err()
        );
        assert_eq!(fs::read_to_string(dir.config()).unwrap(), before);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xdg_dirs_use_their_own_variables() {
        let home = Path::new("/Users/me");
        let env = |var: &str| Some(OsString::from(format!("/env/{var}")));

        assert_eq!(xdg_config_dir(env, home), Path::new("/env/XDG_CONFIG_HOME"));
        assert_eq!(xdg_state_dir(env, home), Path::new("/env/XDG_STATE_HOME"));
        assert_eq!(
            xdg_config_dir(|_| None, home),
            Path::new("/Users/me/.config")
        );
        assert_eq!(
            xdg_state_dir(|_| None, home),
            Path::new("/Users/me/.local/state")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn xdg_dir_requires_absolute_path() {
        let home = Path::new("/Users/me");

        assert_eq!(
            resolve_xdg_dir(Some("/tmp/xdg".into()), home, ".config"),
            Path::new("/tmp/xdg")
        );
        for value in [None, Some("".into()), Some("relative/dir".into())] {
            assert_eq!(
                resolve_xdg_dir(value, home, ".local/state"),
                Path::new("/Users/me/.local/state")
            );
        }
    }

    #[test]
    fn removing_a_server_takes_its_accounts() {
        let server = |name: &str| ServerInfo {
            name: name.into(),
            hostname: "h".into(),
            port: "9000".into(),
        };
        let account = |server_index, username: &str| Account {
            server_index,
            username: username.into(),
            password: "p".into(),
        };
        let mut settings = AlembicSettings::new();
        settings.servers = vec![server("a"), server("b"), server("c")];
        settings.accounts = vec![account(2, "x"), account(1, "y"), account(0, "z")];
        settings.selected_server = Some(2);
        settings.selected_account = Some(2);

        settings.remove_server(1);
        assert_eq!(settings.servers, [server("a"), server("c")]);
        assert_eq!(settings.accounts, [account(1, "x"), account(0, "z")]);
        assert_eq!(settings.selected_server, Some(1));
        assert_eq!(settings.selected_account, Some(1));

        // The selected account is on the first server, and the second is selected.
        settings.remove_server(0);
        assert_eq!(settings.accounts, [account(0, "x")]);
        assert_eq!(settings.selected_server, Some(0));
        assert_eq!(settings.selected_account, None);

        settings.remove_server(0);
        assert!(settings.accounts.is_empty());
        assert_eq!(settings.selected_server, None);
    }

    #[test]
    fn using_a_client_adds_it_once_per_prefix() {
        let client = |prefix: &str, name: &str| {
            ClientConfigType::Wine(WineClientConfig {
                name: name.into(),
                client_path: r"C:\AC\acclient.exe".into(),
                launch_command: LaunchCommand::new("wine").env("WINEPREFIX", prefix),
                dlls: vec![],
                selected_dll: None,
            })
        };
        let mut settings = AlembicSettings::new();
        settings.use_client(client("/a", "A"));
        settings.use_client(client("/b", "B"));
        assert_eq!(settings.selected_client, Some(1));
        settings.use_client(client("/a", "Found again"));
        assert_eq!(settings.clients.len(), 2);
        assert_eq!(settings.get_selected_client().unwrap().name(), "A");
    }

    #[test]
    fn a_client_without_a_prefix_is_in_the_default_one() {
        let wine = |command: LaunchCommand| {
            ClientConfigType::Wine(WineClientConfig {
                name: "A".into(),
                client_path: r"C:\AC\acclient.exe".into(),
                launch_command: command,
                dlls: vec![],
                selected_dll: None,
            })
        };
        let by_hand = wine(LaunchCommand::new("wine"));
        let default = by_hand.wine_prefix().unwrap();
        let default = LaunchCommand::new("wine").env("WINEPREFIX", default.display().to_string());
        assert!(by_hand.is_same(&wine(default)));
        assert!(!by_hand.is_same(&wine(LaunchCommand::new("wine").env("WINEPREFIX", "/a"))));

        let windows = ClientConfigType::Windows(WindowsClientConfig {
            name: "A".into(),
            client_path: r"C:\AC\acclient.exe".into(),
            dlls: vec![],
            selected_dll: None,
        });
        assert!(!by_hand.is_same(&windows));
    }

    #[test]
    fn accounts_only_count_on_their_own_server() {
        let mut settings = AlembicSettings::new();
        for (server_index, username) in [(0, "a"), (1, "b"), (0, "c"), (1, "d")] {
            settings.accounts.push(Account {
                server_index,
                username: username.into(),
                password: String::new(),
            });
        }
        let there = settings.accounts_on(1).map(|(i, it)| (i, &*it.username));
        assert_eq!(there.collect::<Vec<_>>(), [(1, "b"), (3, "d")]);

        (settings.selected_server, settings.selected_account) = (Some(1), Some(3));
        assert_eq!(settings.get_selected_account_there().unwrap().username, "d");
        settings.selected_account = Some(0);
        assert!(settings.get_selected_account_there().is_none());
    }
}
