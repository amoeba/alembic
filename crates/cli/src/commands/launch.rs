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

    let named = SettingsManager::get(|settings| {
        with_password(settings, server_name.as_deref(), account_name.as_deref())
            .map_err(|error| error.to_string())
    })
    .map_err(anyhow::Error::msg);
    if let (Some(server), Some(account)) = (&server_name, &account_name) {
        // Without its owner signed in, a password still works.
        match Identity::load() {
            Ok(identity) if with_ticket(&identity, server, account, named.is_ok()) => {
                return ticket_launch(&client_config, &identity, server, account);
            }
            Err(error) if named.is_err() => return Err(error),
            _ => {}
        }
    }
    let (server_info, account_info) = named?;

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

/// The server and account to use a password for: those named, or else those selected. Never an
/// account on another server, whose password is none of this one's business.
fn with_password(
    settings: &AlembicSettings,
    server: Option<&str>,
    account: Option<&str>,
) -> anyhow::Result<(ServerInfo, Account)> {
    let both = server.is_some() && account.is_some();
    let on = |i: usize| {
        let mut accounts = settings.accounts.iter();
        accounts.find(|it| it.server_index == i && Some(&*it.username) == account)
    };
    let i = match server {
        Some(name) => {
            let servers = settings.servers.iter().enumerate();
            let same: Vec<usize> = servers
                .filter(|(_, it)| it.name == name)
                .map(|(i, _)| i)
                .collect();
            let selected = settings.get_selected_account();
            let selected = selected
                .map(|it| it.server_index)
                .filter(|_| account.is_none());
            let with_account = same
                .iter()
                .find(|i| on(**i).is_some() || Some(**i) == selected);
            let i = with_account.or(same.first()).copied();
            i.with_context(|| not_found("Server", name, both))?
        }
        None => settings
            .selected_server
            .context("No server selected. Use 'alembic config server select <index>'")?,
    };
    let server = settings.servers.get(i);
    let server = server.context("The selected server doesn't exist")?;
    let account = match account {
        Some(name) => on(i).with_context(|| {
            let advice = not_found("Account", name, both);
            format!("{advice} (looked on {})", server.name)
        })?,
        None => {
            let account = settings.get_selected_account();
            let account = account
                .context("No account selected. Use 'alembic config account select <index>'")?;
            if account.server_index != i {
                bail!(
                    "The selected account, {}, isn't on {}. Name one with --account",
                    account.username,
                    server.name
                );
            }
            account
        }
    };
    Ok((server.clone(), account.clone()))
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
    fn accounts_use_their_own_password_or_a_ticket() {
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
        let password = |settings: &AlembicSettings, server, account| {
            let (server, account) = with_password(settings, server, account).ok()?;
            Some(format!("{} {}", server.name, account.password))
        };
        let me = Some("me");
        for name in ["here", "other"] {
            let expected = Some(format!("{name} for {name}"));
            assert_eq!(password(&settings, Some(name), me), expected);
        }
        // What's selected fills in the rest.
        (settings.selected_server, settings.selected_account) = (Some(1), Some(1));
        let here = Some("here for here".to_string());
        assert_eq!(password(&settings, None, me), here);
        assert_eq!(password(&settings, Some("here"), None), here);
        assert_eq!(password(&settings, None, None), here);
        assert_eq!(password(&settings, Some("other"), None), None);
        // Two servers can have the same name.
        settings.servers[0].name = "here".into();
        assert_eq!(password(&settings, Some("here"), None), here);
        settings.servers[0].name = "other".into();
        settings.accounts.pop();
        assert_eq!(password(&settings, Some("here"), me), None);
        assert_eq!(password(&settings, None, me), None);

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
