//! The plugins of Labby's own library: which a session's agent gets, and how
//! clients see and turn them off.

use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::library::{
    Library, LibraryAgent, LibraryOffer, LibraryPlugin, LibrarySkill, LibraryUser,
};

const S1: &str = "ahp-session:/s1";

/// One plugin with one subagent, as each agent gets it.
struct Shelf(Mutex<Vec<String>>);

impl Library for Shelf {
    fn offer(&self, user: LibraryUser<'_>) -> LibraryOffer {
        let codex = user.provider == ProviderKind::Codex;
        self.0.lock().unwrap().push(format!(
            "{} {:?} {:?}",
            user.provider.as_str(),
            user.codex_home.is_some(),
            user.directories
        ));
        let plugin = LibraryPlugin {
            id: "team/review-kit".to_owned(),
            uri: "labby-source:/team/plugins/review-kit".to_owned(),
            name: "review-kit".to_owned(),
            folder: (!codex).then(|| PathBuf::from("/shelf/review-kit")),
            agents: vec![LibraryAgent {
                name: "reviewer".to_owned(),
                uri: "labby-source:/team/plugins/review-kit/agents/reviewer.md".to_owned(),
                description: "Reviews a diff".to_owned(),
                model: None,
                tools: (!codex).then(|| vec!["Read".to_owned()]),
                codex_file: codex.then(|| PathBuf::from("/shelf/codex/reviewer.toml")),
            }],
            notes: codex
                .then(|| "Codex does not limit an agent's tools.".to_owned())
                .into_iter()
                .collect(),
            skills: vec![LibrarySkill {
                name: "tidy".to_owned(),
                uri: "skill://labby/tidy/SKILL.md".to_owned(),
                description: "Tidies up".to_owned(),
            }],
            skills_folder: codex.then(|| PathBuf::from("/shelf/skills")),
        };
        LibraryOffer {
            plugins: vec![plugin],
            instructions: Some("LOOK FOR SKILLS FIRST".to_owned()),
        }
    }
}

fn given(provider: &Provider) -> Vec<Value> {
    let calls = provider.calls().into_iter();
    let given = calls.filter_map(|call| {
        let options = call.strip_prefix("options s1 ")?;
        Some(serde_json::from_str(options).unwrap())
    });
    given.collect()
}

async fn plugin(client: &mut Client) -> Value {
    let answer = client.call("subscribe", json!({"channel": S1})).await;
    let listed = answer["result"]["snapshot"]["state"]["customizations"].clone();
    let mut listed = listed.as_array().cloned().unwrap_or_default();
    listed.retain(|one| one["type"] == "plugin");
    assert_eq!(listed.len(), 1, "{listed:?}");
    listed.remove(0)
}

async fn started(client: &mut Client, provider: &str) -> String {
    let params =
        json!({"channel": S1, "provider": provider, "workingDirectories": ["file:///tmp/work"]});
    let created = client.call("createSession", params).await;
    assert!(created["error"].is_null(), "{created}");
    for _ in 0..400 {
        let answer = client.call("subscribe", json!({"channel": S1})).await;
        let state = &answer["result"]["snapshot"]["state"];
        if state["lifecycle"] == "ready" {
            return state["defaultChat"].as_str().unwrap().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    unreachable!("the session is not ready");
}

fn says(id: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-29T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}}})
}

