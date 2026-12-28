//! Which Direct3D 9 the game gets on Linux: Wine's own, or DXVK, which uses Vulkan.
//!
//! A prefix can have DXVK's DLL without using it. Wine prefers its own unless an override
//! says otherwise, and tools like Lutris only set that for what they launch themselves.

use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
pub use overrides::{VARIABLE, overrides};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Graphics {
    /// Whatever is set up in Wine. If that's nothing, DXVK if it's installed.
    #[default]
    Automatic,
    Dxvk,
    Wine,
}

#[cfg(target_os = "linux")]
mod overrides {
    use std::path::Path;

    use anyhow::{Result, bail};
    use libalembic::client_config::WineClientConfig;
    use libalembic::scanner::windows_to_unix_path;

    use super::Graphics;

    /// Which DLLs Wine uses, like `d3d9,d3d8=n,b;winmm=`. It beats the registry.
    pub const VARIABLE: &str = "WINEDLLOVERRIDES";
    const DLL: &str = "d3d9.dll";
    /// DXVK's DLL, or Wine's own if that can't be loaded.
    const NATIVE: &str = "n,b";
    const BUILTIN: &str = "b";
    /// What Wine puts after the DOS header of its own DLLs, and where.
    const WINES: &[u8] = b"Wine builtin DLL";
    const WINES_AT: usize = 0x40;

    /// What to set `VARIABLE` to when launching this client, or None to leave it alone.
    pub fn overrides(graphics: Graphics, client: &WineClientConfig) -> Result<Option<String>> {
        let current = match client.launch_command.env.get(VARIABLE) {
            Some(current) => current.clone(),
            None => std::env::var(VARIABLE).unwrap_or_default(),
        };
        choose(graphics, &current, &client.prefix(), &client.client_path)
    }

    fn choose(
        graphics: Graphics,
        current: &str,
        prefix: &Path,
        client: &Path,
    ) -> Result<Option<String>> {
        let order = match graphics {
            Graphics::Automatic => {
                let registry = std::fs::read(prefix.join("user.reg")).unwrap_or_default();
                let path = client.to_string_lossy();
                let game = path.rsplit(['\\', '/']).next().unwrap_or_default();
                let chosen =
                    in_variable(current) || in_registry(&String::from_utf8_lossy(&registry), game);
                if chosen || !has_dxvk(prefix, client) {
                    return Ok(None);
                }
                NATIVE
            }
            Graphics::Dxvk if !has_dxvk(prefix, client) => bail!(
                "DXVK isn't installed in {}. Install it there, or choose other graphics",
                prefix.display()
            ),
            Graphics::Dxvk => NATIVE,
            Graphics::Wine => BUILTIN,
        };
        Ok(Some(with_d3d9(current, order)))
    }

    /// Whether DXVK is where the game, which is 32-bit, looks for DLLs: beside it, or in
    /// Windows' folder for them.
    fn has_dxvk(prefix: &Path, client: &Path) -> bool {
        let windows = prefix.join("drive_c/windows");
        // Only 64-bit prefixes have this one, and then the other is for 64-bit DLLs.
        let wow64 = windows.join("syswow64");
        let system = if wow64.is_dir() {
            wow64
        } else {
            windows.join("system32")
        };
        let beside = windows_to_unix_path(prefix, client).map(|game| game.with_file_name(DLL));
        is_dxvk(&system.join(DLL)) || beside.is_ok_and(|dll| is_dxvk(&dll))
    }

    fn is_dxvk(dll: &Path) -> bool {
        let Ok(dll) = std::fs::read(dll) else {
            return false;
        };
        let wines = dll
            .get(WINES_AT..)
            .is_some_and(|dll| dll.starts_with(WINES));
        !wines && dll.windows(4).any(|bytes| bytes == b"DXVK")
    }

    /// Whether an override's name, like `*d3d9` or `d3d9.dll`, is for Direct3D 9.
    fn is_d3d9(name: &str) -> bool {
        let name = name.trim_start_matches('*').to_ascii_lowercase();
        name.strip_suffix(".dll").unwrap_or(&name) == "d3d9"
    }

    /// The DLLs in an override. Wine takes spaces between them as well as commas.
    fn split(names: &str) -> impl Iterator<Item = &str> {
        names
            .split([',', ' ', '\t'])
            .filter(|name| !name.is_empty())
    }

    fn in_variable(current: &str) -> bool {
        current
            .split(';')
            .filter_map(|entry| entry.split('=').next())
            .any(|names| split(names).any(is_d3d9))
    }

    /// Whether `user.reg` has an override for every program, or for the game.
    fn in_registry(registry: &str, game: &str) -> bool {
        let everywhere = r"[software\\wine\\dlloverrides]".to_string();
        let here = format!(
            r"[software\\wine\\appdefaults\\{}\\dlloverrides]",
            game.to_ascii_lowercase()
        );
        let mut inside = false;
        registry.lines().any(|line| {
            if line.starts_with('[') {
                // The time it was changed comes after the key.
                let line = line.to_ascii_lowercase();
                inside = line.starts_with(&everywhere) || line.starts_with(&here);
                return false;
            }
            let name = line
                .strip_prefix('"')
                .and_then(|line| line.split('"').next());
            inside && name.is_some_and(is_d3d9)
        })
    }

