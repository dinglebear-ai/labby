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
            if other != effect
                && !line.starts_with("systemd-analyze")
                && !line.starts_with("lister")
            {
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
