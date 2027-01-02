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

## Keeping account state on your own PDS

Signing in tells you which servers your accounts are on, but `identity.json` —
the local memory of what you created and which characters are on it — is
lost if the file is deleted or the computer is replaced. Alongside signing in,
you can keep every account's state as records in your own AT Protocol
repository (your "PDS"), so it can be read back later:

```bash
alembic account pds             # once, in your browser
alembic account list            # normal use
alembic account recover        # after a loss
```

`alembic account pds` walks through an OAuth flow with your PDS: a browser
sign-in (with a fresh, single-use authorization code and a device-bound key),
then a session the CLI can refresh. It works for the PDS you already use — if
your identity record's DID is a `did:plc` it resolves the PDS automatically.
To point at a hand-typed PDS instead:

```bash
alembic account pds --url pds.example.org
```

While you play, the wall writes each account's state to the repo every time
a client's player list changes. `alembic account recover` reads the records
back and adds accounts that aren't here yet — server, account name and which
characters sit on it. It does not restore login tickets or where the server
currently is; the next time you play on an account, the normal login flow
refreshes that.

Your PDS is not a file vault. Records are plaintext JSON, stored in your own
repository and only readable by whoever can read your repo — the PDS operator
(unless they revoke access), not by other players. That's the right trade for
this: there is no durable shared secret in the OAuth flow to key encryption
off of, and an app-password design that recovers from `pds.json` loss the same
way is a different branch. If you want stronger at-rest protection, don't use
`account pds` — keep your identity record in a file you trust and back it up.

To stop keeping state there (your records stay, though stale), use
`alembic account pds-forget`. To remove the link without touching the records,
that's it too.

**One thing outside this repo**: the OAuth client is declared by a metadata
document at `https://ac.treestats.net/oauth-client-metadata.json`. That
file has to exist and match the fields in `crates/identity/src/pds.rs`
before any server will authorize the client. The fields are:

```json
{
  "client_id": "https://ac.treestats.net/oauth-client-metadata.json",
  "application_type": "native",
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "scope": "atproto",
  "redirect_uris": ["net.treestats.ac:/callback"],
  "dpop_bound_access_tokens": true,
  "token_endpoint_auth_method": "none"
}
```

**The callback itself**: the browser lands back at a custom URL scheme
(`net.treestats.ac:/callback`). The macOS app in the installer registers that
scheme, so the app can receive the callback. In a browser without the scheme
registered, the sign-in page shows the address, and you paste it into the
terminal instead. On Linux and Windows there is no scheme registration yet —
the paste path is the supported flow there.
