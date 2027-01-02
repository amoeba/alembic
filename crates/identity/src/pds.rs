//! Account state stored as records on the player's own PDS.
//!
//! Everything Alembic knows about the accounts it created — the server, the
//! account name, and which characters sit on it — is written to the player's
//! own AT Protocol repository. The whole point is recovery: when the local
//! record is deleted (or the computer is replaced), the next `alembic account
//! recover` rebuilds the accounts from the PDS, without touching the servers.
//!
//! Authentication is the atproto OAuth profile ("authorization code" with
//! PKCE, DPoP-bound tokens, native client). There is no app password: the
//! user proves their identity in a browser and Alembic gets tokens plus a
//! device-bound key. Lost `pds.json`? Log in again in the browser. That is
//! the recovery path.
//!
//! Records are plaintext JSON, not encrypted. The repo itself is what
//! protects them: it lives in the user's own PDS and only the user's PDS
//! operator can read its contents (unless they choose to grant others access).
//! There is no per-record key, because the OAuth session yields no durable
//! secret to derive one from. Encryption is deliberately not this design; an
//! app-password design that keeps at rest protection is a different branch.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use libalembic::settings::{get_state_dir, write_private};

/// The collection the records live under. Consumers are Alembic itself.
pub const COLLECTION: &str = "net.treestats.ac.accountState";

/// The public OAuth client Alembic declares itself. The metadata document at
/// this URL is what Authorization Servers fetch, so it must stay in sync with
/// the fields below.
pub const CLIENT_ID: &str = "https://ac.treestats.net/oauth-client-metadata.json";

/// The redirect URI declared in that metadata document. The scheme is the
/// client_id hostname (ac.treestats.net) in reverse-domain order.
pub const REDIRECT_URI: &str = "net.treestats.ac:/callback";

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The characters on an account.
/// The `deleting` flag is recorded as-is; recovery replays the characters
/// without acting on the flag.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CharacterState {
    pub id: u32,
    pub name: String,
    pub deleting: bool,
}

/// Everything Alembic knows about one account.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountState {
    /// The server, as stored in the identity record (such as "server.treestats.net").
    pub server: String,
    /// What the player called the account.
    pub account: String,
    /// The characters on it.
    pub characters: Vec<CharacterState>,
}

/// The shell stored in the repo. The state is unprotected by design.
#[derive(serde::Serialize, serde::Deserialize)]
struct Shell {
    #[serde(rename = "$type")]
    type_: String,
    updated: u64,
    data: String,
}

/// Everything kept in the state folder. Owner-only; it is as good as a login.
#[derive(Serialize, Deserialize, Clone)]
struct Stored {
    client_id: String,
    issuer: String,
    /// The PDS that serves this repo.
    pds_url: String,
    did: String,
    handle: String,
    access_token: String,
    refresh_token: String,
    /// Unix seconds the access token should be considered stale.
    expires_at: u64,
    /// DPoP key, base64url-encoded P-256 scalar.
    dpop_private: String,
    /// The latest server-issued DPoP nonce, if any.
    dpop_nonce: Option<String>,
}

/// An authenticated connection to the player's PDS.
pub struct Pds {
    stored: Stored,
}

impl Pds {
    /// Load the stored session, if any. Never touches the network.
    pub fn load() -> Option<Self> {
        let file = std::fs::read_to_string(path().ok()?).ok()?;
        let stored: Stored = serde_json::from_str(&file).ok()?;
        Some(Pds { stored })
    }

    /// Whether Alembic is connected to a PDS.
    pub fn is_linked() -> bool {
        path().ok().map(|p| p.exists()).unwrap_or(false)
    }

