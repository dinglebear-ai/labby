---
title: "Restart for Settings"
created: "2027-01-01"
updated: "2027-01-01"
---

# Restart for changed settings

Settings such as the address Labby listens on hold only after a restart. Labby
restarts itself for them on request, and puts the old values back when nobody
gets back in with the new ones.

## Who decides a value

The system service loads `~/.labby/.env` with `EnvironmentFile=`, so every key of
that file is in the process environment before Labby reads the file itself. A
variable counts as set from outside only when its value differs from the one in
the file at startup, or the file doesn't have it. Only those are read-only in
Settings, with `overridden_by_env` in `settings.state`.

A `config.toml` setting whose variable is in `.env` is written to `.env`, because
that is the value that holds.

`LABBY_PUBLIC_URL`, `LABBY_AUTH_ADMIN_EMAIL` and the other sign-in settings stay
with the operator, as before: a listed administrator's browser session, a
loopback caller, or an operator transport credential. `settings.state` marks them
with `operator_only`, so that a client signed in for a person can say so instead
of offering a change that is refused.

## The actions

| `setup` action | What it does |
| --- | --- |
| `settings.restart.state` | The phase, the changed settings, whether Labby can restart itself, and what it waits for |
| `settings.restart` | Restart once nothing runs, for up to 30 minutes; `now: true` cuts off what runs |
| `settings.restart.confirm` | Keep the new values, or dismiss that the old ones were put back |

The phases are `none`, `saved`, `waiting`, `restarting`, `trying` and `undone`.

Labby can restart itself when it is the main process of a systemd service with
`Restart=on-failure` or `always`. Anywhere else `settings.restart` answers
`conflict` and says what to do; the setting is saved all the same.

## What happens

1. A save remembers the value from before it in
   `~/.labby/settings-restart.json` (mode `0600`). Later saves keep the first old
   value. Saving the old value again takes the setting off the list.
2. `settings.restart` waits until nothing runs, as
   [in-place updates](./IN_PLACE_UPDATES.md) do, and holds new requests from then
   on. It is refused during an update.
3. Labby marks the change as on trial and exits with code 75. systemd starts it
   again. This needs no root and no change to the unit.
4. The new process serves with the new values. Whoever gets in calls
   `settings.restart.confirm` with the id from the state. The desktop app does so
   by itself whenever it connects.
5. Without that, the old values return after 3 minutes, or after 10 when the web
   address or a sign-in setting changed, as people have to sign in again then.
   Labby restarts once more. The clock runs from the start of the process, so
   one that hangs before it serves is undone too.
6. If the process on trial ends by itself, such as because the port was taken in
   the meantime, the next one puts the old values back before it reads any
   setting, and starts over with them in the same process.

Settings can't be changed during the trial. Someone else's restart in the
`saved` phase takes the new values without a trial; a stop in good order during
the trial begins the trial again.

`settings-restart.json.lock` is held from the look at the record until what
follows from it is written, by a save, the restart, the undo and the
confirmation, and also by a save from the command line.

## What a save checks

- A new host or port is tried first. One that is taken, needs root, or is not an
  address of the machine is refused.
- A new web address keeps the host that Labby runs with in `LABBY_MCP_ALLOWED_HOSTS`, so that
  whoever still uses it, above all the client that made the change, isn't turned
  away. Remove it later if it should stop working. An address that was saved but
  never used isn't kept, and taking the change back before the restart takes the
  name back too.

Labby can't change a reverse proxy, a tunnel or the redirect address at the
sign-in provider. If they still point at the old values, nobody gets in and the
old values return.
