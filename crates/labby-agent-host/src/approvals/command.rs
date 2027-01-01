//! Which shell commands a rule can name, and what it is called there.
//!
//! [`action`] is the only judge: a rule is saved under the name it gives a
//! command, and answers another command only when that one gets the same name.
//! So a command that may never have a rule can never match one either, also one
//! saved before this list knew it.
//!
//! It reads no shell grammar. A command with any character that could make the
//! shell do more than run one program with plain words gets no name. Neither
//! does a program that runs what it is given, nor an option that does.

/// What makes more of a command than one program and its words, or hides what
/// the program gets: chains, pipes, redirects, expansions, quotes, patterns.
const SHELL: &[char] = &[
    ';', '&', '|', '`', '$', '<', '>', '(', ')', '{', '}', '"', '\'', '\\', '*', '?', '[', ']',
    '!', '#', '^',
];

/// Programs that run a program, a script or an expression they are given, here
/// or on another computer, or send and fetch files for anyone.
const RUN_OTHERS: &[&str] = &[
    // Run what follows them.
    "sudo",
    "doas",
    "su",
    "pkexec",
    "runuser",
    "run0",
    "env",
    "xargs",
    "timeout",
    "gtimeout",
    "nice",
    "ionice",
    "chrt",
    "taskset",
    "nohup",
    "setsid",
    "stdbuf",
    "unbuffer",
    "flock",
    "chroot",
    "unshare",
    "nsenter",
    "bwrap",
    "firejail",
    "proot",
    "fakeroot",
    "systemd-run",
    "systemd-inhibit",
    "time",
    "command",
    "builtin",
    "exec",
    "eval",
    "source",
    ".",
    "trap",
    "coproc",
    "alias",
    "watch",
    "entr",
    "watchexec",
    "nodemon",
    "caffeinate",
    "arch",
    "setarch",
    "parallel",
    "strace",
    "ltrace",
    "gdb",
    "lldb",
    "valgrind",
    "perf",
    "script",
    "expect",
    "at",
    "batch",
    "crontab",
    "launchctl",
    "systemctl",
    "service",
    "tmux",
    "screen",
    "zellij",
    "open",
    "xdg-open",
    "start",
    "direnv",
    "dotenv",
    "op",
    "chamber",
    "doppler",
    "hyperfine",
    "faketime",
    // Shells and languages.
    "bash",
    "sh",
    "zsh",
    "dash",
    "ash",
    "fish",
    "ksh",
    "mksh",
    "csh",
    "tcsh",
    "nu",
    "xonsh",
    "elvish",
    "busybox",
    "toybox",
    "pwsh",
    "powershell",
    "cmd",
    "wsl",
    "osascript",
    "node",
    "nodejs",
    "deno",
    "bun",
    "tsx",
    "ts-node",
    "python",
    "pythonw",
    "pypy",
    "ipython",
    "perl",
    "ruby",
    "irb",
    "php",
    "lua",
    "luajit",
    "tclsh",
    "wish",
    "java",
    "jshell",
    "groovy",
    "scala",
    "kotlin",
    "elixir",
    "iex",
    "erl",
    "escript",
    "ghc",
    "runghc",
    "julia",
    "swift",
    "dotnet",
    "racket",
    "guile",
    "sbcl",
    "clojure",
    "clj",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "sed",
    "gsed",
    "bc",
    "m4",
    "gcc",
    "g++",
    "cc",
    "c++",
    "clang",
    "clang++",
    "rustc",
    "ld",
    "sqlite",
    "psql",
    "mysql",
    "mariadb",
    "mongosh",
    "redis-cli",
    // Package runners, environments and hosts.
    "npx",
    "pnpx",
    "bunx",
    "uvx",
    "pipx",
    "poetry",
    "pipenv",
    "pdm",
    "hatch",
    "conda",
    "mamba",
    "micromamba",
    "tox",
    "nox",
    "bundle",
    "bundler",
    "rake",
    "gem",
    "nix",
    "nix-shell",
    "nix-env",
    "nix-build",
    "guix",
    "devbox",
    "devcontainer",
    "vagrant",
    "incus",
    "lxc",
    "podman",
    "nerdctl",
    "docker-compose",
    "helm",
    "terraform",
    "tofu",
    "ansible",
    "ansible-playbook",
    "ssh",
    "mosh",
    "scp",
    "sftp",
    "rsync",
    "rclone",
    "telnet",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "curl",
    "wget",
    "aria2c",
    "http",
    "https",
    "xh",
    // Run a program from their options, or from inside.
    "find",
    "fd",
    "fdfind",
    "rg",
    "ag",
    "ack",
    "tar",
    "gtar",
    "bsdtar",
    "zip",
    "unzip",
    "7z",
    "cpio",
    "vim",
    "vi",
    "view",
    "nvim",
    "emacs",
    "emacsclient",
    "ed",
    "ex",
    "nano",
    "code",
    "cursor",
    "less",
    "more",
    "most",
    "man",
    "info",
    "split",
    "csplit",
    "install",
    "dd",
    "tee",
    "pre-commit",
    "husky",
    "lefthook",
    "act",
    "meson",
    "cmake",
    "ninja",
    "gradle",
    "gradlew",
    "mvn",
    "ant",
    "bazel",
    "buck",
    "buck2",
    // Agents.
    "claude",
    "codex",
    "gemini",
    "opencode",
    "aider",
    "amp",
    "goose",
    "labby",
];