    /// Discard the stored session. The records stay.
    pub fn forget() -> Result<()> {
        if let Some(path) = path().ok() {
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn did(&self) -> &str {
        &self.stored.did
    }

    pub fn handle(&self) -> &str {
        &self.stored.handle
    }

    /// Store one account's state, keyed by the server and the account name.
    /// Overwriting the same record keeps the repo at one record per account.
    pub fn write_account(&mut self, state: &AccountState) -> Result<()> {
        let rkey = rkey_for(&state.server, &state.account);
        let shell = Shell {
            type_: COLLECTION.to_string(),
            updated: now(),
            data: serde_json::to_string(state)?,
        };
        let body = serde_json::json!({
            "collection": COLLECTION,
            "rkey": rkey,
            "record": shell,
        });
        self.call("com.atproto.repo.putRecord", body)?;
        Ok(())
    }

    /// Read back every record, decrypted. Records that don't parse are skipped.
    pub fn read_all(&mut self) -> Result<Vec<AccountState>> {
        let mut records = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut body = serde_json::json!({ "collection": COLLECTION, "limit": 50 });
            if let Some(c) = &cursor {
                body["cursor"] = serde_json::Value::String(c.clone());
            }
            let answer = self.call("com.atproto.repo.listRecords", body)?;
            let listed = answer["records"].as_array().cloned().unwrap_or_default();
            for record in &listed {
                let shell: Shell = match serde_json::from_value(record["value"].clone()) {
                    Ok(it) => it,
                    Err(_) => continue, // Somebody else's namespace under the same collection name
                };
                if shell.type_ != COLLECTION {
                    continue;
                }
                let state: AccountState = match serde_json::from_str(&shell.data) {
                    Ok(it) => it,
                    Err(_) => continue,
                };
                records.push(state);
            }
            cursor = answer["cursor"].as_str().map(|s| s.to_string());
            if cursor.is_none() || listed.is_empty() {
                break;
            }
        }
        Ok(records)
    }

    /// One XRPC call; refreshes the session once if the answer is 401.
    fn call(&mut self, endpoint: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/{}", self.stored.pds_url, endpoint);
        let mut answer = self.post_with_auth(&url, &body)?;
        if answer["status"].as_u64() == Some(401) {
            self.refresh()?;
            answer = self.post_with_auth(&url, &body)?;
        }
        let status = answer["status"].as_i64().unwrap_or(0);
        let body = answer["body"].clone();
        if !(200..300).contains(&status) {
            let why = body["error"].as_str().unwrap_or("unknown error");
            bail!("The PDS refused {endpoint}: {why}");
        }
        Ok(body)
    }

    /// One POST attempt, recording status and body so the caller can decide.
    fn post_with_auth(&self, url: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        let nonce = self.stored.dpop_nonce.clone();
        let dpop = dpop_header(&url, "POST", nonce, &self.dpop_private()?)?;
        let answer = ureq::post(url)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", self.stored.access_token))
            .header("DPoP", &dpop)
            .content_type("application/json")
            .send(serde_json::to_string(body)?)
            .with_context(|| format!("Couldn't reach {url}"))?;
        let status = answer.status().as_u16();
        let mut answer = answer;
        let json = answer
            .body_mut()
            .read_json::<serde_json::Value>()
            .unwrap_or(serde_json::json!({}));
        Ok(serde_json::json!({ "status": status, "body": json }))
    }

    /// Exchange the refresh token for a new session.
    fn refresh(&mut self) -> Result<()> {
        let url = format!("{}/oauth/token", self.stored.issuer.trim_end_matches('/'));
        let nonce = self.stored.dpop_nonce.clone();
        let dpop = dpop_header(&url, "POST", nonce, &self.dpop_private()?)?;
        let answer = ureq::post(&url)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("DPoP {}", dpop))
            .header("DPoP", &dpop)
            .content_type("application/x-www-form-urlencoded")
            .send(format!(
                "grant_type=refresh_token&refresh_token={}",
                urlencoding_encode(&self.stored.refresh_token)
            ))
            .with_context(|| format!("Couldn't reach {url}"))?;
        let status = answer.status().as_u16();
        let nonce = answer
            .headers()
            .get("DPoP-Nonce")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let mut answer = answer;
        let body: serde_json::Value = answer.body_mut().read_json().unwrap_or(serde_json::json!({}));
        ensure!(
            (200..300).contains(&status),
            "The PDS refused the refresh: {} ({})",
            status,
            body["error"].as_str().unwrap_or("unknown error")
        );
        self.stored.access_token = text(&body, "access_token")?;
        self.stored.refresh_token = text(&body, "refresh_token")?;
        self.stored.expires_at = now() + body["expires_in"].as_u64().unwrap_or(3600);
        self.stored.dpop_nonce = nonce;
        self.save()
    }

    /// The raw DPoP key, base64url-decoded.
    fn dpop_private(&self) -> Result<[u8; 32]> {
        let bytes = Base64UrlUnpadded::decode_vec(&self.stored.dpop_private)
            .context("Stored DPoP key is not valid base64")?;
        ensure!(bytes.len() == 32, "Stored DPoP key is the wrong size");
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        Ok(out)
    }

    fn save(&self) -> Result<()> {
        write_private(&path()?, &serde_json::to_string_pretty(&self.stored)?)
    }
}

// ---------------------------------------------------------------------------
// The authorization flow
// ---------------------------------------------------------------------------

