#!/usr/bin/env python3
"""Validate Labby's canonical product documentation and agent-instruction topology."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]

TOP_LEVEL_DOCS = {
    "README.md",
    "docs/README.md",
    "docs/ARCH.md",
    "docs/CONVENTIONS.md",
    "docs/OPERATIONS.md",
    "docs/PLUGINS.md",
    "docs/RUST.md",
    "docs/TECH.md",
    "apps/README.md",
    "apps/web/README.md",
    "apps/web/components/aurora/README.md",
    "docs/assets/brand/README.md",
    "docs/specs/stdio-mcp-proxy.md",
    "plugins/labby/README.md",
}

CANONICAL_DIRS = (
    "docs/access-control/",
    "docs/artifacts/",
    "docs/services/",
    "docs/surfaces/",
    "docs/runtime/",
    "docs/contracts/",
    "docs/guides/",
    "docs/design/",
    "docs/generated/",
    "docs/snippets/",
    "plugins/labby/.apm/skills/",
    "apps/web/docs/",
)

CANONICAL_DEV = {
    "docs/dev/CODE_MODE.md",
    "docs/dev/DISPATCH.md",
    "docs/dev/DEVELOPMENT.md",
    "docs/dev/DOCUMENTATION.md",
    "docs/dev/UPSTREAM_INTERNALS.md",
    "docs/dev/ERRORS.md",
    "docs/dev/OBSERVABILITY.md",
    "docs/dev/RUSTDOC.md",
    "docs/dev/SERVICE_ONBOARDING.md",
    "docs/dev/SERVICES.md",
    "docs/dev/TESTING.md",
    "docs/dev/VERIFICATION.md",
}

MAINTAINED_NONCANONICAL_DIRS = (
    "docs/features/",
    "docs/plans/",
)

IGNORED_PREFIXES = (
    "docs/references/",
    "docs/sessions/",
    "docs/plans/",
)

RETIRED_PATHS = (
    "docs/GATEWAY.md",
    "docs/UPSTREAM.md",
    "docs/coverage",
    "docs/upstream-api",
    "docs/design/CLI_OUTPUT_THEME_API.md",
    "docs/design/cli-output.md",
    "docs/contracts/code-mode-agent-contract-legacy.md",
    "docs/specs/code-mode-spec-legacy.md",
    "docs/specs/gateway-schema-resources.md",
    "docs/dev/SCAFFOLD_AND_AUDIT.md",
    "apps/web/docs/gateway-detail-redesign.md",
)

STALE_PATTERNS = (
    (re.compile(r"crates/lab/"), "use crates/labby/"),
    (re.compile(r"crates/lab-apis/"), "use crates/labby-apis/"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-apis(?![A-Za-z0-9_-])"), "use labby-apis"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-auth(?![A-Za-z0-9_-])"), "use labby-auth"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-codemode(?![A-Za-z0-9_-])"), "use labby-codemode"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-gateway(?![A-Za-z0-9_-])"), "use labby-gateway"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-runtime(?![A-Za-z0-9_-])"), "use labby-runtime"),
    (re.compile(r"(?<![A-Za-z0-9_-])lab-web(?![A-Za-z0-9_-])"), "use labby-web"),
)

LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def is_canonical(path: Path) -> bool:
    name = rel(path)
    if name.startswith(IGNORED_PREFIXES):
        return False
    if path.name == "AGENTS.md" or name in TOP_LEVEL_DOCS or name in CANONICAL_DEV:
        return True
    if (
        path.name == "README.md"
        and path.parent.parent == ROOT / "crates"
        and (path.parent / "Cargo.toml").is_file()
    ):
        return True
    return name.startswith(CANONICAL_DIRS) and path.suffix.lower() in {".md", ".mdx"}


def repository_paths() -> list[Path]:
    """Return tracked and nonignored new paths, never sibling worktree/cache files.

    Git failure is fatal rather than silently broadening the audit to private or
    generated files. Protected historical trees are excluded before any reads.
    """
    raw = subprocess.check_output(
        ["git", "-C", str(ROOT), "ls-files", "--cached", "--others", "--exclude-standard", "-z"]
    )
    excluded = (
        ".full-review-archive/", "docs/archive/", "docs/references/",
        "docs/sessions/", "docs/superpowers/", "vendor/",
    )
    return sorted({
        ROOT / value.decode("utf-8")
        for value in raw.split(bytes([0]))
        if value and not value.decode("utf-8").startswith(excluded)
        and ((ROOT / value.decode("utf-8")).exists() or (ROOT / value.decode("utf-8")).is_symlink())
    })


def canonical_docs() -> list[Path]:
    return [p for p in repository_paths() if not p.is_symlink() and p.is_file() and is_canonical(p)]


def maintained_noncanonical_docs() -> list[Path]:
    return [
        p
        for p in repository_paths()
        if not p.is_symlink() and p.is_file()
        and p.suffix.lower() in {".md", ".mdx"}
        and rel(p).startswith(MAINTAINED_NONCANONICAL_DIRS)
    ]


def strip_link_target(raw: str) -> str:
    target = raw.strip()
    if target.startswith("<") and target.endswith(">"):
        target = target[1:-1]
    if ' "' in target:
        target = target.split(' "', 1)[0]
    elif " '" in target:
        target = target.split(" '", 1)[0]
    return unquote(target)


def validate_links(path: Path, failures: list[str]) -> None:
    text = path.read_text(encoding="utf-8")
    for match in LINK_RE.finditer(text):
        target = strip_link_target(match.group(1))
        if not target or target.startswith(("#", "/", "http://", "https://", "mailto:", "data:")):
            continue
        if "${" in target or "{{" in target:
            continue
        file_part = target.split("#", 1)[0].split("?", 1)[0]
        if not file_part:
            continue
        resolved = (path.parent / file_part).resolve()
        try:
            resolved.relative_to(ROOT.resolve())
        except ValueError:
            failures.append(f"{rel(path)}: link escapes repository: {target}")
            continue
        if not resolved.exists():
            line = text.count("\n", 0, match.start()) + 1
            failures.append(f"{rel(path)}:{line}: missing local link target: {target}")


def validate_stale_tokens(path: Path, failures: list[str]) -> None:
    text = path.read_text(encoding="utf-8")
    for pattern, guidance in STALE_PATTERNS:
        for match in pattern.finditer(text):
            line = text.count("\n", 0, match.start()) + 1
            failures.append(f"{rel(path)}:{line}: stale product naming {match.group(0)!r}; {guidance}")


def validate_duplicates(paths: list[Path], failures: list[str]) -> None:
    groups: dict[str, list[str]] = {}
    for path in paths:
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        groups.setdefault(digest, []).append(rel(path))
    for names in groups.values():
        if len(names) > 1:
            failures.append("duplicate canonical product docs: " + ", ".join(sorted(names)))


def service_names_from_table(text: str, heading: str | None = None) -> set[str]:
    """Return backticked service ids from the first column of one Markdown table."""
    if heading is not None:
        match = re.search(rf"(?m)^## {re.escape(heading)}\s*$", text)
        if match is None:
            return set()
        text = text[match.end() :]

    names: set[str] = set()
    in_table = False
    for line in text.splitlines():
        if not line.startswith("|"):
            if in_table:
                break
            continue
        in_table = True
        cells = line.split("|")
        if len(cells) < 3:
            continue
        names.update(re.findall(r"`([a-z][a-z0-9_]*)`", cells[1]))
    return names


def validate_service_index_coverage(failures: list[str]) -> None:
    catalog = json.loads(
        (ROOT / "docs/generated/service-catalog.json").read_text(encoding="utf-8")
    )
    service_names = {entry["name"] for entry in catalog}
    indexes = (
        ("docs/README.md", "Current Product Services"),
        ("docs/services/README.md", None),
    )
    for relative_path, heading in indexes:
        text = (ROOT / relative_path).read_text(encoding="utf-8")
        indexed = service_names_from_table(text, heading)
        missing = sorted(service_names - indexed)
        unknown = sorted(indexed - service_names)
        if missing:
            failures.append(
                f"{relative_path}: registered services missing from documentation index table: "
                + ", ".join(missing)
            )
        if unknown:
            failures.append(
                f"{relative_path}: unknown or retired services present in documentation index table: "
                + ", ".join(unknown)
            )


def validate_instruction_symlinks(failures: list[str]) -> None:
    # Inventory every alias as well as the canonical name: an orphan CLAUDE.md
    # must fail even when its AGENTS.md has been removed. Always require root.
    names = {"AGENTS.md", "CLAUDE.md", "GEMINI.md"}
    private_names = {
        "AGENTS.override.md", "CLAUDE.local.md", "AGENTS.local.md",
        "AGENTS.md.local", "CLAUDE.md.local",
    }
    paths = repository_paths()
    for path in paths:
        if path.name in private_names:
            failures.append(f"{rel(path)}: private instructions must remain Git-ignored and untracked")
    directories = {ROOT}
    directories.update(path.parent for path in paths if path.name in names)
    for directory in sorted(directories):
        agents = directory / "AGENTS.md"
        if agents.is_symlink() or not agents.is_file():
            failures.append(f"{rel(agents)}: canonical instructions must be a regular file")
        elif not agents.read_text(encoding="utf-8").strip():
            failures.append(f"{rel(agents)}: canonical instructions must not be empty")
        for sibling in ("CLAUDE.md", "GEMINI.md"):
            candidate = directory / sibling
            if not candidate.is_symlink():
                failures.append(f"{rel(candidate)}: missing symlink -> AGENTS.md")
                continue
            if os.readlink(candidate) != "AGENTS.md":
                failures.append(
                    f"{rel(candidate)}: expected symlink target AGENTS.md, got {os.readlink(candidate)!r}"
                )


def validate_instruction_budgets(failures: list[str]) -> None:
    """Bound root characters and repository-only UTF-8 instruction chains.

    Private/global instructions and dynamic imports are not read by this gate.
    Two separator bytes per boundary conservatively account for concatenation.
    """
    guides: dict[Path, bytes] = {}
    for path in repository_paths():
        if path.name != "AGENTS.md" or path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            failures.append(f"{rel(path)}: instructions must be UTF-8")
            continue
        if path == ROOT / "AGENTS.md" and len(text) > 7900:
            failures.append(f"AGENTS.md: {len(text)} characters exceeds the 7900-character limit")
        guides[path.parent] = data
    for directory in sorted(guides):
        chain = [parent for parent in [directory, *directory.parents] if parent in guides]
        total = sum(len(guides[parent]) for parent in chain) + max(0, len(chain) - 1) * 2
        if total > 32 * 1024:
            failures.append(
                f"{rel(directory / 'AGENTS.md')}: repository instruction chain is {total} UTF-8 bytes; "
                "exceeds 32768 bytes, move detailed references out of startup instructions"
            )


def validate_auth_bypass_guidance(failures: list[str]) -> None:
    sample = (ROOT / ".config/config.example.toml").read_text(encoding="utf-8")
    marker = "# disable_auth = false"
    prefix, found, _ = sample.partition(marker)
    guidance = "\n".join(prefix.splitlines()[-5:]).lower()
    if not found or not all(
        phrase in guidance
        for phrase in ("local development only", "loopback", "must not", "reverse proxy")
    ):
        failures.append(
            ".config/config.example.toml: disable_auth must be fenced as loopback-only local development and forbidden behind a reverse proxy"
        )


def validate_install_config_deployment_contracts(failures: list[str]) -> None:
    upstream = (ROOT / "docs/services/UPSTREAM.md").read_text(encoding="utf-8")
    if re.search(r"stdio definitions are marked\s+destructive", upstream, re.IGNORECASE):
        failures.append(
            "docs/services/UPSTREAM.md: stdio administration must not be described as destructive solely because it spawns or mutates restartable state"
        )

    skill_root = ROOT / "plugins/labby/.apm/skills/using-labby"
    retired = re.compile(
        r"\b(?:marketplace|service[ _.-]?deploy|deploy product)\b|"
        r'\"service\"\s*:\s*\"deploy\"',
        re.IGNORECASE,
    )
    for path in sorted(skill_root.rglob("*.md")):
        text = path.read_text(encoding="utf-8")
        match = retired.search(text)
        if match:
            line = text.count("\n", 0, match.start()) + 1
            failures.append(
                f"{rel(path)}:{line}: shipped operator skill references retired product surface {match.group(0)!r}"
            )

    cicd = (ROOT / "docs/runtime/CICD.md").read_text(encoding="utf-8")
    for match in re.finditer(r"(?<![A-Za-z0-9_-])lab (?:package|binary)", cicd):
        line = cicd.count("\n", 0, match.start()) + 1
        failures.append(
            f"docs/runtime/CICD.md:{line}: release docs must name the labby package/binary; lab is protocol compatibility vocabulary"
        )


def validate_provisioning_guide(failures: list[str]) -> None:
    """Compare the documented package floor and trust table with the provisioning plan."""
    plan_path = ".config/provision/labby-host.yaml"
    plan = (ROOT / plan_path).read_text(encoding="utf-8")
    planned: set[str] = set()
    # The scripts under `actions:` start with `- action: |-`, so they match no install set.
    for package_set in re.split(r"(?m)^ *- action: ", plan)[1:]:
        if re.match(r"[\"']?install\b", package_set):
            # A quoted name or a trailing comment must not hide a package.
            packages = re.findall(r"(?m)^ +- [\"']?([^\s\"'#]+)", package_set)
            if not packages:
                failures.append(f"{plan_path}: an install set has no readable packages")
            planned.update(packages)
    if not planned:
        failures.append(f"{plan_path}: no install packages found")

    host_path = "docs/runtime/HOST_GATEWAY.md"
    host = (ROOT / host_path).read_text(encoding="utf-8")
    floor = re.search(r"package\s+floor\s+\(([^)]*)\)", host)
    documented = set(re.findall(r"`([^`]+)`", floor.group(1))) if floor else set()
    for package in sorted(planned - documented):
        failures.append(f"{host_path}: package floor omits {package}")
    for package in sorted(documented - planned):
        failures.append(f"{host_path}: package floor lists {package}, which is not in the plan")
    if "`adb`" not in host:
        failures.append(f"{host_path}: the opt-in Android packages (`adb`) are not described")

    # Pins are named for the tool, with an optional suffix such as `_installer`.
    pins = re.findall(r"(?m)^ *# LABBY_SUPPLY: (\S+)$", plan)
    if not pins:
        failures.append(f"{plan_path}: no LABBY_SUPPLY pins found")
    trust = host.partition("\n### What Provisioning Trusts\n")[2].partition("\n#")[0]
    table = "\n".join(line for line in trust.splitlines() if line.startswith("|")).lower()
    for pin in pins:
        if not re.search(rf"\b{re.escape(pin.split('_', 1)[0])}\b", table):
            failures.append(f"{host_path}: trust table omits {pin}")


def validate_readme_skill_list(failures: list[str]) -> None:
    """Compare the skills that README says APM deploys with the package's skills."""
    skill_root = "plugins/labby/.apm/skills"
    packaged = {path.parent.name for path in (ROOT / skill_root).glob("*/SKILL.md")}
    if not packaged:
        failures.append(f"{skill_root}: no packaged skills found")

    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    section = readme.partition("\n#### Install through APM\n")[2].partition("\n#")[0]
    sentence = re.search(r"That\s+deploys\s(.*?)\sinto\s", section, re.DOTALL)
    listed = set(re.findall(r"`([^`]+)`", sentence[1])) if sentence else set()
    if not listed:
        failures.append("README.md: no list of the skills that APM deploys")
        return
    for skill in sorted(packaged - listed):
        failures.append(f"README.md: skills deployed by APM omit {skill}")
    for skill in sorted(listed - packaged):
        failures.append(f"README.md: skills deployed by APM list {skill}, which is not packaged")


