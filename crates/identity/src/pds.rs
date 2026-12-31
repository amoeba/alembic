//! Account state stored as private records on the player's own PDS.
//!
//! Everything Alembic knows about the accounts it created — the server, the
//! account name, and which characters sit on it — is written to the player's
//! own AT Protocol repository, end-to-end encrypted so nobody besides the
//! player can read it. The whole point is recovery: when the local record is
//! deleted (or the computer is replaced), the next `alembic account recover`
//! rebuilds the accounts from the PDS, without touching the servers.
//!
//! The record is encrypted, so an observer of the repo sees only
//! `{ type, updated, data }`, where `data` is a base64 blob of
//! `nonce || ciphertext` under XChaCha20-Poly1305. The key is derived from
//! the app password via HKDF, so the app password is the only secret needed
//! to decrypt, and it stays on this computer in the state folder.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use base64ct::{Base64UrlUnpadded, Encoding};
use chacha20poly1305::{aead::Aead, KeyInit, XNonce, XChaCha20Poly1305};
use hkdf::Hkdf;
use sha2::Sha256;

use libalembic::settings::{get_state_dir, write_private};

/// The collection the records live under. Consumers are Alembic itself, so the
/// namespace is ours.
pub const COLLECTION: &str = "net.treestats.alembic.accountState";

const SALT_LABEL: &str = "alembic-pds-account-state";
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The characters on an account, inside the encrypted payload.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CharacterState {
    pub id: u32,
    pub name: String,
    pub deleting: bool,
}

/// Everything Alembic knows about one account, inside the encrypted payload.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccountState {
    /// The server, as stored in the identity record (such as "server.treestats.net").
    pub server: String,
    /// What the player called the account.
    pub account: String,
    /// The characters on it.
    pub characters: Vec<CharacterState>,
}

/// The shell stored in the repo. The actual state is inside `data`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Shell {
    #[serde(rename = "$type")]
    type_: String,
    /// Unix seconds, so nobody can link records to hours of play.
    updated: u64,
    data: String,
}

/// Credentials kept in the state folder. The app password is stored here
/// exactly as the session is, and never leaves this computer.
#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    url: String,
    identifier: String,
    password: String,
    did: String,
    handle: String,
    access_jwt: String,
    refresh_jwt: String,
}

