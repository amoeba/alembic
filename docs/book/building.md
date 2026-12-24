# Building

## Prerequisites

This project is written in Rust.

### Windows

Install the 32-bit MSVC target:

```sh
rustup target add i686-pc-windows-msvc
```

### Linux

Install MinGW toolchain for cross-compiling Windows binaries:

```sh
# Debian/Ubuntu
sudo apt-get install gcc-mingw-w64-i686

# Add the Rust target
rustup target add i686-pc-windows-gnu
```

### All Platforms

Install cargo-make for the build system:

```sh
cargo install cargo-make
```

## Build Instructions

### Quick Start

Use cargo-make to build everything:

```sh
# Build all components (32-bit and native)
cargo make build

# Run the desktop app
cargo run --bin desktop
```

The build task automatically:
1. Builds cork and dll for 32-bit Windows (i686-pc-windows-msvc)
2. Builds desktop and cli for your native architecture

### Manual Build

If you prefer to build manually:

```sh
# Build 32-bit components first
cargo build --target i686-pc-windows-msvc -p cork -p dll

# Then build native components
cargo build -p desktop -p cli
```

## Build Artifacts

Build artifacts are placed in the `target/` directory. The layout is:

- `target/i686-pc-windows-msvc/` - 32-bit Windows binaries
- `target/debug/` or `target/release/` - Native platform binaries

## Windows Installer

The installer is built with [NSIS](https://nsis.sourceforge.io) 3 from release builds, so build those on Windows first:

```sh
cargo build --release --target i686-pc-windows-msvc -p cork -p dll
cargo build --release -p desktop
```

Then compile the script from its own directory:

```sh
cd crates/desktop/installer
makensis installer.nsi
```

This creates `alembic-installer.exe` in the same directory.

`makensis` also runs on macOS (`brew install makensis`), which is handy for checking changes to the script.
The files it packages still have to be in `target/`, at the paths used in the script.
If it crashes with `std::bad_alloc`, your shell is using the C locale. Use a UTF-8 one:

```sh
LC_ALL=en_US.UTF-8 makensis installer.nsi
```
