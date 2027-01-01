# Playing Without Passwords

Some servers let you play with an identity that you already have, such as a Bluesky account:

```bash
alembic account login                                  # once, in your browser
alembic account create server.treestats.net me
alembic launch --server server.treestats.net --account me
```

- **Sign in** once, for all servers. A website does that with you, and neither it nor Alembic sees
  your password. Alembic then gets a new login ticket from the website for each launch, without
  the browser. You stay signed in until you use `alembic account logout`, or don't play for 90 days.
- **Create** as many accounts as you like on each server. The server remembers that they're yours,
  and only its operator can change that. If the name is taken, you hear so at once.
- **List** them with `alembic account list`. It only knows those from this computer. To add one
  from another computer, create it again: that changes nothing on the server.

Alembic's [launcher](https://github.com/amoeba/alembic/tree/main/crates/wall) can do all of this too, and has the same login. So you only sign in once
for both, and each lists the accounts that you created in the other.

The website says where a server is, so you don't need it in Alembic's settings. `launch` uses the
client that's selected there, with its DLL.

## Signing in

- **A browser on another computer or phone:** open the address there, and tick "I started this on
  another computer". The website then shows a short code to type into the terminal. With
  `--no-browser`, Alembic doesn't open a browser itself, and the box is already ticked. Never give
  that code to anyone.
- **Another website:** the default is <https://zefir.treestats.net>. For others, use
  `alembic account login --site ADDRESS`.

Alembic keeps your login in `identity.json` in its state folder, which is `~/.local/state/Alembic` on
macOS and Linux, and `%LOCALAPPDATA%\Alembic` on Windows. Whoever has that file can play as you, so don't
share it.

Other people who use the computer can see the ticket while the client runs, but it only works
once.

Any website can do this. [gromnie's sign-in service](https://github.com/amoeba/gromnie/tree/main/experiments/sign-in)
says how it talks to Alembic.
