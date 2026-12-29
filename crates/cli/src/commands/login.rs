//! Launches a client for whoever signs in on a website, without a password.
//!
//! The website signs them in and sends the browser back to us with a code. We trade that and
//! a secret of ours for a login ticket. So the code alone is useless. A browser on another
//! computer shows the code instead, and the player types it here.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::mpsc::{Receiver, channel},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use base64ct::{Base64UrlUnpadded, Encoding};
use clap::Args;
use libalembic::{
    command_line::Login,
    cork::find_cork,
    launcher::Launch,
    settings::{ServerInfo, SettingsManager},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// How long someone can take to sign in.
const PATIENCE: Duration = Duration::from_secs(10 * 60);
/// How long a browser can take to send its request. Some open connections that they don't use.
const REQUEST_TIME: Duration = Duration::from_secs(2);

#[derive(Args)]
pub struct LoginArgs {
    /// The server to play on, such as server.treestats.net. The website lists them
    pub server: String,

    /// The account to play on, instead of the one named after your handle. If there's none with
    /// this name, the server may make one
    #[arg(long, allow_hyphen_values = true)]
    pub account: Option<String>,

    /// The website to sign in at
    #[arg(long, default_value = "https://ac.treestats.net")]
    pub site: String,

    /// Only print the address to open, such as on another computer. The website shows a code to
    /// type here then
    #[arg(long)]
    no_browser: bool,
}

/// What the website gives us.
#[derive(Debug, Deserialize)]
struct Traded {
    ticket: String,
    account: String,
    server: Server,
}

#[derive(Debug, Deserialize)]
struct Server {
    name: String,
    host: String,
    port: u16,
}

#[derive(Serialize)]
struct Trade<'a> {
    code: &'a str,
    secret: &'a str,
}

pub fn login(args: LoginArgs) -> Result<()> {
    // Find out what's missing before the player signs in.
    let cork = find_cork()?;
    let client = SettingsManager::get(|s| s.get_selected_client().cloned())
        .context("No client selected. Use 'alembic config client select <index>'")?;
    let dll = SettingsManager::get(|s| {
        let index = s.selected_client?;
        s.get_client_selected_dll(index).cloned()
    });
    let site = parse_site(&args.site)?;
    let launch = Launch {
        cork: &cork,
        client: &client,
        // The website knows where the server is, and the rest is made up until then too.
        server: &ServerInfo {
            name: args.server.clone(),
            hostname: "localhost".into(),
            port: "9000".into(),
        },
        account: args.account.as_deref().unwrap_or("account"),
        login: Login::Ticket("ticket"),
        dll: dll.as_ref(),
    };
    launch.check()?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("Couldn't listen")?;
    let secret = Base64UrlUnpadded::encode_string(&rand::random::<[u8; 32]>());
    let page = page(
        &site,
        &args.server,
        args.account.as_deref(),
        listener.local_addr()?.port(),
        &secret,
        args.no_browser,
    )?;
    if args.no_browser {
        println!("Sign in at this address, on any computer:\n{page}\n");
        println!("Then type the code that it shows here, and press Return:");
    } else {
        // If this fails, the address is there anyway.
        let _ = webbrowser::open(page.as_str());
        println!("Sign in in your browser. If it didn't open, go to:\n{page}\n");
        println!("On another computer, tick the box there. Then type the code that it shows here:");
    }

    let typed = read_lines();
    let traded = loop {
        let code = wait_for_code(&listener, &typed, PATIENCE)?;
        if let Some(traded) = trade(&site, &code, &secret)? {
            break traded;
        }
        println!("That code is wrong or too old. Type it again, or open the address again:");
    };
    let server = traded.server;
    println!(
        "Launching the client for {} on {}",
        traded.account, server.name
    );
    let launched = Launch {
        server: &ServerInfo {
            name: server.name,
            hostname: server.host,
            port: server.port.to_string(),
        },
        account: &traded.account,
        login: Login::Ticket(&traded.ticket),
        ..launch
    }
    .start()?;
    for warning in launched.warnings {
        eprintln!("Warning: {warning}");
    }
    println!("Launched the client.");
    Ok(())
}

/// Tickets would be readable on the way without HTTPS.
fn parse_site(site: &str) -> Result<Url> {
    let site = Url::parse(site).context("That's no address. It starts with https://")?;
    let is_here = matches!(site.host_str(), Some("localhost" | "127.0.0.1"));
    ensure!(
        site.scheme() == "https" || site.scheme() == "http" && is_here,
        "The website's address has to start with https://"
    );
    Ok(site)
}

