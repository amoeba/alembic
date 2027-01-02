//! Who the player is, as proven to a website, and which accounts are theirs.
//!
//! The website gave us a session when they signed in, and gives us a login ticket for it whenever
//! they create an account or play on it. Whose an account is, is up to its server. We only
//! remember them for the player.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use libalembic::command_line::{Login, arguments_for};
use libalembic::settings::{get_state_dir, write_private};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use url::Url;

mod create;
pub mod pds;
pub mod sign_in;

/// Everything we remember. It's not in the settings, as people share those, and the session is as
/// good as a password.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Identity {
    pub signed_in: Option<SignedIn>,
    #[serde(default)]
    accounts: Vec<Account>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SignedIn {
    pub site: Url,
    pub session: String,
    pub did: String,
    /// What they're called, if they signed in with that. It can change, unlike the DID.
    pub handle: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Account {
    did: String,
    /// What the website calls it, such as its address.
    pub server: String,
    pub account: String,
    /// Where that was when we last heard.
    at: Option<Server>,
}

impl Account {
    /// Where its server is, as far as we know.
    pub fn place(&self) -> Server {
        self.at.clone().unwrap_or_else(|| Server {
            name: self.server.clone(),
            host: self.server.clone(),
            port: 9000,
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct Given {
    pub ticket: String,
    pub server: Server,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Server {
    pub name: String,
    pub host: String,
    pub port: u16,
}

#[derive(Serialize)]
struct Wanted<'a> {
    server: &'a str,
    account: &'a str,
    create: bool,
}

#[derive(Deserialize)]
struct Refusal {
    error: String,
}

fn path() -> Result<PathBuf> {
    Ok(get_state_dir()?.join("identity.json"))
}

impl Identity {
    pub fn load() -> Result<Self> {
        Self::load_from(&path()?)
    }

    fn load_from(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            text => text,
        };
        let what = || format!("Couldn't read {}", path.display());
        serde_json::from_str(&text.with_context(what)?).with_context(what)
    }

    /// Change what's saved. Others may be changing it too, so don't load it long before.
    pub fn change<T>(change: impl FnOnce(&mut Self) -> T) -> Result<T> {
        Self::change_in(&path()?, change)
    }

    fn change_in<T>(path: &Path, change: impl FnOnce(&mut Self) -> T) -> Result<T> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        // Saving replaces the file itself, so that can't be what's locked.
        let lock = File::create(path.with_extension("lock"))?;
        lock.lock()?;
        let mut identity = Self::load_from(path)?;
        let result = change(&mut identity);
        write_private(path, &serde_json::to_string_pretty(&identity)?)?;
        Ok(result)
    }

    pub fn signed_in(&self) -> Result<&SignedIn> {
        let signed_in = self.signed_in.as_ref();
        Ok(signed_in.ok_or(SignedOut(None))?)
    }

    /// Remember an account, and where its server is now.
    pub fn add(&mut self, did: &str, server: &str, account: &str, at: &Server) {
        for known in self.accounts.iter_mut().filter(|it| it.server == server) {
            known.at = Some(at.clone());
        }
        let account = Account {
            did: did.into(),
            server: server.into(),
            account: account.into(),
            at: Some(at.clone()),
        };
        if !self.accounts.contains(&account) {
            self.accounts.push(account);
        }
    }

    /// Whether someone who signed in here created this account. It may not be who's signed in now.
    pub fn knows(&self, server: &str, account: &str) -> bool {
        self.owners(server, account).next().is_some()
    }

    fn owners(&self, server: &str, account: &str) -> impl Iterator<Item = &str> {
        let accounts = self.accounts.iter();
        let same = accounts.filter(move |it| it.server == server && it.account == account);
        same.map(|it| &*it.did)
    }

    /// Whoever is signed in, if this account is theirs.
    pub fn signed_in_for(&self, server: &str, account: &str) -> Result<&SignedIn> {
        let signed_in = self.signed_in()?;
        ensure!(
            self.owners(server, account).any(|did| did == signed_in.did),
            "You're signed in as {}, but another identity created {account}. Sign in with that one",
            signed_in.name()
        );
        Ok(signed_in)
    }

    /// The accounts of whoever is signed in.
    pub fn accounts(&self) -> impl Iterator<Item = &Account> {
        let did = self.signed_in.as_ref().map(|it| &it.did);
        self.accounts.iter().filter(move |it| Some(&it.did) == did)
    }

    /// Add accounts from a PDS recovery.
    ///
    /// The recovery only adds what we don't have: the servers these accounts
    /// were tied to, the account name, and the DID they belong to. We do not
    /// have the server's current address, so `at` stays `None` until the
    /// first play finds it.
    pub fn recover(&mut self, did: &str, server: &str, account: &str) -> bool {
        let account = Account {
            did: did.into(),
            server: server.into(),
            account: account.into(),
            at: None,
        };
        if self.accounts.contains(&account) {
            return false;
        }
        self.accounts.push(account);
        true
    }
}

impl SignedIn {
    pub fn name(&self) -> &str {
        self.handle.as_deref().unwrap_or(&self.did)
    }

    /// Get a login ticket, which works once and only for a short time.
    fn ticket(&self, server: &str, account: &str, create: bool) -> Result<Given> {
        let wanted = Wanted {
            server,
            account,
            create,
        };
        let answer = ureq::post(self.site.join("/ticket")?.as_str())
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", self.session))
            .content_type("application/json")
            .send(serde_json::to_string(&wanted)?);
        let mut answer = answer.with_context(|| format!("Couldn't reach {}", self.site))?;
        let status = answer.status();
        if status == 401 {
            return Err(SignedOut(Some(self.site.clone())).into());
        }
        if !status.is_success() {
            let why = read::<Refusal>(&mut answer).map_or(status.to_string(), |it| it.error);
            bail!("{} didn't give us a login ticket: {why}", self.site);
        }
        read(&mut answer).with_context(|| format!("Couldn't understand {}", self.site))
    }

    /// End the session, so that nobody can use it anymore.
    pub fn end(&self) -> Result<()> {
        let answer = ureq::delete(self.site.join("/session")?.as_str())
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", self.session))
            .call()?;
        let status = answer.status();
        // It may have ended already.
        ensure!(status.is_success() || status == 401, "{status}");
        Ok(())
    }
}

pub const TIMEOUT: Duration = Duration::from_secs(20);

fn read<T: DeserializeOwned>(answer: &mut ureq::http::Response<ureq::Body>) -> Result<T> {
    Ok(answer.body_mut().read_json()?)
}

/// Nobody is signed in, or the website ended the session.
#[derive(Debug)]
pub struct SignedOut(Option<Url>);

impl std::error::Error for SignedOut {}

impl std::fmt::Display for SignedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(site) => write!(f, "{site} signed you out. Sign in again"),
            None => write!(f, "You aren't signed in"),
        }
    }
}

