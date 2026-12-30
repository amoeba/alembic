# Alembic

![Alembic Logo](./crates/desktop/assets/logo.png)

Alembic is a cross-platform GUI and CLI Asheron's Call launcher supporting both [Decal](https://decaldev.com) and my own minimal Decal-lite reimplementation, [Alembic](#alembic).
This is the first Asheron's Call client launcher that runs natively on Linux and macOS that can inject Decal into a game client running under Wine.

## Status

It's not feature complete so here's what works today:

<table>
  <thead>
    <tr>
      <th></th>
      <th colspan="3" style="text-align: center">CLI</th>
      <th colspan="3" style="text-align: center">Desktop</th>
    </tr>
    <tr>
      <th>&nbsp;</th>
      <th>Launching</th>
      <th>Decal</th>
      <th>Alembic</th>
      <th>Launching</th>
      <th>Decal</th>
      <th>Alembic</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <th>Windows</th>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
    </tr>
    <tr>
      <th>Linux</th>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
    </tr>
    <tr>
      <th>macOS</th>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
      <td>✅</td>
    </tr>
  </tbody>
</table>

## Alembic

Tiny demonstration of using [retour-rs](https://github.com/Hpmason/retour-rs) to hook Asheron's Call client functions and [egui](https://www.egui.rs) to give all of that a UI.

Built for my curiosity.
This quickly got very out of hand.

![](./docs/screenshot_macos.png)

See the [Alembic Walkthrough](https://www.youtube.com/watch?v=Q9_YcRT3qpg) to see how it works.

## Features

- [x] Desktop GUI written in [egui](https://www.egui.rs)
  - [x] Complete Servers and Accounts management UI
  - [x] Shows ingame chat
  - [x] Shows game client network activity
  - [x] Cross-platform support, though it only works fully on Windows
- [x] CLI for launching and injecting from the command line
- [x] Settings system for persisting
- [x] RPC system for communicating between the game client and the GUI/CLI. In theory, the game client could be injected locally but controlled remotely.
- [x] Client Hooks
  - [x] Chat
  - [x] Networking
- [x] NSIS-based installer

## Settings

Your clients, servers, and accounts are stored in `config.json`. Account passwords are stored in plain text, so be careful about sharing this file. What Alembic remembers between runs, such as your current selections, is stored in `state.json`, which is safe to delete.

| Platform        | `config.json`                                     | `state.json`                                          |
| --------------- | ------------------------------------------------- | ----------------------------------------------------- |
| Linux and macOS | `$XDG_CONFIG_HOME/Alembic` or `~/.config/Alembic` | `$XDG_STATE_HOME/Alembic` or `~/.local/state/Alembic` |
| Windows         | `%APPDATA%\Alembic`                               | `%LOCALAPPDATA%\Alembic`                              |

## Source Code

The project is managed as a single Cargo Workspace with these subcrates:

- **cli:** CLI for launching game clients and injecting
- **cork:** Shim program to launch and inject game clients under Wine
- **desktop:** Cross-platform egui desktop application for launching game clients and injecting
- **dll:**: Source for for the injected DLL. Windows-only.
- **wall:** Prototype gpui launcher for macOS that shows every running client live. It has a workspace of its own. See [its README](./crates/wall/README.md).
- **libalembic:** Common and/shared functionality. Lots of code in here.

## Future Plans

- Initial release. I need to figure out what I consider a reasonable first release. If you'd like to help with testing, let me know.
- Improved network handling (i.e., convert/reassemble packets into game messages)
- Plugin system, e.g.,
  - Discord relay
  - Web server
- Refactor read-heavy shared state from Mutexes to RwLocks. Apparently this is better performance-wise.
- Hook up tracing/opentelemetry crates instead of the current spotty use of `println!`

## Installing from Source

With the [prerequisites](#prerequisites) in place, run this from a checkout:

```sh
cargo xtask install
```

This builds `alembic` (the CLI) and `cork.exe` (the helper it uses to launch the game) and installs both to Cargo's bin directory, usually `~/.cargo/bin`.
Run it again to update.

- `--dir <DIR>` installs somewhere else. Keep the two files together: `alembic` looks for `cork.exe` next to itself.
- `--debug` installs debug builds.

On macOS and Linux you also need Wine to launch the game.

### Prerequisites

This project is written in Rust.

On Windows, you need the 32-bit MSVC target installed:

```sh
rustup target add i686-pc-windows-msvc
```

On macOS and Linux, you need the MinGW toolchain for cross-compiling Windows binaries (cork, dll):

```sh
# macOS
brew install mingw-w64

# Debian/Ubuntu
sudo apt-get install gcc-mingw-w64-i686

# Add the Rust target
rustup target add i686-pc-windows-gnu
```

## Building

The workspace contains six crates:

- `desktop`: Desktop GUI (written in egui) - builds for native architecture
- `cli`: Command-line interface - builds for native architecture
- `tui`: Terminal UI - builds for native architecture
- `cork`: DLL injector utility - **always builds as 32-bit (i686-pc-windows-msvc)**
- `dll`: The injectable DLL - **always builds as 32-bit (i686-pc-windows-msvc)**
- `libalembic`: Common library code, used in the above crates

### Quick Start

Build everything with:

```sh
# Build all components (32-bit and native)
cargo xtask build

# Run the desktop app
cargo run --bin desktop

# Or build and run wall, the gpui launcher, with the cork and dll it needs
cargo xtask wall

# Or run it with DirectX demo clients already open
cargo xtask wall --demo
```

Add `--release` for release builds, or `-p <package>` to build only `cork`, `dll`, `desktop`, `cli`, `demo` or `wall`. `-p wall` builds cork and dll too. Without `-p`, wall isn't built: on macOS and Windows, its program would replace the CLI's, as their names differ only in case.

`cargo xtask dist` makes release builds of everything in a release, wall included, and puts them in `target/dist`.

The build task automatically:
1. Builds cork and dll for 32-bit Windows (i686-pc-windows-msvc, or i686-pc-windows-gnu on macOS and Linux)
2. Builds desktop and cli for your native architecture

### Manual Build

If you prefer to build manually:

```sh
# Build 32-bit components first
cargo build --target i686-pc-windows-msvc -p cork -p dll

# Then build native components
cargo build -p desktop -p cli
```

On macOS, build the 32-bit components with `cargo xtask build -p cork -p dll` instead.
Homebrew's MinGW can't link them with plain `cargo build`.

## Contributing

I'm open to contributions through filing issues, asking questions, or submitting pull requests.

Some good ways to contribute are:

- Help me with Rust: I was learning Rust while I wrote most of this so if you see things that could be improved, please let me know
- Improve data handling. For example, network messages aren't yet parsed into fragments or reconstructed into game messages.
- Make the UI nicer: For example, the packet UI could be way better.
