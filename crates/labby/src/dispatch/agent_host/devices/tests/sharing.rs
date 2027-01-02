//! A device borrowing accounts: a real relay here, and a stand-in for the
//! device's Labby that joins with the code it is sent.

use std::sync::atomic::{AtomicUsize, Ordering};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use labby_agent_host::accounts::Accounts;
use labby_auth::upstream::encryption::load_key;

use super::*;
use crate::dispatch::agent_host::relay::{JoinRequest, Relay, Setup};
use crate::dispatch::agent_host::{self, AgentHostDispatchContext, InstallationSealer, peers};

/// What the device's Labby does when it is told to join.
#[derive(Clone, Copy)]
enum Device {
    Joins,
    /// It does, and its answer is lost.
    JoinsUnheard,
    /// It is another installation than the one that was set up.
    IsAnother,
    Refuses,
    IsOld,
}

struct Main {
    fixture: Fixture,
    context: AgentHostDispatchContext,
    /// Every body the device was sent.
    sent: Arc<Mutex<Vec<Value>>>,
    joins: Arc<AtomicUsize>,
}

impl Main {
    async fn new(device: Device, public_url: Option<&str>) -> Self {
        drop(rustls::crypto::ring::default_provider().install_default());
        let fixture = Fixture::new();
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let folder = fixture.directory.path().join("codex");
        let accounts =
            Arc::new(Accounts::memory(folder, Arc::new(InstallationSealer(key))).unwrap());
        let settings = tempfile::tempdir().unwrap().path().join("config.toml");
        let relay = Relay::new(Setup {
            settings: agent_host::shared_settings::SharedSettings::new(settings, Arc::new(|_| {})),
            accounts: Arc::clone(&accounts),
            installation: "inst_main".into(),
            name: "main".into(),
            public_url: public_url.map(str::to_owned),
            open_host: Arc::new(|_| Box::pin(async { unreachable!("nothing opens this one") })),
            open_usage: Arc::new(|| Box::pin(async { unreachable!("nothing sends token use") })),
        })
        .unwrap();
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let joins: Arc<AtomicUsize> = Arc::default();
        let (hub, seen, count) = (Arc::clone(&relay), Arc::clone(&sent), Arc::clone(&joins));
        let answer = move |axum::Json(body): axum::Json<Value>| {
            let hub = Arc::clone(&hub);
            seen.lock().unwrap().push(body.clone());
            count.fetch_add(1, Ordering::Relaxed);
            async move {
                assert_eq!(body["action"], "agent_host.relay.join");
                let join = async |installation: &str| {
                    let code = body["params"]["code"].as_str().unwrap().to_owned();
                    let request = JoinRequest {
                        code,
                        installation: installation.into(),
                    };
                    hub.accept(request, None).await.unwrap();
                };
                let error = |status: u16, kind: &str| {
                    let body = json!({"kind": kind, "message": "it said no"});
                    (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        axum::Json(body),
                    )
                };
                match device {
                    Device::Joins => join("inst_1").await,
                    Device::JoinsUnheard => {
                        join("inst_1").await;
                        return error(500, "internal_error");
                    }
                    Device::IsAnother => join("inst_2").await,
                    Device::Refuses => return error(409, "conflict"),
                    Device::IsOld => return error(400, "unknown_action"),
                }
                (axum::http::StatusCode::OK, axum::Json(json!({})))
            }
        };
        let router = axum::Router::new()
            .route("/health", axum::routing::get(|| async {}))
            .route("/v1/agent-host", axum::routing::post(answer));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        fixture.labby(listener.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        fixture.add("ana").await.unwrap();
        fixture
            .until("ana", |list| list[0]["state"] == "ready")
            .await;
        let context = AgentHostDispatchContext {
            actor: None,
            owner: OwnerId::new("ana"),
            accounts,
            made_by: None,
            relay: Some(relay),
            links: peers::Links::new(None, "ana", None),
            devices: Ok(fixture.devices.clone()),
            approvals: Err(ToolError::internal_message("no approvals here")),
            caller: Default::default(),
            host: None,
        };
        Self {
            fixture,
            context,
            sent,
            joins,
        }
    }

    async fn act(&self, action: &str, params: Value) -> Result<Value, ToolError> {
        let action = format!("agent_host.{action}");
        agent_host::dispatch(&self.context, &action, params).await
    }

    async fn share(&self) -> Result<Value, ToolError> {
        self.act("devices.share", json!({"name": "dev"})).await
    }

    async fn machines(&self) -> Vec<Value> {
        let status = self.act("relay.status", json!({})).await.unwrap();
        status["machines"].as_array().unwrap().clone()
    }

    async fn device(&self) -> Value {
        let mut list = self.act("devices.list", json!({})).await.unwrap();
        list["devices"][0].take()
    }

    fn code(&self) -> String {
        let sent = self.sent.lock().unwrap();
        sent.last().unwrap()["params"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Whether the last code would still let somebody in.
    async fn code_works(&self) -> bool {
        let request = JoinRequest {
            code: self.code(),
            installation: "inst_1".into(),
        };
        let relay = self.context.relay.as_ref().unwrap();
        relay.accept(request, None).await.is_ok()
    }
}

const PUBLIC: Option<&str> = Some("https://labby.example");

#[tokio::test]
async fn a_device_borrows_only_once_it_is_told_to_and_the_code_stays_off_command_lines() {
    let main = Main::new(Device::Joins, PUBLIC).await;
    assert_eq!(main.device().await.get("sharing"), None);
    assert_eq!(main.machines().await, Vec::<Value>::new());

    let shared = main.share().await.unwrap();
    assert!(shared["sharing"]["loans"].is_array(), "{shared}");
    let machines = main.machines().await;
    assert_eq!(
        (&machines[0]["name"], &machines[0]["accounts_only"]),
        (&json!("dev"), &json!(true))
    );
    let device = main.device().await;
    assert_eq!(device["sharing"]["connected"], false, "{device}");
    let sent = main.sent.lock().unwrap()[0]["params"].clone();
    assert_eq!(
        (&sent["url"], &sent["accounts_only"]),
        (&json!("https://labby.example"), &json!(true))
    );

    let code = main.code();
    let folder = main.fixture.directory.path();
    let kept = std::fs::read_to_string(folder.join("agent-host/devices.json")).unwrap();
    for (place, text) in [
        ("the command lines", main.fixture.calls()),
        ("devices.json", kept),
        ("the answers", format!("{shared}{device}")),
    ] {
        assert!(!text.contains(&code), "the code is in {place}");
    }
}

#[tokio::test]
async fn turning_it_off_or_removing_the_device_ends_its_key_and_its_code() {
    for (action, params) in [
        ("devices.share", json!({"name": "dev", "shared": false})),
        ("devices.remove", json!({"name": "dev"})),
        ("devices.remove", json!({"name": "dev", "forget": true})),
    ] {
        let main = Main::new(Device::Joins, PUBLIC).await;
        main.share().await.unwrap();
        main.act(action, params.clone()).await.unwrap();
        assert!(main.machines().await.is_empty(), "{action} {params}");
        assert!(!main.code_works().await, "{action} {params}");
    }
}

#[tokio::test]
async fn a_join_that_fails_leaves_nothing_behind() {
    for (device, kind, says) in [
        (Device::Refuses, "device_join_failed", "it said no"),
        (Device::JoinsUnheard, "device_join_failed", "it said no"),
        (Device::IsAnother, "device_join_failed", "try again"),
        (Device::IsOld, "device_outdated", "update it"),
    ] {
        let main = Main::new(device, PUBLIC).await;
        let error = main.share().await.unwrap_err();
        assert_eq!(error.kind(), kind, "{error}");
        assert!(error.user_message().contains(says), "{error}");
        assert!(main.machines().await.is_empty(), "{says}");
        assert!(!main.code_works().await, "{says}");
        assert_eq!(main.device().await["state"], "ready");
    }
}

#[tokio::test]
async fn what_cannot_work_is_refused_before_the_device_is_asked() {
    let main = Main::new(Device::Joins, None).await;
    let error = main.share().await.unwrap_err();
    assert!(error.user_message().contains("LABBY_PUBLIC_URL"), "{error}");
    let params = json!({"name": "dev", "url": "http://labby.example"});
    let error = main.act("devices.share", params).await.unwrap_err();
    assert!(error.user_message().contains("https://"), "{error}");
    let error = main
        .act("devices.share", json!({"name": "nobody"}))
        .await
        .unwrap_err();
    assert!(error.user_message().contains("nobody"), "{error}");

    // Somebody else's agents run as the same user there.
    main.fixture.add("bob").await.unwrap();
    let list = main
        .fixture
        .until("bob", |list| list[0]["state"] == "ready")
        .await;
    assert_eq!(list.len(), 1);
    let params = json!({"name": "dev", "url": "https://labby.example"});
    let error = main.act("devices.share", params).await.unwrap_err();
    assert!(error.user_message().contains("somebody else"), "{error}");
    assert_eq!(main.joins.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn another_machine_of_the_same_name_is_left_alone() {
    let main = Main::new(Device::Joins, PUBLIC).await;
    let invite = json!({"machine": "dev"});
    let invite = main.act("relay.invite", invite).await.unwrap();
    let code = invite["code"].as_str().unwrap().rsplit('/').next().unwrap();
    let code = code.rsplit(['#', '=']).next().unwrap().to_owned();
    let request = JoinRequest {
        code,
        installation: "inst_other".into(),
    };
    let relay = main.context.relay.as_ref().unwrap();
    relay.accept(request, None).await.unwrap();

    let error = main.share().await.unwrap_err();
    assert_eq!(error.kind(), "conflict", "{error}");
    assert_eq!(main.device().await.get("sharing"), None);
    main.act("devices.remove", json!({"name": "dev"}))
        .await
        .unwrap();
    assert_eq!(main.machines().await.len(), 1);
}

#[tokio::test]
async fn a_device_that_somebody_else_adds_stops_borrowing() {
    let main = Main::new(Device::Joins, PUBLIC).await;
    main.share().await.unwrap();
    main.device().await;
    assert_eq!(main.machines().await.len(), 1);
    main.fixture.add("bob").await.unwrap();
    main.fixture
        .until("bob", |list| list[0]["state"] == "ready")
        .await;
    assert_eq!(main.device().await.get("sharing"), None);
    assert_eq!(main.machines().await, Vec::<Value>::new());
}

/// Bob knows the same machine by another SSH name, and the Labby on it was
/// there before, so which one it is comes out only when the setup is done.
#[tokio::test]
async fn a_device_somebody_else_adds_under_another_name_stops_borrowing() {
    let main = Main::new(Device::Joins, PUBLIC).await;
    main.share().await.unwrap();
    assert_eq!(main.machines().await.len(), 1);
    let bob = AgentHostDispatchContext {
        actor: None,
        owner: OwnerId::new("bob"),
        accounts: Arc::clone(&main.context.accounts),
        made_by: None,
        relay: main.context.relay.clone(),
        links: peers::Links::new(None, "bob", None),
        caller: agent_host::usage::UsageCaller::default(),
        devices: Ok(main.fixture.devices.clone()),
        approvals: Err(ToolError::internal_message("no approvals here")),
        host: None,
    };
    let params = json!({"name": "box", "ssh": "dev.lan"});
    agent_host::dispatch(&bob, "agent_host.devices.add", params)
        .await
        .unwrap();
    // Without asking through the actions, as a client that adds and opens does.
    main.fixture
        .until("bob", |list| list[0]["state"] == "ready")
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(main.machines().await, Vec::<Value>::new());
}

/// Ana's device borrows and is away for a moment; sharing again fails.
#[tokio::test]
async fn sharing_again_with_a_device_that_is_away_ends_nothing() {
    let main = Main::new(Device::Joins, PUBLIC).await;
    main.share().await.unwrap();
    main.fixture.put("down", "");
    main.share().await.unwrap_err();
    assert_eq!(main.machines().await.len(), 1);
}
