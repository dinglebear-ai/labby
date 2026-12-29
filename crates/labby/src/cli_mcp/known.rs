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

struct Known {
    command: &'static str,
    /// Its subcommands, as the words that start the arguments.
    read: &'static [&'static str],
    change: &'static [&'static str],
    destroy: &'static [&'static str],
}

/// Everything else these commands can do is refused.
const KNOWN: &[Known] = &[
    // Whoever reaches Docker's socket has the whole machine, so these lists are
    // the only guard. `inspect`, `logs` and `top` can print secrets.
    Known {
        command: "docker",
        read: &[
            "ps",
            "container ls",
            "images",
            "image ls",
            "volume ls",
            "network ls",
            "stats",
            "system df",
            "version",
        ],
        change: &[
            "start",
            "stop",
            "restart",
            "pause",
            "unpause",
            "container start",
            "container stop",
            "container restart",
            "container pause",
            "container unpause",
        ],
        destroy: &[
            "rm",
            "rmi",
            "container rm",
            "container prune",
            "image rm",
            "image prune",
            "volume rm",
            "volume prune",
            "network rm",
            "network prune",
            "builder prune",
            "system prune",
        ],
    },
    Known {
        command: "zfs",
        read: &["list", "get", "version"],
        change: &["snapshot"],
        destroy: &["rollback", "destroy"],
    },
    Known {
        command: "zpool",
        read: &["list", "status", "get", "iostat", "version"],
        change: &["scrub", "trim"],
        destroy: &[],
    },
    Known {
        command: "systemctl",
        read: &[
            "show",
            "list-units",
            "list-unit-files",
            "list-timers",
            "list-dependencies",
            "is-active",
            "is-enabled",
            "is-failed",
        ],
        change: &["start", "stop", "restart", "reload"],
        destroy: &[],
    },
];

/// Words that lose data in most commands.
const LOSES_DATA: &[&str] = &[
    "delete", "destroy", "erase", "format", "prune", "purge", "remove", "rm", "rollback", "wipe",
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

/// Check that ARGS of PROGRAM do no more than EFFECT says.
pub(super) fn check(program: &str, args: &[&str], effect: Effect) -> Result<()> {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    let Some(known) = KNOWN.iter().find(|known| known.command == name) else {
        ensure!(
            effect == Effect::Destroy || !args.iter().any(|arg| LOSES_DATA.contains(arg)),
            "`{name} {}` looks like it loses data: give the tool effect = \"destroy\"",
            args.join(" ")
        );
        return Ok(());
    };
    let is = |list: &[&str]| list.iter().any(|words| starts_with(args, words));
    let real = if is(known.destroy) {
        Effect::Destroy
    } else if is(known.change) {
        Effect::Change
    } else if is(known.read) {
        Effect::Read
    } else {
        anyhow::bail!(
            "`{name} {}` is not supported: it can show secrets or do more than one approved thing",
            args.first().unwrap_or(&"")
        );
    };
    ensure!(
        real == effect,
        "`{name} {}` needs effect = \"{}\"",
        args.first().unwrap_or(&""),
        match real {
            Effect::Read => "read",
            Effect::Change => "change",
            Effect::Destroy => "destroy",
        }
    );
    if name == "docker" && real == Effect::Read {
        docker_output(args)?;
    }
    if name == "systemctl" && args.first() == Some(&"show") {
        unit_properties(args)?;
    }
    Ok(())
}

/// `systemctl show` prints a unit's environment unless it is told what to print.
fn unit_properties(args: &[&str]) -> Result<()> {
    let mut properties = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if matches!(*arg, "-p" | "--property") {
            properties.extend(rest.next().copied());
        } else if let Some(list) = arg
            .strip_prefix("--property=")
            .or_else(|| arg.strip_prefix("-p"))
        {
            properties.push(list);
        }
    }
    ensure!(
        !properties.is_empty()
            && !properties
                .iter()
                .flat_map(|list| list.split(','))
                .any(|name| name.contains("Environment") || name.starts_with("Exec")),
        "`systemctl show` needs --property with what to show, and no environment or command line"
    );
    Ok(())
}

/// `docker` prints command lines and labels unless it is told what to print.
fn docker_output(args: &[&str]) -> Result<()> {
    let mut formats = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if *arg == "--format" {
            formats.extend(rest.next().copied());
        } else if let Some(format) = arg.strip_prefix("--format=") {
            formats.push(format);
        }
    }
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
mod tests {
    use super::*;

    fn check_line(line: &str, effect: Effect) -> Result<()> {
        let words = line.split(' ').collect::<Vec<_>>();
        check(words[0], &words[1..], effect)
    }

    #[test]
    fn a_tool_is_what_it_says() {
        for (line, effect) in [
            ("docker ps -a --format {{.Names}}", Effect::Read),
            ("docker images", Effect::Read),
            ("docker system df", Effect::Read),
            ("docker stats --no-stream", Effect::Read),
            ("docker restart web", Effect::Change),
            ("docker system prune -f", Effect::Destroy),
            ("zfs list -H", Effect::Read),
            ("/usr/sbin/zfs snapshot pool@a", Effect::Change),
            ("zfs rollback pool@a", Effect::Destroy),
            ("zpool scrub pool", Effect::Change),
            ("systemctl show -p Id docker.service", Effect::Read),
            ("systemd-analyze blame", Effect::Read),
            ("anything purge", Effect::Destroy),
        ] {
            check_line(line, effect).unwrap_or_else(|error| panic!("{line}: {error}"));
            for other in [Effect::Read, Effect::Change] {
                if other != effect && !line.starts_with("systemd-analyze") {
                    assert!(check_line(line, other).is_err(), "{line} as {other:?}");
                }
            }
        }
    }

    #[test]
    fn what_can_show_secrets_or_do_anything_is_refused() {
        for line in [
            "docker inspect web",
            "docker logs web",
            "docker exec web env",
            "docker run image",
            "docker -H tcp://other ps",
            "docker compose down",
            "docker ps",
            "docker ps -a",
            "docker ps --format json",
            "docker ps --format {{json .}}",
            "docker ps --format {{.}}",
            "docker ps --format {{.Names}}{{.Labels}}",
            "docker ps --format={{.Command}}",
            "docker images --format {{json .}}",
            "docker stats",
            "zfs send pool@a",
            "zpool destroy pool",
            "zpool export pool",
            "systemctl edit web",
            "systemctl",
            "systemctl status web",
            "systemctl show web",
            "systemctl show --property=Id,Environment web",
        ] {
            for effect in [Effect::Read, Effect::Change, Effect::Destroy] {
                assert!(check_line(line, effect).is_err(), "{line} as {effect:?}");
            }
        }
    }
}