/// Programs without actions of their own, which run nothing: a rule names the
/// program alone.
const PLAIN: &[&str] = &[
    "ls",
    "eza",
    "exa",
    "cat",
    "head",
    "tail",
    "wc",
    "nl",
    "tac",
    "rev",
    "cut",
    "tr",
    "uniq",
    "comm",
    "paste",
    "join",
    "fold",
    "column",
    "grep",
    "egrep",
    "fgrep",
    "zgrep",
    "diff",
    "cmp",
    "stat",
    "file",
    "du",
    "df",
    "tree",
    "which",
    "whereis",
    "type",
    "whoami",
    "id",
    "groups",
    "hostname",
    "uname",
    "uptime",
    "date",
    "cal",
    "pwd",
    "echo",
    "printf",
    "true",
    "false",
    "sleep",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "touch",
    "mkdir",
    "rmdir",
    "cp",
    "mv",
    "ln",
    "rm",
    "chmod",
    "jq",
    "yq",
    "md5sum",
    "sha1sum",
    "sha256sum",
    "shasum",
    "cksum",
    "b3sum",
    "base64",
    "xxd",
    "hexdump",
    "od",
    "strings",
    "ps",
    "pgrep",
    "lsof",
    "free",
    "nproc",
    "lscpu",
    "lsblk",
    "seq",
    "test",
    "tokei",
    "cloc",
];

/// Programs whose second word is the action, with the actions that run nothing
/// they are given: the rest get no rule.
const KNOWN_ACTIONS: &[(&str, &[&str])] = &[
    (
        "git",
        &[
            "add",
            "blame",
            "branch",
            "cat-file",
            "check-ignore",
            "checkout",
            "cherry",
            "cherry-pick",
            "clone",
            "commit",
            "count-objects",
            "describe",
            "diff",
            "diff-tree",
            "fetch",
            "for-each-ref",
            "log",
            "ls-files",
            "ls-remote",
            "ls-tree",
            "merge",
            "merge-base",
            "mv",
            "name-rev",
            "pull",
            "push",
            "range-diff",
            "reflog",
            "reset",
            "restore",
            "rev-list",
            "rev-parse",
            "revert",
            "rm",
            "shortlog",
            "show",
            "show-ref",
            "stash",
            "status",
            "switch",
            "tag",
            "version",
            "worktree",
        ],
    ),
    (
        "docker",
        &[
            "diff", "events", "history", "images", "info", "inspect", "logs", "port", "ps",
            "stats", "top", "version",
        ],
    ),
    (
        "kubectl",
        &[
            "api-resources",
            "api-versions",
            "cluster-info",
            "describe",
            "explain",
            "get",
            "logs",
            "top",
            "version",
        ],
    ),
    (
        "go",
        &["build", "doc", "fmt", "list", "test", "version", "vet"],
    ),
    (
        "cargo",
        &[
            "bench", "build", "check", "clippy", "deny", "doc", "fmt", "metadata", "nextest",
            "test", "tree", "update", "version",
        ],
    ),
    ("pip", &["check", "freeze", "list", "show"]),
    ("uv", &["tree", "version"]),
    (
        "brew",
        &[
            "deps", "desc", "info", "leaves", "list", "outdated", "search", "uses",
        ],
    ),
    ("mise", &["current", "ls", "where", "which"]),
];

