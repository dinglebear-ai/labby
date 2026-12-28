//! When an automation is due, and what a definition may say.

use serde_json::{Value, json};

use super::*;

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// Every hour, from 09:30.
fn hourly() -> Value {
    json!({
        "title": "Triage",
        "message": {"text": "look", "origin": {"kind": "automation"}},
        "session": {"workingDirectories": ["file:///tmp/work"]},
        "enabled": true,
        "triggers": [{
            "kind": "schedule", "id": "hourly",
            "schedule": {"expression": "0 * * * *", "timeZone": "UTC"},
        }],
    })
}

fn with(changes: Value) -> Value {
    let mut definition = hourly();
    for (key, value) in changes.as_object().unwrap() {
        definition[key] = value.clone();
    }
    definition
}

fn create(definition: Value) -> Result<AutomationRecord, String> {
    AutomationRecord::create(
        OwnerId::new("alice"),
        "ahp-automation:/a".into(),
        serde_json::from_value(definition).unwrap(),
        at("2026-10-02T09:30:00Z"),
    )
}

fn is_due(record: &AutomationRecord, now: Timestamp) -> bool {
    record.is_due(record.next_run_at(), now)
}

fn patch(record: &AutomationRecord, changes: Value, now: &str) -> AutomationRecord {
    record
        .update(serde_json::from_value(changes).unwrap(), at(now))
        .unwrap()
}

fn skipping() -> Value {
    let mut definition = hourly();
    definition["triggers"][0]["misfirePolicy"] = json!("skip");
    definition
}

#[test]
fn an_occurrence_is_taken_once() {
    let mut record = create(hourly()).unwrap();
    assert_eq!(record.next_run_at(), Some(at("2026-10-02T10:00:00Z")));
    assert!(!is_due(&record, at("2026-10-02T09:59:59Z")));
    let now = at("2026-10-02T10:00:01Z");
    assert!(is_due(&record, now));
    let run = record.take_due(now, false).unwrap();
    assert_eq!(run.scheduled_for.as_deref(), Some("2026-10-02T10:00:00Z"));
    assert_eq!(run.catch_up, None);
    assert!(!is_due(&record, now));
    assert_eq!(record.take_due(now, false), None);
    // Nor after the clock went back.
    assert_eq!(record.take_due(at("2026-10-02T09:59:00Z"), false), None);
    assert_eq!(record.take_due(now, false), None);
}

#[test]
fn triggers_take_turns_by_how_long_they_wait() {
    let trigger = |id: &str, expression: &str| {
        json!({"kind": "schedule", "id": id,
            "schedule": {"expression": expression, "timeZone": "UTC"}})
    };
    let mut record = create(with(json!({
        "triggers": [trigger("often", "* * * * *"), trigger("daily", "0 10 * * *")],
    })))
    .unwrap();
    // A run that takes longer than a minute, again and again.
    let mut taken = Vec::new();
    for minute in ["10:00", "10:02", "10:04"] {
        let now = at(&format!("2026-10-02T{minute}:30Z"));
        taken.push(record.take_due(now, false).unwrap().trigger_id);
    }
    assert!(taken.contains(&"daily".to_owned()), "{taken:?}");

    // Both schedules have a fresh occurrence each time the previous run finishes.
    let mut record = create(with(json!({
        "triggers": [trigger("often", "* * * * *"), trigger("even", "*/2 * * * *")],
    })))
    .unwrap();
    let mut taken = Vec::new();
    for minute in ["10:00", "10:02", "10:04"] {
        let now = at(&format!("2026-10-02T{minute}:30Z"));
        let run = record.take_due(now, false).unwrap();
        assert_eq!(run.scheduled_for, Some(format!("2026-10-02T{minute}:00Z")));
        taken.push(run.trigger_id);
    }
    assert_eq!(taken, ["often", "even", "often"]);
}

#[test]
fn a_clock_that_was_ahead_does_not_silence_a_schedule() {
    let mut record = create(hourly()).unwrap();
    record.take_due(at("2030-01-01T00:00:00Z"), false).unwrap();
    record.not_ahead_of(at("2026-10-02T09:40:00Z"));
    assert_eq!(record.next_run_at(), Some(at("2026-10-02T10:00:00Z")));
}

