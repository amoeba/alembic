//! Logs of what cork, Wine and the client print, and of when their output ends. Kept in
//! a private folder, without the account's password, and never growing forever.

use std::borrow::Cow;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use libalembic::command_line::to_windows_1252;
use libalembic::settings::get_state_dir;

/// The most output to keep from one client.
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
/// How many logs to keep, besides those of clients that are still running.
const MAX_LOGS: usize = 20;
const HIDDEN: &str = "<hidden>";
/// Cork's flags before a secret.
const SECRET_FLAGS: [&str; 2] = ["--password", "--ticket"];

/// Where the logs go.
pub fn folder() -> Result<PathBuf> {
    Ok(get_state_dir()?.join("wall-logs"))
}

pub struct LaunchLog {
    /// None if it couldn't be created, which is no reason not to launch.
    file: Mutex<Option<Output>>,
    secret: Secret,
}

struct Output {
    file: File,
    /// How much more output it takes.
    left: u64,
}

impl LaunchLog {
    /// Start a log in `folder`, and delete old ones there. `password` is kept out of it.
    pub fn create(folder: &Path, password: &str) -> Self {
        let file = match create_file(folder) {
            Ok((file, path)) => {
                eprintln!("client launch: logging to {}", path.display());
                Some(file)
            }
            Err(error) => {
                eprintln!("client launch: can't log to {}: {error}", folder.display());
                None
            }
        };
        if let Err(error) = delete_old(folder, MAX_LOGS) {
            eprintln!("client launch: can't delete old logs: {error}");
        }
        Self::new(file, password, MAX_OUTPUT)
    }

    fn new(file: Option<File>, password: &str, left: u64) -> Self {
        Self {
            file: Mutex::new(file.map(|file| Output { file, left })),
            secret: Secret::new(password),
        }
    }

    /// Add a line that was printed, unless the log is full.
    pub fn output(&self, line: &[u8]) {
        let mut output = self.file.lock().unwrap();
        let Some(output) = output.as_mut().filter(|output| output.left > 0) else {
            return;
        };
        let mut line = self.secret.redact(line).into_owned();
        line.push(b'\n');
        if line.len() as u64 > output.left {
            output.left = 0;
            line = b"-- too much output: the rest isn't logged --\n".into();
        } else {
            output.left -= line.len() as u64;
        }
        let _ = output.file.write_all(&line);
    }

    /// Add a line about the client's status, even if the log is full.
    pub fn note(&self, note: &str) {
        if let Some(output) = self.file.lock().unwrap().as_mut() {
            let _ = output.file.write_all(format!("-- {note} --\n").as_bytes());
        }
    }

    /// Note what is being launched.
    pub fn command(&self, command: &Command) {
        self.note(&format!("launching {}", self.secret.describe(command)));
    }

    /// Take the password out of text that will be shown elsewhere.
    /// It has to be as it was printed, since the password may not be UTF-8.
    pub fn redact(&self, text: &[u8]) -> String {
        String::from_utf8_lossy(&self.secret.redact(text)).into_owned()
    }
}

/// Create a log that only we can read. On Windows, that comes from being in the user's
/// own folder. `is_unused` can tell for as long as it's open.
fn create_file(folder: &Path) -> io::Result<(File, PathBuf)> {
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg_attr(windows, allow(unused_mut))]
    let mut builder = DirBuilder::new();
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    match builder.create(folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
            }
        }
        result => result?,
    }
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    let time = time.unwrap_or_default().as_millis();
    // The names sort by age.
    let path = folder.join(format!("client-{time:013}-{}.log", std::process::id()));
    // This never follows a link or opens a file that's already there.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Others can read it meanwhile, but not write or delete it. A lock would keep them
        // from reading it too.
        options.share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
    }
    let file = options.write(true).create_new(true).open(&path)?;
    // Only tells `is_unused` that it's in use, so it's fine without. Waits, since another
    // launcher's `is_unused` can have it locked for a moment.
    #[cfg(unix)]
    let _ = file.lock();
    Ok((file, path))
}

