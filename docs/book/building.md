# Building

## Prerequisites

This project is written in Rust.

### Windows

Install the 32-bit MSVC target:

```sh
rustup target add i686-pc-windows-msvc
```

### macOS

Install MinGW toolchain for cross-compiling Windows binaries:

```sh
brew install mingw-w64

# Add the Rust target
rustup target add i686-pc-windows-gnu
```

### Linux

Install MinGW toolchain for cross-compiling Windows binaries:

```sh
# Debian/Ubuntu
sudo apt-get install gcc-mingw-w64-i686

# Add the Rust target
rustup target add i686-pc-windows-gnu
```

## Build Instructions

### Quick Start

Build everything with:

```sh
# Build all components (32-bit and native)
cargo xtask build

# Run the desktop app
cargo run --bin desktop
```

Add `--release` for release builds, or `-p <package>` to build only `cork`, `dll`, `desktop`, `cli` or `testclient`.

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

## Build Artifacts

Build artifacts are placed in the `target/` directory. The layout is:

- `target/i686-pc-windows-msvc/` - 32-bit Windows binaries
- `target/debug/` or `target/release/` - Native platform binaries
