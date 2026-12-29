use anyhow::{Context, bail};
use libalembic::{
    command_line::Login,
    cork::find_cork,
    launcher::Launch,
    settings::{Account, AlembicSettings, ServerInfo, SettingsManager},
};

use identity::Identity;

use crate::commands::identity::hint;

#[allow(clippy::too_many_arguments)]
pub fn exec_launch(
    mode: String,
    client_path: String,
    hostname: String,
    port: String,
    username: String,
    password: String,
    launcher_path: String,
    wine_prefix: Option<String>,
    env_vars: Vec<(String, String)>,
) -> anyhow::Result<()> {
    use libalembic::client_config::{LaunchCommand, WindowsClientConfig, WineClientConfig};
    use libalembic::settings::ClientConfigType;
    use std::path::PathBuf;

    let client_config = match mode.to_lowercase().as_str() {
        "windows" => ClientConfigType::Windows(WindowsClientConfig {
            name: "CLI-specified Windows client".to_string(),
            client_path: PathBuf::from(&client_path),
            dlls: vec![],
            selected_dll: None,
        }),
        "wine" => {
            let prefix =
                wine_prefix.ok_or_else(|| anyhow::anyhow!("Wine prefix required for wine mode"))?;

            let mut launch_command = LaunchCommand::new(&launcher_path).env("WINEPREFIX", prefix);

            for (key, value) in env_vars {
                launch_command.env.insert(key, value);
            }

            ClientConfigType::Wine(WineClientConfig {
                name: "CLI-specified Wine client".to_string(),
                client_path: PathBuf::from(&client_path),
                launch_command,
                dlls: vec![],
                selected_dll: None,
            })
        }
        _ => bail!(
            "Invalid launch mode '{}'. Must be 'windows' or 'wine'.",
            mode
        ),
    };

    let server_info = ServerInfo {
        name: hostname.clone(),
        hostname,
        port,
    };

    let account_info = Account {
        server_index: 0,
        username,
        password,
    };

    println!("Launch mode: {}", mode);
    println!("Server: {}:{}", server_info.hostname, server_info.port);
    println!("Account: {}", account_info.username);

    // No DLL injection for manual CLI launches (for now)
    run_launcher(client_config, None, server_info, account_info)
}

/// Validate that client and DLL paths exist before launching.
/// For Wine configs, Windows paths are validated by running a check under Wine.
#[allow(dead_code)]
pub fn validate_launch_config(
    client_config: &libalembic::settings::ClientConfigType,
    inject_config: &Option<libalembic::inject_config::InjectConfig>,
) -> anyhow::Result<()> {
    let result = client_config.validate(inject_config.as_ref());

    if result.is_valid {
        Ok(())
    } else {
        bail!(
            "Launch configuration validation failed:\n  - {}",
            result.errors.join("\n  - ")
        )
    }
}

pub fn preset_launch(
    server_name: Option<String>,
    account_name: Option<String>,
) -> anyhow::Result<()> {
    // Get selected client config
    let client_config =
        SettingsManager::get(|s| s.get_selected_client().cloned()).ok_or_else(|| {
            anyhow::anyhow!("No client selected. Use 'alembic config client select <index>'")
        })?;

    let both = server_name.is_some() && account_name.is_some();
    let mut named = None;
    if let (Some(server), Some(account)) = (&server_name, &account_name) {
        // Without its owner signed in, a password still works.
        named = SettingsManager::get(|s| with_password(s, server, account));
        match Identity::load() {
            Ok(identity) if with_ticket(&identity, server, account, named.is_some()) => {
                return ticket_launch(&client_config, &identity, server, account);
            }
            Err(error) if named.is_none() => return Err(error),
            _ => {}
        }
    }

    // Get server (by name override or selected index)
    let server_info = if let Some(name) = server_name {
        let server = match &named {
            Some((server, _)) => Some(server.clone()),
            None => SettingsManager::get(|s| {
                let mut servers = s.servers.iter();
                servers.find(|srv| srv.name == name).cloned()
            }),
        };
        server.with_context(|| not_found("Server", &name, both))?
    } else {
        SettingsManager::get(|s| s.get_selected_server().cloned()).ok_or_else(|| {
            anyhow::anyhow!("No server selected. Use 'alembic config server select <index>'")
        })?
    };

    // Get account (by username override or selected index)
    let account_info = if let Some(username) = account_name {
        let account = match named {
            Some((_, account)) => Some(account),
            None if both => None,
            None => SettingsManager::get(|s| {
                let mut accounts = s.accounts.iter();
                accounts.find(|acc| acc.username == username).cloned()
            }),
        };
        account.with_context(|| not_found("Account", &username, both))?
    } else {
        SettingsManager::get(|s| s.get_selected_account().cloned()).ok_or_else(|| {
            anyhow::anyhow!("No account selected. Use 'alembic config account select <index>'")
        })?
    };

    // Get selected client index to access its DLLs
    let client_idx = SettingsManager::get(|s| s.selected_client);

    // Get selected DLL for the selected client (optional - if none selected, no injection will occur)
    let inject_config = match client_idx {
        Some(idx) => SettingsManager::get(|s| s.get_client_selected_dll(idx).cloned()),
        None => None,
    };

    // TODO: Validation doesn't support flatpak yet, skip for now
    // validate_launch_config(&client_config, &inject_config)?;

    println!("Client: {}", client_config.name());
    println!(
        "Server: {} ({}:{})",
        server_info.name, server_info.hostname, server_info.port
    );
    println!("Account: {}", account_info.username);
    if let Some(ref dll) = inject_config {
        println!("DLL: {} ({})", dll.dll_type, dll.dll_path.display());
    } else {
        println!("DLL: None (no injection)");
    }

    run_launcher(client_config, inject_config, server_info, account_info)
}

