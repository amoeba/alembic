//! The player's identity, and their accounts with it.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context, Error, Result};
use clap::Args;
use identity::sign_in::{DEFAULT_SITE, SignIn};
use identity::{Identity, SignedOut};
use identity::pds;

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

/// The OAuth/PDS side of the identity.
///
/// 1. Discover the Authorization Server for the player's DID.
/// 2. Start an authorization flow: PKCE, PAR, and a browser URL.
/// 3. The user signs in in the browser and the browser lands back here.
/// 4. We check the callback, do the token exchange, and save the session.
pub fn pds(url: Option<&str>) -> Result<()> {
    let identity = Identity::load()?;
    let signed_in = identity.signed_in().map_err(hint)?;
    let do_identify = signed_in.did.clone();
    let handle = signed_in.name().to_string();
    let (auth_server, pds_url) = pds::discover(&do_identify, url)
        .map_err(|e| e.context("To sign in here, run 'alembic account login' first"))?;
    let begin = pds::begin_flow(&pds_url, &do_identify, &handle)
        .with_context(|| format!("Starting the PDS flow: {auth_server}"))?;
    // Best effort: if the browser doesn't open, the address is printed.
    let _ = pds::open_browser(&begin.authorization_url);
    println!("Sign in in your browser. If it didn't open, go to:\n{}\n", begin.authorization_url);
    println!("When the sign-in page says you're done, paste the address of this page here:");
    let line = read_line()?;
    let pds = pds::finish_flow(begin, line.trim())?;
    println!(
        "Account state will now live on the PDS. Records for it will be written as the player plays:\n{} ({})",
        pds.handle(),
        pds.did()
    );
    Ok(())
}

pub fn pds_forget() -> Result<()> {
    if !pds::Pds::is_linked() {
        println!("No PDS is linked.");
        return Ok(());
    }
    pds::Pds::forget()?;
    println!("Forgotten. The records stay on your PDS; they'll be stale from now on.");
    Ok(())
}

/// Bring back accounts the PDS remembered.
pub fn recover() -> Result<()> {
    let mut pds = pds::Pds::load()
        .ok_or_else(|| Error::msg("No PDS is linked. Use 'alembic account pds' first"))?;
    let states = pds.read_all()?;
    if states.is_empty() {
        println!("Your PDS has no account state to recover.");
        return Ok(());
    }
    let did = pds.did().to_string();
    let mut added = 0usize;
    let mut skipped = 0usize;
    let mut records: Vec<(String, String)> = Vec::new();
    for state in &states {
        records.push((state.server.clone(), state.account.clone()));
    }
    Identity::change(|identity| {
        for (server, account) in &records {
            let as_known = identity.accounts().any(|it| {
                it.server == *server && it.account == *account
            });
            if as_known {
                skipped += 1;
                continue;
            }
            if identity.recover(&did, server, account) {
                added += 1;
            } else {
                skipped += 1;
            }
        }
    })?;
    if added == 0 && skipped == 0 {
        println!("Nothing to recover.");
    } else {
        println!("Restored {added} account(s) from the PDS.");
        if skipped > 0 {
            println!("{skipped} account(s) were already here.");
        }
    }
    let identity = Identity::load()?;
    let signed_in = identity.signed_in().map_err(hint)?;
    if signed_in.did != did {
        println!(
            "Warning: you're signed in as {}, but the PDS records belong to the DID {did}.              Those accounts may want a fresh sign-in.",
            signed_in.name()
        );
    }
    Ok(())
}

fn read_line() -> Result<String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line)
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
