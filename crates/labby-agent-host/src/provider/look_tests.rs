//! What an agent offers is asked without a session, in a process of its own.

use super::conformance_tests::{MOCK_AGENT, scripted_agent};
use super::*;
use crate::{Looked, SecretValue};

struct Rig {
    runtime: Arc<AcpProviderRuntime>,
    transcript: PathBuf,
    dir: tempfile::TempDir,
    events: Mutex<tokio::sync::mpsc::Receiver<ProviderEvent>>,
}

impl Rig {
    fn new(profile: &Value, acp_v2: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (spec, transcript) = scripted_agent(dir.path(), MOCK_AGENT, profile);
        let config = ProviderConfig {
            claude: spec.clone(),
            codex: spec,
            initialize_timeout: Duration::from_secs(2),
            shutdown_grace: Duration::from_millis(500),
            acp_v2,
            ..ProviderConfig::default()
        };
        let (sink, events) = tokio::sync::mpsc::channel(64);
        Self {
            runtime: Arc::new(AcpProviderRuntime::new(config, sink)),
            transcript,
            dir,
            events: Mutex::new(events),
        }
    }

    async fn look(&self, provider: ProviderKind) -> Result<Looked> {
        let (name, value) = if provider == ProviderKind::Claude {
            ("CLAUDE_CODE_OAUTH_TOKEN", "not-real".to_owned())
        } else {
            ("CODEX_HOME", self.dir.path().to_string_lossy().into_owned())
        };
        let account = AccountLaunch {
            account_id: AccountId::new("a"),
            env: BTreeMap::from([(name.to_owned(), SecretValue::new(value))]),
        };
        let looked = self.runtime.look(provider, &account, self.dir.path()).await;
        // Nothing it says is any session's.
        assert!(lock(&self.events).try_recv().is_err());
        looked
    }

    fn sent(&self) -> Vec<Value> {
        let lines = std::fs::read_to_string(&self.transcript).unwrap_or_default();
        lines
            .lines()
            .map(|line| serde_json::from_str::<String>(line).unwrap())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        let sent = self.sent();
        let methods = sent.iter().filter_map(|one| one["method"].as_str());
        methods.map(str::to_owned).collect()
    }

    fn is_over(&self) -> bool {
        let spawned = lock(&self.runtime.spawned);
        let mut left = spawned.iter().filter_map(Weak::upgrade);
        left.all(|process| process.is_over()) && lock(&self.runtime.processes).is_empty()
    }
}

fn profile(answer: &Value) -> Value {
    json!({
        "initialize": {"protocolVersion": 1, "agentInfo": {"name": "mock", "version": "3"},
            "agentCapabilities": {"sessionCapabilities": {"options": {}}}},
        "on": {"session/options": answer},
    })
}

#[tokio::test]
async fn an_agent_says_what_it_offers_without_a_session() {
    let offers =
        json!({"modes": {"currentModeId": "ask", "availableModes": []}, "configOptions": []});
    let mut answer = offers.clone();
    answer["_meta"] = json!({"more": true});
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let rig = Rig::new(&profile(&json!({"result": answer})), false);
        let looked = rig.look(provider).await.unwrap();
        assert_eq!(looked.offers, Some(offers.clone()));
        assert_eq!(looked.agent, json!({"name": "mock", "version": "3"}));
        assert_eq!(rig.methods(), ["initialize", "session/options"]);
        let asked = &rig.sent()[1]["params"];
        assert_eq!(asked["cwd"], rig.dir.path().to_string_lossy().as_ref());
        assert!(asked.get("mcpServers").is_none(), "{asked}");
        let options = &asked["_meta"]["claudeCode"]["options"];
        if provider == ProviderKind::Claude {
            assert_eq!(options["env"]["CLAUDE_CODE_OAUTH_TOKEN"], "not-real");
            assert_eq!(
                options["settings"]["cleanupPeriodDays"],
                CLAUDE_KEEPS_CHATS_DAYS
            );
        } else {
            assert!(options.is_null(), "{asked}");
        }
        assert!(rig.is_over());
    }
}

