//! Which shell commands a rule can name, and what it is called there.
//!
//! [`action`] is the only judge: a rule is saved under the name it gives a
//! command, and answers another command only when that one gets the same name.
//! Few commands share a name: those in [`GENERAL`], with options that are known
//! to be harmless. Any other is called by all its words, so its rule covers
//! nothing else.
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
    "noglob",
    "run-parts",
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
    "xvfb-run",
    "numactl",
    "torsocks",
    "torify",
    "proxychains",
    "proxychains4",
    "dbus-run-session",
    "dbus-launch",
    "catchsegv",
    "rlwrap",
    "vite-node",
    "qjs",
    "esno",
    "jiti",
    "babel-node",
    "ts-node-dev",
    "concurrently",
    "npm-run-all",
    "cross-env",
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

/// Programs that show keys and passwords, or everything in the environment.
const SECRETS: &[&str] = &[
    "printenv",
    "security",
    "secret-tool",
    "keyctl",
    "gpg",
    "pass",
    "op",
    "bw",
    "vault",
    "sops",
    "age",
];

/// Programs that end or delete what they are given: in another folder, the same
/// words can be about something else.
const DESTROY: &[&str] = &[
    "rm", "rmdir", "unlink", "shred", "truncate", "srm", "trash", "kill", "pkill", "killall",
    "skill", "shutdown", "reboot", "halt", "poweroff", "mkfs", "fdisk", "parted", "wipefs",
    "diskutil", "dropdb", "dropuser",
];
/// Words that say a command does, whatever its program.
const DESTROY_WORDS: &[&str] = &[
    "delete", "destroy", "remove", "rm", "rmi", "erase", "purge", "prune", "wipe", "drop",
];

/// A command whose rule also covers its usual options and other words.
struct General {
    /// The command as the rule names it.
    name: &'static str,
    /// The short options it can have, also several after one dash.
    short: &'static str,
    /// The long ones, by their whole names.
    long: &'static [&'static str],
    /// It can have other words: files, branches, tests.
    words: bool,
}