def generated_cli_help() -> dict[tuple[str, ...], str]:
    """Map every public command path to its generated Clap help."""
    help_text = (ROOT / "docs/generated/cli-help.md").read_text(encoding="utf-8")
    sections = list(re.finditer(r"(?m)^## `(?P<command>labby(?: [^`]+)?)`\n", help_text))
    ends = [section.start() for section in sections[1:]] + [len(help_text)]
    return {
        tuple(section.group("command").split()): help_text[section.end() : end]
        for section, end in zip(sections, ends)
    }


def cli_argument_error(arguments: list[str], commands: dict[tuple[str, ...], str]) -> str | None:
    """Name the first argument that the generated help does not list, if any."""
    command = ("labby",)
    expects_value = operand_seen = False
    for argument in arguments:
        if expects_value:
            expects_value = False
        elif argument == "--" or (operand_seen and command == ("labby", "proxy")):
            return None  # The rest belongs to another program.
        elif argument.startswith("-") and argument != "-":
            if argument.startswith("--"):
                spelling, has_value, _ = argument.partition("=")
            else:  # `-n5` carries its value and `-vv` repeats a flag.
                spelling, has_value = argument[:2], argument[2:]
            options = {
                name: bool(value)
                for *names, value in re.findall(
                    r"(?m)^[ \t]+(?:(-\w), )?(--[a-z0-9][a-z0-9-]*)( <)?", commands[command]
                )
                for name in names
                if name
            }
            if spelling not in options:
                return f"{spelling} is not accepted by {' '.join(command)}"
            expects_value = options[spelling] and not has_value
        elif (*command, argument) in commands:
            command = (*command, argument)
        elif re.search(r"(?m)^Arguments:$", commands[command]):
            operand_seen = True
        else:
            return f"{argument} is not a command or operand of {' '.join(command)}"
    return None