/// The areas of `gh` whose next word is the action: `gh pr view` is not
/// `gh pr merge`.
const GH: &[&str] = &[
    "cache", "issue", "label", "pr", "project", "release", "repo", "run", "search", "workflow",
];

/// Actions of any other program that run what they are given, install what then
/// runs, or change what a later command runs.
const RUN_ACTIONS: &[&str] = &[
    "add",
    "alias",
    "api",
    "apply",
    "attach",
    "bin",
    "ci",
    "compose",
    "config",
    "create",
    "debug",
    "deploy",
    "dlx",
    "edit",
    "enter",
    "env",
    "eval",
    "exec",
    "execute",
    "extension",
    "get",
    "global",
    "hook",
    "hooks",
    "i",
    "init",
    "install",
    "invoke",
    "it",
    "link",
    "login",
    "ops",
    "plugin",
    "plugins",
    "proxy",
    "publish",
    "rebuild",
    "repl",
    "run",
    "run-script",
    "script",
    "self",
    "serve",
    "set",
    "setup",
    "shell",
    "spawn",
    "ssh",
    "sync",
    "tool",
    "up",
    "update",
    "upgrade",
    "x",
];

/// Long options that run a program, load a file as code or settings, or work in
/// another folder. A program can take a shorter spelling, and `git` takes any.
const RUN_OPTIONS: &[&str] = &[
    "exec",
    "exec-path",
    "ext-diff",
    "extcmd",
    "eval",
    "upload-pack",
    "receive-pack",
    "template",
    "config",
    "config-env",
    "config-file",
    "output",
    "output-directory",
    "textconv",
    "strategy",
    "gpg-sign",
    "toolexec",
    "vettool",
    "modfile",
    "overlay",
];
/// More of them, for programs other than `git`.
const RUN_OPTIONS_ELSEWHERE: &[&str] = &[
    "compress-program",
    "command",
    "cmd",
    "shell",
    "script-shell",
    "script",
    "run",
    "prefix",
    "dir",
    "cwd",
    "chdir",
    "directory",
    "workdir",
    "working-directory",
    "root",
    "manifest-path",
    "makefile",
    "file",
    "justfile",
    "set",
    "kubeconfig",
    "userconfig",
    "globalconfig",
    "node-options",
    "require",
    "import",
    "loader",
    "plugin",
    "resolve-plugins-relative-to",
    "runner",
    "registry",
    "index-url",
    "pager",
    "editor",
    "hook",
    "pre",
    "post",
    "host",
    "context",
    "server",
    "reporter",
    "env-file",
];

const MAX_COMMAND: usize = 4096;

/// A word that can be an action, as in `cargo test`.
fn is_action(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_lowercase())
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | ':'))
}

/// A program's name without the version some are installed under: `python3.12`
/// is `python`.
fn unversioned(name: &str) -> &str {
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '_'));
    if bare.is_empty() { name } else { bare }
}

fn runs_others(name: &str) -> bool {
    RUN_OTHERS.contains(&name) || RUN_OTHERS.contains(&unversioned(name))
}

