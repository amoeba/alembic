//! Builds the game client's command line, which the client splits up itself.
//!
//! It splits at spaces, except between double quotes, and drops every quote. It has no
//! escapes: a backslash is just a backslash. So an argument can have spaces in it, but
//! never a quote. An empty argument is skipped, and the next one gets used instead.

use anyhow::{Result, ensure};

/// The arguments to log in with. Fails if the client couldn't read one of them.
pub fn login_arguments(
    hostname: &str,
    port: &str,
    account: &str,
    password: &str,
) -> Result<String> {
    let values = [
        ("-h", "server address", hostname),
        ("-p", "server port", port),
        ("-a", "account name", account),
        ("-v", "password", password),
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
        arguments.push(format!("{flag} {}", quote(value)));
    }
    Ok(arguments.join(" "))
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
    fn refuses_what_the_client_cannot_read() {
        let error = |password| {
            login_arguments("localhost", "9000", "me", password)
                .unwrap_err()
                .to_string()
        };
        assert!(!error("se\"cret").contains("cret"));
        assert!(error("a\0b").contains("null"));
        assert_eq!(error(""), "The password is empty");
    }
}