def documented_cli_invocations(
    text: str,
    program: str = "labby",
    *,
    include_inline: bool = True,
    shell_errors: list[tuple[int, str]] | None = None,
) -> list[tuple[int, list[str]]]:
    """Collect a program's arguments from shell fences and inline code, by line.

    An unreadable command is read word by word, or only added to `shell_errors` when given.
    """
    found: list[tuple[int, list[str]]] = []
    prefix = r"(?:\w+=\S*|sudo)"  # `NAME=value labby ...` and `sudo labby ...`
    # A quoted value may hold spaces, and a condition or a group may open the command.
    leading = re.compile(r"(?s:\w+=.*)|sudo|if|elif|then|else|while|until|do|!|\{")

    def collect(line: int, source: str) -> None:
        # Drop the descriptor of `2>&1` and keep `a#b` from starting a comment.
        source = re.sub(r"(?<!\S)\d+(?=[<>])", "", source)
        source = re.sub(r"(?<=\w)#", r"\#", source)
        lexer = shlex.shlex(source, posix=True, punctuation_chars=True)
        lexer.whitespace_split = True
        shell_error = None
        try:
            tokens = [*lexer, ";"]
        except ValueError as error:
            shell_error = str(error)
            tokens = [*source.split(), ";"]
        operator = re.compile(r"[();<>|&]+")
        # A redirection and its target may stand anywhere among the arguments.
        redirection = re.compile(r"[<>|&]*[<>][<>|&]*")
        tokens = [
            token
            for before, token in zip(["", *tokens], tokens)
            if not redirection.fullmatch(token)
            and (operator.fullmatch(token) or not redirection.fullmatch(before))
        ]
        start = 0
        for index, token in enumerate(tokens):
            if operator.fullmatch(token):
                while leading.fullmatch(tokens[start]):
                    start += 1
                if tokens[start] == program:
                    if shell_error is not None and shell_errors is not None:
                        shell_errors.append((line, shell_error))
                    else:
                        found.append((line, tokens[start + 1 : index]))
                start = index + 1

    def blank(match: re.Match[str]) -> str:
        return "\n" * match.group().count("\n")

    # A placeholder may contain words, but never a separate command-line flag.
    placeholder = re.compile(r"(?<!<)<\w[^<>\s]*(?:\s+\w[^<>\s]*)*\s*>")
    fence = re.compile(
        r"(?ms)^[ \t]*(?P<mark>`{3,}|~{3,})(?P<language>[^`\n]*)\n(?P<body>.*?)"
        r"(?:^[ \t]*(?P=mark)[`~]*[ \t]*$|\Z)"  # An unclosed fence runs to the end of the file.
    )
    for match in fence.finditer(text):
        language = match["language"].strip()
        if language not in {"bash", "sh", "shell", "console"}:
            continue
        line = text.count("\n", 0, match.start("body")) + 1
        # Unprompted lines of a prompted console session are output.
        session = language == "console" and re.search(r"(?m)^[ \t]*\$ ", match["body"])
        for command in re.findall(r"(?:[^\n]*\\\n)*[^\n]*\n", match["body"] + "\n"):
            if not session or command.lstrip().startswith("$ "):
                source = command.replace("\\\n", " ").strip().removeprefix("$ ")
                # `<name>` is a placeholder, not a redirection that ends the arguments.
                collect(line, placeholder.sub("VALUE", source))
            line += command.count("\n")
    if not include_inline:
        return found

    prose = fence.sub(blank, text)
    for match in re.finditer(rf"`((?:{prefix}\s+)*{program}\s[^`]+)`", prose):
        source = re.sub(r"<[^<>]+>", "VALUE", match[1])
        if re.match(rf"{program}\s+[A-Z]", source):  # `labby RESOURCE ACTION` describes the grammar.
            continue
        choice = re.search(r"\S+(?:\|\S+)+", source)
        for word in choice[0].split("|") if choice else [""]:
            line = prose.count("\n", 0, match.start()) + 1
            collect(line, source.replace(choice[0], word) if choice else source)
    return found