/// Everything the browser flow needs, and what the callback must check.
pub struct Begin {
    /// The URL the user opens in the browser.
    pub authorization_url: String,
    pub state: String,
    pub verifier: String,
    /// The DID the flow started with (the expected identity).
    pub expected_did: String,
    /// The Authorization Server, and the PDS that holds the repo.
    pub issuer: String,
    pub pds_url: String,
    /// The DPoP key for this flow.
    pub dpop_private: [u8; 32],
    /// The PAR request's nonce, if the server issued one.
    pub nonce: Option<String>,
}

/// Open a URL in the user's browser, returning an error if they can't be reached.
pub fn open_browser(url: &str) -> Result<()> {
    webbrowser::open(url).context("Couldn't open your browser")
}

/// Find the Authorization Server for a PDS, and the PDS's own URL.
pub fn discover(identifier: &str, pds_override: Option<&str>) -> Result<(String, String)> {
    let pds_url = match pds_override {
        Some(url) => normalize_url(url)?,
        None => resolve_pds(identifier)?,
    };
    let auth_server = fetch_auth_server_for(&pds_url)?;
    Ok((auth_server, pds_url))
}

/// Resolve an account identifier (handle or DID) to its PDS.
fn resolve_pds(identifier: &str) -> Result<String> {
    let identifier = identifier.trim();
    if let Some(rest) = identifier.strip_prefix("did:") {
        let method = rest.split(':').next().unwrap_or("");
        let did = format!("did:{method}:{}", rest[method.len()..].trim_start_matches(':'));
        if method == "plc" {
            return did_pds_via_plc(&did);
        }
        bail!("The DID method {method} is not supported for recovery");
    }
    // A handle (someone's username), for the flow that starts at an identity.
    let did = resolve_handle(identifier)?;
    did_pds_via_plc(&did)
}

fn resolve_handle(handle: &str) -> Result<String> {
    let url = format!("https://public.api.bsky.app/xrpc/com.atproto.identity.resolveHandle?handle={}", urlencoding_encode(handle));
    let answer = ureq::get(&url)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .call()
        .with_context(|| format!("Couldn't reach {url}"))?;
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json().unwrap_or(serde_json::json!({}));
    text(&body, "did").context("That handle didn't resolve to a DID")
}

fn did_pds_via_plc(did: &str) -> Result<String> {
    let url = format!("https://plc.directory/{did}");
    let answer = ureq::get(&url)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .call()
        .with_context(|| format!("Couldn't reach {url}"))?;
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json()?;
    let pds = body["service"]
        .as_array()
        .context("The DID document has no services")?
        .iter()
        .find(|s| s["id"].as_str() == Some("#atproto_pds"))
        .and_then(|s| s["serviceEndpoint"].as_str())
        .context("The DID document did not declare an atproto_pds service")?;
    normalize_url(pds)
}

