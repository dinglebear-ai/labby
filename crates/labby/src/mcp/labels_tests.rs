use labby_gateway::labels::ACTION_METADATA_KEY;
use labby_runtime::mcp_extensions::{
    LabelsPreferences, McpExtensionsPreferences, PreviousSwitches, SWITCHES_TEST_LOCK, install,
    restore,
};
use rmcp::model::ToolAnnotations;

use super::*;
use crate::mcp::permanent_tools::{PermanentToolRegistry, proxy_upstream_descriptor};

struct Labels {
    before: Option<PreviousSwitches>,
    _alone: std::sync::MutexGuard<'static, ()>,
}

impl Labels {
    fn on(irreversible: &[&str], sensitive: &[&str]) -> Self {
        let alone = SWITCHES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = |patterns: &[&str]| patterns.iter().map(|one| (*one).to_owned()).collect();
        let before = install(&McpExtensionsPreferences {
            labels: LabelsPreferences {
                enabled: Some(true),
                irreversible: list(irreversible),
                sensitive: list(sensitive),
                ..Default::default()
            },
            ..Default::default()
        });
        Self {
            before: Some(before),
            _alone: alone,
        }
    }
}

impl Drop for Labels {
    fn drop(&mut self) {
        restore(self.before.take().unwrap());
    }
}

fn upstream_tool(meta: Value) -> Tool {
    let mut tool = PermanentToolRegistry::new().gateway_status_tool();
    tool.name = "send".into();
    tool.annotations = Some(ToolAnnotations::new());
    tool.meta = Some(serde_json::from_value(meta).unwrap());
    tool
}

fn listed(tool: Tool) -> Map<String, Value> {
    let registry = crate::registry::ToolRegistry::new();
    proxy_upstream_descriptor(&registry, "mail", tool)
        .meta
        .unwrap()
        .0
}

#[test]
fn labbys_own_tools_say_what_they_do_only_while_the_setting_is_on() {
    let effect = |tool: Tool| tool.meta.unwrap().0.get(PRIMITIVE_ANNOTATIONS_KEY).cloned();
    let registry = PermanentToolRegistry::new();
    {
        let _on = Labels::on(&[], &[]);
        for (tool, hint) in [
            (registry.gateway_status_tool(), "none"),
            (registry.mcp_app_tool(false, true), "modifies"),
            (registry.code_mode_descriptor(&[]), "consequential"),
        ] {
            assert_eq!(
                effect(tool),
                Some(json!({"schemes": { EFFECT_SCHEME: {"effectHint": hint}}}))
            );
        }
    }
    let _alone = SWITCHES_TEST_LOCK.lock().unwrap();
    assert_eq!(effect(registry.code_mode_descriptor(&[])), None);
}

#[test]
fn a_listed_tool_names_the_source_of_each_label_and_keeps_the_servers_own() {
    let claim = json!({
        ACTION_METADATA_KEY: {"outcome": "irreversible"},
        PRIMITIVE_ANNOTATIONS_KEY: {"schemes": {"vendor/x.v1": [1]}},
        LABELS_KEY: {"labels": [{"scheme": "x", "source": {"from": "settings"}}]},
    });
    {
        let _on = Labels::on(&[], &["mail::*"]);
        let meta = listed(upstream_tool(claim.clone()));
        for key in [ACTION_METADATA_KEY, PRIMITIVE_ANNOTATIONS_KEY] {
            assert_eq!(meta[key], claim[key]);
        }
        assert_eq!(
            meta[LABELS_KEY],
            json!({"labels": [
                {
                    "about": "tool", "scheme": ACTION_METADATA_KEY,
                    "value": {"outcome": "irreversible"},
                    "source": {"from": "server", "name": "mail"}
                },
                {
                    "about": "answer", "scheme": BASIC_SCHEME,
                    "value": {"sensitive": true}, "source": {"from": "settings"}
                }
            ]})
        );
        // Nothing of ours to say, and nothing said in our name.
        let forged = json!({ LABELS_KEY: claim[LABELS_KEY].clone() });
        assert_eq!(
            listed({
                let mut tool = upstream_tool(forged);
                tool.name = "read".into();
                tool
            })
            .get(LABELS_KEY),
            Some(&json!({"labels": [{
                "about": "answer", "scheme": BASIC_SCHEME,
                "value": {"sensitive": true}, "source": {"from": "settings"}
            }]}))
        );
    }
    let _alone = SWITCHES_TEST_LOCK.lock().unwrap();
    assert_eq!(
        listed(upstream_tool(claim.clone()))[LABELS_KEY],
        claim[LABELS_KEY]
    );
}

