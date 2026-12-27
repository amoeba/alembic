//! Starts, lists and stops game clients, for everybody who works on this computer.
//!
//! Each client gets a name and a Wine prefix of its own, which is a copy that's deleted
//! when it's stopped. What's known about it is in a folder that everybody shares, so
//! that nobody stops somebody else's client, or starts more than the computer can take.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    net::UdpSocket,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use comfy_table::{Table, presets::NOTHING};
use libalembic::{
    client_config::{LaunchCommand, WineClientConfig},
    command_line::login_arguments,
    launcher::wine::{cork_command, wine_command},
    scanner::windows_to_unix_path,
    settings::{ClientConfigType, SettingsManager, get_state_dir},
};
use serde::{Deserialize, Serialize};

const START_TIME: Duration = Duration::from_secs(90);
const STOP_TIME: Duration = Duration::from_secs(15);
/// The first port to try for a server.
const FIRST_PORT: u16 = 9100;
/// How long a port is kept for whoever asked for it, before their server uses it.
const PORT_TIME: u64 = 10 * 60;
const MAX_VARIABLE: &str = "ALEMBIC_MAX_CLIENTS";
const DEFAULT_MAX: usize = 4;

#[derive(clap::Args)]
pub struct StartArgs {
    /// A name for the client, to stop it by. Letters, digits, - and _. Repeat it to start
    /// several, which either all start or none do
    #[arg(long = "name", value_name = "NAME", required = true)]
    names: Vec<String>,

    /// Server port
    #[arg(long)]
    port: u16,

    /// Server hostname
    #[arg(long, default_value = "127.0.0.1")]
    hostname: String,

    /// Account username, if you start one client [default: the client's name]
    #[arg(long, allow_hyphen_values = true)]
    account: Option<String>,

    /// Account password, for all of the clients. Others who use this computer can see it
    /// while the client runs, so use throwaway accounts
    #[arg(long, allow_hyphen_values = true)]
    password: String,

    /// The Wine prefix to copy [default: the selected client's]
    #[arg(long)]
    wine_prefix: Option<PathBuf>,

    /// Path to acclient.exe inside Wine [default: the selected client's]
    #[arg(long)]
    client_path: Option<PathBuf>,

    /// The wine64 to use [default: the selected client's, or wine64]
    #[arg(long)]
    wine: Option<PathBuf>,

    /// Bring the client to the front when it opens
    #[arg(long)]
    front: bool,

    /// If too many clients are running, wait up to this many seconds for a place
    #[arg(long, value_name = "SECONDS", default_value_t = 0)]
    wait: u32,

    /// Start even if too many clients are running, or memory is short
    #[arg(long)]
    force: bool,
}

/// Who started something.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Owner {
    /// Tells owners apart. Names don't, as they can change.
    id: String,
    name: String,
    project: String,
}

impl Owner {
    fn current() -> Result<Self> {
        let folder = std::env::current_dir()?;
        // The checkout, when there is one, so that it works from any folder in it.
        let root = folder
            .ancestors()
            .find(|folder| folder.join(".git").exists())
            .unwrap_or(&folder);
        Ok(Self::new(|name| std::env::var(name).ok(), root))
    }

    fn new(variable: impl Fn(&str) -> Option<String>, root: &Path) -> Self {
        let variable = |name| variable(name).filter(|value| !value.is_empty());
        let last = |path: &Path| match path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => path.display().to_string(),
        };
        // Several sessions of Sesh can share a folder.
        let project =
            variable("SESH_ROOT_PATH").map_or_else(|| last(root), |path| last(Path::new(&path)));
        if let Some(id) = variable("ALEMBIC_OWNER") {
            let name = id.clone();
            return Self { id, name, project };
        }
        match variable("SESH_SESSION_ID") {
            Some(id) => Self {
                name: variable("SESH_SESSION_NAME").unwrap_or_else(|| id.clone()),
                id,
                project,
            },
            None => Self {
                id: root.display().to_string(),
                name: last(root),
                project,
            },
        }
    }
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.name, self.project)
    }
}

