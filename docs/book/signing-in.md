# Signing In Without a Password

Some servers let you log in with an identity that you already have, such as a Bluesky account.
A website signs you in, and gives Alembic a login ticket that works once:

```bash
alembic account login https://ac.treestats.net --server localhost --account me
```

This opens your browser, waits until you've signed in there, and launches the client that's
selected in the settings, with its DLL. Neither Alembic nor the website sees your password.

- **Server:** its ID on that website, which lists them. The website also says where the
  server is, so you don't need it in Alembic's settings.
- **Account:** the one to play on. If there's none with this name, the server may make one for
  you.
- **Another browser:** with `--no-browser`, this only prints the address. Open it on the same
  computer, as the website sends your browser back to Alembic there.

Other people who use the computer can see the ticket while the client runs, but it only works
once.

Any website can do this. [gromnie's sign-in service](https://github.com/amoeba/gromnie/tree/main/experiments/sign-in)
says how it talks to Alembic.
