//! Listens to clients that have Alembic's DLL in them. See `libalembic::link`.

use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender;
use libalembic::link::Report;

use crate::Event;

/// Start listening, and return the address to give to clients.
pub fn listen(events: UnboundedSender<Event>) -> Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("Failed to listen for clients' reports")?;
    let address = listener.local_addr()?;
    std::thread::spawn(move || {
        for (link, client) in listener.incoming().flatten().enumerate() {
            let events = events.clone();
            std::thread::spawn(move || pass_on(link, client, &events));
        }
    });
    Ok(address)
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
        let address = listen(sender).unwrap();
        let mut client = TcpStream::connect(address).unwrap();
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
}
