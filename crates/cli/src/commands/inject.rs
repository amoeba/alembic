use anyhow::{Context, bail};
use libalembic::settings::SettingsManager;

pub fn inject() -> anyhow::Result<()> {
    use libalembic::settings::ClientConfigType;
    use std::process::Command;

    println!("Running cork to find and inject into acclient.exe...");
    println!();

    // Get selected client config and index
    let (client_config, client_idx) =
        SettingsManager::get(|s| (s.get_selected_client().cloned(), s.selected_client));

    let client_config = match client_config {
        Some(config) => config,
        None => {
            bail!(
                "No client selected. Use 'alembic config client select <index>' to select a client."
            );
        }
    };

    // Only Wine clients are supported for now
    let wine_config = match client_config {
        ClientConfigType::Wine(config) => config,
        ClientConfigType::Windows(_) => {
            bail!("Inject command currently only supports Wine clients");
        }
    };

    // Get selected DLL config for the selected client
    let dll_config = match client_idx {
        Some(idx) => SettingsManager::get(|s| s.get_client_selected_dll(idx).cloned()),
        None => None,
    };

    let dll_config = match dll_config {
        Some(config) => config,
        None => {
            bail!(
                "No DLL selected. Use 'alembic config client dll --client <index> select <dll_index>' to select a DLL for injection."
            );
        }
    };

    let cork_path = libalembic::cork::find_cork()?;

    println!("Client: {}", wine_config.name);
    if let Some(prefix) = wine_config.launch_command.env.get("WINEPREFIX") {
        println!("Wine prefix: {}", prefix);
    }
    println!("DLL: {}", dll_config.dll_path.display());
    if let Some(func) = &dll_config.startup_function {
        println!("Function: {}", func);
    }
    println!("Cork path: {}", cork_path.display());
    println!();

    // Run cork.exe under wine using the launch_command configuration
    let launch_cmd = &wine_config.launch_command;
    let mut cmd = Command::new(&launch_cmd.program);

    // Add pre-args (e.g., for flatpak: "run", "--command=wine", "net.lutris.Lutris")
    for arg in &launch_cmd.args {
        cmd.arg(arg);
    }

    // Set environment variables
    for (key, value) in &launch_cmd.env {
        cmd.env(key, value);
    }

    // Suppress Wine fixme debug spam unless the user explicitly set WINEDEBUG
    if !launch_cmd.env.contains_key("WINEDEBUG") {
        cmd.env("WINEDEBUG", "fixme-all");
    }

    cmd.arg(cork_path.to_str().context("Invalid cork path")?)
        .arg("inject")
        .arg("--dll")
        .arg(&dll_config.dll_path);
    if let Some(func) = &dll_config.startup_function {
        cmd.arg("--function").arg(func);
    }

    // Let cork write straight to the terminal. Capturing its output would delay
    // it until Wine's background processes, which share the pipes, exit too.
    let status = cmd
        .status()
        .context("Failed to execute cork.exe under wine")?;

    if !status.success() {
        bail!("Cork failed to inject the DLL ({status})");
    }
    Ok(())
}
