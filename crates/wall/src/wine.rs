//! Runs cork, under Wine unless this is Windows: to launch clients, and to pass them
//! input.

mod log;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::cork::find_cork;
use libalembic::launcher::cork_command;
use libalembic::link::ADDRESS_VARIABLE;
use libalembic::settings::ClientConfigType;

use crate::Event;
use crate::backend::Start;
use crate::graphics::Graphics;
use crate::link::Live;
use crate::message::Message;
use log::LaunchLog;

/// How long to leave between launches, so that starting many clients doesn't make
/// them all load at once.
const LAUNCH_INTERVAL: Duration = Duration::from_secs(3);
/// How long to wait for cork's error once it has exited.
const ERROR_TIME: Duration = Duration::from_secs(1);
/// How long to wait for the relay to take its last messages.
const FLUSH_TIME: Duration = Duration::from_millis(500);
/// A relay that stops sooner than this after it was ready, or never was, isn't worth
/// replacing, since the next one probably would stop too.
const RELAY_WORKED: Duration = Duration::from_secs(10);

/// What we say when we give up on the relay.
pub const RELAY_STOPPED: &str = "Lost touch with the clients: cork's relay keeps stopping";

/// How cork's relay is doing. Without it, we can't see clients or control them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RelayStatus {
    /// There's no game client to have one for.
    Unused,
    /// Wine is starting it, which can take a while the first time.
    Starting,
    Connected,
    /// It stopped or never started, and won't be back by itself.
    Stopped,
}

/// Cork's relay, which passes messages to clients. See its relay.rs. It exits when this
/// is dropped, after passing on everything it was sent.
pub struct Relay {
    /// Lines for its stdin. Always here until this is dropped.
    messages: Option<mpsc::Sender<String>>,
    /// Disconnects once every message has been written.
    written: mpsc::Receiver<()>,
    /// Whether we meant it to stop.
    stopping: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    process: Process,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        self.messages = None;
        // We may be about to quit, which would end the thread that writes them.
        let _ = self.written.recv_timeout(FLUSH_TIME);
    }
}

impl Relay {
    pub fn is_running(&self) -> bool {
        !self.exited.load(Ordering::Relaxed)
    }

    /// End it if it never got going, in which case it may not notice that we're gone.
    /// Only for when someone asks: it could be Wine setting up a prefix.
    pub fn end_if_stuck(&self) {
        if self.is_running() && !self.ready.load(Ordering::Relaxed) {
            // First, so that it isn't reported as a failure.
            self.stopping.store(true, Ordering::Relaxed);
            self.process.end();
        }
    }

    pub fn send(&self, message: Message) {
        let Message {
            pid,
            id,
            wparam,
            lparam,
        } = message;
        // The client is 32-bit, and so is the relay's signed LPARAM.
        self.write(format!("{pid} {id} {wparam} {}\n", lparam as i32));
    }

    /// Put Alembic's DLL into a client, or take it out. The relay says if that fails.
    pub fn inject(&self, pid: u32, inject: bool) {
        let word = if inject { "inject" } else { "eject" };
        self.write(format!("{word} {pid}\n"));
    }

    fn write(&self, line: String) {
        if let Some(messages) = &self.messages {
            let _ = messages.send(line);
        }
    }

    /// Clients that have Alembic's DLL will report to `address`.
    pub fn start(
        client: &ClientConfigType,
        address: SocketAddr,
        events: UnboundedSender<Event>,
    ) -> Result<Self> {
        let mut command = cork_command(client)?;
        command
            .arg("relay")
            .env(ADDRESS_VARIABLE, address.to_string());
        Self::run(command, events)
    }

    fn run(mut command: Command, events: UnboundedSender<Event>) -> Result<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let (mut child, process) =
            Process::start(&mut command).context("Failed to start cork's relay")?;
        let mut stdin = child.stdin.take().context("No relay stdin")?;
        let stdout = child.stdout.take().context("No relay stdout")?;

        let stopping = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let (stopped, has_exited) = (stopping.clone(), exited.clone());
        let is_ready = ready.clone();