/// Delete all but the newest `keep` logs, not counting or deleting those that are still
/// being written.
fn delete_old(folder: &Path, keep: usize) -> io::Result<()> {
    let mut logs = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("client-") && name.ends_with(".log") && entry.file_type()?.is_file() {
            logs.push(entry.path());
        }
    }
    logs.retain(|path| is_unused(path));
    logs.sort();
    logs.truncate(logs.len().saturating_sub(keep));
    for path in logs {
        // Another launcher could have just deleted it.
        let _ = fs::remove_file(path);
    }
    Ok(())
}

/// Whether nobody is still writing this log.
fn is_unused(log: &Path) -> bool {
    #[cfg(unix)]
    {
        // Closing isn't enough to unlock one while a process that we're just starting has a
        // copy of it.
        let is_unused = |log: File| log.try_lock().is_ok() && log.unlock().is_ok();
        File::open(log).is_ok_and(is_unused)
    }
    #[cfg(windows)]
    {
        // See `create_file`.
        OpenOptions::new().write(true).open(log).is_ok()
    }
}

/// A password, in every way that cork or Wine might print it.
struct Secret(Vec<Vec<u8>>);

impl Secret {
    fn new(password: &str) -> Self {
        let mut forms = Vec::new();
        for text in [password.to_string(), quote_for_windows(password)] {
            forms.push(escape(text.encode_utf16(), |unit| format!("\\{unit:04x}")));
            for bytes in [to_windows_1252(&text), Some(text.into_bytes())]
                .into_iter()
                .flatten()
            {
                let units = bytes.iter().map(|byte| u16::from(*byte));
                forms.push(escape(units, |byte| format!("\\x{byte:02x}")));
                forms.push(bytes);
            }
        }
        forms.retain(|form| !form.is_empty());
        // Longest first, since one can contain another.
        forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        forms.dedup();
        Self(forms)
    }

    fn redact<'a>(&self, line: &'a [u8]) -> Cow<'a, [u8]> {
        let mut line = Cow::Borrowed(line);
        // Wine cuts off long strings, so there can be just part of a password here,
        // which only its flag gives away. Drop everything after that.
        if let Some(end) = password_start(&line) {
            line = Cow::Owned([&line[..end], b" ", HIDDEN.as_bytes()].concat());
        }
        if !self.0.iter().any(|form| find(&line, form).is_some()) {
            return line;
        }
        let mut redacted = Vec::with_capacity(line.len());
        let mut rest = &line[..];
        while let Some(byte) = rest.first() {
            if let Some(form) = self.0.iter().find(|form| rest.starts_with(form)) {
                redacted.extend_from_slice(HIDDEN.as_bytes());
                rest = &rest[form.len()..];
            } else {
                redacted.push(*byte);
                rest = &rest[1..];
            }
        }
        Cow::Owned(redacted)
    }

    /// Like a command's `Debug`, without the password.
    fn describe(&self, command: &Command) -> String {
        let hide = |text: &std::ffi::OsStr| {
            let text = self.redact(text.as_encoded_bytes()).into_owned();
            format!("{:?}", String::from_utf8_lossy(&text))
        };
        let mut words = Vec::new();
        for (name, value) in command.get_envs() {
            if let Some(value) = value {
                words.push(format!("{}={}", name.to_string_lossy(), hide(value)));
            }
        }
        words.push(hide(command.get_program()));
        let mut arguments = command.get_args();
        while let Some(argument) = arguments.next() {
            if let Some(flag) = SECRET_FLAGS.iter().find(|flag| argument == **flag) {
                words.push(format!("{flag} {HIDDEN}"));
                arguments.next();
            } else {
                words.push(hide(argument));
            }
        }
        words.join(" ")
    }
}

