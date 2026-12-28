use super::traits::{ClientConfig, LaunchCommand};
use crate::inject_config::InjectConfig;
use crate::validation::{
    ValidationResult, is_windows_path, validate_native_path, validate_wine_path,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WineClientConfig {
    pub name: String,
    pub client_path: PathBuf,
    /// The launch command specifying program, args, and env vars
    pub launch_command: LaunchCommand,
    /// DLL configurations for this client
    #[serde(default)]
    pub dlls: Vec<InjectConfig>,
    /// Index of the currently selected DLL for this client. This is state, not
    /// config, so it's persisted separately. See `settings::StateFile`.
    #[serde(skip)]
    pub selected_dll: Option<usize>,
}

impl ClientConfig for WineClientConfig {
    fn name(&self) -> &str {
        &self.name
    }

    fn client_path(&self) -> &Path {
        &self.client_path
    }

    fn launch_command(&self) -> Option<&LaunchCommand> {
        Some(&self.launch_command)
    }

    fn validate(&self, inject_config: Option<&InjectConfig>) -> ValidationResult {
        // For validation, we need to find the wine executable
        // It could be the program itself (e.g., /usr/bin/wine) or
        // passed via --command= arg (e.g., flatpak run --command=wine)
        let wine_exe = self.get_wine_executable();

        let mut result = ValidationResult::ok();

        // Validate client path
        if is_windows_path(&self.client_path) {
            result.merge(validate_wine_path(
                &wine_exe,
                &self.client_path,
                &self.launch_command.env,
                "Client executable",
            ));
        } else {
            result.merge(validate_native_path(&self.client_path, "Client executable"));
        }

        // Validate DLL if present
        if let Some(dll) = inject_config {
            if is_windows_path(&dll.dll_path) {
                result.merge(validate_wine_path(
                    &wine_exe,
                    &dll.dll_path,
                    &self.launch_command.env,
                    "DLL",
                ));
            } else {
                result.merge(validate_native_path(&dll.dll_path, "DLL"));
            }
        }

        result
    }
}

impl WineClientConfig {
    /// The Wine prefix that this runs in. If it isn't set, that's the one in our own
    /// environment, which Wine inherits, or else Wine's default.
    pub fn prefix(&self) -> PathBuf {
        self.prefix_or(std::env::var_os("WINEPREFIX"))
    }

    fn prefix_or(&self, inherited: Option<OsString>) -> PathBuf {
        if let Some(prefix) = self.launch_command.env.get("WINEPREFIX") {
            return prefix.into();
        }
        match inherited.filter(|prefix| !prefix.is_empty()) {
            Some(prefix) => prefix.into(),
            None => std::env::home_dir().unwrap_or_default().join(".wine"),
        }
    }

    /// Get the wine executable path for validation purposes.
    /// Handles both direct wine paths and flatpak --command=wine patterns.
    fn get_wine_executable(&self) -> PathBuf {
        // Check if any arg contains --command=wine (flatpak pattern)
        for arg in &self.launch_command.args {
            if arg.starts_with("--command=") {
                let cmd = arg.strip_prefix("--command=").unwrap();
                return PathBuf::from(cmd);
            }
        }
        // Otherwise, the program itself is wine
        self.launch_command.program.clone()
    }
}

impl std::fmt::Display for WineClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        ClientConfig::fmt_display(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_prefix_that_wine_will_use() {
        let mut client = WineClientConfig {
            name: "A".into(),
            client_path: r"C:\AC\acclient.exe".into(),
            launch_command: LaunchCommand::new("wine"),
            dlls: vec![],
            selected_dll: None,
        };
        let default = std::env::home_dir().unwrap().join(".wine");
        assert_eq!(client.prefix_or(None), default);
        assert_eq!(client.prefix_or(Some("".into())), default);
        assert_eq!(client.prefix_or(Some("/ours".into())), Path::new("/ours"));

        client.launch_command = client.launch_command.env("WINEPREFIX", "/its");
        assert_eq!(client.prefix_or(Some("/ours".into())), Path::new("/its"));
    }
}
