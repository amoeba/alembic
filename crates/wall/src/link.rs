//! Listens to clients that have Alembic's DLL in them, and tells them what to do. See
//! `libalembic::link`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use futures::channel::mpsc::UnboundedSender;
use libalembic::link::{Command, Report};

use crate::Event;

/// How long a client can take no commands before we hang up on it. The window waits for
/// this, but the DLL reads them even if the game is stuck.
const SEND_TIMEOUT: Duration = Duration::from_millis(100);

struct Link {
    client: TcpStream,
    /// Once it has said so.
    pid: Option<u32>,
    /// Whether its DLL takes them.
    commands: bool,
}

/// Disconnect, and have the thread that listens to it notice.
fn hang_up(client: &TcpStream) {
    let _ = client.shutdown(Shutdown::Both);
    // On Windows, that doesn't end a read that's already waiting.
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::IO::CancelIoEx;

        let _ = unsafe { CancelIoEx(HANDLE(client.as_raw_socket() as *mut _), None) };
    }
}

/// Whether what clients say is still wanted.
#[derive(Clone)]
pub struct Live(Arc<Mutex<bool>>);

impl Live {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(true)))
    }

    pub fn get(&self) -> bool {
        *self.0.lock().unwrap()
    }

    /// Send an event, unless `end` has returned.
    pub fn send(&self, events: &UnboundedSender<Event>, event: Event) {
        let live = self.0.lock().unwrap();
        if *live {
            let _ = events.unbounded_send(event);
        }
    }

    /// Returns whether it still was.
    fn end(&self) -> bool {
        std::mem::replace(&mut *self.0.lock().unwrap(), false)
    }
}

/// Where clients report to. Once this is dropped, nothing more comes from them.
pub struct Links {
    /// To give to clients.
    pub address: SocketAddr,
    pub live: Live,
    open: Arc<Mutex<HashMap<usize, Link>>>,
}

impl Links {
    /// Tell a client's DLL to do something. It's in no hurry to, and doesn't answer.
    pub fn send(&self, pid: u32, command: &Command) -> Result<()> {
        let open = self.open.lock().unwrap();
        // The newest, as an old one can take a moment to end.
        let links = open.iter().filter(|(_, link)| link.pid == Some(pid));
        let (_, link) = links
            .max_by_key(|(number, _)| **number)
            .context("Alembic's DLL isn't in it")?;
        ensure!(
            link.commands,
            "Its alembic.dll is too old for this. Eject and inject it on the Vitals page"
        );
        let line = serde_json::to_string(command)? + "\n";
        let sent = (&link.client).write_all(line.as_bytes());
        if sent.is_err() {
            // Part of it may have been, which would spoil the next. The DLL connects again.
            hang_up(&link.client);
        }
        sent.context("Alembic's DLL can't be reached")
    }

    /// Hang up on every client, and hear nothing more.
    pub fn close(&self) {
        // The listener only notices when someone connects. Once it has, Windows would
        // keep trying for seconds.
        if self.live.end() {
            let _ = TcpStream::connect(self.address);
        }
        for link in self.open.lock().unwrap().values() {
            hang_up(&link.client);
        }
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        self.close();
    }
}

/// Start listening.
pub fn listen(events: UnboundedSender<Event>) -> Result<Links> {
    // Different every time, as old clients may still try an old listener's.
    static NEXT_LINK: AtomicUsize = AtomicUsize::new(0);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("Failed to listen for clients' reports")?;
    let links = Links {
        address: listener.local_addr()?,
        live: Live::new(),
        open: Arc::default(),
    };
    let (live, open) = (links.live.clone(), links.open.clone());
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let link = NEXT_LINK.fetch_add(1, Ordering::Relaxed);
            let _ = client.set_write_timeout(Some(SEND_TIMEOUT));
            if let Ok(client) = client.try_clone() {
                open.lock().unwrap().insert(link, Link { client, pid: None, commands: false });
            }
            // After that, so that dropping `Links` hangs up on this one or stops it here.
            if !live.get() {
                return;
            }
            let (events, live, open) = (events.clone(), live.clone(), open.clone());
            std::thread::spawn(move || {
                pass_on(link, client, &events, &live, |pid, commands| {
                    if let Some(link) = open.lock().unwrap().get_mut(&link) {
                        (link.pid, link.commands) = (Some(pid), commands);
                    }
                });
                open.lock().unwrap().remove(&link);
            });
        }
    });
    Ok(links)
}