/// Without an account, the website names it after whoever signs in.
/// `elsewhere` says that the browser can't get back to us.
fn page(
    site: &Url,
    server: &str,
    account: Option<&str>,
    port: u16,
    secret: &str,
    elsewhere: bool,
) -> Result<Url> {
    let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(secret));
    let mut page = site.join("/sign-in")?;
    let mut query = page.query_pairs_mut();
    query.append_pair("server", server);
    if let Some(account) = account {
        query.append_pair("account", account);
    }
    query
        .append_pair("port", &port.to_string())
        .append_pair("challenge", &challenge);
    if elsewhere {
        query.append_pair("elsewhere", "true");
    }
    drop(query);
    Ok(page)
}

/// What the player types from now on, line by line.
fn read_lines() -> Receiver<String> {
    let (sender, lines) = channel();
    // This can't be interrupted, so it goes on until the program ends.
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// Players may also paste the address that the browser couldn't open.
fn typed_code(line: &str) -> Option<String> {
    let line = line.trim();
    let from_address = Url::parse(line).ok().and_then(|address| {
        let mut query = address.query_pairs();
        query.find_map(|(name, value)| (name == "code").then(|| value.into_owned()))
    });
    from_address.or_else(|| (!line.is_empty()).then(|| line.to_owned()))
}

/// Wait for the browser to come back, or for the player to type a code.
fn wait_for_code(
    listener: &TcpListener,
    typed: &Receiver<String>,
    patience: Duration,
) -> Result<String> {
    listener.set_nonblocking(true)?;
    let end = Instant::now() + patience;
    while Instant::now() < end {
        if let Some(code) = typed.try_iter().find_map(|line| typed_code(&line)) {
            return Ok(code);
        }
        let Ok((stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        // Something else that connects doesn't matter.
        if let Ok(Some(answer)) = answer(stream) {
            return match answer {
                Answer::Code(code) => Ok(code),
                Answer::Error(error) => bail!("You weren't signed in ({error:?}). Try again"),
            };
        }
    }
    bail!("Nobody signed in for {} minutes", patience.as_secs() / 60)
}

#[derive(Debug, PartialEq)]
enum Answer {
    Code(String),
    Error(String),
}

/// Returns nothing if it isn't the browser coming back, but asking for an icon, say.
fn answer(mut stream: TcpStream) -> Result<Option<Answer>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(REQUEST_TIME))?;
    stream.set_write_timeout(Some(REQUEST_TIME))?;
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    let end = Instant::now() + REQUEST_TIME;
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let length = stream.read(&mut buffer)?;
        ensure!(
            length > 0 && request.len() < 64 * 1024 && Instant::now() < end,
            "that's no request"
        );
        request.extend(&buffer[..length]);
    }
    let answer = parse(&String::from_utf8_lossy(&request));
    let (status, text) = match &answer {
        Some(Answer::Code(_)) => ("200 OK", "You're signed in. The game starts by itself."),
        Some(Answer::Error(_)) => ("200 OK", "You weren't signed in. Start again in alembic."),
        None => ("404 Not Found", "There's nothing here."),
    };
    // The browser may be gone already.
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    Ok(answer)
}

fn parse(request: &str) -> Option<Answer> {
    let path = request.strip_prefix("GET /?")?.split(' ').next()?;
    url::form_urlencoded::parse(path.as_bytes()).find_map(|(name, value)| match &*name {
        "code" => Some(Answer::Code(value.into())),
        "error" => Some(Answer::Error(value.into())),
        _ => None,
    })
}

