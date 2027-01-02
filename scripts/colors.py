#!/usr/bin/env python3
"""Put the colors of docs/design/colors.json into every copy of them: the web UI, the MCP cards, the sign-in pages, the command line and the desktop app.

Usage:
  colors.py                     write the colors into every copy in this repository
  colors.py --check             change nothing, fail when a copy differs
  colors.py --desktop <folder>  also bring a labby-desktop checkout up to date (or check it)
"""

import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "docs/design/colors.json"
# A custom property that is set to a color, or to one that the app it is shown in may replace.
COLOR = re.compile(r"(--[\w-]+)('?\s*:\s*'?(?:var\(--[\w-]+,\s*)?)(#[0-9a-fA-F]{3,8})\b")
LEVELS = (0, 95, 135, 175, 215, 255)


def value(colors, name, mode):
    found = colors[name][mode]
    return found if found.startswith("#") else value(colors, found, mode)


def full(color):
    """A color as #rrggbb, with what comes after it when it lets light through."""
    digits = color[1:].lower()
    if len(digits) in (3, 4):
        digits = "".join(digit * 2 for digit in digits)
    return digits[:6], digits[6:]


def rgb(color):
    return tuple(int(color[at : at + 2], 16) for at in (1, 3, 5))


def nearest_256(color):
    """The closest of the 240 fixed colors of a terminal that can't show every color."""
    red, green, blue = rgb(color)
    cube = [(16 + 36 * r + 6 * g + b, (LEVELS[r], LEVELS[g], LEVELS[b])) for r in range(6) for g in range(6) for b in range(6)]
    grays = [(232 + at, (8 + 10 * at,) * 3) for at in range(24)]
    return min(cube + grays, key=lambda it: (it[1][0] - red) ** 2 + (it[1][1] - green) ** 2 + (it[1][2] - blue) ** 2)[0]


def paint_css(text, copy, source):
    """The file with its colors replaced, and what is wrong with it."""
    names, problems = copy.get("names", {}), []
    if isinstance(names, str):
        names = source["names"][names]
    names = names | copy.get("also", {})
    for start, mode in copy["blocks"].items():
        places = [found.start() for found in re.finditer(r"(?:^|(?<=\n))" + re.escape(start), text)]
        if not places:
            problems.append(f"{copy['file']} has no `{start}` block")
        for at in reversed(places):
            end = text.index("}", at + len(start))

            def replaced(found):
                variable, between, old = found.groups()
                short = variable.removeprefix("--").removeprefix("aurora-")
                if short in copy.get("own", []):
                    return found.group(0)
                name = names.get(short, short)
                if name not in source["colors"]:
                    problems.append(f"{copy['file']}: {variable} is {old}, which is not a color of colors.json")
                    return found.group(0)
                new, (kept, faded) = value(source["colors"], name, mode), full(old)
                return found.group(0) if new[1:] == kept else f"{variable}{between}{new}{faded}"

            text = text[:at] + COLOR.sub(replaced, text[at:end]) + text[end:]
    return text, problems


def paint_terminal(text, terminal, source):
    """The numbers of each constant, and of the calls that paint with it."""
    problems = []
    for constant, name in terminal["names"].items():
        color = value(source["colors"], name, "dark")
        red, green, blue = rgb(color)
        line = re.compile(rf"(pub const {constant}: u8 = )\d+(; // --[\w-]+\s+)#\w{{6}} \(\d+,\d+,\d+\)")
        text, count = line.subn(rf"\g<1>{nearest_256(color)}\g<2>{color} ({red},{green},{blue})", text)
        if count != 1:
            problems.append(f"{terminal['file']} has no line for {constant}")
        text = re.sub(rf"paint\(\(\d+, \d+, \d+\), aurora::{constant},", f"paint(({red}, {green}, {blue}), aurora::{constant},", text)
    return text, problems


def copies(source, desktop):
    """Every copy: where it is, what it should say and what is wrong with it."""
    for copy in source["copies"]:
        path = ROOT / copy["file"]
        yield path, *paint_css(path.read_text(), copy, source)
    path = ROOT / source["terminal"]["file"]
    yield path, *paint_terminal(path.read_text(), source["terminal"], source)
    if desktop:
        # The app works its own colors out of these, with its tools/labby.py.
        mine = {"about": "A copy of docs/design/colors.json in dinglebear-ai/labby. Change it there, then run scripts/colors.py --desktop with this folder."}
        for mode in ("dark", "light"):
            mine[mode] = {name: value(source["colors"], name, mode) for name in source["colors"]}
        yield desktop / "tools/labby-colors.json", json.dumps(mine, indent=2) + "\n", []


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="change nothing, fail when a copy differs")
    parser.add_argument("--desktop", type=Path, help="a labby-desktop checkout to include")
    args = parser.parse_args()
    source, failed = json.loads(SOURCE.read_text()), False
    for path, text, problems in copies(source, args.desktop):
        for problem in problems:
            print(problem, file=sys.stderr)
            failed = True
        if path.exists() and path.read_text() == text:
            continue
        if args.check:
            print(f"{path} has other colors than docs/design/colors.json. Run `python3 scripts/colors.py`.", file=sys.stderr)
            failed = True
        else:
            path.write_text(text)
            print(f"wrote {path}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
