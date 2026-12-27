//! The characters on each account, as seen on the client's login screen.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::{Account, ServerInfo, get_state_dir, read_if_exists, write_private};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Character {
    /// Identifies the character on its server.
    pub id: u32,
    pub name: String,
    /// Waiting to be deleted, so it can't be played.
    #[serde(default)]
    pub deleting: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Screen {
    /// Starting up or connecting, or anything else we don't know.
    #[default]
    Other,
    Login,
    World,
}

/// What a running client is doing. Sent by cork's relay.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientState {
    pub screen: Screen,
    /// In the order the server sent them. Empty until the client receives them.
    pub characters: Vec<Character>,
    /// How many characters the account can have.
    pub slots: u32,
    /// The character selected on the login screen, or being played.
    pub selected: Option<u32>,
}

impl ClientState {
    pub fn selected(&self) -> Option<&Character> {
        self.characters.iter().find(|c| Some(c.id) == self.selected)
    }
}

/// Identifies an account by what it logs in with, so that it doesn't depend on the
/// order of the config, which can be edited by hand.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AccountKey {
    pub hostname: String,
    pub port: String,
    pub username: String,
}

impl AccountKey {
    pub fn new(server: &ServerInfo, account: &Account) -> Self {
        Self {
            hostname: server.hostname.clone(),
            port: server.port.clone(),
            username: account.username.clone(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct KnownAccount {
    #[serde(flatten)]
    key: AccountKey,
    characters: Vec<Character>,
    /// The character to log in automatically.
    #[serde(default)]
    login: Option<u32>,
}

/// Every character we've seen. Stored in the state directory and safe to delete.
///
/// This has a file of its own because the launchers can run at the same time, and
/// each saves all of `state.json` from memory.
#[derive(Debug, Default)]
pub struct KnownCharacters {
    accounts: Vec<KnownAccount>,
    /// Where to save, or None to only remember until we exit.
    path: Option<PathBuf>,
}

impl KnownCharacters {
    pub fn load() -> anyhow::Result<Self> {
        Ok(Self::load_from(&get_state_dir()?.join("characters.json")))
    }

    fn load_from(path: &Path) -> Self {
        let accounts = read_if_exists(path)
            .and_then(|contents| Ok(contents.map(|c| serde_json::from_str(&c)).transpose()?))
            .unwrap_or_else(|error| {
                eprintln!("Ignoring invalid {}: {error}", path.display());
                None
            });
        Self {
            accounts: accounts.unwrap_or_default(),
            path: Some(path.into()),
        }
    }

    pub fn characters(&self, key: &AccountKey) -> &[Character] {
        self.find(key).map_or(&[], |account| &account.characters)
    }

    /// The character to log in automatically.
    pub fn login(&self, key: &AccountKey) -> Option<&Character> {
        let account = self.find(key)?;
        let id = account.login?;
        account
            .characters
            .iter()
            .find(|c| c.id == id && !c.deleting)
    }

    /// Remember the characters an account has now.
    pub fn remember(&mut self, key: &AccountKey, characters: &[Character]) {
        if self.find(key).is_some() && self.characters(key) == characters {
            return;
        }
        self.change(|known| known.entry(key).characters = characters.to_vec());
    }

    pub fn set_login(&mut self, key: &AccountKey, id: Option<u32>) {
        self.change(|known| known.entry(key).login = id);
    }

    fn find(&self, key: &AccountKey) -> Option<&KnownAccount> {
        self.accounts.iter().find(|account| account.key == *key)
    }

    fn entry(&mut self, key: &AccountKey) -> &mut KnownAccount {
        let index = match self.accounts.iter().position(|a| a.key == *key) {
            Some(index) => index,
            None => {
                self.accounts.push(KnownAccount {
                    key: key.clone(),
                    characters: vec![],
                    login: None,
                });
                self.accounts.len() - 1
            }
        };
        &mut self.accounts[index]
    }

    /// Change something without undoing what another launcher has saved.
    fn change(&mut self, change: impl FnOnce(&mut Self)) {
        // Without a lock, saving at the very same time could still go wrong, but that's
        // no reason not to save.
        let lock = self
            .path
            .as_ref()
            .and_then(|path| std::fs::File::create(path.with_extension("lock")).ok());
        if let Some(lock) = &lock {
            let _ = lock.lock();
        }
        self.reload();
        change(self);
        self.save();
    }

    fn reload(&mut self) {
        if let Some(path) = &self.path
            && path.exists()
        {
            *self = Self::load_from(path);
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let saved = serde_json::to_string_pretty(&self.accounts)
            .map_err(Into::into)
            .and_then(|contents| write_private(path, &contents));
        if let Err(error) = saved {
            eprintln!("Failed to save {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(username: &str) -> AccountKey {
        AccountKey {
            hostname: "localhost".into(),
            port: "9000".into(),
            username: username.into(),
        }
    }

    fn character(id: u32, name: &str) -> Character {
        Character {
            id,
            name: name.into(),
            deleting: false,
        }
    }

    #[test]
    fn remembers_across_loads() {
        let path = std::env::temp_dir().join(format!("characters-{}.json", std::process::id()));
        let mut known = KnownCharacters::load_from(&path);
        assert!(known.characters(&key("a")).is_empty());
        known.remember(&key("a"), &[character(1, "One"), character(2, "Two")]);
        known.set_login(&key("a"), Some(2));
        known.remember(&key("b"), &[character(1, "Other")]);

        // Another launcher, at the same time.
        let mut other = KnownCharacters::load_from(&path);
        known.remember(&key("c"), &[character(1, "Third")]);
        other.set_login(&key("b"), Some(1));

        let mut known = KnownCharacters::load_from(&path);
        assert_eq!(known.characters(&key("c")).len(), 1);
        assert_eq!(known.login(&key("b")).unwrap().name, "Other");
        assert_eq!(known.characters(&key("a")).len(), 2);
        assert_eq!(known.login(&key("a")).unwrap().name, "Two");

        // A character that's being deleted can't be logged in.
        let mut two = character(2, "Two");
        two.deleting = true;
        known.remember(&key("a"), &[character(1, "One"), two]);
        assert_eq!(known.login(&key("a")), None);
        // Nor can one that's gone.
        known.remember(&key("a"), &[character(1, "One")]);
        assert_eq!(known.login(&key("a")), None);
        std::fs::remove_file(path.with_extension("lock")).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