    /// Replace what `current` says about Direct3D 9, and keep the rest.
    fn with_d3d9(current: &str, order: &str) -> String {
        let mut entries = Vec::new();
        for entry in current.split(';').filter(|entry| !entry.trim().is_empty()) {
            let (names, value) = match entry.split_once('=') {
                Some((names, value)) => (names, Some(value)),
                None => (entry, None),
            };
            let names: Vec<_> = split(names).filter(|name| !is_d3d9(name)).collect();
            if !names.is_empty() {
                let names = names.join(",");
                entries.push(match value {
                    Some(value) => format!("{names}={value}"),
                    None => names,
                });
            }
        }
        entries.push(format!("d3d9={order}"));
        entries.join(";")
    }

    #[cfg(test)]
    mod tests {
        use std::path::PathBuf;

        use super::*;

        const GAME: &str = "acclient.exe";
        const CLIENT: &str = r"C:\AC\acclient.exe";

        /// A prefix that's deleted when dropped.
        struct Prefix(PathBuf);

        impl Prefix {
            fn new(name: &str) -> Self {
                let name = format!("wall-graphics-{name}-{}", std::process::id());
                let path = std::env::temp_dir().join(name);
                let _ = std::fs::remove_dir_all(&path);
                std::fs::create_dir_all(path.join("drive_c/windows/system32")).unwrap();
                Self(path)
            }

            fn dll(&self, folder: &str, marker: &[u8], text: &[u8]) {
                let folder = self.0.join("drive_c").join(folder);
                std::fs::create_dir_all(&folder).unwrap();
                let mut dll = vec![0; WINES_AT];
                dll.extend(marker);
                dll.extend(text);
                std::fs::write(folder.join("d3d9.dll"), dll).unwrap();
            }

            fn choose(&self, graphics: Graphics, current: &str) -> Option<String> {
                choose(graphics, current, &self.0, Path::new(CLIENT)).unwrap()
            }

            fn has_dxvk(&self) -> bool {
                has_dxvk(&self.0, Path::new(CLIENT))
            }
        }

        impl Drop for Prefix {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn finds_dxvk() {
            let prefix = Prefix::new("find");
            assert!(!prefix.has_dxvk());
            prefix.dll("windows/system32", WINES, b"DXVK");
            assert!(!prefix.has_dxvk());
            // Microsoft's, say.
            prefix.dll("windows/system32", b"", b"Direct3D");
            assert!(!prefix.has_dxvk());
            prefix.dll("windows/system32", b"", b"xDXVK: ");
            assert!(prefix.has_dxvk());
            // The game can't load a 64-bit one.
            prefix.dll("windows/syswow64", WINES, b"");
            assert!(!prefix.has_dxvk());
            prefix.dll("windows/syswow64", b"", b"DXVK");
            assert!(prefix.has_dxvk());
            // It can also be beside the game.
            prefix.dll("windows/syswow64", WINES, b"");
            prefix.dll("AC", b"", b"DXVK");
            assert!(prefix.has_dxvk());
        }

        #[test]
        fn chooses_graphics() {
            let prefix = Prefix::new("choose");
            let set = |order: &str| Some(format!("winmm=;d3d9={order}"));
            assert_eq!(prefix.choose(Graphics::Automatic, "winmm="), None);
            assert_eq!(prefix.choose(Graphics::Wine, "winmm="), set("b"));
            let error = choose(Graphics::Dxvk, "", &prefix.0, Path::new(CLIENT)).unwrap_err();
            assert!(error.to_string().contains("DXVK isn't installed"));

            prefix.dll("windows/system32", b"", b"DXVK");
            assert_eq!(prefix.choose(Graphics::Automatic, "winmm="), set("n,b"));
            assert_eq!(prefix.choose(Graphics::Dxvk, "winmm="), set("n,b"));
            assert_eq!(prefix.choose(Graphics::Wine, "winmm="), set("b"));

            // What the user set up wins, unless they chose otherwise here.
            assert_eq!(prefix.choose(Graphics::Automatic, "d3d9=b"), None);
            let registry = "[Software\\\\Wine\\\\DllOverrides] 1\n\"d3d9\"=\"builtin\"\n";
            std::fs::write(prefix.0.join("user.reg"), registry).unwrap();
            assert_eq!(prefix.choose(Graphics::Automatic, "winmm="), None);
            assert_eq!(prefix.choose(Graphics::Dxvk, "winmm="), set("n,b"));
        }

        #[test]
        fn reads_the_registry() {
            let section = |key: &str, value: &str| {
                format!("[Software\\\\Wine\\\\{key}] 1768091686\n#time=1dc\n{value}\n\n")
            };
            let d3d9 = r#""*d3d9"="native""#;
            assert!(in_registry(&section("DllOverrides", d3d9), GAME));
            let ours = section(r"AppDefaults\\ACClient.exe\\DllOverrides", d3d9);
            assert!(in_registry(&ours, GAME));
            let other = section(r"AppDefaults\\other.exe\\DllOverrides", d3d9);
            assert!(!in_registry(&other, GAME));
            let others = section("DllOverrides", r#""d3d8"="native""#) + &section("X11", d3d9);
            assert!(!in_registry(&others, GAME));
        }

        #[test]
        fn keeps_other_overrides() {
            assert_eq!(with_d3d9("", "b"), "d3d9=b");
            assert_eq!(
                with_d3d9("d3d8,D3D9.dll=n;*d3d9=b;;winmm=", "n,b"),
                "d3d8=n;winmm=;d3d9=n,b"
            );
            assert_eq!(
                with_d3d9("d3d8 d3d9\t winmm=b", "n,b"),
                "d3d8,winmm=b;d3d9=n,b"
            );
            assert!(in_variable("winmm=;d3d8,d3d9=n"));
            assert!(in_variable("d3d8 d3d9=b"));
            assert!(!in_variable("winmm=d3d9;d3d8=n"));
        }
    }
}
