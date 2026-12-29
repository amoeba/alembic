use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};

use crate::{
    command_line::{Login, arguments_for},
    inject_config::InjectConfig,
    settings::{ClientConfigType, ServerInfo},
};

/// CREATE_NO_WINDOW in the Windows API.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A game client to launch. For any program that launches one: it prints nothing, and
/// says whether it worked.
pub struct Launch<'a> {
    /// The cork.exe to launch it with, which has to be from the same version as this
    /// library. [`crate::cork::find_cork`] finds the one beside the running program.
    pub cork: &'a Path,
    pub client: &'a ClientConfigType,
    pub server: &'a ServerInfo,
    pub account: &'a str,
    pub login: Login<'a>,
    pub dll: Option<&'a InjectConfig>,
}

/// A client that was launched.
#[derive(Debug, PartialEq)]
pub struct Launched {
    /// Its process ID in Windows. Under Wine, that's not the one that the rest of the
    /// system knows it by.
    pub pid: u32,
    /// What may not have worked, such as starting the DLL.
    pub warnings: Vec<String>,
}

impl Launch<'_> {
    /// Find out what would keep [`Self::start`] from working, as far as that's clear without
    /// trying. `start` does this too.
    pub fn check(&self) -> Result<()> {
        self.command().map(drop)
    }

    /// Launch the client, and wait until it runs. That doesn't mean it has logged in. It
    /// keeps running when we exit.
    pub fn start(&self) -> Result<Launched> {
        // A file, as the client inherits this under Wine and can outlive us. It would get
        // stuck or fail if it wrote to a pipe that nobody reads.
        let file = tempfile::NamedTempFile::new().context("Failed to create a temporary file")?;
        // With a position of its own, since the client may still be writing when we read.
        let mut output = file.reopen()?;
        let mut command = self.command()?;
        command
            .stdin(Stdio::null())
            .stdout(file.as_file().try_clone()?)
            .stderr(file.as_file().try_clone()?);
        // Nobody would read what this makes Wine print, which can include the password.
        #[cfg(not(windows))]
        command.env("WINEDEBUG", "-all");
        // Or programs without a console would open one for cork.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
        // So that Ctrl-C doesn't take the client with it.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let status = command.status().with_context(|| {
            format!("Failed to run {}", command.get_program().to_string_lossy())
        })?;

        let mut bytes = Vec::new();
        // Only what's there by now, or a busy client could keep us here.
        let length = file.as_file().metadata()?.len();
        output.by_ref().take(length).read_to_end(&mut bytes)?;
        let output = String::from_utf8_lossy(&bytes);
        let redact = |text: &str| text.replace(self.login.secret(), "<hidden>");
        let mut warnings = Vec::new();
        for line in output.lines().map(str::trim) {
            if let Some(warning) = line.strip_prefix("Warning: ") {
                warnings.push(redact(warning));
            } else if let Some(pid) = line.strip_prefix("PID ")
                && let Ok(pid) = pid.parse()
                && status.success()
            {
                // From here on, it can be the client's own output.
                return Ok(Launched { pid, warnings });
            }
        }
        bail!(
            "Cork couldn't launch the client ({status})\n{}",
            redact(output.trim())
        )
    }

    /// The command that runs cork.
    fn command(&self) -> Result<Command> {
        // Cork checks this too, but its message is harder to read.
        arguments_for(
            &self.server.hostname,
            &self.server.port,
            self.account,
            self.login,
        )?;
        let mut command = match self.client {
            #[cfg(all(target_os = "windows", target_env = "msvc"))]
            ClientConfigType::Windows(client) => {
                check_files(&client.client_path, self.dll)?;
                Command::new(self.cork)
            }
            #[cfg(not(all(target_os = "windows", target_env = "msvc")))]
            ClientConfigType::Wine(client) => {
                super::wine::check_files(client, self.dll)?;
                let mut command = super::wine::wine_command(client);
                command.arg(self.cork);
                command
            }
            _ => bail!("{} can't run on this system", self.client.name()),
        };
        command
            .args(["launch", "--client"])
            .arg(self.client.client_path())
            .args(["--hostname", &self.server.hostname])
            .args(["--port", &self.server.port])
            .args(["--account", self.account]);
        match self.login {
            Login::Password(password) => command.args(["--password", password]),
            Login::Ticket(ticket) => command.args(["--ticket", ticket]),
        };
        if let Some(dll) = self.dll {
            command.arg("--dll").arg(&dll.dll_path);
            if let Some(function) = &dll.startup_function {
                command.args(["--function", function]);
            }
        }
        Ok(command)
    }
}

