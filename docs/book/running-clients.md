# Running Several Clients

`alembic client` starts, lists and stops game clients. It's for scripts, agents and
people who share a computer, so that they don't get in each other's way. It needs Wine.

```bash
alembic client port                                   # prints a free port, such as 9102
alembic client start --name ann --name bob --port 9102 --password secret
alembic client list                                   # everybody's clients
alembic client stop ann bob                           # or --mine for all of yours
```

- **Wine prefixes:** each client gets a new copy of the selected client's prefix, which is
  deleted when you stop it. So settings that change in the game aren't kept. On APFS, and
  on Linux file systems with reflinks, the copy takes almost no disk space.
- **DLLs:** clients start without any, even if one is selected for the client in the settings.
- **CrossOver:** its bottles can't be copied this way. Use another Wine, with `--wine`.
- **In the background:** clients don't come to the front when they open, unless you add
  `--front`. You can't bring them to the front by clicking on them either. This only
  works with the final (2016) client.
- **Owners:** a client belongs to whoever started it, which is the Sesh session or else the
  checkout. To choose another name, set `ALEMBIC_OWNER`. You can't stop somebody else's
  client without `--force`.
- **Accounts:** each client's name is also its account, unless you use `--account`. Others
  who use the computer can see the password while the client runs, so use throwaway
  accounts.
- **Limits:** at most 4 clients run at once, and none start when macOS is almost out of
  memory. Clients that were started in other ways count too. If there's no room, `start`
  fails and says who's running what, or waits if you add `--wait 600`. Set
  `ALEMBIC_MAX_CLIENTS` to change the limit, or use `--force`.
- **Tests with several clients:** start them with one command, which takes places for all
  of them. If you start them one by one, tests can end up waiting for each other.
- **After a crash:** a client that has closed doesn't count, and the next `start` deletes
  what's left of it. Nothing stops a client that still runs after whoever started it has
  gone. Look for those in `list`.
- **Scripts:** `list --json` has each client's prefix and process ID too.
- **Ports:** `port` also checks the port after the one it prints, as servers use both. It
  keeps them for you for 10 minutes, while you start the server.

## Taking turns with the screen

Clients in the background can run side by side. A test that needs the mouse, the
keyboard or the screen should take its turn first:

```bash
alembic client screen take --for "testing mouse look" --wait 300
alembic client screen who
alembic client screen free
```

This doesn't stop anybody who doesn't ask for their turn.