/// Get a ticket, or forget the session if it's over.
fn ticket(signed_in: &SignedIn, server: &str, account: &str, create: bool) -> Result<Given> {
    let given = signed_in.ticket(server, account, create);
    if given.as_ref().is_err_and(|error| error.is::<SignedOut>()) {
        // Unless they've signed in again since
        let same = |it: &mut SignedIn| it.session == signed_in.session;
        Identity::change(|identity| identity.signed_in.take_if(same))?;
    }
    given
}

/// Create an account on a server, or add it if it's theirs already. Returns the server.
pub fn create_account(server: &str, account: &str) -> Result<Server> {
    // Or else nobody could play on it.
    arguments_for("host", "9000", account, Login::Ticket("ticket"))?;
    let identity = Identity::load()?;
    let signed_in = identity.signed_in()?;
    let given = ticket(signed_in, server, account, true)?;
    let place = given.server;
    create::ask(&place.host, place.port, account, &given.ticket)?;
    Identity::change(|identity| identity.add(&signed_in.did, server, account, &place))?;
    Ok(place)
}

/// Get a login ticket to play on an account.
pub fn ticket_to_play(server: &str, account: &str) -> Result<Given> {
    let identity = Identity::load()?;
    let signed_in = identity.signed_in_for(server, account)?;
    let given = ticket(signed_in, server, account, false)?;
    // It may have moved.
    Identity::change(|identity| identity.add(&signed_in.did, server, account, &given.server))?;
    Ok(given)
}

