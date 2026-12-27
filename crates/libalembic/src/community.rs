//! The community's list of public servers.

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::settings::ServerInfo;

/// Where to download the list from.
pub const URL: &str =
    "https://raw.githubusercontent.com/acresources/serverslist/refs/heads/master/Servers.xml";

#[derive(Clone, Debug, Deserialize)]
pub struct CommunityServer {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// The server software, such as ACE.
    #[serde(default)]
    pub emu: String,
    pub server_host: String,
    pub server_port: String,
    /// Such as PvE.
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub status: String,
    pub website_url: Option<String>,
    pub discord_url: Option<String>,
}

#[derive(Deserialize)]
struct List {
    #[serde(rename = "ServerItem")]
    servers: Vec<CommunityServer>,
}

impl CommunityServer {
    pub fn info(&self) -> ServerInfo {
        ServerInfo {
            name: self.name.clone(),
            hostname: self.server_host.clone(),
            port: self.server_port.clone(),
        }
    }
}

/// Parse the list, and sort it by name.
pub fn parse(list: &str) -> Result<Vec<CommunityServer>> {
    let list: List = serde_xml_rs::from_str(list).context("The server list has changed format")?;
    let mut servers = list.servers;
    servers.sort_by_key(|server| server.name.to_lowercase());
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_list() {
        let servers = parse(
            r#"<?xml version="1.0" encoding="utf-8"?>
            <ArrayOfServerItem>
              <ServerItem>
                <id>1</id><name>Second</name><description>About it.</description><emu>ACE</emu>
                <server_host>second.example</server_host><server_port>9000</server_port>
                <type>PvE</type><status>Stable</status><website_url></website_url>
              </ServerItem>
              <ServerItem>
                <id>2</id><name>first</name><description></description><emu>GDL</emu>
                <server_host>first.example</server_host><server_port>9060</server_port>
                <type>PvP</type><status>Stable</status>
              </ServerItem>
              <ServerItem>
                <name>Third</name>
                <server_host>third.example</server_host><server_port>9000</server_port>
              </ServerItem>
            </ArrayOfServerItem>"#,
        )
        .unwrap();
        assert_eq!(servers.len(), 3);
        assert_eq!(servers[0].info().hostname, "first.example");
        assert_eq!(servers[1].description, "About it.");
        assert_eq!(servers[2].info().hostname, "third.example");
        assert_eq!(servers[2].status, "");
        assert!(parse("<html>not found</html>").is_err());
    }
}
