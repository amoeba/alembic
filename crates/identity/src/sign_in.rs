//! Signs the player in on a website, so that they need no password for servers that trust it.
//!
//! The website signs them in and sends the browser back to us with a code. We trade that and
//! a secret of ours for a session. So the code alone is useless. A browser on another
//! computer shows the code instead, and the player types it here.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Identity, SignedIn, TIMEOUT};

/// How long someone can take to sign in.
const PATIENCE: Duration = Duration::from_secs(10 * 60);
/// How long a browser can take to send its request. Some open connections that they don't use.
const REQUEST_TIME: Duration = Duration::from_secs(2);

pub const DEFAULT_SITE: &str = "https://zefir.treestats.net";

/// What the website gives us.
#[derive(Debug, Deserialize)]
struct Session {
    session: String,
    did: String,
    handle: Option<String>,
}

#[derive(Serialize)]
struct Trade<'a> {
    code: &'a str,
    secret: &'a str,
}

/// Someone who's about to sign in with their browser.
pub struct SignIn {
    site: Url,
    listener: TcpListener,
    secret: String,
}

impl SignIn {
    pub fn begin(site: &str) -> Result<Self> {
        // Find out if that's broken before the player signs in.
        Identity::load()?;
        Ok(Self {
            site: parse_site(site)?,
            listener: TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("Couldn't listen")?,
            secret: Base64UrlUnpadded::encode_string(&rand::random::<[u8; 32]>()),
        })
    }

    /// The address to open. If it's `elsewhere`, on another computer, the website shows a code.
    pub fn page(&self, elsewhere: bool) -> Result<Url> {
        let port = self.listener.local_addr()?.port();
        page(&self.site, port, &self.secret, elsewhere)
    }

    pub fn open_browser(&self) -> Result<()> {
        webbrowser::open(self.page(false)?.as_str()).context("Couldn't open your browser")
    }

    /// Wait until they're signed in, and remember that. `typed` has the codes that they type,
    /// and `wrong` hears if one is. Stops if it's `cancelled`.
    pub fn finish(
        self,
        typed: &Receiver<String>,
        wrong: impl Fn(),
        cancelled: &AtomicBool,
    ) -> Result<SignedIn> {
        let session = loop {
            let code = wait_for_code(&self.listener, typed, cancelled, PATIENCE)?;
            if let Some(session) = trade(&self.site, &code, &self.secret)? {
                break session;
            }
            wrong();
        };
        let new = SignedIn {
            site: self.site,
            session: session.session,
            did: session.did,
            handle: session.handle,
        };
        if cancelled.load(Ordering::Relaxed) {
            let _ = new.end();
            bail!("Cancelled");
        }
        let old = Identity::change(|identity| identity.signed_in.replace(new.clone()))?;
        if let Some(old) = old {
            // It ends by itself if this doesn't work.
            let _ = old.end();
        }
        Ok(new)
    }
}

/// Sessions and tickets would be readable on the way without HTTPS.
fn parse_site(site: &str) -> Result<Url> {
    let site = Url::parse(site).context("That's no address. It starts with https://")?;
    let is_here = matches!(site.host_str(), Some("localhost" | "127.0.0.1"));
    ensure!(
        site.scheme() == "https" || site.scheme() == "http" && is_here,
        "The website's address has to start with https://"
    );
    Ok(site)
}

/// `elsewhere` says that the browser can't get back to us.
fn page(site: &Url, port: u16, secret: &str, elsewhere: bool) -> Result<Url> {
    let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(secret));
    let mut page = site.join("/sign-in")?;
    let mut query = page.query_pairs_mut();
    query
        .append_pair("port", &port.to_string())
        .append_pair("challenge", &challenge);
    if elsewhere {
        query.append_pair("elsewhere", "true");
    }
    drop(query);
    Ok(page)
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
    cancelled: &AtomicBool,
    patience: Duration,
) -> Result<String> {
    listener.set_nonblocking(true)?;
    let end = Instant::now() + patience;
    while Instant::now() < end {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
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
        Some(Answer::Code(_)) => ("200 OK", "You're signed in. Go back to Alembic."),
        Some(Answer::Error(_)) => ("200 OK", "You weren't signed in. Start again in Alembic."),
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
fn trade(site: &Url, code: &str, secret: &str) -> Result<Option<Session>> {
    let mut answer = ureq::post(site.join("/session")?.as_str())
        .config()
        .timeout_global(Some(TIMEOUT))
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
        "{site} didn't sign us in ({status}). Try again"
    );
    let session = answer.body_mut().read_json();
    session
        .map(Some)
        .with_context(|| format!("Couldn't understand {site}"))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    static GO_ON: AtomicBool = AtomicBool::new(false);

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
        let code = wait_for_code(&listener, &nobody(), &GO_ON, Duration::from_secs(20)).unwrap();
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
            let code = wait_for_code(&listener, &codes, &GO_ON, Duration::from_secs(20)).unwrap();
            assert_eq!(code, expected);
        }
    }

    #[test]
    fn it_says_if_nobody_signed_in() {
        let (listener, port) = listen();
        let browser = std::thread::spawn(move || get(port, "/?error=refused"));
        let error =
            wait_for_code(&listener, &nobody(), &GO_ON, Duration::from_secs(20)).unwrap_err();
        assert!(error.to_string().contains("refused"));
        browser.join().unwrap();
        assert!(wait_for_code(&listener, &nobody(), &GO_ON, Duration::ZERO).is_err());
        let cancelled = AtomicBool::new(true);
        let end = wait_for_code(&listener, &nobody(), &cancelled, Duration::from_secs(20));
        assert_eq!(end.unwrap_err().to_string(), "Cancelled");
    }

    #[test]
    fn a_code_and_the_secret_get_a_session() {
        let (listener, port) = listen();
        let site = parse_site(&format!("http://127.0.0.1:{port}")).unwrap();
        let service = std::thread::spawn(move || {
            [
                (
                    "200 OK",
r#"{"session": "abc", "did": "did:web:bob", "handle": null}"#,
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
        let session = trade(&site, "code", "secret").unwrap().unwrap();
        assert_eq!((&*session.session, &*session.did), ("abc", "did:web:bob"));
        // They can type another.
        assert!(trade(&site, "code", "secret").unwrap().is_none());
        let [request, _] = service.join().unwrap();
        assert!(request.starts_with("POST /session "), "{request}");
        assert!(request.ends_with(r#"{"code":"code","secret":"secret"}"#));
    }

    #[test]
    fn the_page_does_not_have_the_secret() {
        let site = parse_site("https://ac.example.org").unwrap();
        // What `printf secret | shasum -a 256` returns, as base64url
        let expected = "https://ac.example.org/sign-in?port=5555&challenge=K7gNU3sdo-OL0wNhqoVWhr3g6s1xYv72ol_pe_Unols";
        assert_eq!(
            page(&site, 5555, "secret", false).unwrap().as_str(),
            expected
        );
        let elsewhere = page(&site, 5555, "secret", true).unwrap();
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