def validate_documented_cli_commands(failures: list[str]) -> None:
    """Check the CLI and upstream references against the generated Clap help."""
    commands = generated_cli_help()
    cli_reference = "docs/surfaces/CLI.md"
    for name in ("docs/services/UPSTREAM.md", cli_reference):
        for line, arguments in documented_cli_invocations((ROOT / name).read_text(encoding="utf-8")):
            if error := cli_argument_error(arguments, commands):
                failures.append(f"{name}:{line}: {error}")

    groups = service_names_from_table(
        (ROOT / cli_reference).read_text(encoding="utf-8"), "Resource groups"
    )
    public = {path[1] for path in commands if len(path) == 2}
    for group in sorted(groups - public):
        failures.append(f"{cli_reference}: resource groups list unknown command {group}")
    for group in sorted(public - groups):
        failures.append(f"{cli_reference}: resource groups omit labby {group}")


def validate_snippet_examples(failures: list[str]) -> None:
    """Require introductory examples to use a built-in or a snippet the page created earlier.

    The snippet guide must also list the upstreams that each built-in declares.
    """
    guide = "docs/snippets/README.md"
    builtins: dict[str, set[str]] = {}
    for path in sorted((ROOT / guide).parent.iterdir()):
        if path.suffix not in {".md", ".js"} or path.name == "README.md":
            continue
        # `tools:` is a YAML list, inline or one entry per line, that ends at the next key.
        tools = re.search(r"(?ms)^tools:(.*?)^(?=\w|---)", path.read_text(encoding="utf-8"))
        builtins[path.stem] = set(re.findall(r"([\w.-]+)::", tools[1] if tools else ""))

    section = (ROOT / guide).read_text(encoding="utf-8")
    section = section.partition("\n## Built-in Snippet Upstreams\n")[2].partition("\n## ")[0]
    listed = {
        row[1]: set(re.findall(r"`([^`]+)`", row[2]))
        for row in re.finditer(r"(?m)^\| \[([^]]+)\]\([^)]*\) \|(.*)$", section)
    }
    for snippet in sorted(builtins.keys() | listed.keys()):
        if listed.get(snippet) != builtins.get(snippet):
            failures.append(
                f"{guide}: upstream table lists {sorted(listed.get(snippet, []))} for {snippet!r}, "
                f"which declares {sorted(builtins.get(snippet, []))}"
            )

    literal = r"[a-z0-9][a-z0-9_-]*"  # A placeholder such as `<name>` does not match.
    for name in ("README.md", "docs/dev/CODE_MODE.md", guide):
        text = (ROOT / name).read_text(encoding="utf-8")
        created: dict[str, int] = {}
        uses: list[tuple[int, str]] = []
        for line, arguments in documented_cli_invocations(text):
            words = [word for word in arguments if not word.startswith("-")]
            snippet = next((word for word in words[2:] if re.fullmatch(literal, word)), None)
            if words[:1] != ["snippet"] or snippet is None:
                continue
            if words[1] == "add":
                created.setdefault(snippet, line)
            elif words[1] != "validate" or not any(
                re.match(r"--(?:file|code)\b", argument) for argument in arguments
            ):  # `validate NAME --file PATH` checks a body that is not saved yet.
                uses.append((line, snippet))
        for match in re.finditer(rf"""\bcodemode\.run\(\s*\\?["'`]({literal})\\?["'`]""", text):
            uses.append((text.count("\n", 0, match.start()) + 1, match[1]))
        for line, snippet in sorted(uses):
            if snippet not in builtins and created.get(snippet, line) >= line:
                failures.append(
                    f"{name}:{line}: snippet {snippet!r} is neither built in nor created earlier on the page"
                )


