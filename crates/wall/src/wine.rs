//! Runs cork under Wine: to launch clients, and to pass them input.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::characters::AccountKey;
use libalembic::client_config::WineClientConfig;
use libalembic::launcher::wine::{cork_command, find_cork};
use libalembic::link::ADDRESS_VARIABLE;
use libalembic::settings::{Account, ServerInfo};

use crate::Event;
use crate::message::Message;

/// How long to leave between launches, so that starting many clients doesn't make
/// them all load at once.
const LAUNCH_INTERVAL: Duration = Duration::from_secs(3);
/// How long to wait for cork's error once it has exited.
const ERROR_TIME: Duration = Duration::from_secs(1);
/// How long to wait for the relay to take its last messages.
const FLUSH_TIME: Duration = Duration::from_millis(500);
/// A relay that stops sooner than this isn't worth replacing, since the next one
/// probably would too.
const RELAY_WORKED: Duration = Duration::from_secs(10);

/// Cork's relay, which passes messages to clients. See its relay.rs. It exits when this
/// is dropped, after passing on everything it was sent.
pub struct Relay {
    /// Always here until this is dropped.
    messages: Option<mpsc::Sender<Message>>,
    /// Disconnects once every message has been written.
    written: mpsc::Receiver<()>,
    /// Whether we meant it to stop.
    stopping: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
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

    pub fn send(&self, message: Message) {
        if let Some(messages) = &self.messages {
            let _ = messages.send(message);
        }
    }

    pub fn start(client: &WineClientConfig, events: UnboundedSender<Event>) -> Result<Self> {
        let mut child = cork_command(client)?
            .arg("relay")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Failed to start cork's relay")?;
        let mut stdin = child.stdin.take().context("No relay stdin")?;
        let stdout = child.stdout.take().context("No relay stdout")?;

        let stopping = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let (stopped, has_exited) = (stopping.clone(), exited.clone());
        let started = Instant::now();

        // The relay exits once this thread ends and closes its stdin.
        let (sender, messages) = mpsc::channel::<Message>();
        let (writing, written) = mpsc::channel();
        std::thread::spawn(move || {
            let _writing: mpsc::Sender<()> = writing;
            for message in messages {
                let Message {
                    pid,
                    id,
                    wparam,
                    lparam,
                } = message;
                // The client is 32-bit, and so is the relay's signed LPARAM.
                let line = format!("{pid} {id} {wparam} {}\n", lparam as i32);
                if stdin.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
        });

        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let event = match line.trim().split_once(' ') {
                    Some(("client", pid)) => pid.parse().ok().map(Event::Appeared),
                    Some(("gone", pid)) => pid.parse().ok().map(Event::Gone),
                    Some(("state", state)) => parse_state(state),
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
                let retrying = started.elapsed() >= RELAY_WORKED;
                let _ = events.unbounded_send(Event::Disconnected { retrying });
                if !retrying {
                    let error = "Lost touch with the clients: cork's relay keeps stopping";
                    let _ = events.unbounded_send(Event::Failed(error.into()));
                }
            }
        });

        Ok(Self {
            messages: Some(sender),
            written,
            stopping,
            exited,
        })
    }
}

fn parse_state(line: &str) -> Option<Event> {
    let (pid, state) = line.split_once(' ')?;
    Some(Event::State(
        pid.parse().ok()?,
        serde_json::from_str(state).ok()?,
    ))
}

/// Launch a client for each account, one after another. They report to `address`.
pub fn launch(
    client: WineClientConfig,
    address: SocketAddr,
    accounts: Vec<(ServerInfo, Account)>,
    events: UnboundedSender<Event>,
) {
    std::thread::spawn(move || {
        for (i, (server, account)) in accounts.iter().enumerate() {
            if i > 0 {
                std::thread::sleep(LAUNCH_INTERVAL);
            }
            let event = match launch_one(&client, address, server, account) {
                Ok(pid) => Event::Launched(pid, AccountKey::new(server, account)),
                Err(error) => Event::Failed(format!("{}: {error:#}", account.username)),
            };
            let _ = events.unbounded_send(event);
        }
    });
}

