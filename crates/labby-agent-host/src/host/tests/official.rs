//! The host as Microsoft's own AHP client sees it.

#![allow(clippy::panic)] // a test's own failure

use ahp::client::{ClientConfig, SubscriptionEvent};
use ahp::reducers::apply_action_to_root;
use ahp::{ClientError, Transport, TransportError, TransportMessage};
use ahp_types::commands::ReconnectResult;
use ahp_types::common::ROOT_RESOURCE_URI;
use ahp_types::errors::{UnsupportedProtocolVersionErrorData, ahp_error_codes};
use ahp_types::state::{RootState, SnapshotState};

use super::*;

struct InProcess(Connection);

impl Transport for InProcess {
    async fn send(&mut self, message: TransportMessage) -> std::result::Result<(), TransportError> {
        let text = serde_json::to_string(&message.into_parsed()?).unwrap();
        let sent = self.0.inbound.send(text).await;
        sent.map_err(|_| TransportError::Closed)
    }
    async fn recv(&mut self) -> std::result::Result<Option<TransportMessage>, TransportError> {
        Ok(self.0.outbound.recv().await.map(TransportMessage::Text))
    }
}

async fn connect(host: &TestHost, owner: &str) -> ahp::Client {
    let transport = InProcess(host.connect(OwnerId::new(owner)));
    let config = ClientConfig {
        default_request_timeout: Some(Duration::from_secs(5)),
        ..ClientConfig::default()
    };
    ahp::Client::connect(transport, config).await.unwrap()
}

/// A client that keeps the root state as the SDK's reducer makes it.
struct Mirror {
    client: ahp::Client,
    events: ahp::client::SessionSubscription,
    root: RootState,
    seen: i64,
}

impl Mirror {
    async fn new(host: &TestHost, owner: &str, id: &str) -> Self {
        let client = connect(host, owner).await;
        let events = client.attach_subscription(ROOT_RESOURCE_URI).await;
        let hello = client
            .initialize(
                id.to_owned(),
                vec!["1.1.0".to_owned()],
                vec![ROOT_RESOURCE_URI.to_owned()],
            )
            .await
            .unwrap();
        let SnapshotState::Root(root) = hello.snapshots[0].state.clone() else {
            panic!("not a root snapshot: {hello:?}");
        };
        Self {
            client,
            events,
            root: *root,
            seen: hello.server_seq,
        }
    }

    async fn action(&mut self) -> ahp_types::actions::ActionEnvelope {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv())
                .await
                .expect("an action in time")
                .expect("an open connection");
            if let SubscriptionEvent::Action(envelope) = event {
                self.seen = envelope.server_seq.try_into().unwrap();
                return envelope;
            }
        }
    }

    async fn counts(&mut self, sessions: i64) {
        let envelope = self.action().await;
        assert!(
            matches!(envelope.action, StateAction::RootActiveSessionsChanged(_)),
            "{envelope:?}"
        );
        apply_action_to_root(&mut self.root, &envelope.action);
        assert_eq!(self.root.active_sessions, Some(sessions));
    }

    async fn create(&self, uri: &str) {
        let params = json!({
            "channel": uri, "provider": "claude", "workingDirectories": ["file:///tmp/work"],
        });
        let made: std::result::Result<Value, _> =
            self.client.request("createSession", params).await;
        made.unwrap();
    }

    async fn dispose(&self, uri: &str) {
        let params = json!({"channel": uri});
        let gone: std::result::Result<Value, _> =
            self.client.request("disposeSession", params).await;
        gone.unwrap();
    }
}