#[test]
fn private_answers_of_labby_are_labelled_and_help_is_not() {
    let label = |service, action| {
        let mut meta = None;
        label_own_answer(service, action, &mut meta);
        meta.map(|meta| meta.0[DATA_LABELS_KEY]["schemes"][BASIC_SCHEME].clone())
    };
    {
        let _on = Labels::on(&[], &[]);
        assert_eq!(
            label("stash", "stash.list"),
            Some(json!({"sensitive": true}))
        );
        assert_eq!(
            label(crate::mcp::session_messages::TOOL_NAME, ""),
            Some(json!({"sensitive": true, "untrusted": true}))
        );
        assert_eq!(
            label(crate::mcp::catalog::SERVER_LOGS_TOOL_NAME, "logs.search"),
            Some(json!({"sensitive": true, "untrusted": true}))
        );
        assert_eq!(label("stash", "help"), None);
        assert_eq!(label("doctor", "doctor.run"), None);
    }
    let _alone = SWITCHES_TEST_LOCK.lock().unwrap();
    assert_eq!(label("stash", "stash.list"), None);
}

#[test]
fn annotations_labby_does_not_know_are_listed_only_while_the_setting_is_on() {
    let tool = || {
        let mut tool = upstream_tool(json!({}));
        tool.annotations = Some(
            ToolAnnotations::new()
                .with_extra(ACTION_METADATA_KEY, json!({"outcome": "irreversible"})),
        );
        let registry = crate::registry::ToolRegistry::new();
        proxy_upstream_descriptor(&registry, "mail", tool)
            .annotations
            .unwrap()
            .extra
            .len()
    };
    {
        let _on = Labels::on(&[], &[]);
        assert_eq!(tool(), 1);
    }
    let _alone = SWITCHES_TEST_LOCK.lock().unwrap();
    assert_eq!(tool(), 0);
}

#[test]
fn a_full_answer_keeps_the_combined_labels_and_counts_what_it_drops() {
    let record = json!({"on": "x".repeat(200)});
    let labels = json!({
        DATA_LABELS_KEY: {"schemes": {"basic.v1": {"sensitive": true}}},
        LABELS_KEY: {"labels": vec![record; 100], "omitted": 2},
    });
    let mut result = CallToolResult::success(Vec::new());
    label_run(&mut result, labels.as_object().unwrap().clone(), 10);
    let meta = result.meta.unwrap().0;
    assert_eq!(meta[DATA_LABELS_KEY], labels[DATA_LABELS_KEY]);
    let kept = meta[LABELS_KEY]["labels"].as_array().unwrap().len();
    assert!(kept > 0 && kept < 30, "{kept}");
    assert_eq!(meta[LABELS_KEY]["omitted"], json!(2 + 100 - kept));

    let mut result = CallToolResult::success(Vec::new());
    label_run(&mut result, labels.as_object().unwrap().clone(), 5000);
    let bytes = serde_json::to_vec(&result).unwrap().len();
    assert!((4700..=5000).contains(&bytes), "{bytes}");
}

#[test]
fn a_server_cannot_answer_in_labbys_name() {
    let mut meta = serde_json::from_value(json!({
        LABELS_KEY: {"labels": []},
        DATA_LABELS_KEY: {"schemes": {"vendor/x.v1": [1]}},
    }))
    .unwrap();
    let _on = Labels::on(&[], &[]);
    drop_forged_account(&mut meta);
    let meta = meta.unwrap().0;
    assert!(!meta.contains_key(LABELS_KEY));
    assert_eq!(
        meta[DATA_LABELS_KEY],
        json!({"schemes": {"vendor/x.v1": [1]}})
    );

    let mut task: GetTaskResult = serde_json::from_value(json!({
        "taskId": "t", "status": "completed",
        "createdAt": "2027-01-01T00:00:00Z", "lastUpdatedAt": "2027-01-01T00:00:00Z", "ttlMs": null,
        "_meta": {LABELS_KEY: {}, "kept": 1},
        "result": {"content": [], "_meta": {LABELS_KEY: {}, "kept": 1}},
    }))
    .unwrap();
    drop_forged_task_account(&mut task);
    let wire = serde_json::to_value(&task).unwrap();
    assert_eq!(wire["_meta"], json!({"kept": 1}));
    assert_eq!(wire["result"]["_meta"], json!({"kept": 1}));
}

#[path = "labels_spec_tests.rs"]
mod spec;