fn launch_one(
    client: &WineClientConfig,
    address: SocketAddr,
    server: &ServerInfo,
    account: &Account,
) -> Result<u32> {
    let mut command = cork_command(client)?;
    command
        .args(["launch", "--multi", "--background", "--client"])
        .arg(&client.client_path)
        .args(["--hostname", &server.hostname, "--port", &server.port])
        .args(["--account", &account.username])
        .args(["--password", &account.password]);
    // Clients work without our DLL. They just don't report anything.
    if find_cork()?.with_file_name("alembic.dll").exists() {
        command
            .arg("--alembic-dll")
            .env(ADDRESS_VARIABLE, address.to_string());
    }
    if let Some(dll) = client.selected_dll.and_then(|i| client.dlls.get(i)) {
        command.arg("--dll").arg(&dll.dll_path);
        if let Some(function) = &dll.startup_function {
            command.arg("--function").arg(function);
        }
    }
    run_launch(command)
}

/// Run cork until it says which PID the client got.
fn run_launch(mut command: Command) -> Result<u32> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Failed to start Wine")?;

    // The moment we launch, start logging everything cork and Wine print, and keep a
    // handle on the process so the client's status (and eventual exit) is tracked.
    let log_path = std::env::temp_dir().join(format!("wall-client-{}.log", child.id()));
    let log = Arc::new(Mutex::new(File::create(&log_path).ok()));
    log_line(&log, &format!("-- launching {command:?} --"));
    eprintln!("client launch: logging to {}", log_path.display());

    let stdout = child.stdout.take().context("No cork stdout")?;
    let error = find_error(child.stderr.take().context("No cork stderr")?, log.clone());
    let mut lines = BufReader::new(stdout).split(b'\n').map_while(Result::ok);
    while let Some(line) = lines.next() {
        if let Some(f) = log.lock().unwrap().as_mut() {
            let _ = f.write_all(&line);
            let _ = f.write_all(b"\n");
        }
        if let Some(pid) = String::from_utf8_lossy(&line).trim().strip_prefix("PID ") {
            let pid = pid.parse().context("Bad PID from cork")?;
            let log = log.clone();
            std::thread::spawn(move || {
                // The client inherits this, so keep it from filling up.
                for line in lines {
                    if let Some(f) = log.lock().unwrap().as_mut() {
                        let _ = f.write_all(&line);
                        let _ = f.write_all(b"\n");
                    }
                }
                let status = child.wait();
                log_line(&log, &format!("-- client (cork PID {pid}) exited: {status:?} --"));
            });
            return Ok(pid);
        }
    }
    let _ = child.wait();
    let error = error.recv_timeout(ERROR_TIME);
    anyhow::bail!("{}", error.unwrap_or("cork failed".into()))
}

/// Append a line to a client's launch log, if the file opened.
fn log_line(log: &Arc<Mutex<Option<File>>>, line: &str) {
    if let Some(f) = log.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

/// Pick cork's error out of what it and Wine write to stderr. Reads until the end, since
/// they'd get stuck if nobody did.
fn find_error(
    stderr: impl Read + std::marker::Send + 'static,
    log: Arc<Mutex<Option<File>>>,
) -> mpsc::Receiver<String> {
    let (sender, error) = mpsc::channel();
    std::thread::spawn(move || {
        let mut first = None;
        // Not `lines`, which gives up at anything that isn't UTF-8.
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            if let Some(f) = log.lock().unwrap().as_mut() {
                let _ = f.write_all(&line);
                let _ = f.write_all(b"\n");
            }
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            if let Some(error) = line.strip_prefix("Error: ") {
                let _ = sender.send(error.to_string());
            } else if first.is_none() && !line.is_empty() {
                first = Some(line.to_string());
            }
        }
        if let Some(first) = first {
            let _ = sender.send(first);
        }
    });
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(script: &str) -> Result<u32> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        run_launch(command)
    }

    /// Far more than a pipe holds, like WINEDEBUG=+all.
    const NOISE: &str = "head -c 1000000 /dev/zero | tr '\\0' '\\377' >&2; echo >&2;";

    #[test]
    fn launches_despite_noise() {
        assert_eq!(run(&format!("{NOISE} echo PID 32; {NOISE}")).unwrap(), 32);
    }

    #[test]
    fn finds_the_error_in_the_noise() {
        let error = run(&format!("{NOISE} echo 'Error: no DLL' >&2; exit 1")).unwrap_err();
        assert_eq!(error.to_string(), "no DLL");
        assert_eq!(run("echo oh >&2").unwrap_err().to_string(), "oh");
        assert_eq!(run("exit 1").unwrap_err().to_string(), "cork failed");
    }
}
