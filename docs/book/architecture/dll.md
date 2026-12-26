# DLL

The DLL crate is the injectable DLL that hooks into the Asheron's Call client.

## Technologies

- [retour-rs](https://github.com/Hpmason/retour-rs) - Function hooking
- [egui](https://www.egui.rs) - User interface

## Features

- Hooks Asheron's Call client functions
- Chat interception
- Network packet capture
- In-game UI rendering

## Reporting to a launcher

If the client was started with `ALEMBIC_LINK` set to a local address, the DLL connects there instead of to the desktop app, and sends one JSON report per line: chat, vitals and coordinates. The format is in `libalembic/src/link.rs`. Each client says which process it is, so one launcher can listen to many. This doesn't capture packets.

`hooks/frame` runs once a frame on the game's main thread, the only place where it's safe to call the client's own functions. Those calls are in `game.rs`. Actions in the game would belong there too, but there are none yet.

`hooks/input` lets the launcher do mouse look, which the client normally does by reading and moving the real mouse. The launcher sends how far the mouse has moved instead.

## Platform

- ⚠️ **Windows only** - Builds as 32-bit (i686-pc-windows-msvc)