/// Fail if the client or the DLL isn't there. For Wine, that's `wine::check_files`.
#[cfg(any(test, all(target_os = "windows", target_env = "msvc")))]
fn check_files(client: &Path, dll: Option<&InjectConfig>) -> Result<()> {
    let files = [
        ("Client executable", Some(client)),
        ("DLL", dll.map(|dll| dll.dll_path.as_path())),
    ];
    for (name, path) in files {
        if let Some(path) = path.filter(|path| !path.exists()) {
            bail!("{name} not found: {}", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod file_tests {
    use super::*;
    use crate::inject_config::DllType;

    #[test]
    fn missing_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let client = dir.path().join("acclient.exe");
        let dll = InjectConfig {
            dll_path: dir.path().join("Inject.dll"),
            dll_type: DllType::Decal,
            startup_function: None,
        };
        assert!(check_files(&client, None).is_err());
        std::fs::write(&client, "").unwrap();
        check_files(&client, None).unwrap();
        let error = check_files(&client, Some(&dll)).unwrap_err().to_string();
        assert!(error.contains("Inject.dll"), "{error}");
        std::fs::write(&dll.dll_path, "").unwrap();
        check_files(&client, Some(&dll)).unwrap();
    }
}

// They run a shell script in place of Wine.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        client_config::{LaunchCommand, WineClientConfig},
        inject_config::DllType,
    };

    fn start(script: &str, login: Login, dll: Option<&InjectConfig>) -> Result<Launched> {
        start_in(None, script, login, dll)
    }

    fn start_in(
        prefix: Option<&Path>,
        script: &str,
        login: Login,
        dll: Option<&InjectConfig>,
    ) -> Result<Launched> {
        with_launch(prefix, script, login, dll, |launch| launch.start())
    }

    fn with_launch<T>(
        prefix: Option<&Path>,
        script: &str,
        login: Login,
        dll: Option<&InjectConfig>,
        run: impl FnOnce(Launch) -> T,
    ) -> T {
        let mut command = LaunchCommand::new("sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .env("WINEDEBUG", "+process");
        if let Some(prefix) = prefix {
            command = command.env("WINEPREFIX", prefix.to_str().unwrap());
        }
        let client = ClientConfigType::Wine(WineClientConfig {
            name: "Test".into(),
            client_path: r"C:\AC\acclient.exe".into(),
            launch_command: command,
            dlls: vec![],
            selected_dll: None,
        });
        run(Launch {
            cork: Path::new("/bin/cork.exe"),
            client: &client,
            server: &ServerInfo {
                name: "Test".into(),
                hostname: "localhost".into(),
                port: "9000".into(),
            },
            account: "me",
            login,
            dll,
        })
    }

    #[test]
    fn returns_the_process_id() {
        let script = "echo noise >&2; echo 'Client launched'; echo PID 32";
        assert_eq!(start(script, Login::Ticket("abc"), None).unwrap().pid, 32);
    }

    #[test]
    fn returns_corks_warnings() {
        let script = "echo 'Warning: no abc'; echo PID 32; echo 'Warning: from the client'";
        let launched = Launched {
            pid: 32,
            warnings: vec!["no <hidden>".into()],
        };
        assert_eq!(start(script, Login::Ticket("abc"), None).unwrap(), launched);
        let launched = start("echo PID 32", Login::Password("3"), None).unwrap();
        assert_eq!(launched.pid, 32);
    }

    #[test]
    fn does_not_wait_for_the_client() {
        // It keeps cork's output open, like a client does under Wine.
        let started = std::time::Instant::now();
        let script = "sleep 5 & echo PID 32";
        assert_eq!(start(script, Login::Ticket("abc"), None).unwrap().pid, 32);
        assert!(started.elapsed().as_secs() < 4);
    }

    #[test]
    fn reads_the_process_id_while_the_client_writes() {
        let script = "echo PID 32; (for i in $(seq 20000); do echo noise; done) &";
        for _ in 0..20 {
            assert_eq!(start(script, Login::Ticket("abc"), None).unwrap().pid, 32);
        }
    }

    #[test]
    fn passes_cork_the_login_and_the_dll() {
        let check = |expected: &str| {
            format!(
                r#"[ "$*" = '/bin/cork.exe launch --client C:\AC\acclient.exe --hostname localhost --port 9000 --account me {expected}' ] && echo PID 1"#
            )
        };
        start(&check("--ticket abc"), Login::Ticket("abc"), None).unwrap();
        let dll = InjectConfig {
            dll_path: r"C:\Inject.dll".into(),
            dll_type: DllType::Decal,
            startup_function: Some("DecalStartup".into()),
        };
        let script = check(r"--password abc --dll C:\Inject.dll --function DecalStartup");
        start(&script, Login::Password("abc"), Some(&dll)).unwrap();
    }

    #[test]
    fn keeps_wine_from_printing_the_command_line() {
        let script = r#"[ "$WINEDEBUG" = -all ] && echo PID 1"#;
        start(script, Login::Ticket("abc"), None).unwrap();
    }

    #[test]
    fn does_not_run_wine_without_the_files() {
        let prefix = tempfile::tempdir().unwrap();
        let dll = InjectConfig {
            dll_path: r"C:\Inject.dll".into(),
            dll_type: DllType::Decal,
            startup_function: None,
        };
        let start = || {
            let login = Login::Ticket("abc");
            start_in(Some(prefix.path()), "echo PID 1", login, Some(&dll))
        };
        let check = || {
            let (login, script) = (Login::Ticket("abc"), "exit 1");
            let check = |launch: Launch| launch.check();
            with_launch(Some(prefix.path()), script, login, Some(&dll), check)
        };
        let drive = prefix.path().join("drive_c");
        for file in ["AC/acclient.exe", "Inject.dll"] {
            let file = drive.join(file);
            let error = start().unwrap_err().to_string();
            assert!(error.contains(file.to_str().unwrap()), "{error}");
            assert_eq!(check().unwrap_err().to_string(), error);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        check().unwrap();
        start().unwrap();
    }

    #[test]
    fn says_what_went_wrong_without_the_secret() {
        let script = "echo \"Error: no client for $*\" >&2; exit 1";
        for login in [Login::Ticket("s3cret"), Login::Password("s3cret")] {
            let error = start(script, login, None).unwrap_err().to_string();
            assert!(error.contains("no client for"), "{error}");
            assert!(!error.contains("s3cret"), "{error}");
        }
        // Cork always says so if there's a client.
        assert!(start("true", Login::Ticket("abc"), None).is_err());
        assert!(start("echo PID 1", Login::Ticket(""), None).is_err());
    }
}
