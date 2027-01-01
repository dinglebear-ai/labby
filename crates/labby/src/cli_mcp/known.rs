//! What Labby knows about a few commands that can do both: look, and change
//! things. A manifest that calls one of them something it isn't is refused.

use std::path::Path;

use anyhow::{Result, ensure};
use serde::Deserialize;

/// What a tool does to the machine it runs on.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Effect {
    /// Only looks.
    #[default]
    Read,
    /// Changes something that can be changed back, such as a restart.
    Change,
    /// Loses data. A person is asked each time.
    Destroy,
}

/// One thing a command can do.
struct Known {
    command: &'static str,
    /// The words that start its arguments, and other words for the same.
    words: &'static [&'static str],
    effect: Effect,
    /// The options it may have. One with a value ends in `=`.
    options: &'static str,
}

const fn known(
    command: &'static str,
    words: &'static [&'static str],
    effect: Effect,
    options: &'static str,
) -> Known {
    Known {
        command,
        words,
        effect,
        options,
    }
}

const UNIT_CHANGE: &str = "--user --system --no-block";
const UNIT_LIST: &str = "--user --system -a --all -r --recursive -l --full --failed --plain --no-legend --no-pager -t= --type= --state= -o= --output=";
const PRUNE: &str = "-a --all -f --force --filter=";

/// Everything else these commands can do, and every other option, is refused.
const KNOWN: &[Known] = &[
    // Whoever reaches Docker's socket has the whole machine, so these lists are
    // the only guard. `inspect`, `logs`, `top`, `start --attach` and
    // `system df --verbose` can print secrets.
    known(
        "docker",
        &["ps", "container ls"],
        Effect::Read,
        "-a --all -l --latest --no-trunc -q --quiet -s --size -f= --filter= --format= -n= --last=",
    ),
    known(
        "docker",
        &["images", "image ls"],
        Effect::Read,
        "-a --all --digests --no-trunc -q --quiet --tree -f= --filter= --format=",
    ),
    known(
        "docker",
        &["volume ls", "network ls"],
        Effect::Read,
        "--no-trunc -q --quiet -f= --filter= --format=",
    ),
    known(
        "docker",
        &["stats"],
        Effect::Read,
        "-a --all --no-stream --no-trunc --format=",
    ),
    known("docker", &["system df"], Effect::Read, "--format="),
    known("docker", &["version"], Effect::Read, ""),
    known(
        "docker",
        &[
            "start",
            "pause",
            "unpause",
            "container start",
            "container pause",
            "container unpause",
        ],
        Effect::Change,
        "",
    ),
    // A container that was started with `--rm` goes when it stops. Nothing in
    // the arguments says so, and the guide does.
    known(
        "docker",
        &["stop", "restart", "container stop", "container restart"],
        Effect::Change,
        "-s= --signal= -t= --time= --timeout=",
    ),
    known(
        "docker",
        &["rm", "container rm"],
        Effect::Destroy,
        "-f --force -l --link -v --volumes",
    ),
    known(
        "docker",
        &["rmi", "image rm"],
        Effect::Destroy,
        "-f --force --no-prune --platform=",
    ),
    known(
        "docker",
        &["volume rm", "network rm"],
        Effect::Destroy,
        "-f --force",
    ),
    known(
        "docker",
        &[
            "container prune",
            "image prune",
            "volume prune",
            "network prune",
            "builder prune",
        ],
        Effect::Destroy,
        PRUNE,
    ),
    known(
        "docker",
        &["system prune"],
        Effect::Destroy,
        "-a --all -f --force --filter= --volumes",
    ),
    known(
        "zfs",
        &["list"],
        Effect::Read,
        "-H -j -p -r -d= -o= -s= -S= -t=",
    ),
    known("zfs", &["get"], Effect::Read, "-H -j -p -r -d= -o= -s= -t="),
    known("zfs", &["version"], Effect::Read, "-j"),
    known("zfs", &["snapshot"], Effect::Change, "-r -o="),
    known("zfs", &["rollback"], Effect::Destroy, "-f -r -R"),
    known("zfs", &["destroy"], Effect::Destroy, "-d -f -n -p -r -R -v"),
    // Its `-c` runs scripts.
    known(
        "zpool",
        &["list"],
        Effect::Read,
        "-g -H -j -L -p -P -v -o= -T=",
    ),
    known(
        "zpool",
        &["status"],
        Effect::Read,
        "-d -D -e -g -i -j -L -p -P -s -t -v -x -T=",
    ),
    known("zpool", &["get"], Effect::Read, "-H -j -p -o="),
    known(
        "zpool",
        &["iostat"],
        Effect::Read,
        "-g -H -l -L -n -p -P -q -r -v -w -y -T=",
    ),
    known("zpool", &["version"], Effect::Read, "-j"),
    known("zpool", &["scrub"], Effect::Change, "-C -e -p -s -w"),
    known("zpool", &["trim"], Effect::Change, "-c -s -w -r="),
    known(
        "systemctl",
        &["show"],
        Effect::Read,
        "--user --system --no-pager --value -p= --property=",
    ),
    known(
        "systemctl",
        &["list-units", "list-unit-files", "list-timers"],
        Effect::Read,
        UNIT_LIST,
    ),
    known(
        "systemctl",
        &["list-dependencies"],
        Effect::Read,
        "--user --system -a --all -l --full --after --before --reverse --plain --no-pager",
    ),
    known(
        "systemctl",
        &["is-active", "is-enabled", "is-failed"],
        Effect::Read,
        "--user --system -q --quiet",
    ),
    known(
        "systemctl",
        &["start", "stop", "restart", "reload"],
        Effect::Change,
        UNIT_CHANGE,
    ),
];

