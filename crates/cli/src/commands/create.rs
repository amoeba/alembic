//! Creates an account by logging in to the game server once, without a game client.
//!
//! That's how servers create accounts, and this way the player hears at once if the name is taken.

use std::error::Error;
use std::io::Cursor;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use asheron_rs::enums::{NetAuthType, PacketHeaderFlags, S2CMessage};
use asheron_rs::network::crypto::checksum;
use asheron_rs::network::packet::PacketHeader;
use asheron_rs::packets::s2c_packet::S2CPacket;
use asheron_rs::readers::{ACDataType, read_string};
use asheron_rs::writers::{ACWritable, write_i32, write_string, write_string32l, write_u32};

/// What the retail client calls its version.
const CLIENT_VERSION: &str = "1802";
/// How long to wait before sending the login again, as packets get lost. ACE ends logins that it
/// gets twice, so this gives it time to answer.
const REPEAT_LOGIN: Duration = Duration::from_secs(5);
/// How long to wait with the other packet, which ACE ignores if it gets that twice.
const REPEAT: Duration = Duration::from_secs(1);
const PATIENCE: Duration = Duration::from_secs(20);

/// What a server's packet means for us.
#[derive(Debug, PartialEq)]
enum Answer {
    /// It wants to know that this address is ours, and calls us `id` from now on.
    Connect {
        cookie: u64,
        id: u16,
    },
    /// We're in.
    Welcome,
    Refused(String),
}

/// Log in with a ticket that creates `account`. Fails with why the server doesn't let us.
pub fn ask(host: &str, port: u16, account: &str, ticket: &str) -> Result<()> {
    ask_for(host, port, account, ticket, PATIENCE)
}

fn ask_for(host: &str, port: u16, account: &str, ticket: &str, patience: Duration) -> Result<()> {
    // Servers only have IPv4 addresses, as the retail client knows no others.
    let mut addresses = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("Couldn't find {host}"))?;
    let login_port = addresses
        .find(SocketAddr::is_ipv4)
        .with_context(|| format!("{host} has no IPv4 address"))?;
    // The one after it only takes the answer with the cookie.
    let world_port = SocketAddr::new(
        login_port.ip(),
        port.checked_add(1).context("a wrong port")?,
    );

    let socket = UdpSocket::bind(("0.0.0.0", 0)).context("Couldn't open a port")?;
    let login = login_request(account, ticket).map_err(|error| anyhow!("{error}"))?;
    let (mut packet, mut to) = (login, login_port);
    let mut our_id = 0;
    let end = Instant::now() + patience;
    let mut buffer = [0; 2048];
    while Instant::now() < end {
        socket.send_to(&packet, to)?;
        let wait = if to == login_port {
            REPEAT_LOGIN
        } else {
            REPEAT
        };
        let repeat = Instant::now() + wait.min(patience);
        while let Some(left) = repeat.checked_duration_since(Instant::now()) {
            socket.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            // On Windows, this also fails if nobody listens there.
            let Ok((length, from)) = socket.recv_from(&mut buffer) else {
                continue;
            };
            if from.ip() != login_port.ip() {
                continue;
            }
            match read(&buffer[..length]) {
                Some(Answer::Connect { cookie, id }) if to == login_port => {
                    let response = PacketHeaderFlags::CONNECT_RESPONSE;
                    packet = build_packet(response, 0, &cookie.to_le_bytes());
                    our_id = id;
                    to = world_port;
                    break;
                }
                Some(Answer::Welcome) => {
                    let goodbye = build_packet(PacketHeaderFlags::DISCONNECT, our_id, &[]);
                    // Otherwise, the server notices later that we're gone.
                    let _ = socket.send_to(&goodbye, login_port);
                    return Ok(());
                }
                Some(Answer::Refused(why)) => bail!("The server refused{why}"),
                _ => {}
            }
        }
    }
    bail!("{host} didn't answer. If it's running, try again")
}

