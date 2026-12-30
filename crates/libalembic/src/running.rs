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
    let end = command.to_ascii_lowercase().find("acclient.exe")?;
    let ours = runs_under_wine(&command[..end]);
    ours.then_some((pid.parse().ok()?, memory.parse().ok()?))
}

/// Whether what's before a program's name in a command means that Wine is running it.
fn runs_under_wine(before: &str) -> bool {
    if before.contains(".exe") {
        return false;
    }
    let is_wine = |command: &str| {
        let program = command.trim_end().rsplit(['/', ' ']).next();
        program.is_some_and(|program| program.starts_with("wine"))
    };
    match before.find(":\\").and_then(|colon| colon.checked_sub(1)) {
        // On Linux, Wine can leave itself out.
        Some(0) => true,
        // An option like --client-path can come right before it instead.
        Some(drive) => is_wine(&before[..drive]),
        // It was started from its own folder. A shell that was told to do that isn't it.
        None => before.is_empty() || (is_wine(before) && !before.contains(" -")),
    }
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
            r"C:\Turbine\Asheron's Call\acclient.exe -h x".into(),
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
            "vi acclient.exe".into(),
        ] {
            assert_eq!(parse_process(&format!("1 2 {command}")), None, "{command}");
        }
    }
}
