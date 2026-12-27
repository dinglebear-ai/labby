---
title: "Server Logs Service"
created: "2026-08-18"
updated: "2026-12-25"
---

# Server Logs Service

The `server_logs` service reads and filters Labby's own server-process logs. It does not ingest syslog, collect fleet logs, or act as a general host log aggregator.

The generated [action catalog](../generated/action-catalog.md) is authoritative for the exact action schema.

## Surfaces

`server_logs` is always available through CLI, MCP, and HTTP API. The query action requires `lab:admin`.

## Log Directory

Labby writes daily files to the first of these that is set, and `labby logs`
reads the same directory:

1. `LABBY_LOG_DIR` in the process environment
2. `LABBY_LOG_DIR` in the installation's `.env`
3. `[log].dir` in `config.toml`
4. `$LABBY_HOME/logs` when `LABBY_HOME` names an existing installation, so that
   separate installations keep separate logs, as the packaged Linux service does;
   else `~/.local/share/labby/logs`

Use an absolute path. A relative one starts at each process's own working
directory, and `~` is not expanded. A blank `LABBY_LOG_DIR` counts as not set.

Restart the daemon after changing it. A value set only in the service manager's
environment is not visible to `labby logs` in your shell; keep it in `.env` when
both should use it.

## Querying Logs

`server_logs.query` supports bounded filtering by fields including log level, tracing target, service, action, error kind, free-text query, file, result limit, and maximum scan bytes.

For HTTP GET query filters, `levels` is a single comma-separated parameter. The singular `level` and plural `levels` filters cannot be combined. POST and the other action surfaces use the existing array for `levels`. Repeating the GET parameter is not supported.

Callers should treat the returned structure as the stable product response and should not parse raw journal output themselves.

Every response also lists `oversized_files`: retained daily files at or over 100 MB, whatever the filters. A non-empty list usually means one event is flooding the log. `labby doctor` reports the same check as `logs:daily-size`.

## Web Console

The Logs page, a server page's Logs tab, and the logs drawer show the newest
250 matching lines (the drawer shows 50 of them) and ask again every 5 seconds.
The Logs page and the Logs tab have a button that pauses this.

- A line keeps its row for as long as it is among those lines. An open line
  stays open, keyboard focus stays on it, and a screen reader is told only
  about lines that are new. When newer lines push it out of the view, its row
  goes. Pause to keep it.
- The column names stay at the top while lines scroll under them. A line reached
  with the keyboard stops below them, never behind them.
- On a phone the source column is left out; the source is among an opened line's
  fields.
- Enter or Space on a line opens or closes its fields. On the line's copy
  button they copy the line. A browser without a clipboard, such as on a page
  served over plain HTTP, gets a message that nothing was copied.
- A poll waits for an answer that is still on its way, for up to 30 seconds.
  An error stays on screen until lines arrive again.

## CLI Journal Tail

`labby logs` performs a bounded query of local rolling process logs and exits.
Each event lists its redacted structured fields as `key=value`, except those with
a line of their own. `--json` has the same events and fields.
`labby logs journal` explicitly selects the service journal: it reads the local
`labby` systemd unit. Use `--follow` for a
streaming journal tail; journal output does not support `--json`.

Use the generated [CLI help](../generated/cli-help.md) for current flags and arguments.

## Related Docs

- [Observability](../dev/OBSERVABILITY.md)
- [Operations](../OPERATIONS.md)
- [Gateway host runtime](../runtime/HOST_GATEWAY.md)
- [Service model](../dev/SERVICES.md)
