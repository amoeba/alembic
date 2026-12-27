# Ideas and to-dos

Things to come back to. Nothing here has been started unless it says so.

## Ideas

### 1. Share memory between clients (very hard)

Every client loads its own copy of things like textures, so memory use will be an issue
with many clients. Do a deep dive into whether they could share one copy.

To find out first:

- How much memory one client uses, and how much of it is textures, other game data,
  Direct3D's and Wine's own copies, and everything else.
- How much of that is the same in every client.
- Which memory can be shared between processes at all. Textures on the graphics card may
  be a very different problem from game data in ordinary memory.

### 2. Turn down the graphics of each client remotely (could be hard)

Change the graphical detail settings in each client's settings panel from the launcher,
to use less memory. In theory our injected DLL can do this, but we're not sure.

To find out first:

- Which settings save memory, and how much.
- Whether they can change while the client runs, or only when it starts.
- Whether clients that share a folder also share their settings. If they do, one
  client's change could affect the others.

Measuring memory comes first for both 1 and 2. This one is probably the smaller job, and
could show how much is left for 1 to save.

### 3. Full redesign

There are screenshots to go by. Ask the maintainer for them before starting.

### 4. A Mission Control button in the title bar

**Done:** the title bar has **All Clients**, **Vitals** and **Chat**, with the current one
highlighted. **All Clients** also zooms back out from the client being played. Where the
desktop draws the title bar, as on macOS, they're in the status bar instead.

Still to decide: whether macOS should have them in the title bar too.

## To do

### Fix

- [ ] Hovering over a picked account in the sidebar hides that it's picked.
- [ ] A client with Alembic's DLL but started without the launcher exits within about 5
      seconds. Cause unknown.
- [ ] Building `cork` and `dll` with the current MinGW needs a workaround for unwinding.
      Find a proper fix.
- [ ] Alembic has no app icon.

### Known limits on X11

Found by review, and not reproduced. None of these affect Wayland.

- [ ] A modifier tapped around a click can reach the game before the click, because we only
      hear about keys there, not mouse buttons (`Raw::Button`).
- [ ] A key that a window manager grabs and then replays is taken for a repeat, so the game
      doesn't get the press.
- [ ] With an XIM input method, keys that it's slow to pass on, or keeps, can make the game
      lose a key press or get another one instead.

### Test with the screen unlocked

- [ ] Launching a client while playing another one. Clients now open in the background when
      `alembic client start` launches them, but the launcher itself hasn't been tried.
- [ ] Mouse look in the launcher. The fix works on a real client without the launcher.
- [ ] Side mouse buttons in the game.
- [ ] Replying to a tell from another player. Commands, recalls and tells to oneself work.
- [ ] Switching clients with ⌘[ and ⌘].
- [ ] The zoom animation.
- [ ] The **All Clients** button in the status bar on macOS.
- [ ] Opening Settings while playing.
- [ ] 10 or more real clients at once.
- [ ] The Choose… file picker, and macOS's screen recording prompt.
- [ ] Video restarting after a failure, which is hard to cause on purpose.

### Later

- [ ] Move gromnie's `cargo xtask client` over to `alembic client start` and `stop`.
- [ ] Show the launcher's own clients in `alembic client list` by name.
- [ ] Do more in the game through the DLL than type commands, and recall every client at
      once.
- [ ] Try it with other Wine apps, and with Decal.
