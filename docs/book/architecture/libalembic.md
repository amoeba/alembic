# libalembic

The libalembic crate contains common and shared functionality used across all components.

## Key Components

- **RPC System** - Communication between game client and GUI/CLI
  - Built on [tarpc](https://docs.rs/tarpc/)
  - JSON-based message transport
  - TCP networking

- **Settings System** - Persistent configuration management
  - Accounts and servers configuration
  - User preferences

- **Launching** - `launcher::Launch` starts a game client from any program
  - Logs in with a password, or with a login ticket for servers that take them
  - Prints nothing, and returns the client's process ID or what went wrong
  - Needs the `cork.exe` of the same version

- **Networking** - Network packet handling
  - Capture and filtering
  - Message parsing (work in progress)

## Architecture

The shared library abstracts common concerns so other crates can focus on their specific domain (CLI, Desktop, DLL injection).