#[derive(Serialize, Deserialize)]
struct Client {
    owner: Owner,
    server: String,
    account: String,
    /// How to run Wine in its prefix.
    wine: LaunchCommand,
    /// In seconds since 1970.
    started: u64,
    /// The process that's starting it, until it has started.
    starter: Option<u32>,
}

/// The folder that everybody shares.
struct Registry(PathBuf);

/// Keeps others from changing the registry until it's dropped.
struct Guard(#[allow(dead_code)] File);

impl Registry {
    fn open() -> Result<Self> {
        let folder = get_state_dir()?.join("running");
        fs::create_dir_all(folder.join("clients"))?;
        fs::create_dir_all(folder.join("ports"))?;
        // Processes are matched by their folders, which are real paths.
        Ok(Self(folder.canonicalize()?))
    }

    fn lock(&self) -> Result<Guard> {
        let file = File::create(self.0.join("lock"))?;
        file.lock()?;
        Ok(Guard(file))
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.0.join("clients").join(name)
    }

    fn prefix(&self, name: &str) -> PathBuf {
        self.folder(name).join("prefix")
    }

    fn save(&self, name: &str, client: &Client) -> Result<()> {
        write_json(&self.folder(name).join("client.json"), client)
    }

    fn load(&self, name: &str) -> Result<Client> {
        check_name(name)?;
        self.load_if_there(name)?
            .with_context(|| format!("There's no client called {name}. See `alembic client list`"))
    }

    fn load_if_there(&self, name: &str) -> Result<Option<Client>> {
        read_json(&self.folder(name).join("client.json"))
    }

    fn all(&self) -> Result<BTreeMap<String, Client>> {
        let mut all = BTreeMap::new();
        for entry in fs::read_dir(self.0.join("clients"))? {
            let entry = entry?;
            // Not there while another process is deleting the folder.
            if let Some(client) = read_json(&entry.path().join("client.json"))? {
                all.insert(entry.file_name().to_string_lossy().into_owned(), client);
            }
        }
        Ok(all)
    }
}

/// Through a temporary file, so nobody reads half of it.
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let new = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&new, serde_json::to_vec_pretty(value)?)?;
    Ok(fs::rename(new, path)?)
}

fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(json) => serde_json::from_slice(&json)
            .map(Some)
            .with_context(|| format!("Failed to read {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The name becomes a folder's.
fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 40
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte)),
        "Bad client name {name:?}: use up to 40 letters, digits, - and _"
    );
    Ok(())
}

/// The folders of names that only differ in case are the same on most Macs.
fn is_same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// A running game client, whoever started it.
struct Process {
    pid: u32,
    /// Its folder, which is in its Wine prefix.
    folder: PathBuf,
    /// In kilobytes.
    memory: u64,
}