/// None of these options runs a program, writes a file or loads code. What is
/// not in the list leaves the command a name of its own.
const GENERAL: &[General] = &[
    General {
        name: "ls",
        short: "aAbBcCdfFgGhiklmnNopqQrRsStTuUvwxXZ1",
        long: &[
            "all",
            "almost-all",
            "color",
            "human-readable",
            "recursive",
            "size",
            "sort",
            "time",
        ],
        words: true,
    },
    General {
        name: "cat",
        short: "AbeEnstTuv",
        long: &["number", "number-nonblank", "show-all", "squeeze-blank"],
        words: true,
    },
    General {
        name: "head",
        short: "cnqv0123456789",
        long: &["bytes", "lines", "quiet", "verbose"],
        words: true,
    },
    General {
        name: "tail",
        short: "cnqv0123456789",
        long: &["bytes", "lines", "quiet", "verbose"],
        words: true,
    },
    General {
        name: "wc",
        short: "cmlLw",
        long: &["bytes", "chars", "lines", "words"],
        words: true,
    },
    General {
        name: "grep",
        short: "aABcCeEFhHiIlLmnoqrsvwx0123456789",
        long: &[
            "after-context",
            "before-context",
            "color",
            "context",
            "count",
            "exclude",
            "exclude-dir",
            "extended-regexp",
            "files-with-matches",
            "fixed-strings",
            "ignore-case",
            "include",
            "invert-match",
            "line-number",
            "max-count",
            "only-matching",
            "recursive",
            "regexp",
            "word-regexp",
        ],
        words: true,
    },
    General {
        name: "diff",
        short: "abBdiNqstuUwy0123456789",
        long: &[
            "brief",
            "ignore-all-space",
            "side-by-side",
            "stat",
            "unified",
        ],
        words: true,
    },
    General {
        name: "stat",
        short: "cfLx",
        long: &["format"],
        words: true,
    },
    General {
        name: "du",
        short: "abcdhkmsx0123456789",
        long: &["human-readable", "max-depth", "summarize"],
        words: true,
    },
    General {
        name: "df",
        short: "ahHikmT",
        long: &["human-readable"],
        words: true,
    },
    General {
        name: "pwd",
        short: "LP",
        long: &[],
        words: false,
    },
    General {
        name: "whoami",
        short: "",
        long: &[],
        words: false,
    },
    General {
        name: "uname",
        short: "amnoprsv",
        long: &[],
        words: false,
    },
    General {
        name: "which",
        short: "a",
        long: &["all"],
        words: true,
    },
    General {
        name: "basename",
        short: "as",
        long: &[],
        words: true,
    },
    General {
        name: "dirname",
        short: "",
        long: &[],
        words: true,
    },
    General {
        name: "realpath",
        short: "ems",
        long: &[],
        words: true,
    },
    General {
        name: "git status",
        short: "bsuvz",
        long: &[
            "branch",
            "ignored",
            "long",
            "porcelain",
            "short",
            "show-stash",
            "untracked-files",
            "verbose",
        ],
        words: true,
    },
    General {
        name: "git log",
        short: "cgGiLnpPsSuUw0123456789",
        long: &[
            "abbrev-commit",
            "after",
            "all",
            "author",
            "before",
            "branches",
            "cached",
            "color",
            "date",
            "decorate",
            "diff-filter",
            "first-parent",
            "follow",
            "format",
            "graph",
            "grep",
            "max-count",
            "merges",
            "name-only",
            "name-status",
            "no-color",
            "no-decorate",
            "no-merges",
            "no-patch",
            "numstat",
            "oneline",
            "patch",
            "pretty",
            "remotes",
            "reverse",
            "shortstat",
            "since",
            "skip",
            "stat",
            "tags",
            "until",
        ],
        words: true,
    },
    General {
        name: "git diff",
        short: "bMpRSuUw0123456789",
        long: &[
            "cached",
            "check",
            "color",
            "color-words",
            "diff-filter",
            "exit-code",
            "find-renames",
            "ignore-all-space",
            "ignore-space-change",
            "merge-base",
            "minimal",
            "name-only",
            "name-status",
            "no-color",
            "numstat",
            "patch",
            "quiet",
            "shortstat",
            "staged",
            "stat",
            "summary",
            "unified",
            "word-diff",
        ],
        words: true,
    },
    General {
        name: "git show",
        short: "bMpsSuUw0123456789",
        long: &[
            "abbrev-commit",
            "color",
            "format",
            "name-only",
            "name-status",
            "no-color",
            "no-patch",
            "numstat",
            "oneline",
            "patch",
            "pretty",
            "shortstat",
            "stat",
            "summary",
        ],
        words: true,
    },
    General {
        name: "git blame",
        short: "ceflLnpswCM0123456789",
        long: &["date", "porcelain", "show-email"],
        words: true,
    },
    General {
        name: "git ls-files",
        short: "cdkmostuz",
        long: &[
            "cached",
            "deleted",
            "error-unmatch",
            "exclude-standard",
            "modified",
            "others",
            "stage",
        ],
        words: true,
    },
    General {
        name: "git ls-tree",
        short: "dlrtz",
        long: &["name-only"],
        words: true,
    },
    General {
        name: "git rev-parse",
        short: "q",
        long: &[
            "abbrev-ref",
            "absolute-git-dir",
            "git-dir",
            "is-inside-work-tree",
            "quiet",
            "short",
            "show-toplevel",
            "symbolic-full-name",
            "verify",
        ],
        words: true,
    },
    General {
        name: "git rev-list",
        short: "n0123456789",
        long: &["all", "count", "left-right", "max-count", "no-merges"],
        words: true,
    },
    General {
        name: "git merge-base",
        short: "a",
        long: &["all", "fork-point", "is-ancestor"],
        words: true,
    },
    General {
        name: "git describe",
        short: "",
        long: &["all", "always", "dirty", "long", "tags"],
        words: true,
    },
    General {
        name: "git shortlog",
        short: "ens",
        long: &["all", "no-merges", "numbered", "summary"],
        words: true,
    },
    General {
        name: "git branch",
        short: "arv",
        long: &["all", "list", "remotes", "show-current", "verbose"],
        words: false,
    },
    General {
        name: "git add",
        short: "Anuv",
        long: &["all", "dry-run", "intent-to-add", "update", "verbose"],
        words: true,
    },
    General {
        name: "gh pr view",
        short: "cR",
        long: &["comments", "json", "repo"],
        words: true,
    },
    General {
        name: "gh pr list",
        short: "ABHLRs",
        long: &[
            "author", "base", "head", "json", "label", "limit", "repo", "search", "state",
        ],
        words: true,
    },
    General {
        name: "gh pr diff",
        short: "R",
        long: &["color", "name-only", "patch", "repo"],
        words: true,
    },
    General {
        name: "gh pr checks",
        short: "R",
        long: &["json", "repo", "required"],
        words: true,
    },
    General {
        name: "gh pr status",
        short: "R",
        long: &["repo"],
        words: false,
    },
    General {
        name: "gh issue view",
        short: "cR",
        long: &["comments", "json", "repo"],
        words: true,
    },
    General {
        name: "gh issue list",
        short: "aALlRsS",
        long: &[
            "assignee", "author", "json", "label", "limit", "repo", "search", "state",
        ],
        words: true,
    },
    General {
        name: "gh run view",
        short: "jRv",
        long: &[
            "exit-status",
            "job",
            "json",
            "log",
            "log-failed",
            "repo",
            "verbose",
        ],
        words: true,
    },
    General {
        name: "gh run list",
        short: "bcLRsw",
        long: &[
            "branch", "commit", "json", "limit", "repo", "status", "workflow",
        ],
        words: true,
    },
    General {
        name: "gh release list",
        short: "LR",
        long: &["json", "limit", "repo"],
        words: false,
    },
    General {
        name: "gh release view",
        short: "R",
        long: &["json", "repo"],
        words: true,
    },
    General {
        name: "gh repo view",
        short: "b",
        long: &["branch", "json"],
        words: true,
    },
    General {
        name: "cargo test",
        short: "jpqvF",
        long: &[
            "all",
            "all-features",
            "all-targets",
            "bin",
            "bins",
            "doc",
            "example",
            "examples",
            "exact",
            "exclude",
            "features",
            "frozen",
            "ignored",
            "include-ignored",
            "jobs",
            "lib",
            "list",
            "locked",
            "no-default-features",
            "no-fail-fast",
            "no-run",
            "nocapture",
            "offline",
            "package",
            "quiet",
            "release",
            "skip",
            "test",
            "test-threads",
            "tests",
            "verbose",
            "workspace",
        ],
        words: true,
    },
    General {
        name: "cargo build",
        short: "jpqvrF",
        long: &[
            "all",
            "all-features",
            "all-targets",
            "bin",
            "bins",
            "example",
            "examples",
            "exclude",
            "features",
            "frozen",
            "jobs",
            "lib",
            "locked",
            "no-default-features",
            "offline",
            "package",
            "quiet",
            "release",
            "test",
            "tests",
            "verbose",
            "workspace",
        ],
        words: false,
    },
    General {
        name: "cargo check",
        short: "jpqvrF",
        long: &[
            "all",
            "all-features",
            "all-targets",
            "bin",
            "bins",
            "example",
            "examples",
            "exclude",
            "features",
            "frozen",
            "jobs",
            "lib",
            "locked",
            "no-default-features",
            "offline",
            "package",
            "quiet",
            "release",
            "test",
            "tests",
            "verbose",
            "workspace",
        ],
        words: false,
    },
    General {
        name: "cargo clippy",
        short: "jpqvrFADW",
        long: &[
            "all",
            "all-features",
            "all-targets",
            "bin",
            "bins",
            "exclude",
            "features",
            "frozen",
            "lib",
            "locked",
            "no-default-features",
            "no-deps",
            "offline",
            "package",
            "quiet",
            "release",
            "test",
            "tests",
            "verbose",
            "workspace",
        ],
        words: false,
    },
    General {
        name: "cargo fmt",
        short: "pqv",
        long: &["all", "check", "package", "quiet", "verbose"],
        words: false,
    },
    General {
        name: "cargo tree",
        short: "deip",
        long: &[
            "all-features",
            "depth",
            "duplicates",
            "edges",
            "features",
            "invert",
            "no-default-features",
            "package",
            "workspace",
        ],
        words: false,
    },
    General {
        name: "go test",
        short: "v",
        long: &[
            "bench", "benchmem", "count", "cover", "failfast", "json", "race", "run", "short",
            "skip", "tags", "timeout",
        ],
        words: true,
    },
    General {
        name: "go build",
        short: "v",
        long: &["race", "tags"],
        words: true,
    },
    General {
        name: "go vet",
        short: "v",
        long: &["tags"],
        words: true,
    },
    General {
        name: "go fmt",
        short: "nx",
        long: &[],
        words: true,
    },
    General {
        name: "go version",
        short: "",
        long: &[],
        words: false,
    },
    General {
        name: "pytest",
        short: "klmqsvx",
        long: &[
            "durations",
            "exitfirst",
            "failed-first",
            "last-failed",
            "maxfail",
            "quiet",
            "tb",
            "verbose",
        ],
        words: true,
    },
    General {
        name: "mix test",
        short: "",
        long: &[
            "cover",
            "exclude",
            "failed",
            "max-failures",
            "only",
            "seed",
            "slowest",
            "stale",
            "trace",
        ],
        words: true,
    },
    General {
        name: "mix format",
        short: "",
        long: &["check-formatted", "dry-run"],
        words: true,
    },
    General {
        name: "mix compile",
        short: "",
        long: &["force", "warnings-as-errors"],
        words: false,
    },
    General {
        name: "pnpm test",
        short: "",
        long: &[],
        words: true,
    },
    General {
        name: "npm test",
        short: "",
        long: &[],
        words: true,
    },
    General {
        name: "yarn test",
        short: "",
        long: &[],
        words: true,
    },
    General {
        name: "docker ps",
        short: "aflnqs",
        long: &[
            "all", "filter", "format", "last", "latest", "no-trunc", "quiet", "size",
        ],
        words: false,
    },
    General {
        name: "docker images",
        short: "afq",
        long: &["all", "digests", "filter", "format", "quiet"],
        words: true,
    },
    General {
        name: "docker logs",
        short: "fnt",
        long: &["details", "follow", "since", "tail", "timestamps", "until"],
        words: true,
    },
    General {
        name: "pip list",
        short: "",
        long: &["format", "outdated"],
        words: false,
    },
    General {
        name: "pip show",
        short: "f",
        long: &["files"],
        words: true,
    },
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
    "do",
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
    "workspace",
    "workspaces",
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
    "python",
    "ldflags",
    "gcflags",
    "asmflags",
    "gccgoflags",
    "extract-with",
    "project",
    "directory",
];