/// The one of the retail client, as it is with `-glsticketdirect`.
fn login_request(account: &str, ticket: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut payload = Cursor::new(Vec::new());
    write_string(&mut payload, CLIENT_VERSION)?;
    // How long the rest is, which servers don't need
    write_u32(&mut payload, 0)?;
    write_u32(&mut payload, NetAuthType::GlsTicket as u32)?;
    // No flags, and no time
    write_u32(&mut payload, 0)?;
    write_i32(&mut payload, 0)?;
    write_string(&mut payload, account)?;
    // Whom an admin would log in as
    write_string(&mut payload, "")?;
    write_string32l(&mut payload, ticket, false)?;
    let mut payload = payload.into_inner();
    payload.resize(payload.len().next_multiple_of(4), 0);
    Ok(build_packet(PacketHeaderFlags::LOGIN_REQUEST, 0, &payload))
}

fn build_packet(flags: PacketHeaderFlags, id: u16, payload: &[u8]) -> Vec<u8> {
    let mut header = PacketHeader::with_flags(flags);
    header.size = payload.len() as u16;
    header.id = id;
    // What stands in for the checksum while that's calculated
    header.checksum = 0xBADD_70DD;
    let bytes = |header: &PacketHeader| {
        let mut bytes = Cursor::new(Vec::new());
        // Writing to memory can't fail.
        let _ = header.write(&mut bytes);
        bytes.into_inner()
    };
    header.checksum = checksum(&bytes(&header)).wrapping_add(checksum(payload));
    [bytes(&header), payload.to_vec()].concat()
}

fn read(datagram: &[u8]) -> Option<Answer> {
    let packet = S2CPacket::read(&mut Cursor::new(datagram)).ok()?;
    if let Some(request) = packet.connect_request {
        return Some(Answer::Connect {
            cookie: request.cookie,
            id: request.net_id as u16,
        });
    }
    let message = packet.fragments?.data;
    let (opcode, content) = message.split_first_chunk()?;
    let opcode = u32::from_le_bytes(*opcode);
    if opcode == S2CMessage::LoginAccountBooted as u32 {
        // It's the end of "You have been booted from Asheron's Call".
        let why = read_string(&mut Cursor::new(content)).ok()?;
        return Some(Answer::Refused(why));
    }
    if opcode == S2CMessage::LoginAccountBanned as u32 {
        return Some(Answer::Refused(" because the account is banned".into()));
    }
    if opcode == S2CMessage::CharacterCharacterError as u32 {
        return Some(Answer::Refused(" the login".into()));
    }
    // It asks this once the login is done.
    (opcode == S2CMessage::DDDInterrogationMessage as u32).then_some(Answer::Welcome)
}

#[cfg(test)]
mod tests {
    use asheron_rs::readers::{read_string32l, read_u32};

    use super::*;

    const FRAGMENTS: PacketHeaderFlags = PacketHeaderFlags::BLOB_FRAGMENTS;

    /// A packet with one message.
    fn message(opcode: S2CMessage, content: &[u8]) -> Vec<u8> {
        let data = [&(opcode as u32).to_le_bytes(), content].concat();
        let size = 16 + data.len() as u16;
        let mut payload = Vec::new();
        payload.extend(1u32.to_le_bytes()); // Sequence
        payload.extend(0x8000_0000u32.to_le_bytes()); // ID
        payload.extend(1u16.to_le_bytes()); // Count
        payload.extend(size.to_le_bytes());
        payload.extend(0u16.to_le_bytes()); // Index
        payload.extend(9u16.to_le_bytes()); // Group: UIQueue
        payload.extend(data);
        build_packet(FRAGMENTS, 0, &payload)
    }

