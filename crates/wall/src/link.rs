//! Listens to clients that have Alembic's DLL in them. See `libalembic::link`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::link::Report;

use crate::Event;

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

    fn end(&self) {
        *self.0.lock().unwrap() = false;
    }
}

/// Where clients report to. Once this is dropped, nothing more comes from them.
pub struct Links {
    /// To give to clients.
    pub address: SocketAddr,
    pub live: Live,
    open: Arc<Mutex<HashMap<usize, TcpStream>>>,
}

impl Links {
    /// Hang up on every client, and hear nothing more.
    pub fn close(&self) {
        self.live.end();
        // The listener only notices when someone connects.
        let _ = TcpStream::connect(self.address);
        for client in self.open.lock().unwrap().values() {
            let _ = client.shutdown(Shutdown::Both);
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
            if let Ok(client) = client.try_clone() {
                open.lock().unwrap().insert(link, client);
            }
            // After that, so that dropping `Links` hangs up on this one or stops it here.
            if !live.get() {
                return;
            }
            let (events, live, open) = (events.clone(), live.clone(), open.clone());
            std::thread::spawn(move || {
                pass_on(link, client, &events, &live);
                open.lock().unwrap().remove(&link);
            });
        }
    });
    Ok(links)
}

/// Pass on a client's reports until it disconnects, or sends something that isn't one, and
/// then say that there won't be more.
fn pass_on(link: usize, client: TcpStream, events: &UnboundedSender<Event>, live: &Live) {
    let send = |event| live.send(events, event);
    let mut reports = BufReader::new(client)
        .lines()
        .map_while(|line| serde_json::from_str(&line.ok()?).ok());
    let Some(Report::Hello { pid }) = reports.next() else {
        return;
    };
    send(Event::ReportsStarted(pid, link));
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