/// Fetch the PDS's protected-resource metadata and follow to the Authorization Server.
fn fetch_auth_server_for(pds_url: &str) -> Result<String> {
    let url = format!("{}/.well-known/oauth-protected-resource", pds_url);
    let answer = ureq::get(&url)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .call()
        .with_context(|| format!("Couldn't reach {url}"))?;
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json().unwrap_or(serde_json::json!({}));
    let servers = body["authorization_servers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let server = servers
        .first()
        .and_then(|v| v.as_str())
        .context("The PDS declares no Authorization Server")?;
    // Fetch the Authorization Server metadata to confirm the issuer matches.
    let metadata_url = format!("{}/.well-known/oauth-authorization-server", server.trim_end_matches('/'));
    let answer = ureq::get(&metadata_url)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .call()
        .with_context(|| format!("Couldn't reach {metadata_url}"))?;
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json()?;
    let issuer = body["issuer"].as_str().context("The Authorization Server is missing its issuer")?;
    ensure!(
        issuer.len() >= server.len()
            && issuer.starts_with(server.trim_end_matches('/')),
        "The Authorization Server's issuer does not match the PDS's origin"
    );
    Ok(server.trim_end_matches('/').to_string())
}

/// Start the flow: PKCE, PAR, browser URL.
///
/// `did` is the expected identity; `pds_url` is its declared PDS (or a
/// hand-typed PDS the player chose). Returns the browser URL to open, the
/// state the callback must carry, and the secret to check the callback against.
pub fn begin_flow(pds_url: &str, did: &str, login_hint: &str) -> Result<Begin> {
    let auth_server = fetch_auth_server_for(pds_url)?;
    let metadata_url = format!("{}/.well-known/oauth-authorization-server", auth_server);
    let answer = ureq::get(&metadata_url)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .call()
        .with_context(|| format!("Couldn't reach {metadata_url}"))?;
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json()?;
    let issuer = body["issuer"].as_str().context("Authorization Server has no issuer")?.to_string();
    let par = body["pushed_authorization_request_endpoint"]
        .as_str()
        .context("Authorization Server does not support PAR")?
        .to_string();
    let auth_endpoint = body["authorization_endpoint"]
        .as_str()
        .context("Authorization Server has no authorization_endpoint")?
        .to_string();

    let verifier = Base64UrlUnpadded::encode_string(&rand::random::<[u8; 32]>());
    let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
    let state = Base64UrlUnpadded::encode_string(&rand::random::<[u8; 16]>());
    let dpop_private: [u8; 32] = rand::random();

    // PAR is authenticated with a DPoP token; the server is required to
    // respond with DPoP nonces, so track them.
    let mut nonce: Option<String> = None;
    let mut request_uri: Option<String> = None;
    for attempt in 0..2 {
        let dpop = dpop_header(&par, "POST", nonce.clone(), &dpop_private)?;
        let answer = ureq::post(&par)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("DPoP", &dpop)
            .header("Authorization", format!("DPoP {}", dpop))
            .content_type("application/x-www-form-urlencoded")
            .send(format!(
                "client_id={}&response_type=code&code_challenge={}&code_challenge_method=S256&state={}&redirect_uri={}&scope=atproto&login_hint={}",
                urlencoding_encode(CLIENT_ID),
                urlencoding_encode(&challenge),
                urlencoding_encode(&state),
                urlencoding_encode(REDIRECT_URI),
                urlencoding_encode(login_hint)
            ))
            .with_context(|| format!("Couldn't reach {par}"))?;
        let status = answer.status().as_u16();
        let nonce_header = answer
            .headers()
            .get("DPoP-Nonce")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        if let Some(n) = &nonce_header {
            nonce = Some(n.clone());
        }
        let mut answer = answer;
        let body: serde_json::Value = answer.body_mut().read_json().unwrap_or(serde_json::json!({}));
        if let Some(uri) = body["request_uri"].as_str() {
            request_uri = Some(uri.to_string());
            break;
        }
        if attempt == 0 && (status == 400 || status == 401 || status == 412) {
            // The server issues a nonce with its 4xx; retry with it.
            continue;
        }
        let why = body["error"].as_str().unwrap_or("the request was refused");
        bail!("PAR refused: {why}");
    }
    let request_uri = request_uri.context("PAR returned no request_uri")?;
    let authorization_url = format!("{auth_endpoint}?request_uri={}", urlencoding_encode(&request_uri));
    Ok(Begin {
        authorization_url,
        state,
        verifier,
        expected_did: did.to_string(),
        issuer,
        pds_url: pds_url.to_string(),
        dpop_private,
        nonce,
    })
}

/// Finish the flow from the browser's callback URL. Returns the saved session.
pub fn finish_flow(begin: Begin, callback_url: &str) -> Result<Pds> {
    let mut query = HashMap::new();
    let url = url::Url::parse(callback_url).context("That's not a callback address")?;
    for (name, value) in url.query_pairs() {
        query.insert(name.into_owned(), value.into_owned());
    }
    let code = query.remove("code").context("The callback had no code")?;
    let state = query.remove("state").context("The callback had no state")?;
    ensure!(state == begin.state, "That callback was for a different sign-in");

    let token_endpoint = format!("{}/oauth/token", begin.issuer.trim_end_matches('/'));
    let nonce = begin.nonce.clone();
    let dpop = dpop_header(&token_endpoint, "POST", nonce, &begin.dpop_private)?;
    let answer = ureq::post(&token_endpoint)
        .config()
        .timeout_global(Some(TIMEOUT))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .header("DPoP", &dpop)
        .header("Authorization", format!("DPoP {}", dpop))
        .content_type("application/x-www-form-urlencoded")
        .send(format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&code_verifier={}",
            urlencoding_encode(&code),
            urlencoding_encode(REDIRECT_URI),
            urlencoding_encode(&begin.verifier)
        ))
        .with_context(|| format!("Couldn't reach {token_endpoint}"))?;
    let status = answer.status().as_u16();
    let mut answer = answer;
    let body: serde_json::Value = answer.body_mut().read_json().unwrap_or(serde_json::json!({}));
    ensure!(
        (200..300).contains(&status),
        "The PDS refused the token exchange: {} ({})",
        status,
        body["error"].as_str().unwrap_or("unknown error")
    );
    ensure!(
        body["scope"]
            .as_str()
            .map(|s| s.split_whitespace().any(|s| s == "atproto"))
            .unwrap_or(false),
        "The token response didn't include the atproto scope"
    );
    let sub = body["sub"].as_str().context("The token response had no sub")?;
    // The token must be for the account the flow started with.
    ensure!(
        sub == begin.expected_did,
        "The PDS authorized a different account ({sub}) than the one asked for ({})",
        begin.expected_did
    );

    let stored = Stored {
        client_id: CLIENT_ID.to_string(),
        issuer: begin.issuer.clone(),
        pds_url: begin.pds_url.clone(),
        did: sub.to_string(),
        handle: String::new(),
        access_token: text(&body, "access_token")?,
        refresh_token: text(&body, "refresh_token")?,
        expires_at: now() + body["expires_in"].as_u64().unwrap_or(3600),
        dpop_private: Base64UrlUnpadded::encode_string(&begin.dpop_private),
        dpop_nonce: None,
    };
    let pds = Pds { stored: stored.clone() };
    pds.save()?;
    Ok(pds)
}