/// A rule's name can be as long.
pub(super) const MAX_COMMAND: usize = 500;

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
fn is_risky(program: &str, act: Option<&str>, word: &str) -> bool {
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
    // What these letters stand for is another thing in each action.
    let short = match act {
        _ if !git => "xucSCefdIro",
        Some("clone") => "uc",
        Some("fetch" | "ls-remote" | "pull") => "uS",
        Some("log" | "diff" | "show" | "cherry-pick") => "",
        _ => "xS",
    };
    !option.starts_with('-') && option.contains(|c| short.contains(c))
}

/// Whether a `git` command throws away work.
fn is_forced(action: &str, words: &[&str]) -> bool {
    let first = words.iter().find(|word| !word.starts_with('-')).copied();
    let long = |starts: &[&str]| {
        let starts = |word: &&str| starts.iter().any(|start| word.starts_with(start));
        words.iter().any(starts)
    };
    let short = |of: &[char]| {
        let has =
            |word: &&str| word.starts_with('-') && !word.starts_with("--") && word.contains(of);
        words.iter().any(has)
    };
    match action {
        "push" => {
            let cuts = |word: &&str| {
                word.starts_with(['+', ':'])
                    || (!word.starts_with("--dry")
                        && ["--f", "--d", "--mi", "--pru"]
                            .iter()
                            .any(|start| word.starts_with(start)))
            };
            words.iter().any(cuts) || short(&['f', 'd'])
        }
        "reset" => long(&["--h", "--me", "--k"]),
        "branch" | "tag" => long(&["--d", "--f", "--mo"]) || short(&['d', 'D', 'f', 'M', 'C']),
        // `git checkout a.txt` takes back what was changed in the file. Without
        // a `.`, only the folder tells a file from a branch: see `may_be_files`.
        "checkout" | "switch" => {
            words.contains(&"--")
                || long(&["--f", "--di", "--ou", "--th", "--pat"])
                || words
                    .iter()
                    .any(|word| word.contains('.') || word.starts_with(':'))
                || short(&['f', 'B', 'C', 'p'])
        }
        "fetch" => long(&["--fo", "--pru", "+"]) || short(&['f', 'p', 'P']),
        "restore" | "rm" => true,
        "stash" => !matches!(
            first,
            None | Some("push" | "save" | "list" | "show" | "apply")
        ),
        // A strategy is a program of that name.
        "merge" | "pull" | "cherry-pick" | "revert" => {
            long(&["--str", "--ab", "--sk", "--quit", "--fo", "--pru", "+"])
                || short(&['s', 'X', 'f', 'p'])
        }
        "worktree" => {
            !matches!(first, Some("list" | "add")) || long(&["--f"]) || short(&['f', 'B'])
        }
        "reflog" => !matches!(first, None | Some("show" | "exists")),
        _ => false,
    }
}