/// Words that lose data in most commands.
const LOSES_DATA: &[&str] = &[
    "delete", "destroy", "erase", "format", "prune", "purge", "remove", "rm", "rollback", "wipe",
];

/// Programs that do nothing else, besides those named as the words above.
const LOSING_PROGRAMS: &[&str] = &[
    "blkdiscard",
    "dd",
    "mke2fs",
    "mkswap",
    "rmdir",
    "shred",
    "truncate",
    "unlink",
    "wipefs",
];

fn loses_data(name: &str, args: &[&str]) -> bool {
    LOSES_DATA.contains(&name)
        || LOSING_PROGRAMS.contains(&name)
        || name.starts_with("mkfs")
        || args.iter().any(|arg| {
            let option = arg.trim_start_matches('-');
            if option.len() == arg.len() {
                return LOSES_DATA.contains(arg);
            }
            // `--delete-after` is one too, but `--format=json` only prints.
            let word = option.split(['-', '=']).next().unwrap_or(option);
            word != "format" && LOSES_DATA.contains(&word)
        })
}

/// What `systemctl show` may say of a unit: not its environment, its command
/// lines or its credentials.
const UNIT_PROPERTIES: &[&str] = &[
    "ActiveEnterTimestamp",
    "ActiveExitTimestamp",
    "ActiveState",
    "After",
    "Before",
    "CPUUsageNSec",
    "Conflicts",
    "ControlGroup",
    "Description",
    "ExecMainCode",
    "ExecMainExitTimestamp",
    "ExecMainPID",
    "ExecMainStartTimestamp",
    "ExecMainStatus",
    "FragmentPath",
    "Group",
    "Id",
    "InactiveEnterTimestamp",
    "InactiveExitTimestamp",
    "LastTriggerUSec",
    "LoadState",
    "MainPID",
    "MemoryCurrent",
    "MemoryMax",
    "MemoryPeak",
    "NRestarts",
    "Names",
    "NeedDaemonReload",
    "NextElapseUSecMonotonic",
    "NextElapseUSecRealtime",
    "PartOf",
    "RequiredBy",
    "Requires",
    "Restart",
    "RestartUSec",
    "Result",
    "Slice",
    "StateChangeTimestamp",
    "SubState",
    "TasksCurrent",
    "TasksMax",
    "TriggeredBy",
    "Triggers",
    "Type",
    "UnitFilePreset",
    "UnitFileState",
    "User",
    "WantedBy",
    "Wants",
];

/// The fields a `docker ... --format` template may show. Labels, the command
/// line and a whole record can hold secrets.
const DOCKER_FIELDS: &[&str] = &[
    "Active",
    "BlockIO",
    "CPUPerc",
    "Container",
    "Containers",
    "CreatedAt",
    "CreatedSince",
    "Digest",
    "Driver",
    "ID",
    "Image",
    "LocalVolumes",
    "MemPerc",
    "MemUsage",
    "Name",
    "Names",
    "NetIO",
    "Networks",
    "PIDs",
    "Ports",
    "Reclaimable",
    "Repository",
    "RunningFor",
    "Scope",
    "Size",
    "State",
    "Status",
    "Tag",
    "TotalCount",
    "Type",
];

fn starts_with(args: &[&str], words: &str) -> bool {
    let words = words.split(' ').collect::<Vec<_>>();
    args.starts_with(&words)
}