fn processes() -> Result<Vec<Process>> {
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
        return Ok(fs::read_link(format!("/proc/{pid}/cwd")).ok());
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
    let before = &command[..end];
    let drive = before.find(":\\")?.checked_sub(1)?;
    // An option like --client-path can come right before it instead.
    let program = before[..drive].trim_end().rsplit(['/', ' ']).next()?;
    let ours = program.starts_with("wine") && !before.contains(".exe");
    ours.then_some((pid.parse().ok()?, memory.parse().ok()?))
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

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// Whether macOS is close to running out of memory.
fn is_memory_short() -> bool {
    cfg!(target_os = "macos")
        && output(Command::new("sysctl").args(["-n", "kern.memorystatus_vm_pressure_level"]))
            // 1 is normal, 2 is a warning, and 4 is critical. 2 is common.
            .is_ok_and(|level| level.trim() == "4")
}

/// What to launch: the selected client, with changes from the command line. Its prefix
/// is the one to copy.
fn source(args: &StartArgs) -> Result<WineClientConfig> {
    let saved = SettingsManager::get(|settings| {
        let only = (settings.clients.len() == 1).then(|| &settings.clients[0]);
        match settings.get_selected_client().or(only) {
            Some(ClientConfigType::Wine(client)) => Some(client.clone()),
            _ => None,
        }
    });
    let mut client = match (saved, &args.client_path) {
        (Some(client), _) => client,
        (None, Some(path)) => WineClientConfig {
            name: String::new(),
            client_path: path.clone(),
            launch_command: LaunchCommand::new("wine64"),
            dlls: vec![],
            selected_dll: None,
        },
        (None, None) => bail!(
            "No Wine client is selected. Use `alembic config client select`, or --client-path and --wine-prefix"
        ),
    };
    if let Some(path) = &args.client_path {
        client.client_path = path.clone();
    }
    if let Some(wine) = &args.wine {
        client.launch_command = LaunchCommand {
            program: wine.clone(),
            args: vec![],
            ..client.launch_command
        };
    }
    if let Some(prefix) = &args.wine_prefix {
        client
            .launch_command
            .env
            .insert("WINEPREFIX".into(), prefix.display().to_string());
    }
    Ok(client)
}

pub fn start(args: StartArgs) -> Result<()> {
    let port = args.port.to_string();
    ensure!(
        args.account.is_none() || args.names.len() == 1,
        "--account only works with one --name. Several clients use their names as accounts"
    );
    let account = |name: &str| args.account.clone().unwrap_or_else(|| name.to_owned());
    for (i, name) in args.names.iter().enumerate() {
        check_name(name)?;
        let mut before = args.names[..i].iter();
        ensure!(
            !before.any(|other| is_same_name(other, name)),
            "{name} is there twice"
        );
        // Cork checks this too, but only after a while.
        login_arguments(&args.hostname, &port, &account(name), &args.password)?;
    }

    let source = source(&args)?;
    // It names the original, which the clients would then run in.
    ensure!(
        !source
            .launch_command
            .args
            .iter()
            .any(|arg| arg.starts_with("--bottle")),
        "CrossOver can't run copies of its bottles. Use --wine with another Wine"
    );
    let prefix = source.prefix();
    let exe = windows_to_unix_path(&prefix, &source.client_path)?;
    ensure!(exe.exists(), "There's no client at {}", exe.display());

    let registry = Registry::open()?;
    let owner = Owner::current()?;
    let mut clients: BTreeMap<String, Client> = args
        .names
        .iter()
        .map(|name| {
            let mut wine = source.launch_command.clone();
            let copy = registry.prefix(name).display().to_string();
            wine.env.insert("WINEPREFIX".into(), copy);
            let client = Client {
                owner: owner.clone(),
                server: format!("{}:{port}", args.hostname),
                account: account(name),
                wine,
                started: now(),
                starter: Some(std::process::id()),
            };
            (name.clone(), client)
        })
        .collect();

    let max = match std::env::var(MAX_VARIABLE) {
        _ if args.force => usize::MAX,
        Ok(max) => max
            .parse()
            .with_context(|| format!("{MAX_VARIABLE} should be a number"))?,
        Err(_) => DEFAULT_MAX,
    };
    ensure!(
        clients.len() <= max,
        "The limit is {max} clients. Set {MAX_VARIABLE}, or use --force"
    );
    ensure!(
        args.force || !is_memory_short(),
        "This computer is almost out of memory. Use --force to start anyway"
    );
    let deadline = Instant::now() + Duration::from_secs(args.wait.into());
    while let Err(full) = reserve(&registry, &clients, max)? {
        ensure!(
            Instant::now() < deadline,
            "There's no room for {} more: the limit is {max}, and these are running:\n{full}\n\
             Use --wait to wait for one to stop, set {MAX_VARIABLE}, or use --force",
            clients.len()
        );
        std::thread::sleep(Duration::from_secs(1));
    }

    for name in &args.names {
        let Some(client) = clients.get_mut(name) else {
            continue;
        };
        let log = registry.folder(name).join("client.log");
        let started = copy(&prefix, &registry.prefix(name)).and_then(|()| {
            let mut cork = cork_command(&WineClientConfig {
                launch_command: client.wine.clone(),
                ..source.clone()
            })?;
            cork.args(["launch", "--client"])
                .arg(&source.client_path)
                .args(["--hostname", &args.hostname, "--port", &port])
                .args(["--account", &client.account, "--password", &args.password]);
            if !args.front {
                cork.arg("--background");
            }
            let pid = launch(&mut cork, &registry.prefix(name), &log)?;
            client.started = now();
            client.starter = None;
            // Somebody who's starting one too may have looked for processes just before
            // this one was there. Until they're done, it has to count as starting.
            let _guard = registry.lock()?;
            registry.save(name, client)?;
            Ok(pid)
        });
        match started {
            Ok(pid) => println!("Started {name} (process {pid})."),
            Err(error) => {
                // Its log is about to go, and that may say more.
                let log = fs::read_to_string(&log).unwrap_or_default();
                for (name, client) in &clients {
                    if let Err(error) = end(&registry, name, client) {
                        eprintln!("Couldn't clean up {name}: {error:#}");
                    }
                }
                let error = error.context(format!("Couldn't start {name}, so none are running"));
                return Err(match log.trim() {
                    "" => error,
                    log => error.context(log.to_string()),
                });
            }
        }
    }
    println!("Stop with `alembic client stop {}`.", args.names.join(" "));
    Ok(())
}

/// Take places for all of the clients at once. Otherwise, several people who each have
/// one of the two clients that they need could wait for each other forever. If there
/// aren't enough places, the inner error says who has them.
fn reserve(
    registry: &Registry,
    clients: &BTreeMap<String, Client>,
    max: usize,
) -> Result<Result<(), String>> {
    let _guard = registry.lock()?;
    let mut processes = processes()?;
    let mut running = Vec::new();
    for (name, client) in registry.all()? {
        let prefix = registry.prefix(&name);
        let process = processes
            .iter()
            .position(|process| process.folder.starts_with(&prefix))
            .map(|at| processes.swap_remove(at));
        if process.is_some() || is_starting(&client) {
            ensure!(
                !clients.keys().any(|new| is_same_name(new, &name)),
                "{name} is already running, for {}. Choose another name",
                client.owner
            );
            let time = duration(now().saturating_sub(client.started));
            running.push(format!("  {name}: {}, for {time}", client.owner));
        } else {
            // It crashed, or was closed in the game. The rest of its Wine processes can
            // still be running.
            end_processes(&prefix, &client)?;
            fs::remove_dir_all(registry.folder(&name))?;
        }
    }
    running.extend(processes.iter().map(|process| {
        let folder = short(&process.folder);
        format!("  process {}: {folder}", process.pid)
    }));
    if running.len().saturating_add(clients.len()) > max {
        return Ok(Err(running.join("\n")));
    }
    for (name, client) in clients {
        let folder = registry.folder(name);
        // Without a client.json, it's what's left of something that went wrong.
        if folder.exists() {
            fs::remove_dir_all(&folder)?;
        }
        fs::create_dir(&folder)?;
        registry.save(name, client)?;
    }
    Ok(Ok(()))
}

fn is_starting(client: &Client) -> bool {
    client.starter.is_some_and(|pid| {
        Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "command="])
            .output()
            .is_ok_and(|ps| String::from_utf8_lossy(&ps.stdout).contains("client start"))
    })
}

