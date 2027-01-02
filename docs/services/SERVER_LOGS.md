---
title: "Labby's log"
created: "2026-08-18"
updated: "2027-01-02"
---

# Labby's log

Labby writes down what it does. You can read that log in the web page, with `labby logs`, or through the `server_logs` service. It holds only Labby's own messages, and not those of your other programs or servers. Reading it needs admin access (`lab:admin`).

## Where the files are

Labby writes one file a day. It uses the first of these folders that is set, and `labby logs` looks in the same place:

1. `LABBY_LOG_DIR` in the environment
2. `LABBY_LOG_DIR` in Labby's `.env`
3. `[log].dir` in `config.toml`
4. `$LABBY_HOME/logs`, when `LABBY_HOME` names a Labby that is set up, so that each Labby has its own log. The packaged Linux service does this. Otherwise it is `~/.local/share/labby/logs`.

Give the full path. A relative one would start wherever each program was started, and `~` doesn't work. An empty `LABBY_LOG_DIR` counts as not set.

Restart Labby after you change it. If you set it only for the service, `labby logs` in your terminal doesn't know about it. Put it in `.env`, and both use it.

## Read it on the web page

The Logs page and the Logs tab of a server show the newest 250 lines that match, and the log drawer shows 50. They look for new ones every 5 seconds. The button on the page and the tab stops that for a while.

- A line stays where it is, open and with the keyboard on it, as long as it is among those lines. When newer ones push it out, it goes. Pause to keep it. Screen readers only hear about new lines.
- The names of the columns stay at the top while you scroll, and never cover the line you reach with the keyboard.
- On a phone there is no column for the source. Open a line to see it.
- Enter or Space opens and closes a line, and on the copy button copies it. If your browser can't copy, for example on a page without HTTPS, it says so.
- If an answer takes long, the page waits up to 30 seconds. An error stays until lines arrive again.

## Read it in the terminal

`labby logs` shows the log files of this computer and ends. Each message lists its details as `key=value`, without secrets. `--json` gives the same for a script.

`labby logs journal` reads what systemd kept about the `labby` service instead. `--follow` keeps showing new lines. It has no `--json`.

[All commands](../generated/cli-help.md) lists the options.

## Read it from a program

The action `server_logs.query` works over MCP, on the web API and on the command line. You can filter by level, tracing target, service, action, kind of error, any text and file, and limit the number of results and how many bytes are read. The [action list](../generated/action-catalog.md) has the exact fields.

- Over HTTP GET, `levels` is one parameter with commas. Don't repeat it, and don't use it together with `level`. In POST and everywhere else, `levels` is a list.
- Use the fields you get back, and don't take apart the raw text of the journal.
- `oversized_files` lists daily files of 100 MB or more, whatever you filter for. If there is one, most likely a single message floods the log. `labby doctor` checks the same, as `logs:daily-size`.

## Read more

- [What Labby logs, and how](../dev/OBSERVABILITY.md)
- [Look after Labby](../OPERATIONS.md)
- [Run Labby on a server of its own](../runtime/HOST_GATEWAY.md)
- [How services work](../dev/SERVICES.md)