/// The options in ARGS with their values, or the first argument that ALLOWED
/// does not have. A value is never one that could be an option.
fn options<'a>(args: &[&'a str], allowed: &str) -> Result<Vec<(&'a str, &'a str)>, &'a str> {
    let has = |option: &str| allowed.split(' ').any(|known| known == option);
    let mut found = Vec::new();
    let mut rest = args.iter();
    while let Some(&arg) = rest.next() {
        if !arg.starts_with('-') || has(arg) {
            continue;
        }
        let (option, value) = arg.split_once('=').unzip();
        if let (Some(option), Some(value)) = (option, value)
            && arg.starts_with("--")
            && has(&format!("{option}="))
        {
            found.push((option, value));
        } else if has(&format!("{arg}=")) {
            let value = rest.next().filter(|value| !value.starts_with('-'));
            found.push((arg, value.ok_or(arg)?));
        } else {
            // `-Hp` is `-H` and `-p`.
            let letters = arg[1..].chars().all(|c| has(&format!("-{c}")));
            if arg.len() < 2 || arg.starts_with("--") || !letters {
                return Err(arg);
            }
        }
    }
    Ok(found)
}

/// Check that ARGS of PROGRAM do no more than EFFECT says.
pub(super) fn check(program: &str, args: &[&str], effect: Effect) -> Result<()> {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    if !KNOWN.iter().any(|known| known.command == name) {
        ensure!(
            effect == Effect::Destroy || !loses_data(name, args),
            "`{name} {}` looks like it loses data: give the tool effect = \"destroy\"",
            args.join(" ")
        );
        return Ok(());
    }
    let first = args.first().unwrap_or(&"");
    let found = KNOWN
        .iter()
        .filter(|known| known.command == name)
        .find_map(|known| {
            let words = known.words.iter().find(|words| starts_with(args, words))?;
            Some((known, &args[words.split(' ').count()..]))
        });
    let Some((known, rest)) = found else {
        anyhow::bail!(
            "`{name} {first}` is not supported: it can show secrets or do more than one approved thing"
        );
    };
    ensure!(
        known.effect == effect,
        "`{name} {first}` needs effect = \"{}\"",
        match known.effect {
            Effect::Read => "read",
            Effect::Change => "change",
            Effect::Destroy => "destroy",
        }
    );
    let options = options(rest, known.options).map_err(|option| {
        anyhow::anyhow!(
            "`{name} {first}` cannot have `{option}` here. It can have: {}",
            if known.options.is_empty() {
                "no options"
            } else {
                known.options
            }
        )
    })?;
    if name == "docker" {
        docker_output(args, &options)?;
    }
    if name == "systemctl" && *first == "show" {
        unit_properties(&options)?;
    }
    Ok(())
}

/// `systemctl show` prints a unit's environment unless it is told what to print.
fn unit_properties(options: &[(&str, &str)]) -> Result<()> {
    ensure!(
        !options.is_empty()
            && options
                .iter()
                .flat_map(|(_, list)| list.split(','))
                .all(|name| UNIT_PROPERTIES.contains(&name)),
        "`systemctl show` needs --property with some of: {}",
        UNIT_PROPERTIES.join(", ")
    );
    Ok(())
}

/// `docker` prints command lines and labels unless it is told what to print.
fn docker_output(args: &[&str], options: &[(&str, &str)]) -> Result<()> {
    let formats = options
        .iter()
        .filter(|(option, _)| *option == "--format")
        .map(|(_, format)| *format)
        .collect::<Vec<_>>();
    for format in &formats {
        // `table` and text between the fields print nothing of a container.
        let mut fields = format.split("{{").skip(1).peekable();
        ensure!(
            fields.peek().is_some()
                && fields.all(|field| {
                    field
                        .split_once("}}")
                        .and_then(|(field, _)| field.trim().strip_prefix('.'))
                        .is_some_and(|field| DOCKER_FIELDS.contains(&field))
                }),
            "a docker --format may only use these fields, as {{{{.Name}}}}: {}",
            DOCKER_FIELDS.join(", ")
        );
    }
    if starts_with(args, "ps") || starts_with(args, "container ls") {
        ensure!(
            !formats.is_empty(),
            "`docker ps` needs a --format, because it shows command lines without one"
        );
    }
    if starts_with(args, "stats") {
        ensure!(
            args.contains(&"--no-stream"),
            "`docker stats` needs --no-stream, because it never ends without it"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