#[tokio::test]
async fn a_refused_version_says_which_ones_work() {
    let (host, _, _, _) = host(Limits::default());
    let client = connect(&host, "alice").await;
    let refused = client
        .initialize("c".to_owned(), vec!["9.0.0".to_owned()], Vec::new())
        .await;
    let Err(ClientError::Rpc(error)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(error.code, ahp_error_codes::UNSUPPORTED_PROTOCOL_VERSION);
    let data: UnsupportedProtocolVersionErrorData =
        serde_json::from_value(serde_json::to_value(error.data).unwrap()).unwrap();
    assert_eq!(data.supported_versions, ["1.0.0", "0.9.0"]);
    // The host closes the connection behind the answer.
    client.ping().await.unwrap_err();

    // Each version it names is one it takes.
    for version in data.supported_versions {
        let client = connect(&host, "alice").await;
        let hello = client
            .initialize("c".to_owned(), vec![version.clone()], Vec::new())
            .await
            .unwrap();
        assert_eq!(hello.protocol_version, version);
    }
}

#[tokio::test]
async fn each_owner_follows_its_own_number_of_sessions() {
    let (host, store, provider, _) = host(Limits::default());
    let mut alice = Mirror::new(&host, "alice", "a").await;
    let mut bob = Mirror::new(&host, "bob", "b").await;
    assert_eq!(alice.root.active_sessions, Some(0));

    alice.create("ahp-session:/s1").await;
    alice.counts(1).await;
    alice.create("ahp-session:/s2").await;
    alice.counts(2).await;
    let late = Mirror::new(&host, "alice", "late").await;
    assert_eq!(late.root.active_sessions, Some(2));
    alice.dispose("ahp-session:/s1").await;
    alice.counts(1).await;

    // The first count bob gets is of his own session.
    bob.create("ahp-session:/b1").await;
    bob.counts(1).await;

    // A restarted host counts what it reads back from the index.
    let stored = async {
        while store.0.lock().unwrap().len() != 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), stored)
        .await
        .expect("both sessions in the index");
    let again = Host::new(
        Limits::default(),
        store,
        provider,
        Accounts,
        Recorder::default(),
    );
    let alice = Mirror::new(&again, "alice", "a").await;
    assert_eq!(alice.root.active_sessions, Some(1));
}

#[tokio::test]
async fn a_replay_brings_the_number_of_sessions_up_to_date() {
    let (host, _, _, _) = host(Limits::default());
    let mut away = Mirror::new(&host, "alice", "away").await;
    let mut here = Mirror::new(&host, "alice", "here").await;
    here.create("ahp-session:/s1").await;
    here.counts(1).await;
    away.counts(1).await;
    away.client.shutdown().await;

    for (at, uri) in ["ahp-session:/s2", "ahp-session:/s3"].iter().enumerate() {
        here.create(uri).await;
        here.counts(2 + i64::try_from(at).unwrap()).await;
    }
    let reconnect = async |seen| {
        let client = connect(&host, "alice").await;
        let roots = vec![ROOT_RESOURCE_URI.to_owned()];
        let back = client.reconnect("away".to_owned(), seen, roots).await;
        let ReconnectResult::Replay(replay) = back.unwrap() else {
            panic!("not a replay");
        };
        replay.actions
    };
    let actions = reconnect(away.seen).await;
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert_eq!(i64::try_from(actions[0].server_seq), Ok(here.seen));
    apply_action_to_root(&mut away.root, &actions[0].action);
    assert_eq!(away.root.active_sessions, Some(3));
    // One that missed nothing gets nothing.
    assert_eq!(reconnect(here.seen).await, []);
}

/// Labby offers no root settings, so it has to say no, not stay silent.
#[tokio::test]
async fn a_root_setting_is_refused_with_a_reason() {
    let (host, _, _, _) = host(Limits::default());
    let mut alice = Mirror::new(&host, "alice", "a").await;
    assert_eq!(alice.root.config, None);
    for replace in [false, true] {
        let change = json!({
            "type": "root/configChanged", "config": {"any": 1}, "replace": replace,
        });
        let sent = alice
            .client
            .dispatch(
                ROOT_RESOURCE_URI.to_owned(),
                serde_json::from_value(change).unwrap(),
            )
            .await
            .unwrap();
        let answer = alice.action().await;
        assert_eq!(answer.origin.unwrap().client_seq, sent.client_seq);
        assert_eq!(
            answer.rejection_reason.as_deref(),
            Some("the host has no root configuration")
        );
    }
    let late = Mirror::new(&host, "alice", "late").await;
    assert_eq!(late.root.config, None);
}