        // The relay exits once this thread ends and closes its stdin.
        let (sender, messages) = mpsc::channel::<String>();
        let (writing, written) = mpsc::channel();
        std::thread::spawn(move || {
            let _writing: mpsc::Sender<()> = writing;
            for line in messages {
                if stdin.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
        });

        std::thread::spawn(move || {
            let mut worked_since = None;
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // Older versions of cork only say something once there's a client.
                let word = line.split_whitespace().next();
                if worked_since.is_none()
                    && matches!(word, Some("ready" | "scanned" | "client" | "gone" | "state"))
                {
                    worked_since = Some(Instant::now());
                    is_ready.store(true, Ordering::Relaxed);
                    if !stopped.load(Ordering::Relaxed) {
                        let _ = events.unbounded_send(Event::Relay(RelayStatus::Connected));
                    }
                }
                let event = match line.trim().split_once(' ') {
                    None if line.trim() == "scanned" => Some(Event::Scanned),
                    Some(("client", pid)) => pid.parse().ok().map(Event::Appeared),
                    Some(("size", size)) => parse_size(size),
                    Some(("gone", pid)) => pid.parse().ok().map(Event::Gone),
                    Some(("state", state)) => parse_state(state),
                    Some(("done", pid)) => pid.parse().ok().map(Event::InjectDone),
                    Some(("failed", failure)) => parse_failure(failure),
                    _ => None,
                };
                // Once we've moved on, its clients aren't ours any more.
                if let Some(event) = event
                    && !stopped.load(Ordering::Relaxed)
                {
                    let _ = events.unbounded_send(event);
                }
            }
            let _ = child.wait();
            has_exited.store(true, Ordering::Relaxed);
            if !stopped.load(Ordering::Relaxed) {
                let retrying = worked_since.is_some_and(|since| since.elapsed() >= RELAY_WORKED);
                let _ = events.unbounded_send(Event::Disconnected { retrying });
                if !retrying {
                    let _ = events.unbounded_send(Event::Failed(RELAY_STOPPED.into()));
                }
            }
        });

        Ok(Self {
            messages: Some(sender),
            written,
            stopping,
            exited,
            ready,
            process,
        })
    }
}

/// A way to end the relay, along with Wine and anything that wraps it.
struct Process {
    #[cfg(unix)]
    group: u32,
    #[cfg(windows)]
    handle: std::os::windows::io::OwnedHandle,
}

#[cfg(unix)]
impl Process {
    fn start(command: &mut Command) -> std::io::Result<(Child, Self)> {
        use std::os::unix::process::CommandExt;

        let child = command.process_group(0).spawn()?;
        let group = child.id();
        Ok((child, Self { group }))
    }

    fn end(&self) {
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{}", self.group)])
            .status();
    }
}

#[cfg(windows)]
impl Process {
    fn start(command: &mut Command) -> std::io::Result<(Child, Self)> {
        use std::os::windows::io::AsHandle;

        hide_console(command);
        let child = command.spawn()?;
        let handle = child.as_handle().try_clone_to_owned()?;
        Ok((child, Self { handle }))
    }

    fn end(&self) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::TerminateProcess;

        let _ = unsafe { TerminateProcess(HANDLE(self.handle.as_raw_handle()), 1) };
    }
}

/// Keep Windows from opening a console window for cork.
pub(crate) fn hide_console(_command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        _command.creation_flags(CREATE_NO_WINDOW.0);
    }
}

fn parse_failure(line: &str) -> Option<Event> {
    let (pid, error) = line.split_once(' ')?;
    Some(Event::InjectFailed(pid.parse().ok()?, error.into()))
}

fn parse_state(line: &str) -> Option<Event> {
    let (pid, state) = line.split_once(' ')?;
    Some(Event::State(
        pid.parse().ok()?,
        serde_json::from_str(state).ok()?,
    ))
}

/// Parse `<pid> <width> <height>`.
fn parse_size(line: &str) -> Option<Event> {
    let (pid, size) = line.split_once(' ')?;
    let (width, height) = size.split_once(' ')?;
    let length = |length: &str| length.parse::<u32>().ok().filter(|length| *length > 0);
    let size = (length(width)?.into(), length(height)?.into());
    Some(Event::Resized(pid.parse().ok()?, size))
}