/// This account on this server, and not one of the same name on another, whose password is none of
/// this server's business.
fn with_password(
    settings: &AlembicSettings,
    server: &str,
    account: &str,
) -> Option<(ServerInfo, Account)> {
    let servers = settings.servers.iter().enumerate();
    let mut servers = servers.filter(|(_, it)| it.name == server);
    servers.find_map(|(i, server)| {
        let mut accounts = settings.accounts.iter();
        let account = accounts.find(|it| it.server_index == i && it.username == account)?;
        Some((server.clone(), account.clone()))
    })
}

fn with_ticket(identity: &Identity, server: &str, account: &str, has_password: bool) -> bool {
    let ours = identity.signed_in_for(server, account).is_ok();
    ours || identity.knows(server, account) && !has_password
}

fn not_found(what: &str, name: &str, both: bool) -> String {
    let advice = if both {
        "create the account first: alembic account create <server> <name>"
    } else {
        "give both --server and --account"
    };
    format!(
        "{what} '{name}' not found in settings. If you play with your identity and no password, {advice}"
    )
}

/// Launch with a login ticket, for an account that belongs to the player's identity.
fn ticket_launch(
    client: &libalembic::settings::ClientConfigType,
    identity: &Identity,
    server: &str,
    account: &str,
) -> anyhow::Result<()> {
    let signed_in = identity.signed_in_for(server, account).map_err(hint)?;
    let cork = find_cork()?;
    let dll = SettingsManager::get(|s| {
        let index = s.selected_client?;
        s.get_client_selected_dll(index).cloned()
    });
    let mut launch = Launch {
        cork: &cork,
        client,
        // Until the website says where that is
        server: &ServerInfo {
            name: server.into(),
            hostname: "localhost".into(),
            port: "9000".into(),
        },
        account,
        login: Login::Ticket("ticket"),
        dll: dll.as_ref(),
    };
    // Tickets only work for a short time, so find out what's missing before.
    launch.check()?;
    let given = identity::ticket_to_play(server, account).map_err(hint)?;
    let info = ServerInfo {
        name: given.server.name,
        hostname: given.server.host,
        port: given.server.port.to_string(),
    };
    println!("Client: {}", client.name());
    println!("Server: {} ({}:{})", info.name, info.hostname, info.port);
    println!("Account: {account}, as {}", signed_in.name());
    launch.server = &info;
    launch.login = Login::Ticket(&given.ticket);
    start(launch)
}

fn start(launch: Launch) -> anyhow::Result<()> {
    let launched = launch.start()?;
    for warning in launched.warnings {
        eprintln!("Warning: {warning}");
    }
    println!("Launched the client.");
    Ok(())
}

fn run_launcher(
    client_config: libalembic::settings::ClientConfigType,
    inject_config: Option<libalembic::inject_config::InjectConfig>,
    server_info: ServerInfo,
    account_info: Account,
) -> anyhow::Result<()> {
    start(Launch {
        cork: &find_cork()?,
        client: &client_config,
        server: &server_info,
        account: &account_info.username,
        login: Login::Password(&account_info.password),
        dll: inject_config.as_ref(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_work_while_the_owner_is_signed_out() {
        let mut settings = AlembicSettings::new();
        settings.servers = ["other", "here"]
            .map(|name| ServerInfo {
                name: name.into(),
                hostname: "x".into(),
                port: "9000".into(),
            })
            .into();
        settings.accounts = ["for other", "for here"]
            .into_iter()
            .enumerate()
            .map(|(server_index, password)| Account {
                server_index,
                username: "me".into(),
                password: password.into(),
            })
            .collect();
        let password = |settings: &AlembicSettings, server| {
            let (named, account) = with_password(settings, server, "me")?;
            assert_eq!(named.name, server);
            Some(account.password)
        };
        assert_eq!(password(&settings, "here").unwrap(), "for here");
        assert_eq!(password(&settings, "other").unwrap(), "for other");
        settings.accounts.pop();
        assert_eq!(password(&settings, "here"), None);

        let account = r#"{"did": "did:web:bob", "server": "here", "account": "me"}"#;
        let bob = r#"{"site": "https://x", "session": "", "did": "did:web:bob"}"#;
        for (signed_in, has_password, expected) in [
            (bob, true, true),
            ("null", true, false),
            // It says that they have to sign in.
            ("null", false, true),
        ] {
            let identity = format!(r#"{{"signed_in": {signed_in}, "accounts": [{account}]}}"#);
            let identity = serde_json::from_str(&identity).unwrap();
            assert_eq!(with_ticket(&identity, "here", "me", has_password), expected);
        }
    }
}