#[test]
fn many_missed_occurrences_make_one_catch_up_or_none() {
    let now = at("2026-10-04T12:20:00Z");
    let mut record = create(hourly()).unwrap();
    let run = record.take_due(now, false).unwrap();
    assert_eq!(run.scheduled_for.as_deref(), Some("2026-10-04T12:00:00Z"));
    assert_eq!(run.catch_up, Some(true));
    assert_eq!(record.take_due(now, false), None);

    let mut record = create(skipping()).unwrap();
    assert_eq!(record.take_due(now, false), None);
    assert_eq!(record.next_run_at(), Some(at("2026-10-04T13:00:00Z")));
}

#[test]
fn an_occurrence_during_a_run_waits_or_is_skipped() {
    let (during, after) = (at("2026-10-02T10:00:00Z"), at("2026-10-02T10:10:00Z"));
    let mut record = create(hourly()).unwrap();
    assert_eq!(record.take_due(during, true), None);
    assert_eq!(record.next_run_at(), Some(during));
    assert_eq!(record.take_due(after, false).unwrap().catch_up, Some(true));

    let mut record = create(skipping()).unwrap();
    assert_eq!(record.take_due(during, true), None);
    assert_eq!(record.take_due(after, false), None);
}

#[test]
fn a_number_of_runs_switches_it_off_and_on_starts_over() {
    let mut record = create(with(json!({
        "disableConditions": [{"kind": "afterRuns", "max": 2}],
    })))
    .unwrap();
    assert_eq!(record.run_count, Some(0));
    assert!(record.take_due(at("2026-10-02T10:00:00Z"), false).is_some());
    assert!(record.definition.enabled);
    assert!(record.take_due(at("2026-10-02T11:00:00Z"), false).is_some());
    assert_eq!(
        (record.run_count, record.definition.enabled),
        (Some(2), false)
    );
    assert_eq!(record.next_run_at(), None);
    assert_eq!(record.take_due(at("2026-10-02T12:00:00Z"), false), None);

    // Raising the limit does not switch it on, and keeps the count.
    let raised = json!({"disableConditions": [{"kind": "afterRuns", "max": 5}]});
    let raised = patch(&record, raised, "2026-10-02T12:10:00Z");
    assert_eq!(
        (raised.run_count, raised.definition.enabled),
        (Some(2), false)
    );

    // Switching it on does, from now on and with a fresh count.
    let on = patch(&record, json!({"enabled": true}), "2026-10-02T15:10:00Z");
    assert_eq!((on.run_count, on.definition.enabled), (Some(0), true));
    assert_eq!(on.next_run_at(), Some(at("2026-10-02T16:00:00Z")));

    // Without the condition there is no count, and a new one starts at 0.
    let none = patch(
        &on,
        json!({"disableConditions": []}),
        "2026-10-02T15:11:00Z",
    );
    assert_eq!(none.run_count, None);
}

#[test]
fn a_limit_below_the_count_switches_it_off() {
    let mut record = create(with(json!({
        "disableConditions": [{"kind": "afterRuns", "max": 9}],
    })))
    .unwrap();
    for hour in ["10", "11", "12"] {
        record
            .take_due(at(&format!("2026-10-02T{hour}:00:00Z")), false)
            .unwrap();
    }
    let lowered = json!({"disableConditions": [{"kind": "afterRuns", "max": 3}]});
    let lowered = patch(&record, lowered, "2026-10-02T12:10:00Z");
    assert_eq!(
        (lowered.run_count, lowered.definition.enabled),
        (Some(3), false)
    );
}

#[test]
fn a_date_switches_it_off_after_its_last_occurrence() {
    let until = |date: &str| {
        create(with(json!({
            "disableConditions": [{"kind": "afterDate", "date": date}],
        })))
        .unwrap()
    };
    // The occurrence at the date itself still runs, a moment after it.
    let mut record = until("2026-10-02T10:00:00Z");
    let now = at("2026-10-02T10:00:00.2Z");
    assert!(is_due(&record, now));
    assert!(record.take_due(now, false).is_some());
    assert!(!record.definition.enabled);

    // One that was missed is not made up for after the date.
    let mut record = until("2026-10-02T10:30:00Z");
    let now = at("2026-10-02T11:00:00Z");
    assert!(is_due(&record, now));
    assert_eq!(record.take_due(now, false), None);
    assert!(!record.definition.enabled);

    // With none left before it, there is no next run, and it ends on time.
    let mut record = until("2026-10-02T09:45:00Z");
    assert_eq!(record.next_run_at(), None);
    assert!(!is_due(&record, at("2026-10-02T09:40:00Z")));
    let now = at("2026-10-02T09:46:00Z");
    assert!(is_due(&record, now));
    assert_eq!(record.take_due(now, false), None);
    assert!(!record.definition.enabled);

    // One in the past never starts.
    assert!(!until("2026-10-02T09:00:00Z").definition.enabled);
}

