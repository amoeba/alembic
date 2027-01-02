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

## Keeping account state on your PDS

`identity.json` is the whole local record of which accounts you have. Lose it and the accounts are
forgotten from Alembic's side, though they still exist on the servers. To keep a durable copy,
Alembic can write that state to your PDS, encrypted:

```bash
alembic account pds https://pds.example.org   # ask for an app password from the PDS
```

That prompts for your identifier and an [app password](https://bsky.app/settings/app-passwords)
for the PDS. Once connected, every time Alembic learns the player list for an account (a game
client sends it over the relay), the record for that account is written to your PDS:

```
net.treestats.alembic.accountState
{
  "$type": "net.treestats.alembic.accountState",
  "updated": 1750000000,
  "data": "base64url-unpadded ChaCha20-Poly1305 of JSON: {server, account, characters: [{id, name, deleting}]}"
}
```

The record is opaque to anyone else: the key is derived from your app password with HKDF, and
the shell only says when it was written. It is never sent anywhere else, and the state stays on
this computer too. The write runs continuously in the background, and each account is written
under the same record key (derived from the server name and account name), so repeated writes
overwrite one record per account rather than piling up.

Recover after losing the file with `alembic account recover`. It reads your PDS, and adds the
accounts that it finds. This doesn't contact the servers, so it confirms the local list, not
server existence: if an account is gone on the server, you'll hear so the first time you play.

`alembic account pds-forget` drops the connection. The records stay on your PDS.

**Note — what "private" means here.** A record in your PDS is in your repository, so it is only
readable by you when you connect, in the sense that you are the only one with the key. The
containers that hold records are not access-controlled per-record in the AT Protocol: anybody
who can read your repository can read the record, but not decrypt it. A truly private record
would need a per-record ACL, which is not part of the protocol today.

**Why the client writes, and not the game server.** The alternative is for the game server to
record this, since it is the one that holds the player list. That doesn't work well for
sites like treestats where the server is just the game: adding PDS handling there would mean
the server keeps a long-lived app password or OAuth grant for each account owner, which it
would have to store and refresh, and the clients would not need to know anything. The client
already knows everything — the identity, the account list and the current player list are all
here — so the durable copy is written at the point where the state is known, and the server
stays a game server. The trade-off is that the write runs on the client, so it only keeps the
record current while game clients are running here.

Other people who use the computer can see the ticket while the client runs, but it only works
once.

Any website can do this. [gromnie's sign-in service](https://github.com/amoeba/gromnie/tree/main/experiments/sign-in)
says how it talks to Alembic.
