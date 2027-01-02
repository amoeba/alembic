pub mod acclient;
pub mod async_runtime;
pub mod characters;
pub mod client_config;
pub mod command_line;
pub mod community;
pub mod cork;
pub mod inject_config;
pub mod injector;
pub mod input_log;
pub mod launcher;
pub mod link;
pub mod msg;
pub mod rpc;
pub mod running;
pub mod scanner;
pub mod settings;
pub mod util;
pub mod validation;
pub mod win;

/// Defines how the game client should be launched
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LaunchMode {
    /// Launch using native Windows APIs (Windows only)
    Windows,
    /// Launch using Wine (macOS and Linux)
    Wine,
}
