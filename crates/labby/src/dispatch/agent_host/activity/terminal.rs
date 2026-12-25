//! The reports as a few short tables, for a terminal.

use serde_json::{Map, Value, json};

use super::NOW;
use crate::dispatch::agent_host::usage::grouped;

/// ANSWER, which ACTION gave, for a person to read.
pub fn for_people(action: &str, answer: &Value) -> Value {
    let mut shown = if action == NOW {
        now(answer)
    } else {
        report(answer)
    };
    let mut notes = Vec::new();
    for labby in answer["labbys"].as_array().into_iter().flatten() {
        if labby["ok"] == false {
            let name = labby["name"].as_str().unwrap_or("a linked Labby");
            let why = labby["message"].as_str().unwrap_or("it did not say why");
            notes.push(format!("{name} is not in the numbers: {why}"));
        }
    }
    if let Some(lost) = answer["lost"].as_u64().filter(|lost| *lost > 0) {
        notes.push(format!(
            "{} records are missing, because they could not be saved for too long.",
            grouped(lost)
        ));
    }
    if let Some(message) = answer["recording"]["message"].as_str() {
        notes.push(message.to_owned());
    }
    if !notes.is_empty() {
        shown.insert("notes".into(), json!(notes));
    }
    let mut shown = Value::Object(shown);
    clean(&mut shown);
    shown
}

/// Titles and names come from agents and other Labbys. None may steer the
/// terminal.
fn clean(value: &mut Value) {
    match value {
        Value::String(text) if text.contains(char::is_control) => {
            *text = text.replace(char::is_control, " ");
        }
        Value::Array(all) => all.iter_mut().for_each(clean),
        Value::Object(all) => all.values_mut().for_each(clean),
        _ => {}
    }
}

fn now(answer: &Value) -> Map<String, Value> {
    let mut shown = Map::new();
    let sessions = answer["sessions"].as_array().into_iter().flatten();
    let sessions: Vec<_> = sessions
        .map(|one| {
            let id = one["session"].as_str().unwrap_or_default();
            json!({
                "chat": one["title"].as_str().unwrap_or(id),
                "state": one["phase"],
                "agent": one["agent"],
                "account": one["account_label"],
                "tool": one["tool"],
                "last sign of life": format!("{} ago", length(&one["quiet_ms"])),
                "labby": one["labby"].as_str().unwrap_or("this one"),
            })
        })
        .collect();
    shown.insert(
        "agents".into(),
        json!(format!(
            "{} of at most {}",
            whole(&answer["agents_running"]),
            whole(&answer["agents_limit"])
        )),
    );
    shown.insert("sessions".into(), sessions.into());
    if answer["left_alone"]
        .as_array()
        .is_some_and(|all| !all.is_empty())
    {
        shown.insert(
            "not started for a while".into(),
            answer["left_alone"].clone(),
        );
    }
    shown
}

fn report(answer: &Value) -> Map<String, Value> {
    let line = |name: &Value, one: &Value| {
        json!({
            "name": name,
            "turns": whole(&one["turns"]),
            "finished": whole(&one["complete"]),
            "stopped": whole(&one["cancelled"]),
            // One that Labby's own stop cut short did not finish either.
            "failed": match (one["failed"].as_u64(), one["interrupted"].as_u64()) {
                (Some(failed), Some(cut)) => grouped(failed.saturating_add(cut)),
                _ => "unknown".into(),
            },
            "retried": whole(&one["retried"]),
            "tool calls": whole(&one["tools"]),
            "waited for you": at_least(&one["waited_ms"], &one["waited_unknown"]),
        })
    };
    let groups = answer["groups"].as_array().into_iter().flatten();
    let mut lines: Vec<_> = groups.map(|group| line(&group["label"], group)).collect();
    lines.push(line(&json!("All"), &answer["totals"]));
    let mut shown = Map::new();
    for key in ["since", "until"] {
        shown.insert(key.into(), answer[key].clone());
    }
    shown.insert("sessions".into(), whole(&answer["sessions"]).into());
    let lengths = &answer["lengths"];
    if lengths["median_ms"].is_u64() {
        shown.insert(
            "a finished turn takes".into(),
            json!(format!(
                "about {}, and 19 of 20 at most about {}",
                length(&lengths["median_ms"]),
                length(&lengths["p95_ms"])
            )),
        );
    }
    let by = answer["by"].as_str().unwrap_or_default();
    shown.insert(format!("by {by}"), lines.into());
    let top = |list: &str| -> Vec<Value> {
        let all = answer[list].as_array().into_iter().flatten();
        all.take(10).cloned().collect()
    };
    shown.insert("why turns failed".into(), top("reasons").into());
    let tools = top("tools").into_iter().map(|one| {
        json!({
            "tool": one["tool"],
            "calls": whole(&one["calls"]),
            "failed": whole(&one["failed"]),
            "not allowed": whole(&one["denied"]),
            "time": match (one["timed"].as_u64(), one["calls"].as_u64()) {
                // None of them has a known end.
                (Some(0), calls) if calls > one["denied"].as_u64() => "unknown".into(),
                _ => length(&one["ms"]),
            },
        })
    });
    shown.insert("tools".into(), tools.collect());
    shown.insert("agents".into(), answer["agents"].clone());
    shown
}