/// Copy a Wine prefix. Where the file system can, the copy shares disk space with the
/// original until one of them changes.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let how: &[&str] = if cfg!(target_os = "macos") {
        &["-cRp"]
    } else {
        &["-a", "--reflink=auto"]
    };
    // The source can be a link to a prefix.
    output(
        Command::new("cp")
            .args(how)
            .arg(from.canonicalize()?)
            .arg(to),
    )
    .context("Couldn't copy the Wine prefix")?;
    Ok(())
}

/// Run cork, and wait for the client that it starts in `prefix`.
fn launch(cork: &mut Command, prefix: &Path, log: &Path) -> Result<u32> {
    let log = File::create(log)?;
    cork.stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // So that Ctrl-C, or the end of a script, doesn't take the client with it.
    std::os::unix::process::CommandExt::process_group(cork, 0);
    let mut cork = cork.spawn().context("Failed to run Wine")?;

    let mut deadline = Instant::now() + START_TIME;
    let mut started = false;
    loop {
        let status = cork.try_wait()?;
        if status.is_some_and(|status| !status.success()) {
            bail!("Cork couldn't start the client");
        }
        if status.is_some() && !started {
            // The client is there by now, unless it has crashed.
            started = true;
            deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        }
        if let Some(process) = processes()?
            .iter()
            .find(|process| process.folder.starts_with(prefix))
        {
            // Cork still has to set the client up before it lets it run.
            if status.is_some() {
                return Ok(process.pid);
            }
        }
        ensure!(
            Instant::now() < deadline,
            if started {
                "The client closed right after it started"
            } else {
                "The client didn't start in time"
            }
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A client for `list`, which `--json` prints as it is.
#[derive(Serialize)]
struct Listed {
    /// None if it wasn't started with this.
    name: Option<String>,
    #[serde(flatten)]
    client: Option<Client>,
    /// Whether whoever is asking started it.
    mine: bool,
    prefix: PathBuf,
    pid: Option<u32>,
    memory_kb: Option<u64>,
    state: &'static str,
}

pub fn list(json: bool) -> Result<()> {
    let registry = Registry::open()?;
    let me = Owner::current()?;
    // Otherwise, one that starts in between could look closed.
    let _guard = registry.lock()?;
    let clients = registry.all()?;
    let mut processes = processes()?;
    let mut all = Vec::new();
    for (name, client) in clients {
        let prefix = registry.prefix(&name);
        let process = processes
            .iter()
            .position(|process| process.folder.starts_with(&prefix))
            .map(|at| processes.swap_remove(at));
        all.push(Listed {
            name: Some(name),
            mine: client.owner.id == me.id,
            prefix,
            pid: process.as_ref().map(|process| process.pid),
            memory_kb: process.as_ref().map(|process| process.memory),
            state: match process {
                _ if is_starting(&client) => "starting",
                Some(_) => "running",
                None => "closed",
            },
            client: Some(client),
        });
    }
    all.extend(processes.into_iter().map(|process| Listed {
        name: None,
        client: None,
        mine: false,
        prefix: prefix_of(&process.folder).to_owned(),
        pid: Some(process.pid),
        memory_kb: Some(process.memory),
        state: "running",
    }));
    if json {
        println!("{}", serde_json::to_string_pretty(&all)?);
        return Ok(());
    }
    if all.is_empty() {
        println!("No clients are running.");
        return Ok(());
    }

    let mut table = Table::new();
    table.load_style(NOTHING);
    table.set_header(["NAME", "OWNER", "SERVER", "PID", "UP", "MEMORY", "STATE"]);
    let or_dash = |value: Option<String>| value.unwrap_or_else(|| "-".into());
    for listed in all {
        let client = listed.client.as_ref();
        table.add_row([
            or_dash(listed.name),
            match client {
                Some(client) if listed.mine => format!("you: {}", client.owner),
                Some(client) => client.owner.to_string(),
                None => format!("not known, in {}", short(&listed.prefix)),
            },
            or_dash(client.map(|client| client.server.clone())),
            or_dash(listed.pid.map(|pid| pid.to_string())),
            or_dash(client.map(|client| duration(now().saturating_sub(client.started)))),
            or_dash(listed.memory_kb.map(memory)),
            listed.state.into(),
        ]);
    }
    println!("{table}");
    Ok(())
}

/// The Wine prefix that a folder is in.
fn prefix_of(folder: &Path) -> &Path {
    folder
        .ancestors()
        .find(|folder| folder.ends_with("drive_c"))
        .and_then(Path::parent)
        .unwrap_or(folder)
}

/// The same, with ~ for the home folder.
fn short(folder: &Path) -> String {
    let prefix = prefix_of(folder);
    match std::env::home_dir().and_then(|home| Some(prefix.strip_prefix(home).ok()?.to_owned())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => prefix.display().to_string(),
    }
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

fn memory(kilobytes: u64) -> String {
    format!("{} MB", kilobytes / 1024)
}

pub fn stop(names: Vec<String>, mine: bool, force: bool) -> Result<()> {
    let registry = Registry::open()?;
    let me = Owner::current()?;
    let clients = if mine {
        let mut clients = registry.all()?;
        clients.retain(|_, client| client.owner.id == me.id);
        clients
    } else {
        names
            .into_iter()
            .map(|name| registry.load(&name).map(|client| (name, client)))
            .collect::<Result<_>>()?
    };
    // Before stopping any of them.
    if let Some((name, client)) = clients
        .iter()
        .find(|(_, client)| client.owner.id != me.id && !force)
    {
        bail!(
            "{name} belongs to {}. Use --force if you're sure that they're done with it",
            client.owner
        );
    }
    if clients.is_empty() {
        println!("You have no clients to stop.");
    }
    for (name, client) in &clients {
        end(&registry, name, client).with_context(|| format!("Couldn't stop {name}"))?;
        println!("Stopped {name}.");
    }
    Ok(())
}

/// End everything in a client's Wine prefix, and delete it.
fn end(registry: &Registry, name: &str, client: &Client) -> Result<()> {
    let _guard = registry.lock()?;
    // It can have closed since, and somebody else can have taken its name.
    match registry.load_if_there(name)? {
        None => return Ok(()),
        Some(now) => ensure!(
            now.owner.id == client.owner.id,
            "{name} belongs to {} now",
            now.owner
        ),
    }
    end_processes(&registry.prefix(name), client)?;
    match fs::remove_dir_all(registry.folder(name)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn end_processes(prefix: &Path, client: &Client) -> Result<()> {
    let find = || -> Result<Option<u32>> {
        Ok(processes()?
            .iter()
            .find(|process| process.folder.starts_with(prefix))
            .map(|process| process.pid))
    };
    // Wine would make a new prefix if this one is only half there.
    if prefix.join("system.reg").exists() {
        let wine = WineClientConfig {
            name: String::new(),
            client_path: PathBuf::new(),
            launch_command: client.wine.clone(),
            dlls: vec![],
            selected_dll: None,
        };
        let mut deadline = Instant::now() + STOP_TIME;
        // Not a reason to keep the prefix, or nobody could start a client until it's fixed.
        if let Err(error) = output(wine_command(&wine).args(["wineboot", "--kill"])) {
            eprintln!("Warning: couldn't ask Wine to stop: {error:#}");
            deadline = Instant::now();
        }
        while let Some(pid) = find()? {
            if Instant::now() >= deadline {
                // This fails if it has just closed by itself.
                let _ = output(Command::new("kill").args(["-9", &pid.to_string()]));
                std::thread::sleep(Duration::from_secs(1));
                ensure!(find()?.is_none(), "Process {pid} won't stop");
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Port {
    owner: Owner,
    since: u64,
}

/// Print a port for a server that's free, along with the next one, which servers use too.
pub fn port() -> Result<()> {
    let registry = Registry::open()?;
    let _guard = registry.lock()?;
    let path = |port: u16| registry.0.join("ports").join(format!("{port}.json"));
    for port in (FIRST_PORT..u16::MAX).step_by(2) {
        let kept = read_json::<Port>(&path(port))?
            .is_some_and(|kept| now().saturating_sub(kept.since) < PORT_TIME);
        let free = |port| UdpSocket::bind(("127.0.0.1", port)).is_ok();
        if !kept && free(port) && free(port + 1) {
            let owner = Owner::current()?;
            let since = now();
            write_json(&path(port), &Port { owner, since })?;
            println!("{port}");
            return Ok(());
        }
    }
    bail!("No ports are free")
}

/// Who's using the mouse, the keyboard and the screen.
#[derive(Serialize, Deserialize)]
struct Screen {
    owner: Owner,
    why: String,
    since: u64,
}

#[derive(clap::Subcommand)]
pub enum ScreenCommands {
    /// Take your turn, or fail if it's somebody else's
    Take {
        /// What you're doing, for the others to see
        #[arg(long = "for", value_name = "WHAT")]
        why: String,

        /// Wait up to this many seconds for your turn
        #[arg(long, default_value_t = 0)]
        wait: u32,
    },
    /// End your turn
    Free {
        /// End somebody else's turn
        #[arg(long)]
        force: bool,
    },
    /// Show whose turn it is
    Who,
}

pub fn screen(command: ScreenCommands) -> Result<()> {
    let registry = Registry::open()?;
    let path = registry.0.join("screen.json");
    let me = Owner::current()?;
    let describe = |screen: &Screen| {
        let time = duration(now().saturating_sub(screen.since));
        format!(
            "{} has the screen, for {time}: {}",
            screen.owner, screen.why
        )
    };
    match command {
        ScreenCommands::Take { why, wait } => {
            let deadline = Instant::now() + Duration::from_secs(wait.into());
            loop {
                {
                    let _guard = registry.lock()?;
                    match read_json::<Screen>(&path)? {
                        Some(screen) if screen.owner.id != me.id => {
                            ensure!(Instant::now() < deadline, "{}", describe(&screen));
                        }
                        _ => {
                            let (owner, since) = (me, now());
                            write_json(&path, &Screen { owner, why, since })?;
                            println!("It's your turn. End it with `alembic client screen free`.");
                            return Ok(());
                        }
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        ScreenCommands::Free { force } => {
            let _guard = registry.lock()?;
            match read_json::<Screen>(&path)? {
                None => println!("Nobody has the screen."),
                Some(screen) => {
                    ensure!(
                        force || screen.owner.id == me.id,
                        "{}. Use --force if you're sure that they're done",
                        describe(&screen)
                    );
                    fs::remove_file(&path)?;
                    println!("The screen is free.");
                }
            }
        }
        ScreenCommands::Who => match read_json::<Screen>(&path)? {
            Some(screen) => println!("{}", describe(&screen)),
            None => println!("Nobody has the screen."),
        },
    }
    Ok(())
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
        ] {
            assert_eq!(parse_process(&format!("1 2 {command}")), None, "{command}");
        }
    }

    #[test]
    fn names_are_safe_folders() {
        assert!(check_name("trade-ann_2").is_ok());
        for name in ["", ".", "..", "a/b", "a b", "é", &"a".repeat(41)] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn knows_whose_a_client_is() {
        let owner = |variables: &[(&str, &str)]| {
            let find = |name: &str| {
                let found = variables.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| value.to_string())
            };
            Owner::new(find, Path::new("/dev/gromnie"))
        };
        let plain = owner(&[]);
        assert_eq!(plain.id, "/dev/gromnie");
        assert_eq!(plain.to_string(), "gromnie (gromnie)");

        let sesh = [
            ("SESH_SESSION_ID", "1"),
            ("SESH_SESSION_NAME", "Trade"),
            ("SESH_ROOT_PATH", "/dev/alembic"),
        ];
        let session = owner(&sesh);
        assert_eq!(session.id, "1");
        assert_eq!(session.to_string(), "Trade (alembic)");

        let chosen = owner(&[sesh[0], sesh[1], sesh[2], ("ALEMBIC_OWNER", "me")]);
        assert_eq!(chosen.id, "me");
    }

    #[test]
    fn a_name_can_change_hands() {
        let folder = std::env::temp_dir().join(format!("alembic-running-{}", std::process::id()));
        fs::create_dir_all(folder.join("clients")).unwrap();
        let registry = Registry(folder.clone());
        let client = |id: &str| Client {
            owner: Owner::new(|name| (name == "ALEMBIC_OWNER").then(|| id.into()), &folder),
            server: "127.0.0.1:9000".into(),
            account: "a".into(),
            wine: LaunchCommand::new("wine64"),
            started: 0,
            starter: None,
        };
        let clients = |id: &str| BTreeMap::from([("ann".to_string(), client(id))]);
        reserve(&registry, &clients("me"), usize::MAX)
            .unwrap()
            .unwrap();
        assert!(reserve(&registry, &clients("them"), 0).unwrap().is_err());
        // Mine isn't running, so its name is free.
        reserve(&registry, &clients("them"), usize::MAX)
            .unwrap()
            .unwrap();
        assert!(end(&registry, "ann", &client("me")).is_err());
        assert_eq!(registry.load("ann").unwrap().owner.id, "them");
        end(&registry, "ann", &client("them")).unwrap();
        end(&registry, "ann", &client("them")).unwrap();
        assert!(registry.load("ann").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn says_how_long() {
        assert_eq!(duration(59), "59s");
        assert_eq!(duration(3599), "59m");
        assert_eq!(duration(3661), "1h 1m");
    }
}