/// The end of the flag before a password or ticket, in cork's command line or the client's.
fn password_start(line: &[u8]) -> Option<usize> {
    let after = |start: usize, flag: &[u8]| Some(start + find(&line[start..], flag)? + flag.len());
    let cork = SECRET_FLAGS.map(|flag| after(0, flag.as_bytes()));
    let account = after(0, b" -a ");
    let client = [&b" -v "[..], b" -glsticketdirect "].map(|flag| {
        // Without its last space, like the others.
        after(account?, flag).map(|end| end - 1)
    });
    cork.into_iter().chain(client).flatten().min()
}

fn find(line: &[u8], part: &[u8]) -> Option<usize> {
    line.windows(part.len()).position(|window| window == part)
}

/// How Wine escapes a string in its debug output, one UTF-16 unit or byte at a time.
/// `other` does it for those that aren't printable ASCII.
fn escape(units: impl Iterator<Item = u16>, other: impl Fn(u16) -> String) -> Vec<u8> {
    let escaped: String = units
        .map(|unit| match u8::try_from(unit) {
            Ok(b'\t') => "\\t".into(),
            Ok(c @ (b'"' | b'\\')) => format!("\\{}", c as char),
            Ok(c @ b' '..=b'~') => (c as char).to_string(),
            _ => other(unit),
        })
        .collect();
    escaped.into_bytes()
}