/// Launch a client for each account, one after another, until it isn't `live`. They report
/// to `address`, or don't get Alembic's DLL if there's none.
pub fn launch(
    client: ClientConfigType,
    address: Option<SocketAddr>,
    graphics: Graphics,
    live: Live,
    accounts: Vec<Start>,
    events: UnboundedSender<Event>,
) {
    std::thread::spawn(move || {
        for (i, start) in accounts.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(LAUNCH_INTERVAL);
            }
            if !live.get() {
                return;
            }
            let event = match launch_one(&client, address, graphics, start) {
                Ok(pid) => {
                    #[cfg(target_os = "linux")]
                    crate::stacking::lower_when_open(pid);
                    Event::Launched(pid, start.key.clone())
                }
                Err(error) => Event::LaunchFailed(start.key.clone(), format!("{error:#}")),
            };
            live.send(&events, event);
        }
    });
}

fn launch_one(
    client: &ClientConfigType,
    address: Option<SocketAddr>,
    #[cfg_attr(not(target_os = "linux"), expect(unused_variables))] graphics: Graphics,
    start: &Start,
) -> Result<u32> {
    let Start { server, account, ticket, .. } = start;
    let mut command = cork_command(client)?;
    #[cfg(target_os = "linux")]
    if let ClientConfigType::Wine(client) = client
        && let Some(overrides) = crate::graphics::overrides(graphics, client)?
    {
        command.env(crate::graphics::VARIABLE, overrides);
    }
    command.args(["launch", "--multi"]);
    // New clients shouldn't take the keyboard from the one being played. On macOS that also
    // takes keeping clicks on the client's own window from activating it.
    command.arg(if cfg!(target_os = "macos") {
        "--background"
    } else {
        "--inactive"
    });
    command
        .arg("--client")
        .arg(client.client_path())
        .args(["--account", &account.username]);
    // Clients work without our DLL. They just don't report anything.
    let ours = find_cork()?.with_file_name("alembic.dll").exists();
    if let Some(address) = address.filter(|_| ours) {
        command
            .arg("--alembic-dll")
            .env(ADDRESS_VARIABLE, address.to_string());
    }
    let dll = client.selected_dll().and_then(|i| client.dlls().get(i));
    // An installed copy of ours would only be in its way, or isn't wanted either.
    let skip = ours || address.is_none();
    if let Some(dll) = dll.filter(|dll| !(skip && is_alembics(&dll.dll_path))) {
        command.arg("--dll").arg(&dll.dll_path);
        if let Some(function) = &dll.startup_function {
            command.arg("--function").arg(function);
        }
    }
    // As late as possible, since tickets only work for a short time.
    let given = ticket.as_ref().map(|site_server| {
        identity::ticket_to_play(site_server, &account.username)
    });
    let (server, flag, secret) = match given.transpose()? {
        Some(given) => {
            let server = (given.server.host, given.server.port.to_string());
            (server, "--ticket", given.ticket)
        }
        None => {
            let server = (server.hostname.clone(), server.port.clone());
            (server, "--password", account.password.clone())
        }
    };
    command
        .args(["--hostname", &server.0, "--port", &server.1])
        .args([flag, &secret]);
    let log = LaunchLog::create(&log::folder()?, &secret);
    run_launch(command, log)
}

/// Whether this is Alembic's DLL, by its path in Windows.
fn is_alembics(dll: &Path) -> bool {
    let path = dll.to_string_lossy();
    let name = path.rsplit(['\\', '/']).next();
    name.is_some_and(|name| name.eq_ignore_ascii_case("alembic.dll"))
}