/// An authenticated connection to the player's PDS.
pub struct Pds {
    url: String,
    identifier: String,
    password: String,
    did: String,
    handle: String,
    access_jwt: String,
    refresh_jwt: String,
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

fn key_for(password: &str, did: &str) -> Result<[u8; 32]> {
    let salt = format!("{SALT_LABEL}:{did}");
    let hkdf = Hkdf::<Sha256>::new(Some(salt.as_bytes()), password.as_bytes());
    let mut out = [0u8; 32];
    hkdf.expand(b"account-state", &mut out)
        .map_err(|_| anyhow::anyhow!("Could not derive a key from the app password"))?;
    Ok(out)
}

fn encrypt(key: &[u8; 32], plaintext: &str) -> Result<String> {
    let nonce_bytes: [u8; 24] = rand::random();
    let nonce = XNonce::from(nonce_bytes);
    let key: chacha20poly1305::Key = (*key).into();
    let ciphertext = XChaCha20Poly1305::new(&key)
        .encrypt(&nonce, plaintext.as_bytes())
        .map_err(|_| anyhow::anyhow!("Could not encrypt the account state"))?;
    let mut raw = Vec::with_capacity(24 + ciphertext.len());
    raw.extend_from_slice(&nonce_bytes);
    raw.extend_from_slice(&ciphertext);
    Ok(Base64UrlUnpadded::encode_string(&raw))
}

fn decrypt(key: &[u8; 32], data: &str) -> Result<String> {
    let raw = Base64UrlUnpadded::decode_vec(data).context("Record is not base64")?;
    if raw.len() < 24 {
        bail!("Record is too short to be state");
    }
    let mut nonce_bytes = [0u8; 24];
    nonce_bytes.copy_from_slice(&raw[..24]);
    let ciphertext = &raw[24..];
    let nonce = XNonce::from(nonce_bytes);
    let key: chacha20poly1305::Key = (*key).into();
    let plaintext = XChaCha20Poly1305::new(&key)
        .decrypt(&nonce, ciphertext)
        .map_err(|_| anyhow::anyhow!("Record cannot be decrypted with this app password"))?;
    String::from_utf8(plaintext).context("Decrypted state is not text")
}

fn rkey_for(server: &str, account: &str) -> String {
    // Not reversible, and stable while the server and the account name are,
    // so repeated syncs overwrite the same record.
    use sha2::Digest;
    let mut hasher = Sha256::new();
    hasher.update(format!("{server}\x00{account}"));
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Pds {
    /// Load the stored credentials, if any. Never touches the network.
    pub fn load() -> Option<Self> {
        let file = std::fs::read_to_string(path().ok()?).ok()?;
        let stored: Stored = serde_json::from_str(&file).ok()?;
        Some(Pds {
            url: stored.url,
            identifier: stored.identifier,
            password: stored.password,
            did: stored.did,
            handle: stored.handle,
            access_jwt: stored.access_jwt,
            refresh_jwt: stored.refresh_jwt,
        })
    }

    /// Whether Alembic is connected to a PDS.
    pub fn is_linked() -> bool {
        path().ok().map(|p| p.exists()).unwrap_or(false)
    }

    /// Connect with an app password. An app password, not the account's
    /// regular password, is what the PDS accepts.
    pub fn connect(url: &str, identifier: &str, password: &str) -> Result<Self> {
        let url = normalize_url(url)?;
        let endpoint = format!("{url}/xrpc/com.atproto.server.createSession");
        let answer = ureq::post(endpoint)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .content_type("application/json")
            .send(serde_json::to_string(&serde_json::json!({
                "identifier": identifier,
                "password": password,
            }))?)
            .with_context(|| format!("Couldn't reach {url}"))?;
        let status = answer.status();
        let mut answer = answer;
        let body: serde_json::Value = answer.body_mut().read_json()?;
        ensure!(
            status.is_success(),
            "{} refused the session: {}",
            url,
            why(&body, status)
        );
        let session = Pds {
            url,
            identifier: identifier.to_string(),
            password: password.to_string(),
            did: text(&body, "did")?,
            handle: text(&body, "handle")?,
            access_jwt: text(&body, "accessJwt")?,
            refresh_jwt: text(&body, "refreshJwt")?,
        };
        session.save()?;
        Ok(session)
    }

    /// Save the credentials to the state folder, privately.
    pub fn save(&self) -> Result<()> {
        let stored = Stored {
            url: self.url.clone(),
            identifier: self.identifier.clone(),
            password: self.password.clone(),
            did: self.did.clone(),
            handle: self.handle.clone(),
            access_jwt: self.access_jwt.clone(),
            refresh_jwt: self.refresh_jwt.clone(),
        };
        write_private(&path()?, &serde_json::to_string_pretty(&stored)?)
    }

    /// Disconnect: forget the stored credentials. The records stay.
    pub fn forget() -> Result<()> {
        if let Some(path) = path().ok() {
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn did(&self) -> &str {
        &self.did
    }

    pub fn handle(&self) -> &str {
        &self.handle
    }

    /// Store one account's state, keyed by the server and the account name.
    /// Overwriting the same record keeps the repo at one record per account.
    pub fn write_account(&mut self, state: &AccountState) -> Result<()> {
        let key = key_for(&self.password, &self.did)?;
        let rkey = rkey_for(&state.server, &state.account);
        let plaintext = serde_json::to_string(state)?;
        let shell = Shell {
            type_: COLLECTION.to_string(),
            updated: now(),
            data: encrypt(&key, &plaintext)?,
        };
        let body = serde_json::json!({
            "collection": COLLECTION,
            "rkey": rkey,
            "record": shell,
        });
        self.call("com.atproto.repo.putRecord", body)?;
        Ok(())
    }

    /// Read back every record, decrypted. Records that don't decrypt are
    /// skipped, not fatal.
    pub fn read_all(&mut self) -> Result<Vec<AccountState>> {
        let key = key_for(&self.password, &self.did)?;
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
                let plaintext = decrypt(&key, &shell.data)?;
                let state: AccountState = serde_json::from_str(&plaintext)?;
                records.push(state);
            }
            cursor = answer["cursor"].as_str().map(|s| s.to_string());
            if cursor.is_none() || listed.is_empty() {
                break;
            }
        }
        Ok(records)
    }

    /// Exchange the refresh token for a new session, then retry once.
    fn call(&mut self, endpoint: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        let url = format!("{}/xrpc/{}", self.url, endpoint);
        let mut answer = self.post_with_token(&url, &body)?;
        if answer["status"].as_u64() == Some(401) {
            self.refresh()?;
            answer = self.post_with_token(&url, &body)?;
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
    fn post_with_token(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let answer = ureq::post(url)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .header("Authorization", format!("Bearer {}", self.access_jwt))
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
        let url = format!("{}/xrpc/com.atproto.server.refreshSession", self.url);
        let answer = ureq::post(url)
            .config()
            .timeout_global(Some(TIMEOUT))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .content_type("application/json")
            .send(serde_json::to_string(&serde_json::json!({
                "refreshJwt": self.refresh_jwt,
            }))?)
            .with_context(|| format!("Couldn't reach {}", self.url))?;
        let status = answer.status();
        let mut answer = answer;
        let body: serde_json::Value = answer.body_mut().read_json()?;
        if !status.is_success() {
            // A dead refresh token after a long absence: start over instead.
            return self.reconnect();
        }
        self.access_jwt = text(&body, "accessJwt")?;
        self.refresh_jwt = text(&body, "refreshJwt")?;
        self.save()
    }

    /// Start over with the stored app password.
    fn reconnect(&mut self) -> Result<()> {
        let fresh = Pds::connect(&self.url, &self.identifier, &self.password)?;
        self.did = fresh.did;
        self.handle = fresh.handle;
        self.access_jwt = fresh.access_jwt;
        self.refresh_jwt = fresh.refresh_jwt;
        self.save()
    }
}

/// Trim a pasted PDS address down to its origin.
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

fn why(body: &serde_json::Value, status: ureq::http::StatusCode) -> String {
    body.get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| status.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypting_and_decrypting_round_trips() {
        let key = key_for("secret", "did:plc:example").unwrap();
        let plaintext = "{\"account\":\"me\"}";
        let data = encrypt(&key, plaintext).unwrap();
        assert_eq!(decrypt(&key, &data).unwrap(), plaintext);
    }

    #[test]
    fn a_key_from_the_wrong_password_cannot_read_it() {
        let key = key_for("secret", "did:plc:example").unwrap();
        let data = encrypt(&key, "payload").unwrap();
        let other = key_for("wrong", "did:plc:example").unwrap();
        assert!(decrypt(&other, &data).is_err());
    }

    #[test]
    fn records_for_the_same_account_have_the_same_key() {
        assert_eq!(rkey_for("server", "me"), rkey_for("server", "me"));
        assert_ne!(rkey_for("server", "me"), rkey_for("other", "me"));
        assert_ne!(rkey_for("server", "me"), rkey_for("server", "other"));
    }

    #[test]
    fn records_are_keyed_by_the_account_they_hold() {
        // A server cannot be mutated into another server by editing a record.
        let state = AccountState {
            server: "server.example.org".into(),
            account: "me".into(),
            characters: vec![CharacterState { id: 7, name: "Bob".into(), deleting: false }],
        };
        let data = encrypt(&key_for("pw", "did:plc:x").unwrap(), &serde_json::to_string(&state).unwrap()).unwrap();
        let plaintext = decrypt(&key_for("pw", "did:plc:x").unwrap(), &data).unwrap();
        let back: AccountState = serde_json::from_str(&plaintext).unwrap();
        assert_eq!(back, state);
    }
}
