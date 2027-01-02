//! The player's identity, and their accounts with it.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context, Error, Result};
use clap::Args;
use identity::sign_in::{DEFAULT_SITE, SignIn};
use identity::{Identity, SignedOut};

#[derive(Args)]
pub struct LoginArgs {
    /// The website to sign in at
    #[arg(long, default_value = DEFAULT_SITE)]
    pub site: String,

    /// Only print the address to open, such as on another computer. The website shows a code to
    /// type here then
    #[arg(long)]
    no_browser: bool,
}

pub fn login(args: LoginArgs) -> Result<()> {
    let sign_in = SignIn::begin(&args.site)?;
    let page = sign_in.page(args.no_browser)?;
    if args.no_browser {
        println!("Sign in at this address, on any computer:\n{page}\n");
        println!("Then type the code that it shows here, and press Return:");
    } else {
        // If this fails, the address is there anyway.
        let _ = sign_in.open_browser();
        println!("Sign in in your browser. If it didn't open, go to:\n{page}\n");
        println!("On another computer, tick the box there. Then type the code that it shows here:");
    }
    let wrong =
        || println!("That code is wrong or too old. Type it again, or open the address again:");
    let signed_in = sign_in.finish(&read_lines(), wrong, &AtomicBool::new(false))?;
    println!("Signed in as {}. Your accounts:", signed_in.name());
    println!("  alembic account list");
    println!("To create one:");
    println!("  alembic account create <server> <name>");
    Ok(())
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

/// Say how to sign in, if that's what's missing.
pub fn hint(error: Error) -> Error {
    if error.is::<SignedOut>() {
        return error.context("Use 'alembic account login' first");
    }
    error
}

pub fn create(server: &str, account: &str) -> Result<()> {
    let place = identity::create_account(server, account).map_err(hint)?;
    println!("{account} on {} is yours. To play on it:", place.name);
    println!(
        "  alembic launch --server {} --account {}",
        quoted(server),
        quoted(account)
    );
    Ok(())
}

/// For a shell, so that people can paste it.
fn quoted(text: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_.:".contains(c);
    if text.chars().all(plain) {
        text.into()
    } else if cfg!(windows) {
        // Names can't have quotes in them.
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

pub fn list() -> Result<()> {
    let identity = Identity::load()?;
    println!(
        "Signed in as {}",
        identity.signed_in().map_err(hint)?.name()
    );
    let mut accounts: Vec<_> = identity.accounts().collect();
    if accounts.is_empty() {
        println!("\nNo accounts yet. Use 'alembic account create <server> <name>'");
    }
    // In the order they were created, otherwise
    accounts.sort_by_key(|it| &it.server);
    for server in accounts.chunk_by(|a, b| a.server == b.server) {
        println!("\n{}", server[0].server);
        for account in server {
            println!("  {}", account.account);
        }
    }
    Ok(())
}

pub fn log_out() -> Result<()> {
    let Some(told) = identity::sign_out()? else {
        println!("You aren't signed in.");
        return Ok(());
    };
    if let Err(error) = told {
        eprintln!("Warning: {error:#}");
    }
    println!("Signed out. Your accounts are still yours.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_can_be_pasted() {
        assert_eq!(quoted("server.example.org"), "server.example.org");
        #[cfg(windows)]
        assert_eq!(quoted("My $Name"), "\"My $Name\"");
        #[cfg(not(windows))]
        assert_eq!(quoted("Bob's $Name"), r"'Bob'\''s $Name'");
    }
}

/// Connect to a PDS, so the account state is written there as it changes.
pub fn pds(url: &str) -> Result<()> {
    use identity::pds::Pds;
    println!("Getting an app password:");
    println!("  Open your PDS's settings, find \"App passwords\", and create one.");
    println!("  The account is what you call yourself -- often your handle, such as you@example.org.");
    let identifier = prompt("Your identifier: ");
    if identifier.is_empty() {
        anyhow::bail!("Your identifier is empty");
    }
    let password = rpassword::prompt_password("App password: ")
        .map_err(|error| anyhow::anyhow!("Couldn't read the app password: {error}"))?;
    let pds = Pds::connect(url, &identifier, &password)
        .map_err(|error| anyhow::anyhow!("Couldn't connect to {url}: {error:#}"))?;
    println!("Connected to {} ({}).", pds.handle(), pds.did());
    println!("Each account's state, encrypted, is now written to that PDS as it changes.");
    println!("It is read back with 'alembic account recover'.");
    Ok(())
}

/// Forget the PDS connection. The records stay on the PDS, private to you.
pub fn pds_forget() -> Result<()> {
    identity::pds::Pds::forget()?;
    println!("Not connected to a PDS anymore. Your records stay on it.");
    Ok(())
}

/// Rebuild the accounts from the PDS. Doesn't contact the servers.
pub fn recover() -> Result<()> {
    let mut pds = identity::pds::Pds::load()
        .context("Not connected to a PDS. Use 'alembic account pds <url>' first")?;
    let states = pds.read_all().context("Couldn't read the records from your PDS")?;
    if states.is_empty() {
        println!("No account state records on your PDS yet.");
        println!("Play one or more accounts first, and they'll be written there.");
        return Ok(());
    }
    let identity = Identity::load()?;
    let signed_in = identity.signed_in().map_err(hint)?;
    let did = signed_in.did.clone();
    if pds.did() != did {
        println!("Warning: connected to the PDS as {}, but signed in here as {}.", pds.handle(), did);
        println!("Records from that PDS should be read with the account that signed in there.");
    }
    let mut added = 0;
    let mut skipped = 0;
    let mut by_server: Vec<(String, String)> = Vec::new();
    let did_owned = did.clone();
    identity::Identity::change(|identity| {
        for state in states {
            if identity.recover(&did_owned, &state.server, &state.account) {
                added += 1;
                by_server.push((state.server.clone(), state.account.clone()));
            } else {
                skipped += 1;
            }
        }
    })?;
    println!("Accounts recovered from the PDS:");
    for (server, account) in by_server {
        println!("  {} on {}", account, server);
    }
    if added == 0 && skipped == 0 {
        println!("  nothing to add.");
    }
    if skipped > 0 {
        println!("\n{skipped} were already here.");
    }
    Ok(())
}

fn prompt(text: &str) -> String {
    use std::io::{BufRead, Write};
    print!("{text}");
    std::io::stdout().flush().ok();
    std::io::stdin()
        .lock()
        .lines()
        .next()
        .and_then(|line| line.ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}
