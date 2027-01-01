---
title: "In-Place Updates"
created: "2026-12-31"
updated: "2026-12-31"
---

# In-place updates of the host service

`labby host service restart` and `install` restart the Linux system service
without cutting off what Labby does, and with `--install-self` they replace its
program so that a version that does not come up leaves nothing behind.

## What a person sees

```bash
sudo labby host service restart --install-self --yes            # waits up to 30 minutes
sudo labby host service restart --install-self --wait 120 --yes # waits up to 2 hours
sudo labby host service restart --install-self --now --yes      # cuts off what runs
```

- While Labby works, it serves as usual and the command says what it waits for.
- If Labby never has nothing to do within the limit, the command fails with
  `host_service_busy` and has changed nothing.
- Requests that arrive during the restart wait. systemd keeps the port open, and
  the new process holds them until it is released. A request that arrives in the
  moment between the last look and the stop gets `503` with `Retry-After`.
- If the new version does not come up, the old program and the state from before
  the update are back, and the command fails.

Clients that are only connected, such as open event streams and WebSockets, are
not waited for. They lose their connection and connect again.

## What counts as work

`labby_runtime::work` counts, for the whole process:

| Kind | From | To |
| --- | --- | --- |
| Request | its arrival | the end of its answer |
| Code Mode script | it has a runner | it gives it back, also in the background |
| Agent turn | a turn is open in a chat, or an agent starts or is asked for something | the turn ends, or it has answered |
| Event delivery | the delivery is attempted | it succeeded or failed |
| Terminal command | it is in the foreground, or has replaced the shell with `exec` | the prompt is back |

An event stream that a client asked for with `GET`, an MCP `subscriptions/listen`
and a WebSocket stop counting as requests once they are established, since they
never end by themselves. What is asked for over them counts as its own kind.
Jobs in the background of a terminal or an agent do not count.

While the door is closed, a message over a WebSocket or the relay, a due
automation and a due event delivery wait too: `work::admit` lets nothing begin
between the last look and the stop. If the connection ends before the message
was dealt with, the client got no answer and sends it again.

New work must begin a `Work` where it runs if nothing above covers it.
Otherwise an update cuts it off. Work that neither a request nor other work
starts comes in through `work::admit`.

## Steps

1. The controller, which is the command and runs as root, asks the running Labby
   over `~/.labby/update.sock` until nothing runs. A Labby that listens there
   but does not answer counts as busy. Nothing has changed so far.
2. It writes its recovery journal, puts the units in place, and asks Labby to
   close its door. The door closes only if nothing runs in that very
   moment.
3. For a new program it writes `~/.labby/update-order.json` with the digest of
   that program, and puts the program in place, in this order: whatever starts
   the new program finds the order. It looks once more that the order is still
   there, since an older program that started in between can have taken it back.
   Then it has systemd restart the service.
4. The new process finds the order. Before it opens any database, it copies the
   state to `~/.labby/update-copy`. Then it starts with its door held: requests
   wait, and automations, agents, the relay to other Labbys and webhooks do not
   start.
5. When the new process could serve, the controller releases it. It deletes the
   order first, and then lets requests in.

A restart of the same program does steps 1, 2 and the restart only.

### When it goes wrong

| What happens | Result |
| --- | --- |
| The new version ends, never becomes ready, or does not answer | The service is stopped, the copied state put back, the old program and units restored and started. |
| The controller dies before the restart | The door opens by itself after 20 seconds. If the new program is in place already, the next start is held as after a restart; `labby host service restart` finishes the update and `rollback` undoes it. |
| The controller dies after the restart | A new version that is ready releases itself after 60 seconds. One that is not stays held; `labby host service rollback` undoes the update. |
| The machine stops in between | The same as above, since the order and the copy are on disk. |
| The new version fails after it was released | It stays. Its state has moved on, and an older version may not be able to read it. |
| The state cannot be put back | Labby stays stopped, and the command says what to run once the cause is gone. |

The invariant behind this: **the copied state is put back only while the order
exists, and no request is answered while the order exists.** So nothing that
anybody was told has happened is ever thrown away.

The optional watchdog leaves the service alone while the controller holds the
lock on `/run/labby-update.lock`. The lock ends with the controller, however that
ends. An update order that is less than 15 minutes old keeps the watchdog away
too, so that a new version without its controller gets to serve on its own.

## The copy

Everything in `~/.labby`, and the databases that the configuration places
elsewhere, except lock files and what `durable_state::is_recreated` names, which
Labby builds again. Files are copied with `copy_file_range`, which shares blocks
on file systems that can. Those written within the last minute are read and
written instead, since ZFS lets the sharing of such a file wait until it is on
disk. Files that Labby cannot read are left alone. A copy
that would leave less than a tenth of the free space is refused, and with it the
update.

The copy stays until the next update replaces it. It is not a backup: it lies on
the same disk.

The service's own user makes it and puts it back, never root, because that user
decides what links lie in those folders.

## Updating from a version without this

A Labby that has no `update.sock` cannot be asked. The command says so and
restarts at once, as before. The copy, the hold and the way back work all the
same, since they belong to the new version and the controller.

## Limits

- Linux with the systemd service only. macOS updates through launchd as before.
- There is a pause: the copy plus the start of the new version. Requests wait up
  to 60 seconds and get `503` after that.
- When a new version is undone, connections are refused for about a second, and
  requests that waited for it end without an answer.
- Going back to an older version after the new one has served does not bring
  the older state back.