/// Pass on a client's reports until it disconnects, or sends something that isn't one, and
/// then say that there won't be more. Calls `found` first with whose they are, and
/// whether its DLL takes commands.
fn pass_on(
    link: usize,
    client: TcpStream,
    events: &UnboundedSender<Event>,
    live: &Live,
    found: impl FnOnce(u32, bool),
) {
    let send = |event| live.send(events, event);
    let mut reports = BufReader::new(client)
        .lines()
        .map_while(|line| serde_json::from_str(&line.ok()?).ok());
    let Some(Report::Hello { pid, commands, shown }) = reports.next() else {
        return;
    };
    found(pid, commands);
    send(Event::ReportsStarted(pid, link));
    if let Some(shown) = shown {
        send(Event::Report(pid, Report::Shown(shown)));
    }
    for report in reports {
        send(Event::Report(pid, report));
    }
    send(Event::ReportsEnded(pid, link));
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use futures::StreamExt;
    use futures::channel::mpsc::unbounded;

    use super::*;

    #[test]
    fn passes_on_reports_by_pid() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let mut client = TcpStream::connect(links.address).unwrap();
        let chat = r#"{"chat":{"kind":5,"text":"Hi"}}"#;
        let hello = r#"{"hello":{"pid":32}}"#;
        writeln!(client, "{hello}\n{chat}\nnonsense\n{chat}").unwrap();

        let mut events = futures::executor::block_on_stream(events.take(3));
        let hello = events.next();
        assert!(matches!(hello, Some(Event::ReportsStarted(32, _))));
        let Some(Event::Report(32, Report::Chat { kind: 5, text })) = events.next() else {
            panic!("not the chat");
        };
        assert_eq!(text, "Hi");
        assert!(matches!(events.next(), Some(Event::ReportsEnded(32, _))));
    }

    #[test]
    fn says_what_clients_draw_from_the_start() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let mut client = TcpStream::connect(links.address).unwrap();
        let shown = r#"{"ui":false,"world":true}"#;
        writeln!(client, r#"{{"hello":{{"pid":32,"commands":true,"shown":{shown}}}}}"#).unwrap();
        let mut events = futures::executor::block_on_stream(events);
        assert!(matches!(events.next(), Some(Event::ReportsStarted(32, _))));
        let Some(Event::Report(32, Report::Shown(shown))) = events.next() else {
            panic!("not what it draws");
        };
        assert!(!shown.ui && shown.world);
    }

    #[test]
    fn sends_commands_by_pid() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let mut events = futures::executor::block_on_stream(events);
        let mut clients = [(32, true), (33, false), (32, true)].map(|(pid, commands)| {
            let mut client = TcpStream::connect(links.address).unwrap();
            writeln!(client, r#"{{"hello":{{"pid":{pid},"commands":{commands}}}}}"#).unwrap();
            assert!(matches!(events.next(), Some(Event::ReportsStarted(p, _)) if p == pid));
            client
        });
        let command = Command::Type("@lifestone".into());
        assert!(links.send(34, &command).is_err());
        let error = links.send(33, &command).unwrap_err().to_string();
        assert!(error.contains("too old"), "{error}");
        links.send(32, &command).unwrap();
        drop(links);
        let got = clients.each_mut().map(|client| {
            let mut got = String::new();
            std::io::Read::read_to_string(client, &mut got).unwrap();
            got
        });
        // Only the newest link to it.
        assert_eq!(got, ["", "", "{\"type\":\"@lifestone\"}\n"]);
    }

    #[test]
    fn hangs_up_on_clients_that_take_nothing() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let mut events = futures::executor::block_on_stream(events);
        let mut client = TcpStream::connect(links.address).unwrap();
        writeln!(client, r#"{{"hello":{{"pid":32,"commands":true}}}}"#).unwrap();
        assert!(matches!(events.next(), Some(Event::ReportsStarted(32, _))));
        // More than any buffer holds, though Windows takes the first whatever its size.
        let command = Command::Type("a".repeat(1 << 26));
        assert!((0..3).any(|_| links.send(32, &command).is_err()));
        assert!(matches!(events.next(), Some(Event::ReportsEnded(32, _))));
    }

    #[test]
    fn closes_twice_without_waiting() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        links.close();
        // Ends once the listener has.
        assert!(futures::executor::block_on_stream(events).next().is_none());
        let start = std::time::Instant::now();
        drop(links);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn hears_nothing_once_dropped() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let address = links.address;
        let hello = r#"{"hello":{"pid":32}}"#;
        let mut client = TcpStream::connect(address).unwrap();
        writeln!(client, "{hello}").unwrap();
        let mut events = futures::executor::block_on_stream(events);
        assert!(matches!(events.next(), Some(Event::ReportsStarted(32, _))));
        drop(links);
        // It hangs up, and nobody can connect again.
        assert_eq!(std::io::Read::read(&mut client, &mut [0]).unwrap_or(0), 0);
        if let Ok(mut late) = TcpStream::connect(address) {
            let _ = writeln!(late, "{hello}");
        }
        // This ends once every thread has.
        assert!(events.next().is_none());
    }
}