/// The rule that covers `words` with its usual options, if there is one.
fn general(words: &[&str]) -> Option<&'static str> {
    let known = GENERAL.iter().find(|known| {
        let name = known.name.split(' ');
        let count = name.clone().count();
        words.len() >= count && name.eq(words[..count].iter().copied())
    })?;
    let rest = &words[known.name.split(' ').count()..];
    let covered = rest.iter().enumerate().all(|(at, word)| {
        let Some(option) = word.strip_prefix('-') else {
            let after_option = at > 0 && rest[at - 1].starts_with('-');
            // None of its options has a value: the word would be a new branch.
            let value = after_option && known.name != "git branch" && is_value(word);
            // `pytest @file` takes options from the file.
            return (known.words && (known.name.starts_with("git ") || !word.starts_with('@')))
                || value;
        };
        if option.is_empty() || option == "-" {
            return !option.is_empty();
        }
        let double = option.strip_prefix('-');
        let name = double.unwrap_or(option);
        let name = name.split('=').next().unwrap_or_default();
        // Go takes a long option after one dash.
        let long = double.is_some() || known.name.starts_with("go ");
        (long && known.long.contains(&name))
            || (double.is_none() && option.chars().all(|c| known.short.contains(c)))
    });
    covered.then_some(known.name)
}

