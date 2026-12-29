# Signing In Without a Password

Some servers let you log in with an identity that you already have, such as a Bluesky account.
A website signs you in, and gives Alembic a login ticket that works once:

```bash
alembic account login server.treestats.net
```

This opens your browser, waits until you've signed in there, and launches the client that's
selected in the settings, with its DLL. Neither Alembic nor the website sees your password.

- **Server:** its name on that website, which lists them. The website also says where the
  server is, so you don't need it in Alembic's settings.
- **Account:** it has your handle as its name, and the server may make it the first time. For
  another one, add `--account NAME`. If your handle changes, use that with the old handle to get
  back to your account.
- **Another website:** the default is <https://ac.treestats.net>. For others, add
  `--site ADDRESS`.
- **Another browser:** with `--no-browser`, this only prints the address. Open it on the same
  computer, as the website sends your browser back to Alembic there.

Other people who use the computer can see the ticket while the client runs, but it only works
once.

Any website can do this. [gromnie's sign-in service](https://github.com/amoeba/gromnie/tree/main/experiments/sign-in)
says how it talks to Alembic.
