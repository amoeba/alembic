//! Listens to clients that have Alembic's DLL in them. See `libalembic::link`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::{Shutdown, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::link::Report;

use crate::Event;

/// The clients that report to us.
pub struct Links {
    /// Where, to give to clients.
    pub address: SocketAddr,
    open: Arc<Mutex<HashMap<usize, TcpStream>>>,
}

impl Links {
    /// Hang up on every client. They can still connect again.
    pub fn close(&self) {
        for client in self.open.lock().unwrap().values() {
            let _ = client.shutdown(Shutdown::Both);
        }
    }
}

/// Start listening.
pub fn listen(events: UnboundedSender<Event>) -> Result<Links> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("Failed to listen for clients' reports")?;
    let address = listener.local_addr()?;
    let open = Arc::new(Mutex::new(HashMap::new()));
    let links = Links {
        address,
        open: open.clone(),
    };
    std::thread::spawn(move || {
        for (link, client) in listener.incoming().flatten().enumerate() {
            let (events, open) = (events.clone(), open.clone());
            if let Ok(client) = client.try_clone() {
                open.lock().unwrap().insert(link, client);
            }
            std::thread::spawn(move || {
                pass_on(link, client, &events);
                open.lock().unwrap().remove(&link);
            });
        }
    });
    Ok(links)
}

/// Pass on a client's reports until it disconnects, or sends something that isn't one, and
/// then say that there won't be more.
fn pass_on(link: usize, client: TcpStream, events: &UnboundedSender<Event>) {
    let mut reports = BufReader::new(client)
        .lines()
        .map_while(|line| serde_json::from_str(&line.ok()?).ok());
    let Some(Report::Hello { pid }) = reports.next() else {
        return;
    };
    let _ = events.unbounded_send(Event::ReportsStarted(pid, link));
    for report in reports {
        if events.unbounded_send(Event::Report(pid, report)).is_err() {
            return;
        }
    }
    let _ = events.unbounded_send(Event::ReportsEnded(pid, link));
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
        assert!(matches!(hello, Some(Event::ReportsStarted(32, 0))));
        let Some(Event::Report(32, Report::Chat { kind: 5, text })) = events.next() else {
            panic!("not the chat");
        };
        assert_eq!(text, "Hi");
        assert!(matches!(events.next(), Some(Event::ReportsEnded(32, 0))));
    }

    #[test]
    fn hangs_up() {
        let (sender, events) = unbounded();
        let links = listen(sender).unwrap();
        let mut client = TcpStream::connect(links.address).unwrap();
        writeln!(client, r#"{{"hello":{{"pid":32}}}}"#).unwrap();
        let mut events = futures::executor::block_on_stream(events);
        assert!(matches!(events.next(), Some(Event::ReportsStarted(32, 0))));
        links.close();
        assert!(matches!(events.next(), Some(Event::ReportsEnded(32, 0))));
    }
}
