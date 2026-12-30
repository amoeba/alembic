# Test client

A small stand-in for the game: a real 32-bit Direct3D 9 program, like `acclient.exe`, that needs no game files, server, account or injection. Use it to work on finding, capturing and sending input to clients.

It draws a spinning cube, a crosshair where it thinks the mouse is, a square where each of the last 8 clicks went down (green for left, red for right, blue for others) with a line to where it came up, and a panel with the graphics card, size, frame rate, frame number and, while it's active, the latest input. A frame number that stops, or a crosshair in the wrong place, shows what's broken.

## Running

From the repository root:

```sh
cargo xtask build -p cork -p testclient
WINEPREFIX=~/.wine wine target/i686-pc-windows-gnu/debug/testclient.exe
```

Run it again for more clients. The [gpui launcher](../wall/README.md) shows them all while it's running, if they're in **the same Wine prefix, with the same Wine**, as the game client chosen in its settings, since that's where it runs `cork relay`.

To try input without a launcher, run the relay yourself. It prints each client's PID, and takes lines of `<pid> <message> <wparam> <lparam>`:

```sh
wine target/i686-pc-windows-gnu/debug/cork.exe relay
```

| Option         | Meaning                                       | Default   |
| -------------- | --------------------------------------------- | --------- |
| `-a NAME`      | A name to show in the panel                   |           |
| `-size WxH`    | Size of the picture                           | `800x600` |
| `-fps N`       | Frames a second while active                  | `60`      |
| `-idle-fps N`  | Frames a second while inactive, like the game | `10`      |
| `-log-fps`     | Print the frame rate every second             |           |

It ignores the game's other arguments.

| Input                    | Action                                    |
| ------------------------ | ----------------------------------------- |
| Drag with right button   | Turn the cube                             |
| Wheel                    | Zoom                                      |
| F2                       | Switch between 800x600 and 1024x768       |

## Checking input

It prints its size whenever that changes, such as `size 800 600`, and every input message it gets, such as `input 32 left down 400,300`: its PID, and what happened where, in its own pixels. The gpui launcher logs what it sends in the same words, so whatever differs was lost or changed on the way:

```sh
wine target/i686-pc-windows-gnu/debug/testclient.exe > client.log
WALL_LOG=input cargo run 2> wall.log # in crates/wall, then play the client
diff <(grep '^input 32 ' wall.log | grep -v -e active -e focus) \
  <(tr -d '\r' < client.log | grep '^input ' | grep -v -e active -e focus)
```

That leaves out focus, since Windows sends the client some of those messages itself. Keep the mouse off the client's own window, since it also prints what it gets from there.

`input.py` checks the way there without a launcher. It starts a client and the real relay, sends every kind of input, and fails if anything arrives differently or the relay gets its size wrong. A high DPI in the prefix checks that with newer versions of Wine, which enlarge its window:

```sh
python3 crates/testclient/input.py
```

## What it doesn't do

- Launch from a launcher: `cork launch --multi` patches code that's only in `acclient.exe`, so it refuses this. Start it yourself.
- Have characters, vitals or chat. Those come from the game's memory and Alembic's DLL. For them, use the gpui launcher's `--fake`.

## Injecting

`examples/hooked.rs` is another stand-in, with nothing to look at. It has functions at the addresses that Alembic's DLL hooks in the game, and calls them as the game does, so the DLL works in it. It says in chat what it draws every frame, and is in mouse look every other second. When it's made to type a command, it says so in chat and gets it back as a tell.

`injection.py` uses it to put the DLL into a running client and take it out again many times, with the real relay. It also has it type commands, and hide the UI and the world. Use a **32-bit prefix** of its own, as a 64-bit one has something else at those addresses:

```sh
cargo xtask build -p cork -p dll -p testclient -- --bins --lib --example hooked
export WINEPREFIX=/tmp/hooked-prefix WINEARCH=win32
wineboot -i
wineserver -p300
python3 crates/testclient/injection.py
```

## Opening without taking the keyboard

`src/bin/opening.rs` stands in for how the game opens its window. It has the game's own code for that, at the same addresses, so `cork launch` can patch and start it like the game. It only draws a background. If `OPENING_LOG` is set, it prints to that file.

`opening.py` uses it to check that clients opened with `cork launch --inactive` leave the keyboard alone until they're clicked. It types and clicks, so give it a display of its own. Window managers differ in what they focus, so it needs one of those too:

```sh
cargo build --target i686-pc-windows-gnu -p cork -p testclient
Xvfb :99 -screen 0 1600x1000x24 &
export DISPLAY=:99
xfwm4 &
python3 crates/testclient/opening.py
```

It can't check GNOME on Wayland, which doesn't let it type.

On macOS, `opening.swift` does the same for `cork launch --inactive-on-mac`, and checks that clients don't come to the front. It needs Xcode's command line tools, and your terminal needs permission for Accessibility and Screen Recording. It uses the real mouse and keyboard, so leave those alone for a minute. It stops if another program comes to the front:

```sh
cargo xtask build -p cork -p testclient
WINE=wine64 swift crates/testclient/opening.swift
```

## Tests

The tests are Windows programs too, so they need Wine:

```sh
CARGO_TARGET_I686_PC_WINDOWS_GNU_RUNNER=wine cargo test --target i686-pc-windows-gnu -p testclient
```