    fn connect_request(cookie: u64) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend(0f64.to_le_bytes());
        payload.extend(cookie.to_le_bytes());
        payload.extend(5u32.to_le_bytes()); // ID
        payload.extend([0; 12]);
        build_packet(PacketHeaderFlags::CONNECT_REQUEST, 0, &payload)
    }

    /// Two ports next to each other, as servers have.
    fn server() -> (UdpSocket, UdpSocket, u16) {
        loop {
            let login = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
            let port = login.local_addr().unwrap().port();
            let next = port.checked_add(1);
            if let Some(Ok(world)) = next.map(|port| UdpSocket::bind(("127.0.0.1", port))) {
                return (login, world, port);
            }
        }
    }

    /// Ask a server that answers with `last` in the end. It takes its time with the login, and the
    /// first packet to its other port gets lost.
    fn ask_server(last: Vec<u8>) -> Result<()> {
        let welcome = read(&last) == Some(Answer::Welcome);
        let (login, world, port) = server();
        let server = std::thread::spawn(move || {
            let mut buffer = [0; 2048];
            let mut receive = |socket: &UdpSocket| {
                socket.set_read_timeout(Some(PATIENCE)).unwrap();
                let (length, from) = socket.recv_from(&mut buffer).unwrap();
                (buffer[..length].to_vec(), from)
            };
            let (request, from) = receive(&login);
            std::thread::sleep(2 * REPEAT);
            login.set_nonblocking(true).unwrap();
            assert!(
                login.recv_from(&mut [0; 2048]).is_err(),
                "it was sent again"
            );
            login.set_nonblocking(false).unwrap();
            login.send_to(&connect_request(77), from).unwrap();
            let lost = receive(&world);
            let (response, from) = receive(&world);
            assert_eq!((&response, from), (&lost.0, lost.1));
            assert_eq!(
                response,
                build_packet(PacketHeaderFlags::CONNECT_RESPONSE, 0, &77u64.to_le_bytes())
            );
            world.send_to(&last, from).unwrap();
            if welcome {
                let mut buffer = [0; 2048];
                let (length, _) = login.recv_from(&mut buffer).unwrap();
                let goodbye = build_packet(PacketHeaderFlags::DISCONNECT, 5, &[]);
                assert_eq!(buffer[..length], goodbye);
            }
            request
        });
        let result = ask("127.0.0.1", port, "me", "ticket");
        assert_eq!(
            server.join().unwrap(),
            login_request("me", "ticket").unwrap()
        );
        result
    }

    #[test]
    fn servers_let_us_in_or_say_why_not() {
        ask_server(message(S2CMessage::DDDInterrogationMessage, &[0; 16])).unwrap();

        let mut why = Cursor::new(Vec::new());
        write_string(&mut why, " because the name is taken").unwrap();
        let refused = message(S2CMessage::LoginAccountBooted, &why.into_inner());
        let error = ask_server(refused).unwrap_err().to_string();
        assert_eq!(error, "The server refused because the name is taken");
    }

    #[test]
    fn servers_can_be_down() {
        let (_login, _world, port) = server();
        let error = ask_for("127.0.0.1", port, "me", "x", Duration::from_millis(10));
        assert!(error.unwrap_err().to_string().contains("didn't answer"));
    }

    /// As the retail client's, see gromnie's docs/server/experiments.md.
    #[test]
    fn the_login_has_the_account_and_the_ticket() {
        let ticket = "t".repeat(200);
        let request = login_request("me", &ticket).unwrap();
        let mut start = Cursor::new(&request[..]);
        let header = PacketHeader::read(&mut start).unwrap();
        assert_eq!(header.flags, PacketHeaderFlags::LOGIN_REQUEST);
        assert_eq!(usize::from(header.size), request.len() - 20);
        assert_eq!(read_string(&mut start).unwrap(), "1802");
        let numbers = [(); 4].map(|()| read_u32(&mut start).unwrap());
        assert_eq!(numbers, [0, NetAuthType::GlsTicket as u32, 0, 0]);
        assert_eq!(read_string(&mut start).unwrap(), "me");
        assert_eq!(read_string(&mut start).unwrap(), "");
        assert_eq!(read_string32l(&mut start, false).unwrap(), ticket);
    }
}