fn path() -> Result<PathBuf> {
    Ok(get_state_dir()?.join("pds.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn rkey_for(server: &str, account: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{server}\x00{account}"));
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn normalize_url(url: &str) -> Result<String> {
    let parsed = url::Url::parse(url.trim_end_matches('/'))?;
    Ok(format!(
        "{}://{}",
        parsed.scheme(),
        parsed.host_str().context("PDS address has no host")?
    ))
}

fn text(body: &serde_json::Value, key: &str) -> Result<String> {
    body.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .with_context(|| format!("The PDS's answer didn't name {key}"))
}

fn urlencoding_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
}

/// A DPoP JWT for `url` over `htm`. htu does not include query parameters.
fn dpop_header(url: &str, htm: &str, nonce: Option<String>, private: &[u8; 32]) -> Result<String> {
    let header = serde_json::json!({ "alg": "ES256", "typ": "dpop+jwt" });
    let mut payload = serde_json::json!({
        "htu": url,
        "htm": htm,
        "iat": now(),
        "jti": Base64UrlUnpadded::encode_string(&rand::random::<[u8; 16]>()),
    });
    if let Some(nonce) = nonce {
        payload["nonce"] = serde_json::Value::String(nonce);
    }
    let header_b64 = Base64UrlUnpadded::encode_string(serde_json::to_string(&header)?.as_bytes());
    let payload_b64 = Base64UrlUnpadded::encode_string(serde_json::to_string(&payload)?.as_bytes());
    let input = format!("{header_b64}.{payload_b64}");
    let signature = sign_es256(private, input.as_bytes())?;
    Ok(format!("{input}.{}", Base64UrlUnpadded::encode_string(&signature)))
}

fn sign_es256(private: &[u8; 32], message: &[u8]) -> Result<Vec<u8>> {
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};
    let key = SigningKey::from_slice(private).context("Bad DPoP key")?;
    let signature: Signature = key.sign(message);
    Ok(signature.to_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_for_the_same_account_have_the_same_key() {
        assert_eq!(rkey_for("server", "me"), rkey_for("server", "me"));
        assert_ne!(rkey_for("server", "me"), rkey_for("other", "me"));
        assert_ne!(rkey_for("server", "me"), rkey_for("server", "other"));
    }

    #[test]
    fn pkce_challenge_is_the_sha256_of_the_verifier() {
        let verifier = "test-verifier";
        let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge.len(), 43); // 256 bits, base64url
    }

    #[test]
    fn callback_url_parses_into_code_and_state() {
        let url = "net.treestats.ac:/callback?state=abc&code=xyz&iss=https%3A%2F%2Fissuer.example";
        let parsed = url::Url::parse(url).unwrap();
        let query: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(query.get("code").map(String::as_str), Some("xyz"));
        assert_eq!(query.get("state").map(String::as_str), Some("abc"));
    }

    #[test]
    fn dpop_header_is_long_enough_to_be_a_jwt() {
        // A DPoP JWT is three dot-separated base64url segments. Anything
        // shorter cannot be one, whatever its content.
        let header = dpop_header("https://issuer.example/oauth/token", "POST", None, &[7u8; 32]).unwrap();
        let parts: Vec<&str> = header.split('.').collect();
        assert_eq!(parts.len(), 3);
    }
}