def validate_documented_just_recipes(failures: list[str]) -> None:
    """Require every `just NAME` in current documentation to be a Justfile recipe or alias.

    Plans and the changelog are dated records that may name future or retired recipes.
    """
    recipes = {
        recipe or alias
        for recipe, alias in re.findall(
            r"(?m)^(?:@?([A-Za-z_][\w-]*)[^:\n]*:(?!=)|alias\s+([\w-]+))",
            (ROOT / "Justfile").read_text(encoding="utf-8"),
        )
    }
    for path in repository_paths():
        name = rel(path)
        if path.is_symlink() or path.suffix.lower() not in {".md", ".mdx"}:
            continue
        if name.startswith("docs/plans/") or not (
            is_canonical(path) or path.name == "README.md" or name.startswith("docs/")
        ):
            continue
        for line, arguments in documented_cli_invocations(path.read_text(encoding="utf-8"), "just"):
            # `just NAME=value recipe` sets a variable; `just --list` runs no named recipe.
            recipe = next(
                (word for word in arguments if not re.match(r"[A-Za-z_][\w-]*=", word)), "-"
            )
            if not recipe.startswith("-") and recipe not in recipes:
                failures.append(f"{name}:{line}: just {recipe} is not a Justfile recipe")


def validate_shipped_skill_cli_examples(failures: list[str]) -> None:
    """Check shell examples in the using-labby skill against generated Clap help."""
    commands = generated_cli_help()
    skill_root = ROOT / "plugins/labby/.apm/skills/using-labby"
    for path in sorted(skill_root.rglob("*.md")):
        shell_errors: list[tuple[int, str]] = []
        examples = documented_cli_invocations(
            path.read_text(encoding="utf-8"), include_inline=False, shell_errors=shell_errors
        )
        for line, error in shell_errors:
            failures.append(f"{rel(path)}:{line}: invalid shell example: {error}")
        for line, arguments in examples:
            if error := cli_argument_error(arguments, commands):
                failures.append(f"{rel(path)}:{line}: {error}")