/// Run cork until it says which PID the client got. From then on, everything cork, Wine
/// and the client print is logged, and so is when the client's output ends.
fn run_launch(mut command: Command, log: LaunchLog) -> Result<u32> {
    let log = Arc::new(log);
    log.command(&command);
    hide_console(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .inspect_err(|error| log.note(&format!("failed to start: {error}")))
        .context("Failed to start cork")?;

    let stdout = child.stdout.take().context("No cork stdout")?;
    let error = find_error(child.stderr.take().context("No cork stderr")?, log.clone());
    let mut lines = BufReader::new(stdout).split(b'\n').map_while(Result::ok);
    while let Some(line) = lines.next() {
        log.output(&line);
        if let Some(pid) = String::from_utf8_lossy(&line).trim().strip_prefix("PID ") {
            let pid = pid.parse().context("Bad PID from cork");
            let client = match &pid {
                Ok(pid) => format!("client {pid}"),
                Err(_) => "client with a bad PID".into(),
            };
            std::thread::spawn(move || {
                // Under Wine the client inherits this, so keep it from filling up.
                for line in lines {
                    log.output(&line);
                }
                // Our child only ran cork, which doesn't wait for the client, so its
                // status says nothing about how the client ended.
                log.note(&if cfg!(windows) {
                    format!("{client}'s own output isn't logged on Windows")
                } else {
                    format!("{client} closed its output, so it has probably exited (status unknown)")
                });
                log.note(&cork_status(&mut child));
            });
            return pid;
        }
    }
    log.note("cork didn't launch a client");
    log.note(&cork_status(&mut child));
    let error = error.recv_timeout(ERROR_TIME);
    anyhow::bail!("{}", error.unwrap_or("cork failed".into()))
}

/// Wait for cork, and describe how it went.
fn cork_status(child: &mut Child) -> String {
    match child.wait() {
        Ok(status) => format!("cork's own status: {status}"),
        Err(error) => format!("cork's own status: unknown: {error}"),
    }
}

/// Pick cork's error out of what it and Wine write to stderr. Reads until the end, since
/// they'd get stuck if nobody did.
fn find_error(
    stderr: impl Read + std::marker::Send + 'static,
    log: Arc<LaunchLog>,
) -> mpsc::Receiver<String> {
    let (sender, error) = mpsc::channel();
    std::thread::spawn(move || {
        let mut first = None;
        // Not `lines`, which gives up at anything that isn't UTF-8.
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            log.output(&line);
            // Only trim the end once it's redacted, since a password can have spaces there.
            // An empty error says nothing, so keep looking.
            if let Some(error) = line.trim_ascii_start().strip_prefix(b"Error: ")
                && !error.trim_ascii().is_empty()
            {
                let _ = sender.send(log.redact(error).trim().to_string());
            } else if first.is_none() && !line.trim_ascii().is_empty() {
                first = Some(log.redact(&line).trim().to_string());
            }
        }
        if let Some(first) = first {
            let _ = sender.send(first);
        }
    });
    error
}

// They run shell scripts in place of cork.
#[cfg(all(test, unix))]
mod tests {
    use super::log::tests::TestFolder;
    use super::*;

    const PASSWORD: &str = "made-up";