/// Whether one of a command's later words could run something, or have the
/// program read its instructions from elsewhere.
fn is_risky(program: &str, word: &str) -> bool {
    let git = program == "git";
    let Some(option) = word.strip_prefix('-') else {
        // `make test SHELL=x`, and git's `ext::program` addresses.
        return word.contains('=') || (git && word.contains("::"));
    };
    let name = option.strip_prefix('-').unwrap_or(option);
    let name = name.split('=').next().unwrap_or_default();
    if option.is_empty() || name.is_empty() {
        return false;
    }
    let named = |of: &&str| of.starts_with(name) || name.starts_with(*of);
    if option.starts_with('-') || name.len() > 2 {
        // Some programs, such as Go's, take a long option after one dash.
        let long = RUN_OPTIONS.iter().any(|of| named(of))
            || (!git && RUN_OPTIONS_ELSEWHERE.iter().any(|of| named(of)));
        if long {
            return true;
        }
    }
    let short = if git { "xucS" } else { "xucSCefdIro" };
    !option.starts_with('-') && option.contains(|c| short.contains(c))
}

/// Whether a `git` command throws away work, which its action alone does not
/// say.
fn is_forced(action: &str, word: &str) -> bool {
    match action {
        "push" => {
            word.starts_with(['+', ':'])
                || ["--f", "--d", "--mi", "--pru"]
                    .iter()
                    .any(|start| word.starts_with(start) && !word.starts_with("--dry"))
                || (word.starts_with('-') && !word.starts_with("--") && word.contains(['f', 'd']))
        }
        "reset" => word.starts_with("--h"),
        _ => false,
    }
}

/// The name a rule has for `command`: its program, and the action where it has
/// one. `None` where no rule may answer it.
pub(super) fn action(command: &str) -> Option<String> {
    let command = command.trim_matches([' ', '\t']);
    let odd = |c: char| SHELL.contains(&c) || (c != '\t' && (c.is_control() || !c.is_ascii()));
    if command.len() > MAX_COMMAND || command.contains(odd) {
        return None;
    }
    let mut words = command.split([' ', '\t']).filter(|word| !word.is_empty());
    let program = words.next()?;
    let words: Vec<&str> = words.collect();
    // A path can be to a file the agent wrote. Where capitals do not matter,
    // `SUDO` is `sudo`.
    let plain_name = program.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && program.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.' | '+')
        });
    let script = [".exe", ".cmd", ".bat", ".com", ".sh", ".ps1"];
    if !plain_name || script.iter().any(|end| program.ends_with(end)) || runs_others(program) {
        return None;
    }
    if PLAIN.contains(&program) {
        return Some(program.to_owned());
    }
    if words.iter().any(|word| is_risky(program, word)) {
        return None;
    }
    let second = words.first().copied();
    if program == "gh" {
        let (area, act) = (second?, words.get(1).copied()?);
        let known = GH.contains(&area) && is_action(act);
        return known.then(|| format!("gh {area} {act}"));
    }
    if let Some((_, actions)) = KNOWN_ACTIONS
        .iter()
        .find(|(known, _)| *known == program || *known == unversioned(program))
    {
        let act = second.filter(|act| actions.contains(act))?;
        let forced = program == "git" && words.iter().any(|word| is_forced(act, word));
        return (!forced).then(|| format!("{program} {act}"));
    }
    match second {
        Some(act) if is_action(act) => {
            let runs = RUN_ACTIONS.contains(&act) || runs_others(act);
            (!runs).then(|| format!("{program} {act}"))
        }
        // An action later on is one the program's name alone does not say.
        _ if words.iter().any(|word| is_action(word)) => None,
        _ => Some(program.to_owned()),
    }
}

/// The words of a command that can name a file, for [`super::folder`] to judge.
pub(super) fn paths(command: &str) -> impl Iterator<Item = &str> {
    command
        .split([' ', '\t', '=', ':', ','])
        // `-t.git` is the option `-t` with `.git`.
        .flat_map(|word| {
            [
                Some(word),
                word.strip_prefix('-').and_then(|word| word.get(1..)),
            ]
        })
        .flatten()
        .filter(|word| !word.is_empty())
}

#[cfg(test)]
mod tests;