def rust_product_code(text: str) -> str:
    """Drop comment lines and top-level unit-test modules, wherever they stand in the file."""
    text = re.sub(r"(?m)^\s*//.*$", "", text)
    return re.sub(r"(?ms)^#\[cfg\(test\)\]\n(?:#\[[^\n]*\n)*mod \w+ \{.*?^\}", "", text)


def undeclared_degradation_codes() -> list[str]:
    """Find degradations recorded or built outside the files the code tables are read from."""
    failures = []
    source = ROOT / "crates/labby/src"
    constants = set(
        re.findall(
            r"\bconst (\w+):", rust_product_code((source / "runtime_health.rs").read_text(encoding="utf-8"))
        )
    )
    for path in sorted(source.rglob("*.rs")):
        if path.stem.endswith("tests") or "tests" in path.relative_to(source).parts:
            continue
        text = path.read_text(encoding="utf-8")
        if "record_degraded(" not in text and "ConfigProblem {" not in text:
            continue
        name = path.relative_to(ROOT).as_posix()
        code = rust_product_code(text)
        for argument in re.findall(r"\.record_degraded\(\s*([^,]+?)\s*,", code):
            if argument != "problem.code" and argument.rsplit("::", 1)[-1] not in constants:
                failures.append(
                    f"{name}: record_degraded({argument}) must use a constant from runtime_health.rs"
                )
        if path != source / "composition/config_check.rs" and re.search(
            r"(?<!struct )\bConfigProblem \{\s*\w+:", code
        ):
            failures.append(f"{name}: build ConfigProblem only in composition/config_check.rs")
    return failures