/// Returns nothing if the code is wrong.
fn trade(site: &Url, code: &str, secret: &str) -> Result<Option<Traded>> {
    let mut answer = ureq::post(site.join("/ticket")?.as_str())
        .config()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .content_type("application/json")
        .send(serde_json::to_string(&Trade { code, secret })?)
        .with_context(|| format!("Couldn't reach {site}"))?;
    let status = answer.status();
    if status == 400 {
        return Ok(None);
    }
    ensure!(
        status.is_success(),
        "{site} didn't give us a login ticket ({status}). Try again"
    );
    let traded = answer.body_mut().read_json();
    traded
        .map(Some)
        .with_context(|| format!("Couldn't understand {site}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    fn get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn the_browser_comes_back_with_a_code() {
        let (listener, port) = listen();
        let browser = std::thread::spawn(move || {
            let idle = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            drop(idle);
            assert!(get(port, "/favicon.ico").starts_with("HTTP/1.1 404"));
            get(port, "/?code=a%2Bb")
        });
        let code = wait_for_code(&listener, &nobody(), Duration::from_secs(20)).unwrap();
        assert_eq!(code, "a+b");
        assert!(browser.join().unwrap().contains("signed in"));
    }

    /// Nobody types anything.
    fn nobody() -> Receiver<String> {
        channel().1
    }

    #[test]
    fn codes_can_be_typed() {
        let (listener, _) = listen();
        for (typed, expected) in [
            (" k7qm-4xwp\n", "k7qm-4xwp"),
            ("http://127.0.0.1:5555/?code=K7QM-4XWP", "K7QM-4XWP"),
        ] {
            let (keyboard, codes) = channel();
            // Pressing Return by itself does nothing.
            keyboard.send("\n".into()).unwrap();
            keyboard.send(typed.into()).unwrap();
            let code = wait_for_code(&listener, &codes, Duration::from_secs(20)).unwrap();
            assert_eq!(code, expected);
        }
    }

    #[test]
    fn it_says_if_nobody_signed_in() {
        let (listener, port) = listen();
        let browser = std::thread::spawn(move || get(port, "/?error=refused"));
        let error = wait_for_code(&listener, &nobody(), Duration::from_secs(20)).unwrap_err();
        assert!(error.to_string().contains("refused"));
        browser.join().unwrap();
        assert!(wait_for_code(&listener, &nobody(), Duration::ZERO).is_err());
    }

    #[test]
    fn a_code_and_the_secret_get_a_ticket() {
        let (listener, port) = listen();
        let site = parse_site(&format!("http://127.0.0.1:{port}")).unwrap();
        let service = std::thread::spawn(move || {
            [
                (
                    "200 OK",
                    r#"{"ticket": "abc", "account": "Bob", "server": {"id": "a", "name": "A", "host": "a.example.org", "port": 9000}}"#,
                ),
                ("400 Bad Request", r#"{"error": "no"}"#),
            ]
            .map(|(status, body)| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = String::new();
                let mut buffer = [0; 4096];
                while !request.ends_with('}') {
                    let length = stream.read(&mut buffer).unwrap();
                    request.push_str(std::str::from_utf8(&buffer[..length]).unwrap());
                }
                let length = body.len();
                write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
                request
            })
        });
        let traded = trade(&site, "code", "secret").unwrap().unwrap();
        assert_eq!((&*traded.ticket, &*traded.account), ("abc", "Bob"));
        assert_eq!(
            (&*traded.server.host, traded.server.port),
            ("a.example.org", 9000)
        );
        // They can type another.
        assert!(trade(&site, "code", "secret").unwrap().is_none());
        let [request, _] = service.join().unwrap();
        assert!(request.starts_with("POST /ticket "), "{request}");
        assert!(request.ends_with(r#"{"code":"code","secret":"secret"}"#));
    }

    #[test]
    fn the_page_does_not_have_the_secret() {
        let site = parse_site("https://ac.example.org").unwrap();
        let with = page(&site, "here", Some("a&b"), 5555, "secret", false).unwrap();
        // What `printf secret | shasum -a 256` returns, as base64url
        let expected = "https://ac.example.org/sign-in?server=here&account=a%26b&port=5555&challenge=K7gNU3sdo-OL0wNhqoVWhr3g6s1xYv72ol_pe_Unols";
        assert_eq!(with.as_str(), expected);
        let without = page(&site, "here", None, 5555, "secret", false).unwrap();
        assert_eq!(without.as_str(), expected.replace("&account=a%26b", ""));
        let elsewhere = page(&site, "here", Some("a&b"), 5555, "secret", true).unwrap();
        assert_eq!(elsewhere.as_str(), format!("{expected}&elsewhere=true"));
    }

    #[test]
    fn websites_need_https() {
        assert!(parse_site("https://ac.example.org").is_ok());
        assert!(parse_site("http://localhost:5000").is_ok());
        for wrong in ["http://ac.example.org", "ac.example.org", "file:///x"] {
            assert!(parse_site(wrong).is_err(), "{wrong}");
        }
    }
}
