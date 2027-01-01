use labby_gateway::gateway::manager::GatewayRuntimeHandle;
use labby_runtime::gateway_config::GatewayConfig;
use serde_json::Value;

use super::super::tests::{Person, events, inbox, poll};
use super::*;
use crate::dispatch::codemode_notices::NoticeStore;
use crate::dispatch::gateway::config_store::test_gateway_manager;

const DOWN: &str = "labby.server.down";
const UP: &str = "labby.server.up";

struct Gateway {
    events: Arc<AgentEvents>,
    manager: Arc<GatewayManager>,
    pool: Arc<UpstreamPool>,
    _directory: tempfile::TempDir,
    alerts: PathBuf,
}

/// A gateway with live servers `names`, and a monitor's file of its own.
async fn gateway(names: &[&str]) -> Gateway {
    let directory = tempfile::tempdir().unwrap();
    let runtime = GatewayRuntimeHandle::default();
    let manager = Arc::new(test_gateway_manager(
        directory.path().join("config.toml"),
        runtime.clone(),
    ));
    let configs = names
        .iter()
        .map(|name| {
            serde_json::from_value::<UpstreamConfig>(
                json!({"name": name, "url": "https://upstream.example/mcp"}),
            )
            .unwrap()
        })
        .collect();
    manager
        .seed_config(GatewayConfig {
            upstream: configs,
            ..GatewayConfig::default()
        })
        .await;
    let pool = Arc::new(UpstreamPool::new());
    for name in names {
        let tools = Arc::new(tokio::sync::RwLock::new(vec!["echo".to_owned()]));
        pool.insert_live_tool_server_for_tests(name, tools).await;
    }
    runtime.swap(Some(Arc::clone(&pool))).await;
    Gateway {
        events: events(&NoticeStore::memory().unwrap()),
        manager,
        pool,
        alerts: directory.path().join("agent-notifications/alerts.json"),
        _directory: directory,
    }
}

impl Gateway {
    async fn monitor(&self) -> Monitor {
        Monitor::new(
            Arc::clone(&self.events),
            Arc::clone(&self.manager),
            self.alerts.clone(),
        )
        .await
    }

    async fn fail(&self, name: &str) {
        for _ in 0..3 {
            self.pool.record_failure(name, "connection refused").await;
        }
    }
}

/// Passes 30 seconds apart for `seconds`, on a clock that only tests move.
async fn watch(monitor: &mut Monitor, seconds: u64) {
    for _ in 0..=seconds / 30 {
        monitor.pass().await;
        monitor.started = monitor.started.checked_sub(PASS).unwrap();
    }
}

fn messages(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["data"]["message"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn servers_that_fail_together_make_one_alert_and_so_does_their_return() {
    let gateway = gateway(&["github", "mail", "chat"]).await;
    let ana = Person::new("ana", &["github", "mail", "chat"]);
    let for_ana = inbox(&gateway.events, "ana").await;
    let (_, from) = poll(&gateway.events, &for_ana, &ana, DOWN, None).await;
    poll(&gateway.events, &for_ana, &ana, UP, Some(&from)).await;
    let mut monitor = gateway.monitor().await;
    watch(&mut monitor, 60).await;
    gateway.fail("github").await;
    gateway.fail("mail").await;
    watch(&mut monitor, 600).await;
    let (down, _) = poll(&gateway.events, &for_ana, &ana, DOWN, Some(&from)).await;
    assert_eq!(
        messages(&down),
        ["2 servers connected to Labby are down: github, mail."]
    );
    assert_eq!(
        down[0]["data"]["servers"][0]["reason"],
        "connection_refused"
    );
    for name in ["github", "mail"] {
        gateway.pool.record_success(name).await;
    }
    watch(&mut monitor, 600).await;
    let (up, _) = poll(&gateway.events, &for_ana, &ana, UP, Some(&from)).await;
    assert_eq!(
        messages(&up),
        ["2 servers connected to Labby are back: github, mail."]
    );
    assert_eq!(
        up[0]["data"]["servers"][0]["down_since"],
        down[0]["data"]["servers"][0]["since"]
    );
}

#[tokio::test]
async fn a_restart_during_an_outage_says_nothing_new_until_it_ends() {
    let gateway = gateway(&["github"]).await;
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&gateway.events, "ana").await;
    let (_, from) = poll(&gateway.events, &for_ana, &ana, DOWN, None).await;
    poll(&gateway.events, &for_ana, &ana, UP, Some(&from)).await;
    gateway.fail("github").await;
    watch(&mut gateway.monitor().await, 120).await;

    let mut restarted = gateway.monitor().await;
    watch(&mut restarted, 600).await;
    let (down, _) = poll(&gateway.events, &for_ana, &ana, DOWN, Some(&from)).await;
    assert_eq!(down.len(), 1);
    gateway.pool.record_success("github").await;
    watch(&mut restarted, 120).await;
    let (up, _) = poll(&gateway.events, &for_ana, &ana, UP, Some(&from)).await;
    assert_eq!(up.len(), 1);

    // The file says so too, so the next restart does not announce it again.
    watch(&mut gateway.monitor().await, 600).await;
    let (up, _) = poll(&gateway.events, &for_ana, &ana, UP, Some(&from)).await;
    assert_eq!(up.len(), 1);
}

#[tokio::test]
async fn a_damaged_file_does_not_stop_the_watch() {
    let gateway = gateway(&["github"]).await;
    std::fs::create_dir_all(gateway.alerts.parent().unwrap()).unwrap();
    std::fs::write(&gateway.alerts, b"{").unwrap();
    let monitor = gateway.monitor().await;
    assert_eq!(monitor.saved, Announced::default());
}

#[tokio::test]
async fn a_server_with_sign_in_is_asked_again_without_holding_up_the_pass() {
    let gateway = gateway(&["github"]).await;
    let mut configs = gateway.manager.upstream_configs().await;
    configs[0].oauth = Some(
        serde_json::from_value(json!({
            "mode": "authorization_code_pkce", "registration": {"strategy": "dynamic"},
        }))
        .unwrap(),
    );
    let mut monitor = gateway.monitor().await;
    let people = ["ana", "ben", "cyd"].map(|name| ("github".to_owned(), Some(name.to_owned())));
    monitor.tracker = Tracker::restored(people.iter().cloned().map(|key| (key, now_ms())));
    monitor.recheck(&gateway.pool, &configs);
    // Two at a time for one server; the third is next.
    assert_eq!(monitor.asking.len(), 2);
    while let Some(done) = monitor.rechecks.join_next().await {
        monitor.asking.remove(&done.unwrap());
    }
    monitor.recheck(&gateway.pool, &configs);
    assert_eq!(monitor.asking.iter().collect::<Vec<_>>(), [&people[2]]);
}

#[tokio::test]
async fn shared_servers_are_asked_only_while_someone_waits_for_news() {
    let gateway = gateway(&["github"]).await;
    let mut monitor = gateway.monitor().await;
    monitor.pass().await;
    assert_eq!(monitor.asking.len(), 0);
    let ana = Person::new("ana", &["github"]);
    let for_ana = inbox(&gateway.events, "ana").await;
    poll(&gateway.events, &for_ana, &ana, DOWN, None).await;
    monitor.pass().await;
    assert_eq!(monitor.asking.len(), 1);
}