#[tokio::test]
async fn linked_instructions_reach_the_session_library() {
    struct Receiving(tokio::sync::mpsc::UnboundedSender<String>);
    impl Library for Receiving {
        fn offer(&self, user: LibraryUser<'_>) -> LibraryOffer {
            for agent in user.linked_agents {
                self.0.send(agent.name.clone()).unwrap();
            }
            LibraryOffer::default()
        }
    }

    let (host, _, _, _) = host(Limits::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    host.set_library(Arc::new(Receiving(tx)));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let params = json!({"channel": S1, "provider": "claude", "workingDirectories": ["file:///tmp/work"],
        "_meta": {"acp": {"linkedAgents": [{"plugin": "kit", "name": "editor", "description": "Review", "claude": "Edit."}]}}});
    let created = alice.call("createSession", params).await;
    assert!(created["error"].is_null(), "{created}");
    let name = tokio::time::timeout(Duration::from_secs(4), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(name, "editor");
}

#[tokio::test]
async fn claude_gets_the_library_as_plugins_until_a_client_turns_one_off() {
    let (host, _, provider, _) = host(Limits::default());
    let shelf = Arc::new(Shelf(Mutex::default()));
    host.set_library(shelf.clone());
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    let chat = started(&mut alice, "claude").await;
    assert_eq!(
        given(&provider),
        [json!({"plugins": [{"type": "local", "path": "/shelf/review-kit"}]})]
    );
    assert_eq!(
        *shelf.0.lock().unwrap(),
        [r#"claude false ["/tmp/work"]"#.to_owned()]
    );
    let listed = plugin(&mut alice).await;
    assert_eq!(listed["load"]["kind"], "loaded", "{listed}");
    assert!(listed["clientId"].is_null(), "{listed}");
    let agent = &listed["children"][0];
    assert_eq!(agent["type"], "agent", "{listed}");
    assert_eq!(agent["name"], "reviewer", "{listed}");
    assert_eq!(agent["description"], "Reviews a diff", "{listed}");
    assert_eq!(agent["tools"], json!(["Read"]), "{listed}");
    let skill = &listed["children"][1];
    assert_eq!(skill["type"], "skill", "{listed}");
    assert_eq!(skill["name"], "tidy", "{listed}");

    // Off from the next message on, and it stays off when the agent starts.
    alice.call("subscribe", json!({"channel": chat})).await;
    let off = json!({"type": "session/customizationToggled", "id": listed["id"],
        "enablement": [{"kind": "session", "enabled": false}]});
    alice.dispatch(S1, 1, off).await;
    let starts = |provider: &Provider| {
        let calls = provider.calls().into_iter();
        calls.filter(|call| call.starts_with("start s1")).count()
    };
    assert_eq!(starts(&provider), 1);
    alice.dispatch(&chat, 2, says("t1")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert_eq!(starts(&provider), 2);
    assert_eq!(given(&provider).len(), 1, "the second start has no plugin");
    assert_eq!(
        plugin(&mut alice).await["enablement"][0]["enabled"],
        json!(false)
    );
    alice.dispatch(&chat, 3, says("t2")).await;
    alice.wait(|m| action_of(m, "chat/turnComplete")).await;
    assert_eq!(starts(&provider), 2, "nothing changed since");
}

#[tokio::test]
async fn codex_gets_the_subagents_in_its_configuration() {
    let (host, _, provider, _) = host(Limits::default());
    host.set_library(Arc::new(Shelf(Mutex::default())));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    started(&mut alice, "codex").await;
    assert_eq!(
        given(&provider),
        [json!({"agents": {"reviewer": {
            "description": "Reviews a diff", "config_file": "/shelf/codex/reviewer.toml"}}})]
    );
    let listed = plugin(&mut alice).await;
    assert_eq!(listed["load"]["kind"], "degraded", "{listed}");
    assert_eq!(
        listed["load"]["message"], "Codex does not limit an agent's tools.",
        "{listed}"
    );
    assert!(listed["children"][0]["tools"].is_null(), "{listed}");
}

#[tokio::test]
async fn no_client_can_pass_for_the_library() {
    let (host, _, _, _) = host(Limits::default());
    host.set_library(Arc::new(Shelf(Mutex::default())));
    let mut alice = Client::new(&host, "alice");
    alice.initialize("c1").await;
    started(&mut alice, "claude").await;
    let brings = json!({"type": "session/activeClientSet", "activeClient": {"clientId": "c1",
        "tools": [], "customizations": [{"type": "plugin", "id": "labby-library:other/kit",
            "uri": "virtual://c1/kit", "name": "Kit"}]}});
    alice.dispatch(S1, 1, brings).await;
    assert_eq!(plugin(&mut alice).await["name"], "review-kit");
}

#[test]
fn labbys_words_come_behind_a_clients_own() {
    let tell = |mut prompt: Option<Value>| {
        super::super::state::library::tell(&mut prompt, "SKILLS".to_owned());
        prompt.unwrap()
    };
    let block = |text: &str| json!({"type": "text", "text": text});
    assert_eq!(
        tell(None),
        json!({"mode": "append", "content": [block("SKILLS")]})
    );
    assert_eq!(
        tell(Some(json!({"content": [block("Be brief")]}))),
        json!({"content": [block("Be brief"), block("SKILLS")]})
    );
    let own = json!({"mode": "replace", "content": [block("You are a parrot")]});
    assert_eq!(tell(Some(own.clone())), own);
}