/// Returns whether anybody was signed in, and why the website doesn't know if it doesn't.
pub fn sign_out() -> Result<Option<Result<()>>> {
    // Forget it first, as that has to work without the website too.
    let signed_in = Identity::change(|identity| identity.signed_in.take())?;
    Ok(signed_in.map(|signed_in| {
        signed_in.end().with_context(|| {
            format!(
                "Couldn't tell {}. If someone copied your login, it keeps working there until 90 days after they last use it",
                signed_in.site
            )
        })
    }))
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    fn bob(site: &str) -> SignedIn {
        SignedIn {
            site: Url::parse(site).unwrap(),
            session: "secret".into(),
            did: "did:web:bob".into(),
            handle: None,
        }
    }

    #[test]
    fn accounts_belong_to_whoever_created_them() {
        let mut identity = Identity {
            signed_in: Some(bob("https://ac.example.org")),
            ..Default::default()
        };
        let place = |host: &str| Server {
            name: "A server".into(),
            host: host.into(),
            port: 9000,
        };
        for (server, account) in [("one", "a"), ("two", "x"), ("one", "b"), ("one", "a")] {
            identity.add("did:web:bob", server, account, &place("old"));
        }
        // It moved.
        identity.add("did:web:bob", "one", "a", &place("new"));
        let list = |identity: &Identity| -> Vec<String> {
            let accounts = identity.accounts();
            let show = |it: &Account| format!("{} {} {}", it.server, it.account, it.place().host);
            accounts.map(show).collect()
        };
        let expected = ["one a new", "two x old", "one b new"];
        assert_eq!(list(&identity), expected);
        assert!(identity.knows("two", "x") && !identity.knows("two", "a"));

        let dir = std::env::temp_dir().join(format!("alembic-identity-{}", std::process::id()));
        let path = dir.join("identity.json");
        assert_eq!(Identity::load_from(&path).unwrap(), Identity::default());
        Identity::change_in(&path, |it| it.signed_in = identity.signed_in.clone()).unwrap();
        // As several programs at once
        std::thread::scope(|scope| {
            for account in &identity.accounts {
                let add = |it: &mut Identity| {
                    it.add(
                        &account.did,
                        &account.server,
                        &account.account,
                        &account.place(),
                    )
                };
                let path = &path;
                scope.spawn(move || Identity::change_in(path, add).unwrap());
            }
        });
        let saved = Identity::load_from(&path).unwrap();
        assert_eq!(saved.signed_in, identity.signed_in);
        assert_eq!(saved.accounts.len(), 3);
        assert!(
            identity
                .accounts
                .iter()
                .all(|it| saved.accounts.contains(it))
        );
        std::fs::remove_dir_all(dir).unwrap();

        // They're still there when bob is back.
        identity.signed_in = None;
        assert!(list(&identity).is_empty() && identity.knows("one", "a"));
        let mut ann = bob("https://ac.example.org");
        ann.did = "did:web:ann".into();
        identity.signed_in = Some(ann);
        assert!(list(&identity).is_empty());
        let error = identity.signed_in_for("one", "a").unwrap_err().to_string();
        assert!(error.contains("another identity"), "{error}");
        identity.signed_in = Some(bob("https://ac.example.org"));
        assert_eq!(list(&identity), expected);
        assert!(identity.signed_in_for("one", "a").is_ok());
    }

    #[test]
    fn accounts_need_names_that_the_game_can_take() {
        for name in ["", "a\"b", "żółw"] {
            let error = create_account("server", name).unwrap_err().to_string();
            assert!(error.contains("account name"), "{error}");
        }
    }

    #[test]
    fn recovered_accounts_are_added_once() {
        let mut identity = Identity::default();
        assert!(identity.recover("did:plc:x", "server.example.org", "me"));
        assert!(!identity.recover("did:plc:x", "server.example.org", "me"));
        assert!(identity.recover("did:plc:x", "server.example.org", "other"));
        assert_eq!(identity.accounts.len(), 2);
        let account = &identity.accounts[0];
        assert_eq!(account.place().host, "server.example.org");
        assert!(account.at.is_none());
    }

    #[test]
    fn sessions_can_have_ended_already() {
        for (status, ended) in [
            ("204 No Content", true),
            ("401 Unauthorized", true),
            ("500 Oh No", false),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let site = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let length = stream.read(&mut [0; 4096]).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                length
            });
            let end = bob(&format!("http://127.0.0.1:{port}")).end();
            assert_eq!(end.is_ok(), ended, "{status}");
            site.join().unwrap();
        }
    }

    #[test]
    fn a_session_gets_tickets() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let site = std::thread::spawn(move || {
            [
                (
                    "200 OK",
                    r#"{"ticket": "abc", "server": {"id": "a", "name": "A", "host": "a.example.org", "port": 9000}}"#,
                ),
                ("404 Not Found", r#"{"error": "no such server"}"#),
                ("401 Unauthorized", r#"{"error": "sign in again"}"#),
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
        let bob = bob(&format!("http://127.0.0.1:{port}"));
        let given = bob.ticket("a", "me", true).unwrap();
        assert_eq!(given.ticket, "abc");
        assert_eq!(
            (&*given.server.host, given.server.port),
            ("a.example.org", 9000)
        );
        let error = bob.ticket("b", "me", false).unwrap_err().to_string();
        assert!(error.contains("no such server"), "{error}");
        let error = bob.ticket("a", "me", false).unwrap_err().to_string();
        assert!(error.contains("Sign in again"), "{error}");

        let [request, ..] = site.join().unwrap();
        assert!(request.starts_with("POST /ticket "), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("\r\nauthorization: bearer secret\r\n")
        );
        assert!(request.ends_with(r#"{"server":"a","account":"me","create":true}"#));
    }
}