#[test]
fn a_change_keeps_what_waits_unless_the_schedule_changed() {
    let record = create(hourly()).unwrap();
    let now = "2026-10-02T10:20:00Z";
    let renamed = patch(&record, json!({"title": "New"}), now);
    assert_eq!(renamed.next_run_at(), Some(at("2026-10-02T10:00:00Z")));
    let same = patch(&record, json!({"triggers": hourly()["triggers"]}), now);
    assert_eq!(same.next_run_at(), Some(at("2026-10-02T10:00:00Z")));
    let mut triggers = hourly()["triggers"].clone();
    triggers[0]["schedule"]["expression"] = json!("5 * * * *");
    let moved = patch(&record, json!({"triggers": triggers}), now);
    assert_eq!(moved.next_run_at(), Some(at("2026-10-02T11:05:00Z")));
}

#[test]
fn a_patch_keeps_members_it_does_not_know() {
    let mut definition = hourly();
    definition["triggers"][0]["future"] = json!({"a": 1});
    definition["session"]["future"] = json!(true);
    let record = create(definition).unwrap();
    let renamed = patch(&record, json!({"title": "New"}), "2026-10-02T10:20:00Z");
    let stored = serde_json::to_value(&renamed).unwrap();
    let back: AutomationRecord = serde_json::from_value(stored).unwrap();
    let definition = serde_json::to_value(&back.definition).unwrap();
    assert_eq!(definition["triggers"][0]["future"], json!({"a": 1}));
    assert_eq!(definition["session"]["future"], true);
    assert_eq!(back, renamed);
}

#[test]
fn what_cannot_be_done_is_refused_with_the_reason() {
    let schedule = json!({"expression": "0 * * * *", "timeZone": "UTC"});
    let trigger = |id: &str| json!({"kind": "schedule", "id": id, "schedule": schedule});
    let many: Vec<Value> = (0..=MAX_TRIGGERS)
        .map(|n| trigger(&n.to_string()))
        .collect();
    for (changes, reason) in [
        (
            json!({"message": {"text": "x", "origin": {"kind": "user"}}}),
            "origin kind",
        ),
        (
            json!({"message": {"text": "", "origin": {"kind": "automation"}}}),
            "empty",
        ),
        (json!({"session": {"model": {"id": "m"}}}), "session.config"),
        (
            json!({"session": {"agent": {"uri": "a:b"}}}),
            "custom agents",
        ),
        (json!({"session": {"customizations": []}}), "customizations"),
        (
            json!({"triggers": [trigger("a"), trigger("a")]}),
            "used twice",
        ),
        (json!({"triggers": [trigger("")]}), "empty"),
        (json!({"triggers": many}), "at most"),
        (
            json!({"triggers": [{"kind": "event", "id": "e", "type": "t", "title": "T", "events": []}]}),
            "no trigger type",
        ),
        (
            json!({"triggers": [{"kind": "schedule", "id": "a", "schedule": schedule, "misfirePolicy": "later"}]}),
            "misfire policy",
        ),
        (
            json!({"triggers": [{"kind": "schedule", "id": "a", "schedule": {"expression": "@daily", "timeZone": "UTC"}}]}),
            "five fields",
        ),
        (
            json!({"disableConditions": [{"kind": "afterRuns", "max": 0}]}),
            "positive",
        ),
        (
            json!({"disableConditions": [{"kind": "afterDate", "date": "soon"}]}),
            "timestamp",
        ),
        (
            json!({"disableConditions": [{"kind": "afterRuns", "max": 1}, {"kind": "afterRuns", "max": 2}]}),
            "once",
        ),
        (json!({"title": "x".repeat(MAX_DEFINITION_BYTES)}), "bytes"),
    ] {
        let refused = create(with(changes.clone())).unwrap_err();
        assert!(refused.contains(reason), "{changes}: {refused}");
    }
}