    fn run_in(test: &TestFolder, script: &str) -> Result<u32> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script, "sh", "--password", PASSWORD]);
        run_launch(command, LaunchLog::create(&test.folder(), PASSWORD))
    }

    /// Wait for the client to exit, and get everything that was logged.
    fn read_log(test: &TestFolder) -> String {
        let logs = test.logs();
        assert_eq!(logs.len(), 1);
        let start = Instant::now();
        loop {
            let text = std::fs::read(&logs[0]).unwrap();
            let text = String::from_utf8_lossy(&text).into_owned();
            // What was printed to stderr can still come after it.
            let status = text.split_once("cork's own status: ");
            if status.is_some_and(|(_, rest)| rest.contains("--\n")) {
                return text;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "never exited");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Far more than a pipe holds, like WINEDEBUG=+all.
    const NOISE: &str = "head -c 1000000 /dev/zero | tr '\\0' '\\377' >&2; echo >&2;";

    #[test]
    fn launches_despite_noise() {
        let test = TestFolder::new("noise");
        let script = format!("{NOISE} echo PID 32; {NOISE}");
        assert_eq!(run_in(&test, &script).unwrap(), 32);
        read_log(&test);
    }

    #[test]
    fn keeps_reading_once_the_log_is_full() {
        let test = TestFolder::new("full");
        // More than the log takes, to both. The client would get stuck if nobody read it.
        let noise = "yes 0123456789012345678901234567890123456789 | head -c 12000000";
        let script = format!("echo PID 32; {noise}; {noise} >&2; exit 3");
        assert_eq!(run_in(&test, &script).unwrap(), 32);
        let text = read_log(&test);
        assert!(text.contains("client 32 closed its output"));
        assert!(text.contains("cork's own status: exit status: 3"));
        assert_eq!(text.matches("too much output").count(), 1);
        assert!(text.len() < 9_000_000);
    }

    #[test]
    fn logs_a_launch_without_the_password() {
        let test = TestFolder::new("password");
        // Prints its arguments, like Wine can.
        let script = "echo \"$@\"; echo \"got $2\"; echo PID 32; echo \"later $2\"; exit 3";
        assert_eq!(run_in(&test, script).unwrap(), 32);
        let text = read_log(&test);
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(text.contains("-- launching \"/bin/sh\""), "{text}");
        for line in [
            "--password <hidden>",
            "got <hidden>",
            "PID 32",
            "later <hidden>",
        ] {
            assert!(text.lines().any(|l| l == line), "no {line:?} in {text}");
        }
        assert!(text.contains("client 32 closed its output"), "{text}");
        assert!(text.contains("cork's own status: exit status: 3"), "{text}");
    }

    #[test]
    fn shows_errors_without_the_password() {
        let test = TestFolder::new("error");
        let error = run_in(&test, "echo \"Error: bad $2\" >&2; exit 1").unwrap_err();
        assert_eq!(error.to_string(), "bad <hidden>");
        let text = read_log(&test);
        assert!(text.contains("cork didn't launch a client"), "{text}");
        assert!(text.contains("cork's own status: exit status: 1"), "{text}");
    }

    #[test]
    fn shows_errors_without_a_password_that_is_not_utf8() {
        // "pâté-made-up" in Windows-1252.
        let printed = "p\\342t\\351-made-up";
        for prefix in ["Error: ", ""] {
            let test = TestFolder::new("windows-1252");
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                &format!("printf '{prefix}bad {printed}\\n' >&2; exit 1"),
            ]);
            let log = LaunchLog::create(&test.folder(), "pâté-made-up");
            let error = run_launch(command, log).unwrap_err();
            assert_eq!(error.to_string(), "bad <hidden>");
        }
    }

    #[test]
    fn shows_errors_without_a_password_that_has_spaces_around_it() {
        for password in [" made-up", "made-up ", " made-up "] {
            for prefix in ["", "Error: ", "  Error: ", "Error: bad "] {
                let test = TestFolder::new("spaces");
                let mut command = Command::new("/bin/sh");
                let script = "printf '%s\\n' \"$1\" >&2; exit 1";
                command.args(["-c", script, "sh", &format!("{prefix}{password}")]);
                let log = LaunchLog::create(&test.folder(), password);
                let error = run_launch(command, log).unwrap_err().to_string();
                assert!(error.ends_with("<hidden>"), "{error:?}");
                assert!(!error.contains("made-up"), "{error:?}");
            }
        }
    }

    #[test]
    fn logs_the_status_after_a_bad_pid() {
        let test = TestFolder::new("bad-pid");
        let error = run_in(&test, "echo PID what; echo more; exit 4").unwrap_err();
        assert_eq!(error.to_string(), "Bad PID from cork");
        let text = read_log(&test);
        assert!(text.contains("\nmore\n"), "{text}");
        assert!(text.contains("cork's own status: exit status: 4"), "{text}");
    }

    #[test]
    fn does_not_take_corks_status_for_the_clients() {
        let test = TestFolder::new("status");
        // Like cork, leaves a client running that crashes later.
        let script = "(sleep 0.3; echo crashing; exit 5) & echo PID 32; exit 0";
        assert_eq!(run_in(&test, script).unwrap(), 32);
        let text = read_log(&test);
        let end = "crashing\n-- client 32 closed its output, so it has probably exited \
                   (status unknown) --\n-- cork's own status: exit status: 0 --\n";
        assert!(text.ends_with(end), "{text}");
    }

    fn run_relay(script: &str) -> (Relay, futures::channel::mpsc::UnboundedReceiver<Event>) {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let (sender, events) = futures::channel::mpsc::unbounded();
        (Relay::run(command, sender).unwrap(), events)
    }

    #[test]
    fn reads_the_size_of_a_client() {
        let event = parse_size("7 1024 768");
        assert!(matches!(event, Some(Event::Resized(7, (1024.0, 768.0)))));
        for bad in ["7", "7 1024", "7 0 768", "7 1024 -768", "7 1024 768 1", "x 1024 768"] {
            assert!(parse_size(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn says_how_the_relay_is_doing() {
        let (_relay, events) = run_relay("echo ready; echo scanned");
        let second = futures::executor::block_on_stream(events).nth(1);
        assert!(matches!(second, Some(Event::Scanned)));
        for script in ["echo ready; echo client 7", "echo client 7"] {
            let (_relay, events) = run_relay(script);
            let events: Vec<Event> = futures::executor::block_on_stream(events).collect();
            assert!(matches!(
                events[..],
                [
                    Event::Relay(RelayStatus::Connected),
                    Event::Appeared(7),
                    Event::Disconnected { retrying: false },
                    Event::Failed(_),
                ]
            ));
        }
        // However long it took, it never worked.
        let (_relay, events) = run_relay("exit 1");
        let first = futures::executor::block_on_stream(events).next();
        assert!(matches!(first, Some(Event::Disconnected { retrying: false })));
    }

    #[test]
    fn knows_our_dll_by_name() {
        assert!(is_alembics(Path::new(r"C:\Alembic\Alembic.dll")));
        assert!(is_alembics(Path::new("/opt/alembic.dll")));
        assert!(!is_alembics(Path::new(r"C:\Decal 3.0\Inject.dll")));
    }

    #[test]
    fn asks_the_relay_to_inject() {
        // Fails whatever it's asked for.
        let script = "echo ready; while read word pid; do echo failed $pid no $word; done";
        let (relay, events) = run_relay(script);
        relay.inject(7, true);
        relay.inject(8, false);
        let events: Vec<Event> = futures::executor::block_on_stream(events).take(3).collect();
        let [_, Event::InjectFailed(7, inject), Event::InjectFailed(8, eject)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!([inject, eject], ["no inject", "no eject"]);
    }

    #[test]
    fn ends_a_stuck_relay_and_what_it_started() {
        // The shell waits for this, as Flatpak does for Wine. What it says doesn't count as
        // being ready.
        let (relay, events) = run_relay("sleep 60 & echo done 7; wait");
        let mut events = futures::executor::block_on_stream(events);
        // On macOS, a process that's just being started can miss its group's signal.
        assert!(matches!(events.next(), Some(Event::InjectDone(7))));
        let (exited, started) = (relay.exited.clone(), Instant::now());
        relay.end_if_stuck();
        std::thread::sleep(Duration::from_millis(100));
        drop(relay);
        // We asked for this, so it's not news. This ends once the relay has.
        assert_eq!(events.count(), 0);
        assert!(exited.load(Ordering::Relaxed));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn finds_the_error_in_the_noise() {
        let test = TestFolder::new("errors");
        let run = |script: &str| {
            // They'd have the same name if they started at once.
            std::thread::sleep(Duration::from_millis(2));
            run_in(&test, script)
        };
        let error = run(&format!("{NOISE} echo 'Error: no DLL' >&2; exit 1")).unwrap_err();
        assert_eq!(error.to_string(), "no DLL");
        assert_eq!(run("echo oh >&2").unwrap_err().to_string(), "oh");
        let error = run("echo 'Error: ' >&2; echo 'Error: late' >&2").unwrap_err();
        assert_eq!(error.to_string(), "late");
        assert_eq!(run("exit 1").unwrap_err().to_string(), "cork failed");
    }
}
