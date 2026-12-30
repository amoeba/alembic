//! Finds the game clients that are running under Wine, whoever started them.

use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result, ensure};

/// A running game client, whoever started it.
pub struct Process {
    pub pid: u32,
    /// Its folder, which is in its Wine prefix.
    pub folder: PathBuf,
    /// In kilobytes.
    pub memory: u64,
}

/// Every game client that runs under Wine on this computer.
pub fn processes() -> Result<Vec<Process>> {
    let ps = output(Command::new("ps").args(["-axww", "-o", "pid=,rss=,command="]))?;
    let mut processes = Vec::new();
    for (pid, memory) in ps.lines().filter_map(parse_process) {
        // Nothing if it has just closed.
        if let Some(folder) = folder_of(pid)? {
            processes.push(Process {
                pid,
                folder,
                memory,
            });
        }
    }
    Ok(processes)
}

/// The folder that a process is in.
fn folder_of(pid: u32) -> Result<Option<PathBuf>> {
    if cfg!(target_os = "linux") {
        return Ok(std::fs::read_link(format!("/proc/{pid}/cwd")).ok());
    }
    let lsof = Command::new("lsof")
        .args(["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()])
        .output()
        .context("Failed to run lsof")?;
    let lines = String::from_utf8_lossy(&lsof.stdout);
    let folder = lines.lines().find_map(|line| line.strip_prefix('n'));
    Ok(folder.map(PathBuf::from))
}

/// The process ID and memory from a line of `ps`, if it's a game client.
fn parse_process(line: &str) -> Option<(u32, u64)> {
    let (pid, rest) = line.trim_start().split_once(' ')?;
    let (memory, command) = rest.trim_start().split_once(' ')?;
    // Wine shows "wine64-preloader C:\...\acclient.exe -h ...". Cork and shells can have
    // the client's path in their arguments too.
    let command = command.trim_start();
    let end = command.to_ascii_lowercase().find("acclient.exe")?;
    let ours = runs_under_wine(&command[..end]);
    ours.then_some((pid.parse().ok()?, memory.parse().ok()?))
}

/// Whether what's before a program's name in a command means that Wine is running it.
fn runs_under_wine(before: &str) -> bool {
    if before.contains(".exe") {
        return false;
    }
    let trimmed = before.trim();
    if trimmed.is_empty() {
        return true;
    }
    let is_wine = |command: &str| {
        let program = command.trim_end().rsplit(['/', ' ']).next();
        program.is_some_and(|program| program.starts_with("wine"))
    };
    // A Windows path directly before the program: either Wine was handed it, or Wine left
    // itself out on Linux. Another program's option such as `--client-path` can look like
    // this too.
    if let Some(colon) = trimmed.find(":\\") {
        return match colon.checked_sub(1) {
            Some(0) => true,
            Some(drive) => {
                let command = &trimmed[..drive];
                is_wine(command) && !command.contains(" -")
            }
            None => false,
        };
    }
    if is_wine(trimmed) && !trimmed.contains(" -") {
        return true;
    }
    // The client was run directly, perhaps from its own folder. A shell told to do that
    // isn't the client itself.
    if !trimmed.contains(char::is_whitespace) {
        return is_wine(trimmed) || trimmed.ends_with('/') || trimmed.ends_with('\\');
    }
    // Wine was handed a relative or Unix path, which can end in a separator and contain
    // spaces. Try each split before the path, from the right, for the Wine program.
    if trimmed.contains(" -") {
        return false;
    }
    let path = |text: &str| {
        let text = text.trim();
        !text.is_empty()
            && (text.starts_with('/')
                || text.starts_with('.')
                || text.starts_with('\\')
                || text.ends_with('/')
                || text.ends_with('\\'))
    };
    trimmed
        .rmatch_indices(char::is_whitespace)
        .any(|(at, _)| is_wine(trimmed[..at].trim_end()) && path(&trimmed[at..]))
}

fn output(command: &mut Command) -> Result<String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .with_context(|| format!("Failed to run {program}"))?;
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINE: &str = "/Applications/Game Porting Toolkit.app/bin/wine64-preloader";

    #[test]
    fn finds_game_clients() {
        let client = format!(r"  123  96564 {WINE} C:\Turbine\Asheron's Call\acclient.exe -h x");
        assert_eq!(parse_process(&client), Some((123, 96564)));
        let shouting = format!(r"1 2 {WINE} C:\AC\ACCLIENT.EXE -h x");
        assert_eq!(parse_process(&shouting), Some((1, 2)));
        for command in [
            format!("{WINE} acclient.exe -h x"),
            format!("{WINE} ./acclient.exe -h x"),
            format!("{WINE} /a/acclient.exe -h x"),
            format!("{WINE} ../My Folder/acclient.exe -h x"),
            r"C:\Turbine\Asheron's Call\acclient.exe -h x".into(),
            r".\acclient.exe -h x".into(),
            "./acclient.exe -h x".into(),
            "acclient.exe -h x".into(),
        ] {
            assert_eq!(
                parse_process(&format!("1 2 {command}")),
                Some((1, 2)),
                "{command}"
            );
        }
    }

    #[test]
    fn ignores_what_only_mentions_the_client() {
        for command in [
            format!(r"{WINE} C:\windows\system32\explorer.exe /desktop"),
            format!(r"{WINE} Z:\a\cork.exe launch --client C:\Turbine\acclient.exe"),
            r"wine64 /a/cork.exe launch --client C:\Turbine\acclient.exe".into(),
            r"alembic exec --client-path C:\Turbine\acclient.exe".into(),
            r"alembic exec --mode wine --client-path C:\Turbine\acclient.exe".into(),
            r"alembic client start --wine /a/wine64 --client-path C:\AC\acclient.exe".into(),
            "/bin/zsh -c pgrep acclient.exe".into(),
            "/bin/zsh -c wine64 acclient.exe -h x".into(),
            "/bin/zsh -c ./acclient.exe -h x".into(),
            "vi acclient.exe".into(),
            "vi /a/acclient.exe".into(),
        ] {
            assert_eq!(parse_process(&format!("1 2 {command}")), None, "{command}");
        }
    }
}