#[tokio::test]
async fn an_agent_that_does_not_say_so_is_not_asked() {
    let rig = Rig::new(&json!({}), false);
    let looked = rig.look(ProviderKind::Claude).await.unwrap();
    assert_eq!(looked.offers, None);
    assert_eq!(rig.methods(), ["initialize"]);
}

#[tokio::test]
async fn an_acp_v2_agent_is_asked_too() {
    let mut profile = profile(&json!({"result": {"configOptions": []}}));
    profile["initialize"] = json!({"protocolVersion": 2, "info": {"name": "mock", "version": "4"},
        "capabilities": {"session": {"options": {}}}});
    let rig = Rig::new(&profile, true);
    let looked = rig.look(ProviderKind::Codex).await.unwrap();
    assert_eq!(looked.offers, Some(json!({"configOptions": []})));
    assert_eq!(looked.agent["version"], "4");
}

#[tokio::test]
async fn a_look_that_fails_holds_back_no_start_and_leaves_no_agent() {
    let refuses = json!({"error": {"code": -32000, "message": "sign in first"}});
    let rig = Rig::new(&profile(&refuses), false);
    for _ in 0..=START_TRIES {
        let error = rig.look(ProviderKind::Codex).await.unwrap_err();
        assert!(error.to_string().contains("sign in first"), "{error}");
    }
    assert!(lock(&rig.runtime.failing).is_empty());
    assert!(rig.is_over());

    let rig = Rig::new(
        &profile(&json!({"result": {"configOptions": ["LONG"]}})),
        false,
    );
    let long = MOCK_AGENT.replace(
        "def send(message):\n",
        "def send(message):\n    message = json.loads(json.dumps(message).replace('LONG', 'x' * (1 << 20)))\n",
    );
    assert_ne!(long, MOCK_AGENT);
    std::fs::write(rig.dir.path().join("mock_acp_agent.py"), long).unwrap();
    let error = rig.look(ProviderKind::Codex).await.unwrap_err();
    assert!(error.to_string().contains("more"), "{error}");
}

#[tokio::test]
async fn a_shutdown_ends_a_look() {
    // The agent takes the question and never answers.
    let silent = MOCK_AGENT.replace(
        "    if method == \"session/new\":\n",
        "    if method == \"session/options\":\n        return\n    if method == \"session/new\":\n",
    );
    assert_ne!(silent, MOCK_AGENT);
    let mut rig = Rig::new(&profile(&json!({"result": {}})), false);
    std::fs::write(rig.dir.path().join("mock_acp_agent.py"), &silent).unwrap();
    let config = ProviderConfig {
        initialize_timeout: Duration::from_mins(5),
        ..rig.runtime.config.clone()
    };
    rig.runtime = Arc::new(AcpProviderRuntime::new(config, rig.runtime.events.clone()));
    let runtime = Arc::clone(&rig.runtime);
    let stop = async {
        while rig.methods().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        runtime.shutdown().await;
    };
    let both = async { tokio::join!(rig.look(ProviderKind::Codex), stop) };
    let (looked, ()) = tokio::time::timeout(Duration::from_secs(20), both)
        .await
        .expect("the look ends");
    looked.unwrap_err();
    rig.look(ProviderKind::Codex).await.unwrap_err();
}

#[tokio::test]
async fn closed_update_admission_refuses_a_look_before_spawn() {
    let mut rig = Rig::new(&profile(&json!({"result": {}})), false);
    rig.runtime = Arc::new(
        AcpProviderRuntime::new(rig.runtime.config.clone(), rig.runtime.events.clone())
            .with_update_admission(Arc::new(|| None)),
    );
    let error = rig.look(ProviderKind::Claude).await.unwrap_err();
    assert!(error.to_string().contains("update admission is paused"));
    assert!(rig.methods().is_empty());
    assert!(rig.is_over());
    assert!(lock(&rig.runtime.failing).is_empty());
}