/// How an argument's quotes are escaped in a Windows command line.
fn quote_for_windows(argument: &str) -> String {
    let (mut quoted, mut backslashes) = (String::new(), 0);
    for c in argument.chars() {
        if c == '"' {
            quoted.push_str(&"\\".repeat(backslashes + 1));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        quoted.push(c);
    }
    quoted
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A folder for one test's logs, deleted afterwards.
    pub struct TestFolder(pub PathBuf);

    impl TestFolder {
        pub fn new(name: &str) -> Self {
            let name = format!("wall-test-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        pub fn logs(&self) -> Vec<PathBuf> {
            let entries = fs::read_dir(self.0.join("logs")).unwrap();
            let mut logs: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
            logs.sort();
            logs
        }

        pub fn folder(&self) -> PathBuf {
            self.0.join("logs")
        }
    }

    impl Drop for TestFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn redact(password: &str, line: &str) -> String {
        let line = Secret::new(password).redact(line.as_bytes()).into_owned();
        String::from_utf8(line).unwrap()
    }

    #[test]
    fn describes_a_command_without_its_password() {
        let mut command = Command::new("wine");
        command
            .env("WINEPREFIX", "/fake/prefix")
            .env("EXTRA", "made-up")
            .args(["cork.exe", "launch", "--account", "me"])
            .args(["--password", "made-up", "--dll", "a.dll"]);
        let text = Secret::new("made-up").describe(&command);
        assert_eq!(
            text,
            "EXTRA=\"<hidden>\" WINEPREFIX=\"/fake/prefix\" \"wine\" \"cork.exe\" \"launch\" \
             \"--account\" \"me\" --password <hidden> \"--dll\" \"a.dll\""
        );
    }

    #[test]
    fn redacts_every_form() {
        assert_eq!(
            redact("made-up", "a made-up b made-up"),
            "a <hidden> b <hidden>"
        );
        assert_eq!(redact("made-up", "nothing here"), "nothing here");
        assert_eq!(redact("", "nothing here"), "nothing here");
        // As Wine would print them.
        assert_eq!(redact(r#"a\b"c"#, r#"L"a\\b\"c""#), r#"L"<hidden>""#);
        assert_eq!(
            redact(r#"a"b"#, r#"L"x \"a\\\"b\"""#),
            r#"L"x \"<hidden>\"""#
        );
        assert_eq!(redact("pâté", r#"L"p\00e2t\00e9""#), r#"L"<hidden>""#);
        assert_eq!(redact("pâté", r#""p\xe2t\xe9""#), r#""<hidden>""#);
        // As UTF-8, and as UTF-16 with a surrogate pair.
        assert_eq!(redact("pâté", r#""p\xc3\xa2t\xc3\xa9""#), r#""<hidden>""#);
        assert_eq!(redact("a😀b", r#"L"a\d83d\de00b""#), r#"L"<hidden>""#);
        assert_eq!(redact("a😀b", r#""a\xf0\x9f\x98\x80b""#), r#""<hidden>""#);
        let bytes = Secret::new("pâté").redact(b"p\xe2t\xe9!").into_owned();
        assert_eq!(bytes, b"<hidden>!");
    }

    #[test]
    fn redacts_part_of_a_password() {
        let line = r#"L"cork.exe launch --password made-"..."#;
        let redacted = r#"L"cork.exe launch --password <hidden>"#;
        assert_eq!(redact("made-up", line), redacted);
        let line = r#"L"acclient.exe -h x -p 9000 -a me -v made-"..."#;
        let redacted = r#"L"acclient.exe -h x -p 9000 -a me -v <hidden>"#;
        assert_eq!(redact("made-up", line), redacted);
        let line = "acclient.exe -h x -p 9000 -a me -glsticketdirect AbCd";
        let redacted = "acclient.exe -h x -p 9000 -a me -glsticketdirect <hidden>";
        assert_eq!(redact("AbCdEf", line), redacted);
        assert_eq!(redact("AbCdEf", "cork --ticket AbCd"), "cork --ticket <hidden>");
        assert_eq!(redact("made-up", "tool -v thing"), "tool -v thing");
    }

    #[test]
    fn stops_at_the_limit_but_still_takes_notes() {
        let test = TestFolder::new("limit");
        let (file, path) = create_file(&test.folder()).unwrap();
        let log = LaunchLog::new(Some(file), "made-up", 10);
        for line in ["12345", "6789012345", "x"] {
            log.output(line.as_bytes());
        }
        log.note("exited");
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "12345\n-- too much output: the rest isn't logged --\n-- exited --\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_logs() {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;

        let test = TestFolder::new("private");
        fs::create_dir(test.folder()).unwrap();
        fs::set_permissions(test.folder(), Permissions::from_mode(0o755)).unwrap();
        let (_file, path) = create_file(&test.folder()).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&test.folder()), 0o700);
        assert_eq!(mode(&path), 0o600);
    }

    /// Open a log as if a client is still running.
    fn run(path: &Path) -> File {
        let mut options = OpenOptions::new();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
        }
        let log = options.write(true).open(path).unwrap();
        #[cfg(unix)]
        log.try_lock().unwrap();
        log
    }

    #[test]
    fn running_clients_do_not_use_up_the_logs_kept() {
        let test = TestFolder::new("running");
        fs::create_dir(test.folder()).unwrap();
        let path = |i: u32| test.folder().join(format!("client-{i}.log"));
        for i in 1..=6 {
            fs::write(path(i), "").unwrap();
        }
        // The newest are all running. 3 has just crashed.
        let _running = [4, 5, 6].map(|i| run(&path(i)));
        delete_old(&test.folder(), 2).unwrap();
        assert_eq!(test.logs(), [2, 3, 4, 5, 6].map(path));
    }

    #[test]
    fn deletes_old_logs_unless_in_use() {
        let test = TestFolder::new("old");
        fs::create_dir(test.folder()).unwrap();
        let path = |name: &str| test.folder().join(name);
        for i in 1..=5 {
            fs::write(path(&format!("client-{i}.log")), "").unwrap();
        }
        fs::write(path("another.txt"), "").unwrap();
        let running = run(&path("client-1.log"));
        delete_old(&test.folder(), 2).unwrap();
        let left = [
            "another.txt",
            "client-1.log",
            "client-4.log",
            "client-5.log",
        ];
        assert_eq!(test.logs(), left.map(path));
        drop(running);
        delete_old(&test.folder(), 2).unwrap();
        assert!(!path("client-1.log").exists());
    }
}