fn whole(value: &Value) -> String {
    value.as_u64().map_or_else(|| "unknown".into(), grouped)
}

/// A sum of times, of which UNKNOWN more are not known, or only in part.
fn at_least(ms: &Value, unknown: &Value) -> String {
    match (ms.is_null(), unknown.as_u64()) {
        (true, Some(0)) => length(&json!(0)),
        (false, Some(1..)) => format!("at least {}", length(ms)),
        _ => length(ms),
    }
}

/// A length of time in its two largest units.
fn length(ms: &Value) -> String {
    let Some(ms) = ms.as_u64() else {
        return "unknown".into();
    };
    if ms > 0 && ms < 1_000 {
        return format!("{ms} ms");
    }
    let seconds = ms / 1_000;
    let (minutes, hours, days) = (seconds / 60, seconds / 3_600, seconds / 86_400);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds} s"),
        (0, 0, _) => format!("{minutes} min {} s", seconds % 60),
        (0, ..) => format!("{hours} h {} min", minutes % 60),
        _ => format!("{} d {} h", grouped(days), hours % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_reads_in_words() {
        let answer = json!({
            "since": "a", "until": "b", "by": "agent", "sessions": 1200,
            "totals": {"turns": 5000, "complete": 4000, "failed": 2, "waited_ms": 90_061_000_u64},
            "groups": [{"label": "Codex", "turns": 5000, "failed": 2, "interrupted": 1}],
            "lengths": {"median_ms": 61_000, "p95_ms": 900},
            "reasons": [], "tools": [{"tool": "Bash", "calls": 3, "ms": 5}],
            "labbys": [{"name": null, "ok": true}, {"name": "den", "ok": false, "message": "it is off"}],
            "lost": 2, "recording": {"ok": true},
        });
        let shown = for_people(super::super::REPORT, &answer);
        assert_eq!(shown["by agent"][1]["turns"], "5,000");
        assert_eq!(shown["by agent"][1]["waited for you"], "1 d 1 h");
        assert_eq!(shown["by agent"][0]["failed"], "3");
        // Not known is not zero.
        assert_eq!(shown["by agent"][1]["failed"], "unknown");
        let takes = shown["a finished turn takes"].as_str().unwrap();
        assert!(
            takes.contains("1 min 1 s") && takes.contains("900 ms"),
            "{takes}"
        );
        let notes = shown["notes"].to_string();
        assert!(
            notes.contains("den is not in the numbers: it is off"),
            "{notes}"
        );
        assert!(notes.contains("2 records are missing"), "{notes}");
    }

    #[test]
    fn what_runs_now_names_the_chat_and_where_it_is() {
        let answer = json!({"agents_running": 1, "agents_limit": 12, "left_alone": [],
            "sessions": [{"session": "s1", "title": "a\u{1b}[2Jb", "phase": "waiting", "quiet_ms": 5_000,
                "agent": "Claude", "labby": "den"}]});
        let shown = for_people(NOW, &answer);
        assert_eq!(shown["agents"], "1 of at most 12");
        assert_eq!(shown["sessions"][0]["chat"], "a [2Jb");
        assert_eq!(shown["sessions"][0]["last sign of life"], "5 s ago");
        assert!(shown.get("not started for a while").is_none());
    }
}
