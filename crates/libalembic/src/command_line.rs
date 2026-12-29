//! Builds the game client's command line, which the client splits up itself.
//!
//! It splits at spaces, except between double quotes, and drops every quote. It has no
//! escapes: a backslash is just a backslash. So an argument can have spaces in it, but
//! never a quote. An empty argument is skipped, and the next one gets used instead.
//!
//! It reads the command line as bytes, and takes them for Windows-1252.

use anyhow::{Result, ensure};

/// How an account proves who it is.
#[derive(Clone, Copy)]
pub enum Login<'a> {
    Password(&'a str),
    /// A login ticket, which the client sends to the server just as it is. Only for servers
    /// that take tickets. The account name is still needed: without it, the client doesn't
    /// log in.
    Ticket(&'a str),
}

impl<'a> Login<'a> {
    /// The password or the ticket, to keep it out of messages.
    pub fn secret(&self) -> &'a str {
        match self {
            Login::Password(secret) | Login::Ticket(secret) => secret,
        }
    }
}

/// The arguments to log in with a password. Fails if the client couldn't read one of them.
pub fn login_arguments(
    hostname: &str,
    port: &str,
    account: &str,
    password: &str,
) -> Result<String> {
    arguments_for(hostname, port, account, Login::Password(password))
}

/// The arguments to log in either way. Fails if the client couldn't read one of them.
pub fn arguments_for(
    hostname: &str,
    port: &str,
    account: &str,
    login: Login<'_>,
) -> Result<String> {
    let login = match login {
        Login::Password(password) => ("-v", "password", password),
        Login::Ticket(ticket) => ("-glsticketdirect", "login ticket", ticket),
    };
    let values = [
        ("-h", "server address", hostname),
        ("-p", "server port", port),
        ("-a", "account name", account),
        login,
    ];
    let mut arguments = Vec::new();
    for (flag, name, value) in values {
        ensure!(!value.is_empty(), "The {name} is empty");
        // Don't show the value, since it could be the password.
        for (character, unreadable) in [('"', "a double quote"), ('\0', "a null character")] {
            ensure!(
                !value.contains(character),
                "The game can't take a {name} with {unreadable} in it"
            );
        }
        ensure!(
            to_windows_1252(value).is_some(),
            "The game can't take a {name} with characters that aren't in Windows-1252, \
             which has those of Western European languages"
        );
        arguments.push(format!("{flag} {}", quote(value)));
    }
    Ok(arguments.join(" "))
}

/// None if there's a character that it doesn't have.
pub fn to_windows_1252(text: &str) -> Option<Vec<u8>> {
    /// What it has from 0x80, where Latin-1 has control characters. Some are unused.
    const EXTRA: [char; 32] = [
        '€', '\0', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\0', 'Ž', '\0', '\0',
        '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\0', 'ž', 'Ÿ',
    ];
    text.chars()
        .map(|c| match c {
            '\0'..='\x7f' | '\u{a0}'..='\u{ff}' => u8::try_from(c).ok(),
            _ => {
                let i = EXTRA.iter().position(|extra| *extra == c)?;
                Some(0x80 + i as u8)
            }
        })
        .collect()
}

/// Keep an argument that has no quotes in it together.
pub fn quote(argument: &str) -> String {
    if argument.contains(' ') {
        format!("\"{argument}\"")
    } else {
        argument.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Split a command line like the client does, at 0x4096b0 in the final acclient.exe.
    fn split(line: &str) -> Vec<String> {
        let (mut arguments, mut argument, mut quoted) = (Vec::new(), String::new(), false);
        for c in line.chars().chain([' ']) {
            match c {
                '"' => quoted = !quoted,
                ' ' if !quoted => {
                    if !argument.is_empty() {
                        arguments.push(std::mem::take(&mut argument));
                    }
                }
                c => argument.push(c),
            }
        }
        assert!(!quoted);
        arguments
    }

    #[test]
    fn client_reads_back_what_we_pass() {
        for password in ["pass", "two  words", "-v", r"end\", r"a b\", "it's", " "] {
            let line = login_arguments("localhost", "9000", "My Name", password).unwrap();
            assert_eq!(
                split(&line),
                [
                    "-h",
                    "localhost",
                    "-p",
                    "9000",
                    "-a",
                    "My Name",
                    "-v",
                    password
                ]
            );
        }
    }

    #[test]
    fn passes_a_ticket_instead_of_a_password() {
        let arguments = |ticket| arguments_for("localhost", "9000", "me", Login::Ticket(ticket));
        assert_eq!(
            split(&arguments("abc.DEF_1-2").unwrap()),
            [
                "-h",
                "localhost",
                "-p",
                "9000",
                "-a",
                "me",
                "-glsticketdirect",
                "abc.DEF_1-2"
            ]
        );
        assert_eq!(
            arguments("").unwrap_err().to_string(),
            "The login ticket is empty"
        );
        assert!(
            !arguments("se\"cret")
                .unwrap_err()
                .to_string()
                .contains("cret")
        );
    }

    #[test]
    fn refuses_what_the_client_cannot_read() {
        let error = |password| {
            login_arguments("localhost", "9000", "me", password)
                .unwrap_err()
                .to_string()
        };
        assert!(!error("se\"cret").contains("cret"));
        assert!(error("a\0b").contains("null"));
        assert_eq!(error(""), "The password is empty");
        for password in ["zażółć", "пароль", "\u{81}"] {
            assert!(error(password).contains("Windows-1252"));
            assert!(!error(password).contains(password));
        }
        assert!(login_arguments("localhost", "9000", "żółw", "p").is_err());
        assert!(login_arguments("localhost", "9000", "pâté", "pâté").is_ok());
    }

    #[test]
    fn encodes_windows_1252() {
        let bytes = to_windows_1252("pâté €œŸ").unwrap();
        assert_eq!(bytes, b"p\xe2t\xe9 \x80\x9c\x9f");
        assert_eq!(to_windows_1252("ł"), None);
    }
}