def readiness_and_config_codes() -> tuple[set[str], set[str]]:
    """Read the codes `/ready` can return and the doctor-only ones from the Rust sources."""
    sources = {}
    for name in ("runtime_health", "api/health", "composition/config_check", "dispatch/doctor/system"):
        text = (ROOT / f"crates/labby/src/{name}.rs").read_text(encoding="utf-8")
        sources[name] = rust_product_code(text)
    health = sources["runtime_health"] + sources["api/health"]
    ready = set(re.findall(r'const \w+: &(?:\'static )?str\s*=\s*"([a-z0-9_]+)"', health))
    ready.update(re.findall(r'degraded\.push\(\s*"([a-z0-9_]+)"', health))

    # `labby serve` records the non-fatal runtime guard problems for `/ready`.
    config = sources["composition/config_check"]
    guards = re.search(r"(?ms)^(?:pub(?:\([^)]*\))? )?fn validate_runtime_guards\(.*?^}", config)
    for problem in (guards.group() if guards else "").split("ConfigProblem {")[1:]:
        if re.search(r"\bfatal:\s*false\b", problem):
            ready.update(re.findall(r'\bcode:\s*"([a-z0-9_]+)"', problem))
    doctor = set(re.findall(r'\bcode:\s*"([a-z0-9_]+)"', config))
    doctor.update(re.findall(r'"capability:([a-z0-9_]+)"', sources["dispatch/doctor/system"]))
    return ready, doctor - ready