/// A word that can only be an option's value where no other word can be.
fn is_value(word: &str) -> bool {
    word.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ',' | ':' | '='))
}

/// Whether the rule `name` covers more than that very command.
pub(super) fn is_general(name: &str) -> bool {
    GENERAL.iter().any(|known| known.name == name)
}

/// The name a rule has for `command`: for one in [`GENERAL`] with its usual
/// options, what it is called there, and for any other the whole command, so
/// that the rule covers no other. `None` where no rule may answer it.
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
    // `mkfs.ext4` is `mkfs`.
    let family = program.split('.').next().unwrap_or(program);
    let refused = runs_others(program) || DESTROY.contains(&family) || SECRETS.contains(&program);
    if !plain_name || script.iter().any(|end| program.ends_with(end)) || refused {
        return None;
    }
    let all: Vec<&str> = std::iter::once(program)
        .chain(words.iter().copied())
        .collect();
    if let Some(name) = general(&all) {
        return Some(name.to_owned());
    }
    let second = words.first().copied();
    if words.iter().any(|word| DESTROY_WORDS.contains(word)) {
        return None;
    }
    if words.iter().any(|word| is_risky(program, second, word)) {
        return None;
    }
    if program == "gh" {
        let (area, act) = (second?, words.get(1).copied()?);
        if !GH.contains(&area) || !is_action(act) {
            return None;
        }
    } else if let Some((_, actions)) = KNOWN_ACTIONS
        .iter()
        .find(|(known, _)| *known == program || *known == unversioned(program))
    {
        let act = second.filter(|act| actions.contains(act))?;
        if program == "git" && is_forced(act, &words[1..]) {
            return None;
        }
    } else {
        // `xvfb-run sudo x` is as little as `sudo x`. The action can come after
        // an option's value, as in `pnpm --filter web exec x`, and what comes
        // after the action is its own: `cp a bin`.
        for (at, act) in words.iter().enumerate() {
            if act.starts_with('-') {
                continue;
            }
            if RUN_ACTIONS.contains(act) || runs_others(act) || DESTROY.contains(act) {
                return None;
            }
            if at == 0 || !words[at - 1].starts_with('-') {
                break;
            }
        }
    }
    Some(all.join(" "))
}

/// The words of a command that can name a file, for [`super::folder`] to judge:
/// each whole, and the parts of one such as `--to=a:b`.
pub(super) fn paths(command: &str) -> impl Iterator<Item = &str> {
    command
        .split([' ', '\t'])
        .flat_map(|word| {
            let value = word.split_once('=').map(|(_, value)| value);
            [Some(word), value]
                .into_iter()
                .flatten()
                .chain(word.split(['=', ':', ',']))
        })
        // `-t.git` is the option `-t` with `.git`.
        .flat_map(|word| {
            [
                Some(word),
                word.strip_prefix('@'),
                word.strip_prefix('-').and_then(|word| word.get(1..)),
            ]
        })
        .flatten()
        .filter(|word| !word.is_empty())
}

/// The words of a `git checkout` that take back what was changed in a file or
/// folder, where there is one of that name.
pub(super) fn may_be_files(command: &str) -> impl Iterator<Item = &str> {
    let mut words = command.split([' ', '\t']).filter(|word| !word.is_empty());
    let checks_out = words.next() == Some("git") && words.next() == Some("checkout");
    words.filter(move |word| checks_out && !word.starts_with('-'))
}

/// Whether a command is one of `git`, which reads its settings from the folder.
pub(super) fn is_git(name: &str) -> bool {
    name == "git" || name.starts_with("git ")
}

#[cfg(test)]
mod tests;
