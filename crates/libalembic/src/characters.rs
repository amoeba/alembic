//! What running clients are doing, and as which characters.

use serde::{Deserialize, Serialize};

use crate::settings::{Account, ServerInfo};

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