def validate_readiness_codes(failures: list[str]) -> None:
    """Match the documented readiness codes and doctor check ids with the emitted ones."""
    reference = "docs/services/DOCTOR.md"
    text = (ROOT / reference).read_text(encoding="utf-8")
    ready, config = readiness_and_config_codes()
    failures.extend(undeclared_degradation_codes())
    for heading, emitted in (("Readiness codes", ready), ("Configuration codes", config)):
        documented = service_names_from_table(text, heading)
        for code in sorted(emitted - documented):
            failures.append(f"{reference}: {heading} table omits `{code}`")
        for code in sorted(documented - emitted):
            failures.append(f"{reference}: {heading} table lists `{code}`, which Labby never emits")

    doctor = rust_product_code(
        (ROOT / "crates/labby/src/dispatch/doctor/system.rs").read_text(encoding="utf-8")
    )
    known = {f"capability:{code}" for code in ready | config}
    known.update(f"{prefix}:<code>" for prefix in re.findall(r'check: format!\("(\w+):\{', doctor))
    known.update(re.findall(r'"(config:[^"{}]+)"', doctor))
    for name in (reference, "docs/services/SETUP.md", "docs/runtime/HOST_GATEWAY.md"):
        text = (ROOT / name).read_text(encoding="utf-8")
        for match in re.finditer(r"`((?:capability|config|subsystem):[^`\s]+)`", text):
            if match[1] not in known:
                line = text.count("\n", 0, match.start()) + 1
                failures.append(f"{name}:{line}: doctor never emits the check id {match[1]}")


def main() -> int:
    failures: list[str] = []
    paths = canonical_docs()
    maintained_noncanonical = maintained_noncanonical_docs()

    owned = {rel(path) for path in repository_paths()}
    for retired in RETIRED_PATHS:
        present = any(name == retired or name.startswith(retired + "/") for name in owned)
        if present and ((ROOT / retired).exists() or (ROOT / retired).is_symlink()):
            failures.append(f"retired product doc still present: {retired}")

    for path in [*paths, *maintained_noncanonical]:
        validate_links(path, failures)
        validate_stale_tokens(path, failures)

    validate_duplicates(paths, failures)
    validate_service_index_coverage(failures)
    validate_instruction_symlinks(failures)
    validate_instruction_budgets(failures)
    validate_auth_bypass_guidance(failures)
    validate_install_config_deployment_contracts(failures)
    validate_provisioning_guide(failures)
    validate_readme_skill_list(failures)
    validate_shipped_skill_cli_examples(failures)
    validate_documented_cli_commands(failures)
    validate_snippet_examples(failures)
    validate_documented_just_recipes(failures)
    validate_readiness_codes(failures)

    if failures:
        print(f"product docs check failed ({len(failures)} issue(s)):", file=sys.stderr)
        for failure in failures:
            print(f"  - {failure}", file=sys.stderr)
        return 1

    print(
        "product docs check passed: "
        f"{len(paths)} canonical docs, {len(maintained_noncanonical)} maintained planning/feature docs; "
        "service indexes and instruction symlinks valid"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
