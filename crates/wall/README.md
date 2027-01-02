# Alembic (gpui prototype)

A prototype launcher, built with [gpui](https://gpui.rs), that shows every running client live. Click a client to play it inside the launcher. It runs on macOS, Linux and Windows.

The first time you run it, a wizard sets it up. It shares its settings with Alembic's desktop app and command line, so if you've used those, you're already set up.

## Running

Install [MinGW](../../README.md#prerequisites), then run this from the repository root or this directory:

```sh
cargo xtask wall --release
```

This also builds cork and Alembic's DLL, and stops if it can't. Arguments for wall go after `--`, such as `cargo xtask wall -- --demo 12`. To build without running, use `cargo xtask build -p wall`.

To open a few [DirectX demo clients](../demo/README.md) and then start wall:

```sh
cargo xtask wall --demo    # 6 clients
cargo xtask wall --demo 2
```

This builds cork, Alembic's DLL and the demo, then starts wall with a fake demo config instead of your own servers and accounts. Once wall's relay is ready it starts the demo clients through cork, so they stay in the background, using the Wine and prefix of the game client selected in Alembic's settings.

Wall has its own workspace and lockfile, so you can also use Cargo from this directory:

```sh
cd crates/wall
cargo run --release
```

On macOS and Linux, this also builds cork and Alembic's DLL, which are in the main workspace, and stops if it can't. `cargo build` doesn't, so if you start the program yourself, run `cargo xtask build -p cork -p dll` from the repository root first, with `--release` if wall is a release build.

On Windows, `cargo run` doesn't build them either, so always do that first. You need Rust's MSVC toolchain, and Visual Studio's C++ build tools with a Windows SDK, instead of MinGW. There's no Wine: cork runs directly.

On macOS and Windows, wall (`Alembic`) and the command line (`alembic`) have the same file name, as case doesn't matter there. Both are built in `target/debug` or `target/release`, so whichever was built last replaces the other.

On macOS, `cargo run` puts the launcher in `Alembic.app`, next to the program it built, and runs that. This is how it gets its own entry under Screen Recording, instead of using your terminal's. It keeps the permission when you rebuild, but that's because macOS recognizes it only by its identifier, which any other program could claim. So don't give out this build. Running `target/release/Alembic` directly still uses the terminal's permission.

Set `WALL_LOG=1` to log events, frame rate and delay. `WALL_LOG=input` also logs every click, key and other input sent to a client, with positions in the client's own pixels. That includes anything you type, even passwords. The [demo](../demo/README.md#checking-input) prints what it gets in the same words.

What each client you launch prints, and when its output ends, is logged to `wall-logs`, next to Alembic's `state.json`. Passwords are left out, each log keeps up to 8 MB of output, and old logs are deleted.

### Setting up

The wizard goes through the game client, [the game's settings](#the-games-settings), permission to record the screen on macOS, servers and accounts. **Skip Setup** leaves at any step. Either way, `is_configured` is set in Alembic's `state.json`, so that neither launcher's wizard opens again by itself. Open it again with **Alembic → Setup Assistant…** on macOS, or change the same things in **Settings**. That's in the **Alembic** menu on macOS. On Linux, click the gear in the title bar, or in the status bar if your desktop draws the title bar or you're in fullscreen. On Windows, it's in the status bar.

It looks for `acclient.exe` in:

- `~/.wine`, `$WINEPREFIX`, and folders in `~`, `~/Games`, `~/Wine`, `~/wineprefixes` and `~/.local/share/wineprefixes`
- CrossOver, Whisky, PlayOnMac and Heroic's prefixes
- apps made with Sikarugir, Kegworks or Wineskin
- any other prefix that Spotlight knows about

On Windows, it looks in the usual folders on `C:`. If it misses yours, choose the client's folder.

In each prefix it picks the final (2016) client over older copies, and it uses the Wine that the prefix belongs to. If it still misses yours, choose the prefix, its app, or `acclient.exe` yourself. This is in `libalembic/src/scanner`, and the desktop app and `alembic` command use it too.

### The game's settings

**Settings → Game Settings**, and the wizard, check the settings file that the game uses, which is usually `Documents\Asheron's Call\UserPreferences.ini`:

- **Settings aren't in iCloud** (macOS only). Wine makes a prefix's Documents a link to yours. If iCloud syncs that, macOS can remove the game's settings from this Mac to save space. The game then starts without them, in full screen.
- **Settings can be read.** There's a file, and it's on this computer.
- **Full screen is off:** `FullScreen=False` under `[Display]`.
- **Each client uses its own port:** `ComputeUniquePort=True` under `[Net]`, for running several.

A setting that isn't in the file counts as wrong. They're checked again whenever a client is launched, opens or closes, and when you come back to the launcher. If something's wrong, the status bar says so, but clients still launch. Click it to open the checks.

Nothing is changed until you click **Fix**. That needs every client that uses the same settings to be closed, even one you started elsewhere, because the game can save its own copy over them. For iCloud, **Fix** replaces the prefix's link with a folder of its own, and copies `Asheron's Call` into it. Your own Documents folder isn't changed, but other programs in that prefix no longer see it. To link it again, use **Desktop Integration** in `winecfg`.

macOS may ask whether Alembic can use your Documents folder. If you don't allow it, the settings can't be checked.

### The client list

The sidebar lists every account on every server, plus any client that was started elsewhere. Click a running client to play it, or a stopped account to pick it for launching. To pick several, even across servers, click them with `⌘` held, or `Ctrl` on Linux and Windows. Click with `Shift` held to pick everything from the last one you clicked, except running clients. A plain click drops what was picked before. The rail down the left edge narrows the list to one server, and a green dot marks those with clients running. No client starts by itself, and you choose the character in the client.

- **All, Running, Stopped** filter the list.
- **View** groups it by server or status, or not at all. It also orders it by config, name or lowest health. Health comes from Alembic's DLL (see [below](#vitals-coordinates-and-chat)), and clients without it go last.
- Click a group's heading to fold it.

This only changes the sidebar: the wall always shows every running client, sorted by account name, with those started elsewhere last. The number beside a client is its tile's. Your choices are saved in `wall.json`, next to Alembic's `state.json`.

Right-click for more:

- **An account that isn't running:** launch only that one, with or without the relay this once, or pick it.
- **A group's heading, or a server on the rail:** launch or pick every account in it that isn't running. **Launch All** leaves what you've picked in other groups.
- **A running client**, in the list or on the wall: play it, show its chat, recall its character, inject or eject the relay, or close it. Chat and recalls need the relay, and recalls need a character in the world.

### New versions

Wall looks for a newer release on GitHub when it starts, and every six hours, the same way as **Check for Updates…** below. If there is one, a notice stays in the bottom right corner until you dismiss it. It's hidden while you play a client, and dismissing it lasts until you quit. `--demo` shows a made-up one.

### Signing in without passwords

The round picture at the bottom of the server rail is who you're signed in as, for servers that let you play with an identity you already have, such as a Bluesky account. Click it to sign in in your browser. While you do, clicking it offers to cancel. After that, clicking it offers:

- **Create Account…**, on any server that the [sign-in website](https://zefir.treestats.net) knows. This opens **Accounts** in **Settings**, which lists yours. An account from another computer is added the same way.
- **Sign Out**. Your accounts stay yours, but aren't listed until you sign in again.

These accounts are in the sidebar with the others. Each launch gets its own login ticket from the website, without the browser.

This is the same login as the command line's `alembic account`, so signing in, signing out or creating an account in one shows up in the other within a few seconds. See [Playing Without Passwords](../../docs/book/signing-in.md). To type a code from a browser on another computer, use `alembic account login`.

Your picture is the one on Bluesky, which the launcher asks for by your DID, your identity's public ID. It's kept in Alembic's state folder, so it's there at once the next time and offline too, and a new one replaces it when the launcher starts. Without one, it's the first letter of your name.

### Launching without the relay

Tick **Launch without Relay** to launch clients without Alembic's DLL, such as to see whether it's behind a problem. They have no vitals, chat or commands until you click **Inject**, but you can still see and play them, except that turning the camera by holding the right button doesn't work properly, as the client then follows and moves the real mouse. A DLL chosen in Alembic, like Decal, is still injected.

On Linux, **Graphics**, under **Game Client** in **Settings**, is what draws the game in clients you launch:

- **Automatic** follows any `d3d9` override you set in Wine or in the client's launch settings. If there's none, it uses DXVK if that's installed in the Wine prefix, as Lutris does by default, and otherwise Wine's own Direct3D. If DXVK is installed but doesn't work on your GPU, choose **Wine**.
- **DXVK** always uses DXVK. It has to be installed in the prefix already, as Alembic doesn't install it, and your GPU needs a 32-bit Vulkan driver.
- **Wine** always uses Wine's own Direct3D, even if DXVK is installed.

### Built-in demo clients

To work on the launcher itself, run it with pretend clients. This needs no Wine, MinGW, server, settings or screen recording permission:

```sh
cargo run -- --demo    # 6 clients
cargo run -- --demo 12
cargo run -- --demo setup # as if for the first time
```

Each one draws the input it gets: a crosshair where it thinks the mouse is, the keys being held, recent messages, and a chat box (press Return). Walk with WASD or the arrow keys, turn by dragging with the right button, and zoom with the wheel. As with the game, they slow down when idle, change size after you click Enter, and take a moment to launch from the sidebar. "Broken account" always fails to launch. You're signed in as `bob.fake`, and creating an account called "taken" fails.

On Linux and Windows they're blank, and don't do any of that yet. Set `WALL_LOG=1` to see the messages they get instead. Holding the right button does start mouse look.

The **Map** page has a pretend island and dungeon. To see the real ones, set `WALL_MAP_DATA` to the folder of a game client, with its `.dat` files.

How you set up the client list is remembered only until you quit. The clients are in `src/demo`, behind the same `Backend` as real clients.

### The DirectX demo

`--demo` replaces the whole backend with the built-in demo clients. To exercise the real one (`cork relay`, window capture and input) without the game or a server, use `cargo xtask wall --demo` or the [demo](../demo/README.md), a small Direct3D 9 program that runs under Wine, or directly on Windows.

### Keys

| macOS           | Linux and Windows                 | Action                                     |
| --------------- | --------------------------------- | ------------------------------------------ |
| `⌘1`–`⌘9`       | `Ctrl+Alt+1`–`Ctrl+Alt+9`         | Play a client                              |
| `⌘E`            | `Ctrl+Alt+E`                      | Back to the wall, or play the first client |
| `⌘[` and `⌘]`   | `Ctrl+Alt+[` and `Ctrl+Alt+]`     | Previous and next client                   |
| `⌘W`            | `Ctrl+Alt+W`                      | Close the client being played              |
| `⌘L`            | `Ctrl+Alt+L`                      | Launch the accounts you've picked          |
| `⌘U`            | `Ctrl+Alt+U`                      | Hide the UI, or show it again              |
| `⌘G`            | `Ctrl+Alt+G`                      | Hide the 3D world, or show it again        |
| `⌘,`            | `Ctrl+Alt+,`                      | Settings                                   |

`⌘W` closes Settings when that's in front. On Linux and Windows, `Ctrl+Alt+W` does.

**All Clients** also goes back to the wall, and **Vitals**, **Chat** and **Map** beside it open those pages (see below). They're in the title bar on Linux, and in the status bar on macOS, Windows and in fullscreen.

On macOS, these and the usual shortcuts are in the menu bar. While you play, the game gets every key without `⌘`, or on Linux and Windows without `Ctrl+Alt` or `Super`. On Windows, `Alt+F4` closes the launcher, and what you type with `AltGr` goes to the game even where that's `Ctrl+Alt` and a shortcut's key. It does see `Ctrl` and `Alt` themselves being pressed.

Closing a client, with the shortcut or its menu, asks first. Until you answer, the game gets no input. `Tab` moves between the buttons, `Return` presses the one that's highlighted, which is **Cancel** at first, and `Escape` cancels.

Quitting while clients are connected asks too: **Quit Now** leaves them running, **Close All Clients** asks every client to close and then quits, and **Cancel** stays. It uses the same keys as closing a client.

On X11, unlike Wayland, mouse look stops at the edge of the screen.

**Alembic → Check for Updates…** compares this version with the releases on GitHub, betas included. It only checks when you ask.

### Vitals, coordinates and chat

**Vitals** lists every character's health, stamina and mana, and its coordinates while it's outdoors. Click one to play it. **Chat** has the last 1000 lines from every client's chat window, or only one client's. A client's chat is forgotten when it closes. These come from Alembic's DLL, which clients started from the launcher have if `alembic.dll` was built.

Pick one client on the **Chat** page to type commands into it, or to recall it with **Lifestone**, **Marketplace**, **House** or **Hometown**. **Reply** answers the last player who sent a client a tell. Only commands, which start with `@` or `/`, are typed, since the game says anything else out loud. The game answers in chat if a command doesn't work.

**Eject** on the Vitals page takes the DLL out of a running client, which carries on without it, and **Inject** puts it in, even into a client that was started elsewhere. So you can rebuild the DLL and try it without restarting the client:

```sh
cargo xtask build -p dll
```

Ejecting fails if another DLL has since hooked the same functions, and changes nothing then.

### Hiding the UI and the world

**UI** and **World** in the status bar switch off drawing the game's UI and its 3D world. They're for the client being played, or for all of them while none is. If some clients have a part hidden and some don't, its switch only has an outline, and the first click shows it in all of them. To change only one client from the wall, right-click it.

A hidden UI is only out of sight. It still works, and still takes clicks where it is. The character screen always shows it. The world is the most work to draw, so hiding it saves the most, above all in idle clients. Without it, the background is black (with both hidden, the launcher says so in the picture), characters carry on as usual, and the client draws at most 60 frames a second.

Clients stay like that until you switch it back, eject the DLL or close them. Newly launched clients show everything. This needs Alembic's DLL.

### Map

**Map** shows where every character is: on a map of Dereth, or on a floor plan of the dungeon it's in. Pick a character in the list to follow it from one to the other, or **Dereth** for the whole land. Drag to move the map and scroll to zoom. **Reset** goes back to following. Click a character on the map to play it.

A floor plan shows the character's level over the others, and the buttons in the corner show another one. Characters in buildings stay on the map of the land, except in rooms from which the outside can't be seen, like basements.

The maps are drawn from `client_cell_1.dat` and `client_portal.dat`, in the folder of the game client that's set up. Those files are only read. Where characters are comes from Alembic's DLL. Older versions of it don't say which way a character faces, or where it is indoors, so it's only in the list then.

## How it works

- **Launching:** `cork launch --multi` opens the DAT files read-only and skips the client's check for another running client. The check is only patched in the final (2016) `acclient.exe`.
- **Video:** ScreenCaptureKit, XComposite on Linux or Windows.Graphics.Capture captures each client's window, even behind other windows, and gpui draws the frames without copying them off the GPU. It takes at most 60 frames a second from a client, even on faster displays. While no client is being played, it redraws for new frames at most 20 times a second, so that many clients don't redraw the window many times as often.
- **Input:** `cork relay` runs in the same Wine prefix and sends clients window messages, which is where the client gets all of its mouse and keyboard input. Clients don't need to be focused, and nothing is injected for this.
  The status bar shows whether the relay is connected. If it stops, clients keep running but the launcher can't see or control them. It's started again by itself, unless it never got going or stopped within 10 seconds. Then **Restart** in the status bar tries again.
- **Characters:** `cork relay` reads each client's character list and current screen from its memory, for the final (2016) `acclient.exe` only.
- **Data from the game:** `cork launch --alembic-dll` injects Alembic's DLL, alongside any DLL chosen in Alembic. The DLL connects to a local port that the launcher passes in `ALEMBIC_LINK`, and sends the reports in `libalembic/src/link.rs`. Clients outlive the launcher, so when it starts again, its relay tells the DLL in each of them the new port. A DLL that another launcher is using stays with that one until you click **Inject**. For the final (2016) `acclient.exe` only.
- **Commands and tells:** the launcher sends the DLL commands over the same connection, and the DLL has the game's own chat box code run them, one a frame. For tells, the DLL passes on the server's message as it is, and the launcher reads it with [asheron-rs](https://github.com/amoeba/asheron-rs).
- **Hiding the UI and the world:** the game has a flag for whether it draws its UI, `SceneTool::m_RenderUIObjects`, which the DLL sets. For the world, the DLL hooks the function that draws it, `SmartBox::Draw`, and leaves that out. The game clears the screen before each frame, so nothing stays behind.
- **Injecting into a running client:** only the client's main thread can safely change its code. So the DLL first steps in front of the window procedure, and adds its hooks when the relay's message gets there. To leave, it removes them from the main thread too, and unloads once nothing can be running its code. Each time takes a few of the client's 1088 TLS slots for good, so after about 150 times in the same client the DLL refuses to load.
- **Idle clients:** the game limits itself to about 10 frames a second when told it's inactive, so every client but the one being played is. On Linux and Windows, a client whose own window you click is told it's active too.
- **Opening clients:** new clients don't take the keyboard from the one you're playing. On macOS, `cork launch --background` opens them so that they can't become active at all. On Linux and Windows, `cork launch --inactive` opens them with their window disabled for about 2 seconds, since disabled windows don't get focus. After that, clicking a client's own window activates it as usual. For the final (2016) `acclient.exe` only.
- **Keeping clients in the back:** on Linux, a client's own window goes behind all others when it opens, and when a character enters or leaves the world, as Wine would bring it to the front each time. A client that has the keyboard stays where it is. Clients started elsewhere only open as usual. On Windows, a client goes right behind the launcher instead, if that's in front, when it opens or changes size. If a client is in the back, find it as you would any other window, such as with `Alt+Tab`.

On Windows, capturing needs a GPU with Direct3D 12. Without a real GPU, as in most virtual machines, the launcher runs but says that it can't show clients: gpui and wgpu each pick a different one of Windows' two software GPUs.

Client windows have to stay open behind the launcher. Minimizing one stops its picture. The game also has to run in a window, not full screen, which is how it starts the first time. [Game Settings](#the-games-settings) can change that.

On Linux, also turn off `SyncToRefresh`, in the game's options or with `SyncToRefresh=False` in `UserPreferences.ini`, and restart the client. With it on, Xwayland slows a client that other windows cover to about a frame a second, so its tile looks frozen. The status bar warns while it's on, unless it has an error to show.
