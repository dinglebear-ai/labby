#!/usr/bin/env python3
"""Stands in for `claude setup-token`, `claude auth` and `codex login
--device-auth` in tests.

Claude's half needs a terminal, draws with cursor moves the way the real one
does, and asks again for a code without a "#"; "bad#state" fails the login and
any other code yields a token. Codex's half finishes when a file called
"approve" appears in CODEX_HOME.
"""

import os
import sys
import time
import tty

LINK = "https://claude.example/oauth/authorize?code=true&state=" + "s" * 300
TOKEN = "sk-ant-oat01-" + "made-up_" * 12


def show(text):
    sys.stdout.write(text)
    sys.stdout.flush()


def claude():
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        time.sleep(600)
    assert os.getcwd() == os.path.realpath(os.environ["CLAUDE_CONFIG_DIR"])
    assert not any(name.startswith("ANTHROPIC") for name in os.environ)
    tty.setraw(0)
    # Only the cells that change: "Opening browser" becomes the link's line.
    show("\x1b[2J\x1b[HOpening browser\x1b[1;1H\x1b[K" + LINK[:8])
    show("\x1b[1;9H" + LINK[8:] + "\r\n\r\nPaste code here if prompted > ")
    typed = b""
    while True:
        key = os.read(0, 4096)
        if key == b"\x15":
            typed = b""
            continue
        if key != b"\r":
            typed += key
            show("\x1b[3;1H\x1b[KPaste code here if prompted > " + "*" * len(typed) + "\x1b[4;1H\x1b[K")
            continue
        code = typed.decode()
        if code.isdigit():
            show("\x1b[4;1HThat looks like a verification code. Paste the code from the page instead.")
        elif "#" not in code:
            show("\x1b[4;1HThat doesn't look like the full code. Copy all of it, including the # in the middle.")
        elif code.startswith("bad"):
            show("\x1b[2J\x1b[HOAuth error: Invalid code " + TOKEN + "\r\nPress Enter to retry.")
        else:
            show("\x1b[2J\x1b[H" + TOKEN[:20] + "\x1b[1;21H" + TOKEN[20:] + "\r\n\r\nStore this token securely.")
            time.sleep(0.3)
            return


def claude_code():
    """Takes codes as above, on plain lines; keeps the login in its folder."""
    home = os.environ["CLAUDE_CONFIG_DIR"]
    print("Opening browser to sign in…\nIf the browser didn't open, visit:\n" + LINK, flush=True)
    while True:
        code = input("Paste code here if prompted > ")
        if "#" not in code:
            print("That doesn't look like the full code. Copy all of it, including the # in the middle.")
            continue
        if code.startswith("bad"):
            sys.exit("Couldn't log in: That code wasn't accepted. Sign in again to get a new code.")
        with open(os.path.join(home, ".credentials.json"), "w", encoding="utf-8") as file:
            file.write(code)
        print("Login successful.")
        return


def codex():
    home = os.environ["CODEX_HOME"]
    if os.path.exists(os.path.join(home, "..", "..", "refuse")):
        print("Error logging in with device code: device code request failed with status 403", file=sys.stderr)
        sys.exit(1)
    print("\nWelcome to Codex\n\n1. Open this link\n   \x1b[94mhttps://auth.example/codex/device\x1b[0m\n")
    print("2. Enter this one-time code \x1b[90m(expires in 15 minutes)\x1b[0m\n   \x1b[94mABCD-12345\x1b[0m\n", flush=True)
    while True:
        if os.path.exists(os.path.join(home, "approve")):
            with open(os.path.join(home, "auth.json"), "w", encoding="utf-8") as file:
                file.write("{}")
            print("Successfully logged in")
            return
        time.sleep(0.05)


if sys.argv[1:] == ["setup-token"]:
    claude()
elif sys.argv[1:] == ["auth", "login", "--claudeai"]:
    claude_code()
elif sys.argv[1:] == ["auth", "status"]:
    sys.exit(not os.path.exists(os.path.join(os.environ["CLAUDE_CONFIG_DIR"], ".credentials.json")))
elif sys.argv[1:] == ["login", "--device-auth"]:
    codex()
else:
    sys.exit("unexpected arguments")
