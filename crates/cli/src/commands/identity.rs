//! The player's identity, and their accounts with it.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Error, Result};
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
