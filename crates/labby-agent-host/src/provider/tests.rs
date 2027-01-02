//! Runtime tests against a scripted adapter that speaks newline-delimited
//! JSON-RPC like `claude-agent-acp` and `codex-acp` do. The script is POSIX
//! shell, so these tests run on Unix only; the pure helpers run everywhere.

use std::collections::BTreeMap;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::{OwnerId, SecretValue};

#[cfg(unix)]
mod hang;

fn launch(account: &str, env: &[(&str, &str)]) -> AccountLaunch {
    AccountLaunch {
        account_id: AccountId::new(account),
        env: env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), SecretValue::new(*value)))
            .collect(),
    }
}

fn start_request(session: &str, provider: ProviderKind, account: AccountLaunch) -> StartSession {
    StartSession {
        session_id: SessionId::new(session),
        owner: OwnerId::new("jake"),
        provider,
        account,
        cwd: PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        mcp_servers: vec![McpEndpoint {
            name: "labby-session".into(),
            url: "http://127.0.0.1:1/mcp".into(),
            bearer: SecretValue::new("not-a-real-token"),
        }],
        resume: None,
        fork: None,
        extras: crate::SessionExtras::default(),
    }
}

#[test]
fn claude_login_goes_per_session_and_codex_env_per_process() {
    let claude = launch(
        "c1",
        &[
            ("CLAUDE_CODE_OAUTH_TOKEN", "tok-a"),
            ("CLAUDE_CONFIG_DIR", "/cfg"),
        ],
    );
    let (key, session_env) = split_account(ProviderKind::Claude, &claude);
    assert_eq!(key.account, None);
    assert_eq!(
        key.env,
        vec![("CLAUDE_CONFIG_DIR".to_owned(), "/cfg".to_owned())]
    );
    assert_eq!(
        session_env
            .get("CLAUDE_CODE_OAUTH_TOKEN")
            .map(String::as_str),
        Some("tok-a")
    );

    let params = session_params(
        &start_request("h", ProviderKind::Claude, claude),
        &session_env,
        |_| true,
    )
    .unwrap()
    .0;
    assert_eq!(
        params["_meta"]["claudeCode"]["options"]["env"]["CLAUDE_CODE_OAUTH_TOKEN"],
        "tok-a"
    );
    assert_eq!(params["mcpServers"][0]["type"], "http");
    assert_eq!(
        params["mcpServers"][0]["headers"][0]["value"],
        "Bearer not-a-real-token"
    );
    assert_eq!(params["cwd"], "/tmp");

    let codex = launch("x1", &[("CODEX_HOME", "/codex/x1")]);
    let (key, session_env) = split_account(ProviderKind::Codex, &codex);
    assert_eq!(key.account, Some(AccountId::new("x1")));
    assert!(session_env.is_empty());
    let params = session_params(
        &start_request("h", ProviderKind::Codex, codex),
        &session_env,
        |_| true,
    )
    .unwrap()
    .0;
    assert!(params.get("_meta").is_none());
}

/// What the agent program says of who is signed in goes to all of its process's
/// sessions, so the machine's own login shares none with another account.
#[test]
fn the_machines_login_has_a_process_to_itself() {
    let machine = launch("machine-1", &[]);
    let (machine, _) = split_account(ProviderKind::Claude, &machine);
    let own = launch("c1", &[("CLAUDE_CODE_OAUTH_TOKEN", "tok-a")]);
    assert_ne!(machine, split_account(ProviderKind::Claude, &own).0);
}

fn with_extras(extras: crate::SessionExtras) -> StartSession {
    let mut request = start_request("h", ProviderKind::Codex, launch("x1", &[]));
    request.extras = extras;
    request
}

#[test]
fn a_clients_mcp_servers_follow_the_agents_capabilities() {
    let stdio = json!({"name": "browser", "command": "agent-browser", "args": ["mcp"], "env": []});
    let http =
        json!({"name": "gateway", "type": "http", "url": "http://127.0.0.1:1/mcp", "headers": []});
    let request = with_extras(crate::SessionExtras {
        mcp_servers: vec![stdio.clone(), http.clone()],
        system_prompt: None,
        ..Default::default()
    });
    let (params, _) = session_params(&request, &BTreeMap::new(), |_| true).unwrap();
    assert_eq!(params["mcpServers"][0]["name"], "labby-session");
    assert_eq!(params["mcpServers"][1], stdio);
    assert_eq!(params["mcpServers"][2], http);

    // An agent without HTTP MCP refuses the HTTP server, by name.
    let refused = session_params(&request, &BTreeMap::new(), |_| false).unwrap_err();
    assert!(refused.to_string().contains("\"gateway\""), "{refused}");
    let nameless = with_extras(crate::SessionExtras {
        mcp_servers: vec![json!({"command": "x"})],
        system_prompt: None,
        ..Default::default()
    });
    assert!(session_params(&nameless, &BTreeMap::new(), |_| true).is_err());
}

fn options(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn a_clients_options_reach_claude_beside_its_login() {
    let login = BTreeMap::from([("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), "tok-a".to_owned())]);
    let mut request = start_request("h", ProviderKind::Claude, launch("c1", &[]));
    request.extras.agent_options = options(json!({"allowedTools": ["mcp__gateway"],
        "env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "1"}}));
    let (params, _) = session_params(&request, &login, |_| true).unwrap();
    assert_eq!(
        params["_meta"]["claudeCode"]["options"],
        json!({"allowedTools": ["mcp__gateway"],
            "env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "1", "CLAUDE_CODE_OAUTH_TOKEN": "tok-a",
                "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR": "1"},
            "settings": {"cleanupPeriodDays": 36500}})
    );
}

#[test]
fn a_session_that_only_reads_gets_no_tool_that_changes_anything() {
    let login = BTreeMap::from([("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), "tok-a".to_owned())]);
    let mut request = start_request("h", ProviderKind::Claude, launch("c1", &[]));
    request.extras.read_only = true;
    request.extras.agent_options =
        options(json!({"allowedTools": ["Bash"], "plugins": [{"type": "local", "path": "/p"}]}));
    let (params, _) = session_params(&request, &login, |_| true).unwrap();
    assert_eq!(
        params["_meta"]["claudeCode"]["options"],
        json!({"tools": ["WebSearch"], "allowedTools": ["WebSearch", "mcp__labby__codemode_read"],
            "settingSources": [], "strictMcpConfig": true,
            "settings": {"cleanupPeriodDays": 36500},
            "env": {"CLAUDE_CODE_DISABLE_ATTACHMENTS": "1", "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR": "1",
                "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1", "CLAUDE_CODE_OAUTH_TOKEN": "tok-a"}})
    );
    request.extras.mcp_servers = vec![json!({"name": "files", "command": "files", "args": []})];
    let refused = session_params(&request, &login, |_| true).unwrap_err();
    assert!(refused.to_string().contains("no MCP servers"), "{refused}");
    request.extras.mcp_servers.clear();
    request.provider = ProviderKind::Codex;
    let refused = session_params(&request, &BTreeMap::new(), |_| true).unwrap_err();
    assert!(refused.to_string().contains("only reads"), "{refused}");
}

/// Else Claude Code deletes every chat on the machine that is older than 30 days.
#[test]
fn claude_is_told_to_keep_old_chats_whatever_else_it_is_told() {
    for (chosen, settings) in [
        (json!({}), json!({"cleanupPeriodDays": 36500})),
        (
            json!({"settingSources": ["project"], "settings": {"fastMode": true}}),
            json!({"fastMode": true, "cleanupPeriodDays": 36500}),
        ),
    ] {
        let mut request = start_request("h", ProviderKind::Claude, launch("machine-1", &[]));
        request.extras.agent_options = options(chosen);
        for resume in [None, Some("old".to_owned())] {
            request.resume = resume;
            let (params, _) = session_params(&request, &BTreeMap::new(), |_| true).unwrap();
            assert_eq!(
                params["_meta"]["claudeCode"]["options"]["settings"],
                settings
            );
        }
    }
    let shorter = options(json!({"settings": {"cleanupPeriodDays": 1}}));
    assert!(check_agent_options(ProviderKind::Claude, &shorter).is_err());
}

/// The host picks the session, the login, the config folder and the program.
#[test]
fn only_listed_options_are_taken() {
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    let custom = ProviderKind::from_name("happier").unwrap();
    for (provider, good) in [
        (
            claude,
            json!({"settings": {"fastMode": true}, "env": {}, "settingSources": ["user"]}),
        ),
        (
            codex,
            json!({"features.apps": false, "sandbox_workspace_write": {"writable_roots": []}}),
        ),
        (custom, json!({})),
    ] {
        assert!(
            check_agent_options(provider, &options(good.clone())).is_ok(),
            "{good}"
        );
    }
    for (provider, bad) in [
        (claude, json!({"resume": "other"})),
        (claude, json!({"extraArgs": {"resume": "other"}})),
        (claude, json!({"persistSession": false})),
        (claude, json!({"env": {"HOME": "/elsewhere"}})),
        (claude, json!({"env": "A=1"})),
        (claude, json!({"env": null})),
        (claude, json!({"settings": {"apiKeyHelper": "x"}})),
        (claude, json!({"settings": "/a/file.json"})),
        (codex, json!({"model_provider": "other"})),
        (codex, json!({"hooks": {}})),
        (custom, json!({"a": 1})),
    ] {
        assert!(
            check_agent_options(provider, &options(bad.clone())).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn codex_options_select_the_process_and_keep_the_operators_config() {
    let mut spec = LaunchSpec::new("codex-acp");
    let own = json!({"model": "own", "features": {"apps": true}});
    spec.env.insert("CODEX_CONFIG".to_owned(), own.to_string());
    let config = ProviderConfig {
        codex: spec,
        ..ProviderConfig::default()
    };
    let (events, _) = mpsc::channel(1);
    let runtime = AcpProviderRuntime::new(config, events);
    let account = launch("x1", &[]);
    let key = |given: Value| {
        let picked = runtime.session_process(ProviderKind::Codex, &account, &options(given));
        picked.unwrap().0
    };
    assert_eq!(key(json!({})).env, []);
    let picked = key(json!({"features": {"apps": false}}));
    let (name, value) = &picked.env[0];
    assert_eq!(name, "CODEX_CONFIG");
    assert_eq!(
        serde_json::from_str::<Value>(value).unwrap(),
        json!({"model": "own", "features": {"apps": false}})
    );
    // Labby's subagents join the operator's own, which keep their names.
    let own = json!({"agents": {"max_depth": 2, "reader": {"description": "own"}}});
    let mut spec = LaunchSpec::new("codex-acp");
    spec.env.insert("CODEX_CONFIG".to_owned(), own.to_string());
    let config = ProviderConfig {
        codex: spec,
        ..ProviderConfig::default()
    };
    let runtime = AcpProviderRuntime::new(config, mpsc::channel(1).0);
    let given = json!({"agents": {
        "reader": {"description": "Labby's"}, "writer": {"description": "Labby's"}}});
    let picked = runtime.session_process(ProviderKind::Codex, &account, &options(given));
    let picked = picked.unwrap().0;
    assert_eq!(
        serde_json::from_str::<Value>(&picked.env[0].1).unwrap(),
        json!({"agents": {"max_depth": 2, "reader": {"description": "own"},
            "writer": {"description": "Labby's"}}})
    );
    // They go to the process only.
    let mut request = with_extras(crate::SessionExtras::default());
    request.extras.agent_options = options(json!({"features": {"apps": false}}));
    let (params, _) = session_params(&request, &BTreeMap::new(), |_| true).unwrap();
    assert!(params.get("_meta").is_none());
}

#[test]
fn codex_does_not_warn_of_unfinished_features() {
    let started = |own: Option<&str>, picked: Option<&str>| {
        let config = |text: &str| ("CODEX_CONFIG".to_owned(), text.to_owned());
        let mut spec = LaunchSpec::new("codex-acp");
        spec.env.extend(own.map(config));
        let mut env = vec![("CODEX_HOME".to_owned(), "/home".to_owned())];
        env.extend(picked.map(config));
        hide_codex_feature_warning(&spec, &mut env);
        assert_eq!(env[0].0, "CODEX_HOME");
        env.get(1)
            .map(|(_, text)| serde_json::from_str::<Value>(text).unwrap())
    };
    let quiet = json!({"suppress_unstable_features_warning": true});
    assert_eq!(started(None, None), Some(quiet));
    // The rest of the configuration stays, and what a session picked wins.
    let own = r#"{"model": "own"}"#;
    assert_eq!(
        started(Some(own), None),
        Some(json!({"model": "own", "suppress_unstable_features_warning": true}))
    );
    assert_eq!(
        started(Some(own), Some(r#"{"model": "picked"}"#)),
        Some(json!({"model": "picked", "suppress_unstable_features_warning": true}))
    );
    // So does an operator's wish to see the warning.
    let shown = r#"{"suppress_unstable_features_warning": false}"#;
    assert_eq!(
        started(Some(shown), None),
        Some(serde_json::from_str(shown).unwrap())
    );
    assert_eq!(started(Some("not JSON"), None), None);
}

#[test]
fn a_system_prompt_goes_to_the_agent_or_into_the_first_prompt() {
    let prompt = json!({"mode": "append", "content": [{"type": "text", "text": "Use the lanes."}, {"type": "text", "text": "Keep evidence."}]});
    let request = with_extras(crate::SessionExtras {
        mcp_servers: Vec::new(),
        system_prompt: Some(prompt.clone()),
        ..Default::default()
    });
    let (params, pending) = session_params(&request, &BTreeMap::new(), |pointer| {
        pointer == "/sessionCapabilities/systemPrompt"
    })
    .unwrap();
    assert_eq!(params["systemPrompt"], prompt);
    assert_eq!(pending, None);

    let (params, pending) = session_params(&request, &BTreeMap::new(), |_| false).unwrap();
    assert!(params.get("systemPrompt").is_none());
    assert_eq!(pending.as_deref(), Some("Use the lanes.\n\nKeep evidence."));

    // A resumed agent session may never have had them: the runtime, not
    // the params, knows whether a prompt carried them.
    let mut resumed = request.clone();
    resumed.resume = Some("old-1".into());
    assert!(
        session_params(&resumed, &BTreeMap::new(), |_| false)
            .unwrap()
            .1
            .is_some()
    );

    // Override needs the agent's own support.
    let mut replace = request;
    replace.extras.system_prompt =
        Some(json!({"mode": "override", "content": [{"type": "text", "text": "x"}]}));
    assert!(
        session_params(&replace, &BTreeMap::new(), |pointer| pointer
            == "/sessionCapabilities/systemPrompt")
        .is_err()
    );
    assert!(
        session_params(&replace, &BTreeMap::new(), |_| true)
            .unwrap()
            .0
            .contains_key("systemPrompt")
    );
}

#[test]
fn initialize_advertises_questions_notices_and_acp_v1() {
    let request = initialize_params().unwrap();
    for reported in ["promptSuggestions", "tokenUsage", "cursors", "compaction"] {
        assert!(request["clientCapabilities"]["session"][reported].is_object());
    }
    assert!(request["clientCapabilities"]["session"]["notices"].is_object());
    assert!(request["clientCapabilities"]["session"]["configOptions"]["boolean"].is_object());
    assert!(request["clientCapabilities"]["session"]["compaction"].is_object());
    assert!(request["clientCapabilities"]["plan"].is_object());
    assert_eq!(request["protocolVersion"], 1);
    assert!(request["clientCapabilities"]["elicitation"]["form"].is_object());
    assert!(request["clientCapabilities"]["elicitation"]["url"].is_object());
    assert_eq!(request["clientCapabilities"]["terminal"], false);
    assert_eq!(request["clientInfo"]["name"], "labby-agent-host");
}

#[test]
fn cancel_answers_follow_acp() {
    let permission = cancelled_answer("session/request_permission").unwrap();
    assert_eq!(permission, json!({ "outcome": { "outcome": "cancelled" } }));
    assert_eq!(
        cancelled_answer("elicitation/create").unwrap(),
        json!({ "action": "cancel" })
    );
    assert!(cancelled_answer("fs/read_text_file").is_err());
}

#[tokio::test]
async fn a_missing_adapter_is_a_provider_error() {
    let (sink, _events) = mpsc::channel(4);
    let config = ProviderConfig {
        codex: LaunchSpec::new("labby-no-such-adapter-binary"),
        ..ProviderConfig::default()
    };
    let runtime = AcpProviderRuntime::new(config, sink);
    let started = runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await;
    assert!(
        matches!(started, Err(AgentHostError::Provider(_))),
        "{started:?}"
    );
    assert!(lock(&runtime.processes).is_empty());
    let mut relative = start_request("h2", ProviderKind::Codex, launch("x", &[]));
    relative.cwd = PathBuf::from("work");
    let refused = runtime.start(relative).await;
    assert!(
        matches!(refused, Err(AgentHostError::InvalidRequest(_))),
        "{refused:?}"
    );
    let health = runtime.health();
    let codex = health
        .iter()
        .find(|entry| entry.provider == ProviderKind::Codex)
        .unwrap();
    assert!(!codex.available());
}

/// The scripted adapter. Session ids are `s-1`, `s-2`, ...; `session/prompt`
/// asks a question (`elicitation/create`, id 901) and ends the turn when it is
/// answered, `cancelled` if the answer was a cancel. Steering answers
/// `injected` while a prompt waits.
#[cfg(unix)]
const FAKE_ADAPTER: &str = r#"
echo "adapter starting with token=sk-ant-notreal-123456 in /home/alice/work" >&2
if [ -n "${LABBY_FAKE_PIDFILE:-}" ]; then sleep 300 & echo $! > "$LABBY_FAKE_PIDFILE"; fi
if [ -n "${LABBY_FAKE_SESSION:-}" ]; then
  setsid sh -c "$LABBY_FAKE_SESSION" > /dev/null 2>&1 < /dev/null &
  while [ ! -s "$LABBY_FAKE_SESSION_PID" ]; do sleep 0.02; done
fi
n=0
archive=
if [ -n "${LABBY_FAKE_ARCHIVE:-}" ]; then archive=',"archive":{},"status":{}'; fi
id_of() { printf '%s' "$1" | sed -n 's/^{[^}]*"id":\([0-9][0-9]*\).*/\1/p'; }
method_of() { printf '%s' "$1" | sed -n 's/^{[^}]*"method":"\([^"]*\)".*/\1/p'; }
sid_of() { printf '%s' "$1" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p'; }
ok() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$1" "$2"; }
while IFS= read -r line; do
  id=$(id_of "$line"); method=$(method_of "$line")
  case "$method" in
    initialize)
      ok "$id" "{\"protocolVersion\":1,\"agentCapabilities\":{\"loadSession\":true,\"mcpCapabilities\":{\"http\":true},\"sessionCapabilities\":{\"close\":{},\"list\":{}$archive}},\"_meta\":{\"pid\":$$,\"codexHome\":\"${CODEX_HOME:-}\",\"codexConfig\":${CODEX_CONFIG:-null},\"cwd\":\"$PWD\"}}" ;;
    session/new)
      n=$((n+1))
      ok "$id" "{\"sessionId\":\"s-$n\"}"
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-%s","update":{"sessionUpdate":"available_commands_update"}}}\n' "$n" ;;
    session/load)
      sid=$(sid_of "$line")
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"user_message_chunk"}}}\n' "$sid"
      if [ "$sid" = "s-busy" ]; then
        sub='"update":{"sessionUpdate":"subagent_update","sessionId":"s-busy-sub"'
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-busy",%s}}}\n' "$sub"
        printf '{"jsonrpc":"2.0","id":921,"method":"session/request_permission","params":{"sessionId":"s-busy-sub","options":[]}}\n'
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-busy",%s,"state":{"state":"idle"}}}}\n' "$sub"
      fi
      ok "$id" '{}' ;;
    session/prompt)
      sid=$(sid_of "$line"); turn=$id
      case "$line" in *'Use the lanes.'*) printf '{"jsonrpc":"2.0","method":"_test/saw_instructions","params":{"sessionId":"%s"}}\n' "$sid" ;; esac
      printf '{"jsonrpc":"2.0","id":901,"method":"elicitation/create","params":{"sessionId":"%s","mode":"form","message":"Which branch?","requestedSchema":{"type":"object","properties":{}}}}\n' "$sid"
      while IFS= read -r inner; do
        iid=$(id_of "$inner"); im=$(method_of "$inner")
        if [ "$im" = "_session/steering" ]; then ok "$iid" '{"outcome":"injected"}'; continue; fi
        if [ -z "$im" ] && [ "$iid" = "901" ]; then
          case "$inner" in *'"cancel"'*) stop=cancelled ;; *) stop=end_turn ;; esac
          ok "$turn" "{\"stopReason\":\"$stop\"}"
          break
        fi
      done ;;
    session/archive|session/unarchive)
      if [ -z "${LABBY_FAKE_ARCHIVE:-}" ]; then echo "unasked $method" >&2; exit 4; fi
      sid=$(sid_of "$line"); echo "$method $sid" >> "$LABBY_FAKE_ARCHIVE"
      if [ "$sid" = "s-where" ]; then echo "archived in $$" >> "$LABBY_FAKE_ARCHIVE"; fi
      if [ "$sid" = "s-refuse" ]; then printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32002,"message":"no such session"}}\n' "$id"; else ok "$id" '{}'; fi ;;
    session/status)
      sid=$(sid_of "$line"); echo "$method $sid" >> "$LABBY_FAKE_ARCHIVE"
      case "$sid" in
        s-lost) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32002,"message":"Resource not found"}}\n' "$id" ;;
        s-new) ok "$id" '{"status":"hibernating"}' ;;
        *) ok "$id" '{"status":"open"}' ;;
      esac ;;
    session/close)
      if [ -n "${LABBY_FAKE_ARCHIVE:-}" ]; then echo "$method $(sid_of "$line")" >> "$LABBY_FAKE_ARCHIVE"; fi
      case "$(sid_of "$line")" in
        s-gone) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32002,"message":"no such session"}}\n' "$id" ;;
        s-keeps) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"still busy"}}\n' "$id" ;;
        s-silent) ;;
        s-slow) sleep 2; echo stopped >> "$LABBY_FAKE_ARCHIVE"; ok "$id" '{}' ;;
        *) ok "$id" '{}' ;;
      esac ;;
    session/set_mode)
      if [ -n "${LABBY_FAKE_ARCHIVE:-}" ]; then echo "$method $(sid_of "$line")" >> "$LABBY_FAKE_ARCHIVE"; fi
      ok "$id" '{}' ;;
    session/cancel)
      printf '{"jsonrpc":"2.0","method":"_test/cancelled","params":{"sessionId":"%s"}}\n' "$(sid_of "$line")" ;;
    session/list)
      case "$line" in *'"slow"'*) sleep 5 ;; esac
      ok "$id" '{"sessions":[]}' ;;
    test/subagent)
      sid=$(sid_of "$line")
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"subagent_update","sessionId":"%s-sub"}}}\n' "$sid" "$sid"
      printf '{"jsonrpc":"2.0","id":911,"method":"session/request_permission","params":{"sessionId":"%s-sub","options":[]}}\n' "$sid"
      printf '{"jsonrpc":"2.0","id":912,"method":"session/request_permission","params":{"sessionId":"%s","options":[]}}\n' "$sid"
      ok "$id" '{}' ;;
    test/subagent_idle)
      sid=$(sid_of "$line")
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"subagent_update","sessionId":"%s-sub","state":{"state":"idle"}}}}\n' "$sid" "$sid"
      ok "$id" '{}' ;;
    test/noise)
      echo 'plain text with password=hunter22'
      printf '{"jsonrpc":"2.0","method":"_vendor/thing","params":{"x":1}}\n'
      ok "$id" '{}' ;;
    test/stderr)
      echo "fetch failed with token=sk-ant-notreal-654321 in /home/alice/work" >&2
      ok "$id" '{}' ;;
    test/odd_bytes)
      echo "warning: caf$(printf '\351') token=sk-ant-notreal-654321" >&2
      printf 'plain caf\351 password=hunter22\r\n\377\376\n{"jsonrpc":"2.0",\377"method":"_vendor/broken"}\n'
      printf '{"jsonrpc":"2.0","method":"_vendor/thing","params":{"text":"caf\351 \342\202"}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"\377ok"}}\n' "$id" ;;
    test/late)
      printf '{"jsonrpc":"2.0","id":7777,"result":{"text":"the secret plan"}}\n'
      ok "$id" '{}' ;;
    test/huge)
      head -c 16777300 /dev/zero | tr '\0' a; echo
      ok "$id" '{}' ;;
    test/missing_outcome) printf '{"jsonrpc":"2.0","id":%s}\n' "$id" ;;
    test/null_result) ok "$id" 'null' ;;
    test/die) exit 3 ;;
    test/last) ok "$id" '{"last":true}'; exit 0 ;;
    test/detach) sleep 300 & echo $! > "${LABBY_FAKE_PIDFILE:-/dev/null}.detached"; exit 0 ;;
    "") ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"no %s at /Users/bob"}}\n' "$id" "$method" ;;
  esac
done
"#;

/// A Codex session with no options of its own.
#[cfg(unix)]
fn stored<'a>(account: &'a AccountLaunch, id: &'a str) -> StoredSession<'a> {
    static NONE: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
    StoredSession {
        provider: ProviderKind::Codex,
        account,
        options: &NONE,
        id,
    }
}

#[cfg(unix)]
struct Harness {
    runtime: Arc<AcpProviderRuntime>,
    events: mpsc::Receiver<ProviderEvent>,
    _dir: tempfile::TempDir,
}

#[cfg(unix)]
fn harness() -> Harness {
    harness_with_env(BTreeMap::new())
}

#[cfg(unix)]
fn harness_with_env(env: BTreeMap<String, String>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-adapter.sh");
    std::fs::write(&script, FAKE_ADAPTER).unwrap();
    let spec = LaunchSpec {
        command: "sh".into(),
        args: vec![script.to_string_lossy().into_owned()],
        env,
    };
    let config = ProviderConfig {
        claude: spec.clone(),
        codex: spec.clone(),
        custom: [("mock".to_owned(), spec)].into(),
        initialize_timeout: Duration::from_secs(10),
        open_timeout: Duration::from_secs(60),
        answer_timeout: Duration::from_secs(5),
        close_timeout: Duration::from_secs(4),
        shutdown_grace: Duration::from_millis(500),
        acp_v2: false,
    };
    let (sink, events) = mpsc::channel(64);
    Harness {
        runtime: Arc::new(AcpProviderRuntime::new(config, sink)),
        events,
        _dir: dir,
    }
}

/// The next event that `pick` accepts, skipping others.
#[cfg(unix)]
async fn wait_for(
    events: &mut mpsc::Receiver<ProviderEvent>,
    mut pick: impl FnMut(&ProviderEvent) -> bool,
) -> ProviderEvent {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(10), events.recv()).await;
        let event = next.expect("event in time").expect("sink open");
        if pick(&event) {
            return event;
        }
    }
}

#[cfg(unix)]
fn is_notification(event: &ProviderEvent, wanted: &str) -> bool {
    matches!(event, ProviderEvent::Notification { method, .. } if method == wanted)
}

#[cfg(unix)]
fn pid_of(runtime: &AcpProviderRuntime, session: &str) -> u64 {
    let info = runtime.agent_info(&SessionId::new(session)).unwrap();
    info["_meta"]["pid"].as_u64().unwrap()
}

#[cfg(unix)]
fn spawn_prompt(runtime: &Arc<AcpProviderRuntime>, session: &str) -> JoinHandle<Result<Value>> {
    let runtime = Arc::clone(runtime);
    let session = SessionId::new(session);
    tokio::spawn(async move {
        runtime
            .request(&session, "session/prompt", json!({ "prompt": [] }))
            .await
    })
}

#[cfg(unix)]
#[tokio::test]
async fn updates_sent_right_after_session_new_reach_the_session() {
    let mut h = harness();
    let claude = launch("c1", &[("CLAUDE_CODE_OAUTH_TOKEN", "tok-a")]);
    let started = h
        .runtime
        .start(start_request("h1", ProviderKind::Claude, claude))
        .await
        .unwrap();
    assert_eq!(started.provider_session_id, "s-1");
    let event = wait_for(&mut h.events, |event| {
        is_notification(event, "session/update")
    })
    .await;
    let ProviderEvent::Notification {
        session_id, params, ..
    } = event
    else {
        unreachable!()
    };
    assert_eq!(session_id, SessionId::new("h1"));
    assert_eq!(params["sessionId"], "s-1", "params stay verbatim");
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn questions_wait_for_the_host_and_steering_runs_mid_turn() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x1", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let prompt = spawn_prompt(&h.runtime, "h1");
    let event = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Request { .. })
    })
    .await;
    let ProviderEvent::Request {
        session_id,
        request_id,
        method,
        params,
    } = event
    else {
        unreachable!()
    };
    assert_eq!(
        (session_id.as_str(), method.as_str()),
        ("h1", "elicitation/create")
    );
    assert_eq!(params["message"], "Which branch?");

    let steered = h
        .runtime
        .request(&session, "_session/steering", json!({ "prompt": [] }))
        .await
        .unwrap();
    assert_eq!(steered["outcome"], "injected");
    assert!(
        !prompt.is_finished(),
        "the turn waits for the question's answer"
    );

    let other = h
        .runtime
        .respond(&SessionId::new("nope"), request_id.clone(), Ok(json!({})))
        .await;
    assert!(matches!(other, Err(AgentHostError::NotFound(_))));
    let answer = json!({ "action": "accept", "content": { "branch": "main" } });
    h.runtime
        .respond(&session, request_id.clone(), Ok(answer))
        .await
        .unwrap();
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
    let again = h.runtime.respond(&session, request_id, Ok(json!({}))).await;
    assert!(
        matches!(again, Err(AgentHostError::NotFound(_))),
        "an answered request is closed"
    );
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_settles_open_questions_as_acp_requires() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x1", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let prompt = spawn_prompt(&h.runtime, "h1");
    let event = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Request { .. })
    })
    .await;
    let ProviderEvent::Request { request_id, .. } = event else {
        unreachable!()
    };
    h.runtime
        .notify(&session, "session/cancel", json!({}))
        .await
        .unwrap();
    let settled = wait_for(&mut h.events, |event| {
        is_notification(event, REQUEST_SETTLED_METHOD)
    })
    .await;
    let ProviderEvent::Notification { params, .. } = settled else {
        unreachable!()
    };
    assert_eq!(params["requestId"], request_id);
    assert_eq!(params["answer"]["result"]["action"], "cancel");
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
    let late = h.runtime.respond(&session, request_id, Ok(json!({}))).await;
    assert!(matches!(late, Err(AgentHostError::NotFound(_))));
    h.runtime.shutdown().await;
}

/// Run one prompt to its end, answering the adapter's question; whether the
/// adapter saw the session's instructions in it.
#[cfg(unix)]
async fn prompt_saw_instructions(h: &mut Harness, session: &str) -> bool {
    let prompt = spawn_prompt(&h.runtime, session);
    let mut saw = false;
    let request_id = loop {
        match wait_for(&mut h.events, |_| true).await {
            event if is_notification(&event, "_test/saw_instructions") => saw = true,
            ProviderEvent::Request { request_id, .. } => break request_id,
            _ => {}
        }
    };
    let answer = json!({ "action": "accept", "content": {} });
    h.runtime
        .respond(&SessionId::new(session), request_id, Ok(answer))
        .await
        .unwrap();
    prompt.await.unwrap().unwrap();
    saw
}

#[cfg(unix)]
#[tokio::test]
async fn instructions_lead_the_first_prompt_when_the_agent_takes_no_system_prompt() {
    let mut h = harness();
    let mut request = start_request("h1", ProviderKind::Codex, launch("x1", &[]));
    request.extras.system_prompt = Some(json!({
        "mode": "append",
        "content": [{ "type": "text", "text": "Use the lanes." }],
    }));
    h.runtime.start(request).await.unwrap();
    assert!(prompt_saw_instructions(&mut h, "h1").await);
    let notice = wait_for(&mut h.events, |event| {
        is_notification(event, INSTRUCTIONS_IN_PROMPT_METHOD)
    })
    .await;
    assert!(
        matches!(notice, ProviderEvent::Notification { session_id, .. } if session_id.as_str() == "h1")
    );
    assert!(
        !prompt_saw_instructions(&mut h, "h1").await,
        "only the first prompt carries them"
    );
    h.runtime.shutdown().await;
}

/// What a side chat is told goes the same way, once, also where the agent takes
/// a system prompt of its own.
#[cfg(unix)]
#[tokio::test]
async fn a_side_chats_context_leads_its_first_prompt_only() {
    let mut h = harness();
    let mut request = start_request("h1", ProviderKind::Codex, launch("x1", &[]));
    request.extras.context = Some("Use the lanes.".to_owned());
    h.runtime.start(request).await.unwrap();
    assert!(prompt_saw_instructions(&mut h, "h1").await);
    assert!(!prompt_saw_instructions(&mut h, "h1").await);
    h.runtime.shutdown().await;
}

#[test]
fn a_side_chats_context_comes_before_the_instructions() {
    let mut request = start_request("h1", ProviderKind::Codex, launch("x1", &[]));
    request.extras.context = Some("Said.".to_owned());
    request.extras.system_prompt = Some(json!({
        "mode": "append", "content": [{ "type": "text", "text": "Use the lanes." }],
    }));
    let (params, text) = session_params(&request, &BTreeMap::new(), |_| false).unwrap();
    assert_eq!(text.as_deref(), Some("Said.\n\nUse the lanes."));
    assert!(params.get("systemPrompt").is_none());
    let (params, text) = session_params(&request, &BTreeMap::new(), |_| true).unwrap();
    assert_eq!(text.as_deref(), Some("Said."));
    assert!(params.get("systemPrompt").is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn instructions_wait_across_an_idle_close_end_on_dispose_and_reach_a_resumed_session() {
    let mut h = harness();
    let prompt = json!({
        "mode": "append",
        "content": [{ "type": "text", "text": "Use the lanes." }],
    });
    let mut request = start_request("h1", ProviderKind::Codex, launch("x1", &[]));
    request.extras.system_prompt = Some(prompt.clone());
    let started = h.runtime.start(request.clone()).await.unwrap();
    // Closed while idle, before any prompt, then reattached by resume.
    h.runtime.close(&SessionId::new("h1")).await.unwrap();
    request.resume = Some(started.provider_session_id);
    h.runtime.start(request).await.unwrap();
    assert!(prompt_saw_instructions(&mut h, "h1").await);

    // A disposed session leaves nothing for a later one under its id.
    h.runtime.close(&SessionId::new("h1")).await.unwrap();
    h.runtime.forget(&SessionId::new("h1"));
    let reused = start_request("h1", ProviderKind::Codex, launch("x1", &[]));
    h.runtime.start(reused).await.unwrap();
    assert!(!prompt_saw_instructions(&mut h, "h1").await);

    // An agent session resumed from outside the host gets them too.
    let mut outside = start_request("h2", ProviderKind::Codex, launch("x1", &[]));
    outside.extras.system_prompt = Some(prompt.clone());
    outside.resume = Some("from-a-terminal".into());
    h.runtime.start(outside).await.unwrap();
    assert!(prompt_saw_instructions(&mut h, "h2").await);

    // A session a restarted host restores had them already.
    let mut restored = start_request("h3", ProviderKind::Codex, launch("x1", &[]));
    restored.extras.system_prompt = Some(prompt);
    restored.extras.instructions_delivered = true;
    restored.resume = Some("acp-h3".into());
    h.runtime.start(restored).await.unwrap();
    assert!(!prompt_saw_instructions(&mut h, "h3").await);
    // Which turn had them is not known any more, so any cut can have taken it.
    let h3 = SessionId::new("h3");
    assert!(!h.runtime.instruct_again(&h3, &[], false));
    assert!(h.runtime.instruct_again(&h3, &["t9".to_owned()], false));
    assert!(prompt_saw_instructions(&mut h, "h3").await);
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn resume_loads_history_before_the_answer() {
    let mut h = harness();
    let mut request = start_request("h9", ProviderKind::Claude, launch("c1", &[]));
    request.resume = Some("old-7".into());
    let started = h.runtime.start(request).await.unwrap();
    assert_eq!(started.provider_session_id, "old-7");
    // The replay sits between the two markers, so a mapper can tell it from
    // a live turn.
    let mut seen = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(10), h.events.recv()).await
    {
        let done = is_notification(&event, HISTORY_LOADED_METHOD);
        seen.push(event);
        if done {
            break;
        }
    }
    let at = |wanted: &str| {
        seen.iter()
            .position(|event| is_notification(event, wanted))
            .unwrap()
    };
    assert!(at(HISTORY_STARTED_METHOD) < at("session/update"));
    assert!(at("session/update") < at(HISTORY_LOADED_METHOD));
    let replay = seen[at("session/update")].clone();
    let ProviderEvent::Notification {
        session_id, params, ..
    } = replay
    else {
        unreachable!()
    };
    assert_eq!(session_id, SessionId::new("h9"));
    assert_eq!(params["update"]["sessionUpdate"], "user_message_chunk");
    let session = SessionId::new("h9");
    let mode = h
        .runtime
        .request(&session, "session/set_mode", json!({ "modeId": "plan" }))
        .await;
    assert!(mode.is_ok());
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_second_resume_of_an_open_session_is_refused() {
    let mut h = harness();
    let mut first = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    first.resume = Some("old-1".into());
    h.runtime.start(first).await.unwrap();
    let mut second = start_request("h2", ProviderKind::Codex, launch("x", &[]));
    second.resume = Some("old-1".into());
    let refused = h.runtime.start(second).await;
    assert!(
        matches!(refused, Err(AgentHostError::Conflict(_))),
        "{refused:?}"
    );
    // h1 keeps its route: its next prompt's question still reaches h1.
    let prompt = spawn_prompt(&h.runtime, "h1");
    let event = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Request { .. })
    })
    .await;
    let ProviderEvent::Request {
        session_id,
        request_id,
        ..
    } = event
    else {
        unreachable!()
    };
    assert_eq!(session_id, SessionId::new("h1"));
    let answer = json!({ "action": "decline" });
    h.runtime
        .respond(&session_id, request_id, Ok(answer))
        .await
        .unwrap();
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "end_turn");
    h.runtime.shutdown().await;
}

#[test]
fn launch_paths_relative_to_labby_stay_put_when_codex_moves() {
    let base = tempfile::tempdir().unwrap();
    std::fs::create_dir(base.path().join("bin")).unwrap();
    std::fs::write(base.path().join("adapter.mjs"), "").unwrap();
    std::fs::write(base.path().join("bin").join("codex-acp"), "").unwrap();
    let at = |name: &str| base.path().join(name).to_string_lossy().into_owned();
    let anchored = |value: &str, program| process::anchored(value, base.path(), program);
    // A script or program found from Labby's folder keeps resolving there.
    assert_eq!(anchored("adapter.mjs", false), at("adapter.mjs"));
    assert_eq!(anchored("bin/codex-acp", true), at("bin/codex-acp"));
    // A bare program name is still looked up on PATH, and anything else
    // passes through as given.
    std::fs::write(base.path().join("node"), "").unwrap();
    assert_eq!(anchored("node", true), "node");
    assert_eq!(anchored("acp", false), "acp");
    // So is an argument that only shares its name with a folder there.
    std::fs::create_dir(base.path().join("work")).unwrap();
    assert_eq!(anchored("work", false), "work");
    // One written as a path is a path.
    assert_eq!(anchored("./work", false), at("./work"));
    assert_eq!(anchored("", false), "");
    assert_eq!(anchored("/usr/bin/env", true), "/usr/bin/env");
}

#[cfg(unix)]
#[tokio::test]
async fn codex_gets_a_process_per_account_and_claude_shares_one() {
    let h = harness();
    let rt = &h.runtime;
    let homes = tempfile::tempdir().unwrap();
    let (a, b) = (homes.path().join("a"), homes.path().join("b"));
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    let home = |dir: &str| launch(dir, &[("CODEX_HOME", dir)]);
    rt.start(start_request("a1", ProviderKind::Codex, home(a)))
        .await
        .unwrap();
    rt.start(start_request("a2", ProviderKind::Codex, home(a)))
        .await
        .unwrap();
    rt.start(start_request("b1", ProviderKind::Codex, home(b)))
        .await
        .unwrap();
    assert_eq!(pid_of(rt, "a1"), pid_of(rt, "a2"));
    assert_ne!(pid_of(rt, "a1"), pid_of(rt, "b1"));
    let info = rt.agent_info(&SessionId::new("b1")).unwrap();
    assert_eq!(info["_meta"]["codexHome"], b);
    // Codex reads `.codex/config.toml` in its working folder, so it runs in
    // its own home rather than Labby's folder.
    let cwd = info["_meta"]["cwd"].as_str().unwrap();
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(b).unwrap()
    );

    let token = |value: &str| launch(value, &[("CLAUDE_CODE_OAUTH_TOKEN", value)]);
    rt.start(start_request("c1", ProviderKind::Claude, token("tok-1")))
        .await
        .unwrap();
    rt.start(start_request("c2", ProviderKind::Claude, token("tok-2")))
        .await
        .unwrap();
    assert_eq!(pid_of(rt, "c1"), pid_of(rt, "c2"));
    assert_eq!(lock(&rt.processes).len(), 3);

    let duplicate = rt
        .start(start_request("c1", ProviderKind::Claude, token("tok-1")))
        .await;
    assert!(matches!(duplicate, Err(AgentHostError::Conflict(_))));
    rt.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_codex_session_is_archived_in_the_process_its_options_select() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("archive.log");
    let h = harness_with_env(BTreeMap::from([(
        "LABBY_FAKE_ARCHIVE".to_owned(),
        log.to_string_lossy().into_owned(),
    )]));
    let rt = &h.runtime;
    let account = launch("x1", &[]);
    let (none, own) = (json!({}), json!({"features": {"apps": false}}));
    for (session, given) in [("plain", &none), ("own", &own), ("same", &own)] {
        let mut request = start_request(session, ProviderKind::Codex, account.clone());
        request.extras.agent_options = options(given.clone());
        rt.start(request).await.unwrap();
    }
    assert_ne!(pid_of(rt, "plain"), pid_of(rt, "own"));
    assert_eq!(pid_of(rt, "own"), pid_of(rt, "same"));
    let info = rt.agent_info(&SessionId::new("own")).unwrap();
    assert_eq!(
        info["_meta"]["codexConfig"],
        json!({"features": {"apps": false}, "suppress_unstable_features_warning": true})
    );

    // Stopped, while its process goes on with the other session: Codex may
    // still hold it there.
    let pid = pid_of(rt, "own");
    rt.close(&SessionId::new("own")).await.unwrap();
    let session = StoredSession {
        provider: ProviderKind::Codex,
        account: &account,
        options: &options(own),
        id: "s-where",
    };
    assert!(rt.set_archived(session, true).await.unwrap());
    let asked = std::fs::read_to_string(&log).unwrap();
    assert!(asked.contains(&format!("archived in {pid}\n")), "{asked}");
    rt.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_custom_agent_runs_from_its_own_launch_and_reports_health() {
    let h = harness();
    let mock = ProviderKind::from_name("mock").unwrap();
    let started = h
        .runtime
        .start(start_request("c1", mock, launch("mock:own-login", &[])))
        .await
        .unwrap();
    assert_eq!(started.provider_session_id, "s-1");
    assert!(
        h.runtime
            .health()
            .iter()
            .any(|entry| entry.provider == mock && entry.available())
    );
    // A provider the config does not declare cannot start.
    let unknown = ProviderKind::from_name("nobody").unwrap();
    let refused = h
        .runtime
        .start(start_request("c2", unknown, launch("x", &[])))
        .await;
    assert!(
        matches!(refused, Err(AgentHostError::NotFound(_))),
        "{refused:?}"
    );
}

/// Codex reads its login once, for every chat of the account.
#[cfg(unix)]
#[tokio::test]
async fn after_a_refused_login_the_next_start_gets_a_codex_of_its_own() {
    let h = harness();
    let rt = &h.runtime;
    let start = |id: &str| rt.start(start_request(id, ProviderKind::Codex, launch("x", &[])));
    start("a1").await.unwrap();
    start("a2").await.unwrap();
    let old = u32::try_from(pid_of(rt, "a1")).unwrap();
    rt.retire_login(&SessionId::new("a1"));
    rt.close(&SessionId::new("a1")).await.unwrap();
    start("a1").await.unwrap();
    assert_ne!(pid_of(rt, "a1"), u64::from(old));
    // The other chat goes on, and its process does not outlive Labby.
    assert_eq!(pid_of(rt, "a2"), u64::from(old));
    assert!(pid_alive(old).await);
    rt.shutdown().await;
    for _ in 0..100 {
        if !pid_alive(old).await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!pid_alive(old).await);

    let h = harness();
    let rt = &h.runtime;
    let start = |id: &str| rt.start(start_request(id, ProviderKind::Claude, launch("x", &[])));
    start("c1").await.unwrap();
    rt.retire_login(&SessionId::new("c1"));
    start("c2").await.unwrap();
    assert_eq!(pid_of(rt, "c1"), pid_of(rt, "c2"));
    rt.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn closing_the_last_session_stops_its_process() {
    let h = harness();
    let rt = &h.runtime;
    rt.start(start_request("a1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    rt.start(start_request("a2", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    rt.close(&SessionId::new("a1")).await.unwrap();
    assert_eq!(lock(&rt.processes).len(), 1, "a2 still runs");
    rt.close(&SessionId::new("a2")).await.unwrap();
    assert!(lock(&rt.processes).is_empty());
    assert!(matches!(
        rt.close(&SessionId::new("a2")).await,
        Err(AgentHostError::NotFound(_))
    ));
    let account = launch("x", &[]);
    let listed = rt
        .list_sessions(ProviderKind::Codex, &account, json!({ "cwd": "/tmp" }))
        .await;
    assert_eq!(listed.unwrap(), json!({ "sessions": [] }));
    assert!(
        lock(&rt.processes).is_empty(),
        "a list-only process stops too"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stderr_output_and_unknown_messages_are_forwarded_redacted() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    h.runtime
        .request(&session, "test/noise", json!({}))
        .await
        .unwrap();
    h.runtime
        .request(&session, "test/stderr", json!({}))
        .await
        .unwrap();
    let mut seen = BTreeMap::new();
    let mut stderr = Vec::new();
    // stderr written before the session exists is logged instead; the line
    // `test/stderr` writes comes after it.
    while !(seen.contains_key(OUTPUT_METHOD)
        && seen.contains_key("_vendor/thing")
        && stderr
            .iter()
            .any(|line: &String| line.contains("fetch failed")))
    {
        if let ProviderEvent::Notification {
            method,
            params,
            session_id,
        } = wait_for(&mut h.events, |_| true).await
        {
            assert_eq!(session_id, session);
            if method == STDERR_METHOD {
                stderr.push(params["line"].as_str().unwrap_or_default().to_owned());
            }
            seen.insert(method, params);
        }
    }
    for line in &stderr {
        assert!(
            !line.contains("sk-ant") && !line.contains("alice"),
            "{line}"
        );
    }
    assert_eq!(
        seen[OUTPUT_METHOD]["line"],
        "plain text with password=[redacted]"
    );
    assert_eq!(seen["_vendor/thing"], json!({ "x": 1 }));

    let error = h
        .runtime
        .request(&session, "unknown/method", json!({}))
        .await
        .unwrap_err();
    let AgentHostError::Provider(text) = error else {
        unreachable!("provider error expected, got {error:?}")
    };
    let error: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(error["code"], -32601);
    assert!(!error["message"].as_str().unwrap().contains("bob"));
    h.runtime.shutdown().await;
}

/// Agents print what their tools and files hold, in whatever encoding that is.
#[cfg(unix)]
#[tokio::test]
async fn output_that_is_not_utf8_reads_like_any_other_line() {
    let mut h = harness();
    for id in ["h1", "h2"] {
        h.runtime
            .start(start_request(id, ProviderKind::Codex, launch("x", &[])))
            .await
            .unwrap();
    }
    let pid = pid_of(&h.runtime, "h1");
    assert_eq!(pid, pid_of(&h.runtime, "h2"), "one shared process");
    let session = SessionId::new("h1");
    let answer = h
        .runtime
        .request(&session, "test/odd_bytes", json!({}))
        .await
        .unwrap();
    assert_eq!(answer, json!({ "text": "\u{fffd}ok" }));

    let (mut output, mut thing, mut stderr) = (Vec::new(), None, None);
    while thing.is_none() || stderr.is_none() {
        let event = wait_for(&mut h.events, |_| true).await;
        let ProviderEvent::Notification {
            session_id,
            method,
            params,
        } = event
        else {
            unreachable!("only notices expected, got {event:?}")
        };
        if session_id != session {
            continue;
        }
        let line = params["line"].as_str().unwrap_or_default().to_owned();
        match method.as_str() {
            OUTPUT_METHOD => output.push(line),
            STDERR_METHOD if line.starts_with("warning") => stderr = Some(line),
            "_vendor/thing" => thing = Some(params),
            _ => {}
        }
    }
    assert_eq!(
        output,
        [
            "plain caf\u{fffd} password=[redacted]",
            "\u{fffd}\u{fffd}",
            "{\"jsonrpc\":\"2.0\",\u{fffd}\"method\":\"_vendor/broken\"}",
        ]
    );
    assert_eq!(thing, Some(json!({ "text": "caf\u{fffd} \u{fffd}" })));
    let stderr = stderr.unwrap();
    assert!(stderr.starts_with("warning: caf\u{fffd} "), "{stderr}");
    assert!(!stderr.contains("sk-ant"), "{stderr}");

    // The other session works a turn on the same process.
    let turn = spawn_prompt(&h.runtime, "h2");
    let question = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Request { .. })
    })
    .await;
    let ProviderEvent::Request {
        session_id,
        request_id,
        ..
    } = question
    else {
        unreachable!()
    };
    h.runtime
        .respond(&session_id, request_id, Ok(json!({ "action": "accept" })))
        .await
        .unwrap();
    assert_eq!(turn.await.unwrap().unwrap()["stopReason"], "end_turn");
    assert_eq!(pid, pid_of(&h.runtime, "h2"));
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_oversized_frame_stops_the_adapter_and_says_so() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let failed = h.runtime.request(&session, "test/huge", json!({})).await;
    assert!(
        matches!(failed, Err(AgentHostError::ProviderExited(_))),
        "{failed:?}"
    );
    let notice = wait_for(&mut h.events, |event| is_notification(event, OUTPUT_METHOD)).await;
    let ProviderEvent::Notification { params, .. } = notice else {
        unreachable!()
    };
    assert!(
        params["line"].as_str().unwrap().contains("over"),
        "{params}"
    );
    assert_eq!(params["truncated"], true);
    wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Exited { .. })
    })
    .await;
    // The account's next session gets a fresh process.
    h.runtime
        .start(start_request("h2", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_exited_adapter_fails_waiting_requests_and_says_so() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let failed = h.runtime.request(&session, "test/die", json!({})).await;
    assert!(
        matches!(failed, Err(AgentHostError::ProviderExited(_))),
        "{failed:?}"
    );
    let exited = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Exited { .. })
    })
    .await;
    let ProviderEvent::Exited { session_id, reason } = exited else {
        unreachable!()
    };
    assert_eq!(session_id, session);
    assert!(reason.contains("exit"), "{reason}");
    let later = h
        .runtime
        .request(&session, "session/set_mode", json!({}))
        .await;
    assert!(matches!(later, Err(AgentHostError::ProviderExited(_))));
    // A new session on the same account gets a fresh process.
    h.runtime
        .start(start_request("h2", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_adapter_abandoned_during_initialize_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let script = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
    let spec = LaunchSpec {
        command: "sh".into(),
        args: vec!["-c".into(), script],
        env: BTreeMap::new(),
    };
    let config = ProviderConfig {
        codex: spec,
        shutdown_grace: Duration::from_millis(200),
        ..ProviderConfig::default()
    };
    let (sink, _events) = mpsc::channel(8);
    let runtime = Arc::new(AcpProviderRuntime::new(config, sink));
    let starting = {
        let runtime = Arc::clone(&runtime);
        tokio::spawn(async move {
            runtime
                .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
                .await
        })
    };
    let pid = pid_in(&pid_file).await;
    starting.abort();
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "the abandoned adapter {pid} is still running");
}

#[cfg(unix)]
async fn pid_alive(pid: u32) -> bool {
    // One that ended keeps its id until its parent has asked how, and for a
    // program that left its group that is the system's first process.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    if stat
        .rsplit(") ")
        .next()
        .is_some_and(|state| state.starts_with('Z'))
    {
        return false;
    }
    let mut probe = tokio::process::Command::new("kill");
    probe
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null());
    probe.status().await.unwrap().success()
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_an_adapter_also_stops_tools_it_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let env = BTreeMap::from([(
        "LABBY_FAKE_PIDFILE".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    )]);
    let h = harness_with_env(env);
    let account = launch("x", &[]);
    let listed = h
        .runtime
        .list_sessions(ProviderKind::Codex, &account, json!({ "cwd": "/tmp" }))
        .await;
    assert!(listed.is_ok(), "{listed:?}");
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "the adapter's tool {pid} outlived it");
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_stops_running_adapters_and_their_tools() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let env = BTreeMap::from([(
        "LABBY_FAKE_PIDFILE".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    )]);
    let h = harness_with_env(env);
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_alive(pid).await, "the tool runs while its adapter does");
    h.runtime.shutdown().await;
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "the adapter's tool {pid} outlived shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn nothing_starts_after_shutdown() {
    let h = harness();
    h.runtime.shutdown().await;
    let started = h
        .runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await;
    assert!(
        matches!(started, Err(AgentHostError::ProviderExited(_))),
        "{started:?}"
    );
    assert!(lock(&h.runtime.processes).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_starts_of_one_host_id_open_one_session() {
    let h = harness();
    let first = h
        .runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])));
    let second = h
        .runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])));
    let (first, second) = tokio::join!(first, second);
    let conflicts = [&first, &second]
        .iter()
        .filter(|started| matches!(started, Err(AgentHostError::Conflict(_))))
        .count();
    assert_eq!(
        (first.is_ok() ^ second.is_ok(), conflicts),
        (true, 1),
        "{first:?} {second:?}"
    );
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_adapter_exit_is_seen_while_a_tool_holds_its_output() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let env = BTreeMap::from([(
        "LABBY_FAKE_PIDFILE".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    )]);
    let mut h = harness_with_env(env);
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let failed = h.runtime.request(&session, "test/detach", json!({})).await;
    assert!(
        matches!(failed, Err(AgentHostError::ProviderExited(_))),
        "{failed:?}"
    );
    let exited = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Exited { .. })
    })
    .await;
    assert!(matches!(exited, ProviderEvent::Exited { .. }));
    let detached = dir.path().join("tool.pid.detached");
    let pid: u32 = std::fs::read_to_string(&detached)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !alive,
        "the tool {pid} that held the adapter's output is still running"
    );
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_adapter_reply_must_have_a_result_or_an_error() {
    let h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    let missing = h
        .runtime
        .request(&session, "test/missing_outcome", json!({}))
        .await;
    let null = h
        .runtime
        .request(&session, "test/null_result", json!({}))
        .await;
    h.runtime.shutdown().await;
    assert!(
        matches!(missing, Err(AgentHostError::Provider(_))),
        "{missing:?}"
    );
    assert_eq!(null.unwrap(), Value::Null);
}

#[cfg(unix)]
#[tokio::test]
async fn an_answer_written_just_before_exit_is_delivered() {
    let h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let answer = h
        .runtime
        .request(&SessionId::new("h1"), "test/last", json!({}))
        .await;
    assert_eq!(answer.unwrap(), json!({ "last": true }));
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_cancelled_listing_still_stops_its_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("tool.pid");
    let env = BTreeMap::from([(
        "LABBY_FAKE_PIDFILE".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    )]);
    let h = harness_with_env(env);
    let listing = {
        let runtime = Arc::clone(&h.runtime);
        tokio::spawn(async move {
            let account = launch("x", &[]);
            runtime
                .list_sessions(
                    ProviderKind::Codex,
                    &account,
                    json!({ "cwd": "/tmp", "slow": true }),
                )
                .await
        })
    };
    let pid = pid_in(&pid_file).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    listing.abort();
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !alive,
        "the listing's adapter group ({pid}) is still running"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_closed_session_is_archived_and_a_resume_takes_it_out_again() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("archive.log");
    let env = BTreeMap::from([(
        "LABBY_FAKE_ARCHIVE".to_owned(),
        log.to_string_lossy().into_owned(),
    )]);
    let h = harness_with_env(env);
    let rt = &h.runtime;
    let account = launch("x", &[]);
    let set = |id: &'static str, archived| rt.set_archived(stored(&account, id), archived);
    assert!(set("s-7", true).await.unwrap());
    assert!(
        lock(&rt.processes).is_empty(),
        "a process only for the archive stops too"
    );
    assert!(set("s-refuse", true).await.is_err());
    assert!(set("s-8", false).await.unwrap());
    let mut resumed = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    resumed.resume = Some("s-7".into());
    rt.start(resumed).await.unwrap();
    // A session of its own is in no archive.
    rt.start(start_request("h2", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "session/archive s-7\nsession/archive s-refuse\nsession/unarchive s-8\nsession/status s-7\nsession/unarchive s-7\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_archived_session_is_archived_by_the_agent_that_runs_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("archive.log");
    let env = BTreeMap::from([(
        "LABBY_FAKE_ARCHIVE".to_owned(),
        log.to_string_lossy().into_owned(),
    )]);
    let h = harness_with_env(env);
    let rt = &h.runtime;
    let started = |id: &str, resume: Option<&str>| {
        let mut request = start_request(id, ProviderKind::Codex, launch("x", &[]));
        request.resume = resume.map(str::to_owned);
        rt.start(request)
    };
    started("h1", None).await.unwrap();
    started("h2", Some("s-refuse")).await.unwrap();
    assert!(rt.close_archived(&SessionId::new("h1")).await.unwrap());
    // One the agent does not archive is closed all the same.
    assert!(!rt.close_archived(&SessionId::new("h2")).await.unwrap());
    let log = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        log.lines().skip(2).collect::<Vec<_>>(),
        [
            "session/archive s-1",
            "session/archive s-refuse",
            "session/close s-refuse"
        ]
    );
    assert!(lock(&rt.sessions).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_is_asked_whether_it_still_has_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([(
        "LABBY_FAKE_ARCHIVE".to_owned(),
        dir.path().join("log").to_string_lossy().into_owned(),
    )]);
    let mut h = harness_with_env(env);
    let mut request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    request.resume = Some("s-lost".into());
    let lost = h.runtime.start(request.clone()).await;
    assert!(
        matches!(&lost, Err(AgentHostError::NotFound(why)) if why.contains("no longer has")),
        "{lost:?}"
    );
    // A status this host does not know counts as saved, and starts it too.
    for (id, status) in [("s-7", "open"), ("s-new", "saved")] {
        request.session_id = SessionId::new(id);
        request.resume = Some(id.into());
        h.runtime.start(request.clone()).await.unwrap();
        let said = wait_for(&mut h.events, |event| {
            is_notification(event, "session/status")
        })
        .await;
        assert!(
            matches!(&said, ProviderEvent::Notification { params, .. } if params["status"] == status),
            "{said:?}"
        );
    }
}

/// The replay says how old work ended, not that the question asked now has.
#[cfg(unix)]
#[tokio::test]
async fn a_replayed_stop_leaves_a_subagents_new_question_open() {
    let h = harness();
    let mut request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    request.resume = Some("s-busy".into());
    h.runtime.start(request).await.unwrap();
    let session = SessionId::new("h1");
    let process = Arc::clone(&lock(&h.runtime.sessions)[&session].process);
    let open = process.open_requests(&session);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, 921);
}

#[cfg(unix)]
#[tokio::test]
async fn an_agent_with_no_archive_is_asked_only_once() {
    let h = harness();
    let rt = &h.runtime;
    let account = launch("x", &[]);
    let archived = rt.set_archived(stored(&account, "s-7"), true).await;
    assert!(!archived.unwrap());
    // Known now: a stopped runtime can still answer, since nothing starts.
    rt.shutdown().await;
    let archived = rt.set_archived(stored(&account, "s-7"), true).await;
    assert!(!archived.unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn a_subagents_messages_reach_its_owners_session_and_its_questions_are_its_own() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x1", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    h.runtime
        .request(&session, "test/subagent", json!({}))
        .await
        .unwrap();
    let asked = wait_for(&mut h.events, |event| {
        matches!(event, ProviderEvent::Request { .. })
    })
    .await;
    let ProviderEvent::Request {
        session_id, params, ..
    } = asked
    else {
        unreachable!()
    };
    assert_eq!(session_id, session);
    assert_eq!(params["sessionId"], "s-1-sub");

    // Stopping the session's own turn leaves what the subagent asked open.
    h.runtime
        .notify(&session, "session/cancel", json!({}))
        .await
        .unwrap();
    let settled = wait_for(&mut h.events, |event| {
        is_notification(event, REQUEST_SETTLED_METHOD)
    })
    .await;
    assert!(
        matches!(&settled, ProviderEvent::Notification { params, .. } if params["requestId"] == 912)
    );
    let process = Arc::clone(&lock(&h.runtime.sessions)[&session].process);
    assert_eq!(process.open_requests(&session).len(), 1);

    // An id that is not one of the session's subagents stops nothing, least of
    // all the session itself.
    let refused = h
        .runtime
        .notify(&session, "session/cancel", json!({"sessionId": "s-9"}))
        .await;
    assert!(matches!(refused, Err(AgentHostError::NotFound(_))));
    for (named, sent) in [
        (json!({"sessionId": "s-1-sub"}), "s-1-sub"),
        (json!({}), "s-1"),
    ] {
        // Without a settled request in between: the subagent's stays open
        // only until it is stopped itself.
        h.runtime
            .notify(&session, "session/cancel", named)
            .await
            .unwrap();
        let seen = wait_for(&mut h.events, |event| {
            matches!(event, ProviderEvent::Notification { method, params, .. }
                if method == "_test/cancelled" && params["sessionId"] == sent)
        })
        .await;
        assert!(is_notification(&seen, "_test/cancelled"));
    }
    assert!(process.open_requests(&session).is_empty());

    // One it asked before it stopped by itself is answered as cancelled.
    h.runtime
        .request(&session, "test/subagent", json!({}))
        .await
        .unwrap();
    h.runtime
        .request(&session, "test/subagent_idle", json!({}))
        .await
        .unwrap();
    let left = process.open_requests(&session);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, 912);

    drop(process);
    h.runtime.close(&session).await.unwrap();
    // The subagent's route went with it, or the process would live on.
    assert!(lock(&h.runtime.processes).is_empty());
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_with_subagents_hears_of_its_agents_exit_once() {
    let mut h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x1", &[])))
        .await
        .unwrap();
    let session = SessionId::new("h1");
    h.runtime
        .request(&session, "test/subagent", json!({}))
        .await
        .unwrap();
    drop(h.runtime.request(&session, "test/die", json!({})).await);
    let is_exit = |event: &ProviderEvent| matches!(event, ProviderEvent::Exited { .. });
    wait_for(&mut h.events, is_exit).await;
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(200), h.events.recv()).await
    {
        assert!(!is_exit(&event));
    }
    h.runtime.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn closing_says_when_the_agent_may_still_have_the_session() {
    let h = harness();
    let rt = &h.runtime;
    let start = |id: &str, resume: Option<&str>| {
        let mut request = start_request(id, ProviderKind::Codex, launch("x", &[]));
        request.resume = resume.map(str::to_owned);
        rt.start(request)
    };
    // Another session keeps the adapter running.
    start("other", None).await.unwrap();
    for (session, why) in [
        ("s-fine", None),
        ("s-gone", None),
        ("s-keeps", Some("still busy")),
        ("s-silent", Some("did not answer in time")),
    ] {
        start("h1", Some(session)).await.unwrap();
        let closed = rt.close(&SessionId::new("h1")).await;
        match (why, closed) {
            (None, closed) => closed.unwrap(),
            (Some(why), closed) => {
                let error = closed.unwrap_err().to_string();
                assert!(error.contains(why), "{error}");
            }
        }
    }
    // With the last session the adapter goes, and all that ran in it.
    rt.close(&SessionId::new("other")).await.unwrap();
    start("h1", Some("s-keeps")).await.unwrap();
    rt.close(&SessionId::new("h1")).await.unwrap();
}

/// Happier stops its agent before it answers, which takes longer than an
/// adapter gets to exit. One stopped meanwhile would leave that agent running.
#[cfg(unix)]
#[tokio::test]
async fn an_adapter_that_closes_a_session_slowly_is_not_stopped_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let env = [(
        "LABBY_FAKE_ARCHIVE".to_owned(),
        log.to_string_lossy().into_owned(),
    )];
    let h = harness_with_env(env.into());
    let rt = &h.runtime;
    let (first, slow) = (SessionId::new("h1"), SessionId::new("h2"));
    for (id, resume) in [("h1", "s-fine"), ("h2", "s-slow")] {
        let mut request = start_request(id, ProviderKind::Codex, launch("x", &[]));
        request.resume = Some(resume.to_owned());
        rt.start(request).await.unwrap();
    }
    // The other session ends while this one closes, and leaves it the adapter.
    // A second close of this one is not told that it is gone before it is.
    let stopped = || std::fs::read_to_string(&log).is_ok_and(|log| log.ends_with("stopped\n"));
    let again = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let gone = rt.close(&slow).await;
        assert!(matches!(gone, Err(AgentHostError::NotFound(_))));
        stopped()
    };
    let (other, closed, stopped_first) = tokio::join!(rt.close(&first), rt.close(&slow), again);
    other.unwrap();
    closed.unwrap();
    assert!(stopped_first);
}

/// A close that waited for one that failed fails too.
#[cfg(unix)]
#[tokio::test]
async fn a_second_close_says_that_the_first_one_failed() {
    let h = harness();
    let rt = &h.runtime;
    let silent = SessionId::new("h2");
    for (id, resume) in [("h1", "s-fine"), ("h2", "s-silent")] {
        let mut request = start_request(id, ProviderKind::Codex, launch("x", &[]));
        request.resume = Some(resume.to_owned());
        rt.start(request).await.unwrap();
    }
    let again = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        rt.close(&silent).await
    };
    let (first, second) = tokio::join!(rt.close(&silent), again);
    let first = first.unwrap_err().to_string();
    assert!(first.contains("did not answer in time"), "{first}");
    assert_eq!(second.unwrap_err().to_string(), first);
}

/// Labby's own stop does not wait for a session that is being closed.
#[cfg(unix)]
#[tokio::test]
async fn a_shutdown_keeps_its_own_limit_while_a_session_closes() {
    let h = harness();
    let mut request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    request.resume = Some("s-silent".to_owned());
    h.runtime.start(request).await.unwrap();
    let runtime = Arc::clone(&h.runtime);
    let closing = tokio::spawn(async move { runtime.close(&SessionId::new("h1")).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let began = Instant::now();
    h.runtime.shutdown().await;
    closing.await.unwrap().unwrap();
    assert!(began.elapsed() < Duration::from_secs(3));
}

/// A Claude Code outside the host has the session open: a `sleep` with a
/// record like the ones Claude Code keeps.
#[cfg(unix)]
#[tokio::test]
async fn a_claude_session_open_outside_the_host_is_not_resumed() {
    let config = tempfile::tempdir().unwrap();
    let sessions = config.path().join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let folder = config.path().to_string_lossy().into_owned();
    let h = harness();
    let rt = &h.runtime;
    let start = |id: &str, provider| {
        let account = launch("c", &[("CLAUDE_CONFIG_DIR", &folder)]);
        let mut request = start_request(id, provider, account);
        request.resume = Some("s-7".into());
        rt.start(request)
    };
    start("h1", ProviderKind::Claude).await.unwrap();
    let h1 = SessionId::new("h1");
    assert!(!rt.is_held_elsewhere(&h1).await);

    let mut other = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let record = json!({
        "pid": other.id(),
        "sessionId": "s-7",
        "updatedAt": jiff::Timestamp::now().as_millisecond(),
    });
    let file = sessions.join(format!("{}.json", other.id()));
    std::fs::write(file, record.to_string()).unwrap();
    assert!(rt.is_held_elsewhere(&h1).await);
    rt.close(&h1).await.unwrap();
    let refused = start("h1", ProviderKind::Claude).await.err();
    assert!(matches!(refused, Some(AgentHostError::HeldElsewhere)));
    // The records say nothing about another agent's sessions.
    start("h2", ProviderKind::Codex).await.unwrap();

    other.kill().unwrap();
    other.wait().unwrap();
    start("h1", ProviderKind::Claude).await.unwrap();
}

/// What one owner's agent says late can be another owner's to not see, and
/// neither's to find in the log.
#[cfg(unix)]
#[tokio::test]
async fn a_notice_without_a_session_is_logged_without_its_text() {
    let log = crate::test_log::TestLog::start();
    let h = harness();
    let mut second = start_request("h2", ProviderKind::Codex, launch("x", &[]));
    second.owner = OwnerId::new("eli");
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    h.runtime.start(second).await.unwrap();
    assert_eq!(lock(&h.runtime.processes).len(), 1, "one shared process");
    let session = SessionId::new("h1");
    for method in ["test/noise", "test/stderr", "test/late"] {
        h.runtime
            .request(&session, method, json!({}))
            .await
            .unwrap();
    }
    // Before any session there is no chat to tell, and why an agent does not
    // start is often only in here.
    let started = log.line(&["adapter starting with"]);
    assert!(!started.contains("sk-ant"), "{started}");
    for _ in 0..200 {
        if log.text().matches("no session to receive it").count() >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let text = log.text();
    let output = log.line(&[OUTPUT_METHOD]);
    assert!(output.contains("bytes="), "{output}");
    assert!(text.contains(STRAY_RESPONSE_METHOD), "{text}");
    for said in ["plain text", "fetch failed", "secret plan"] {
        assert!(!text.contains(said), "{said}: {text}");
    }
}

/// Out of memory, the kernel is to stop an agent, not Labby and with it every
/// session.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_agent_is_stopped_before_labby_when_memory_runs_out() {
    let h = harness();
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let score = |pid: String| -> i32 {
        let score = std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj")).unwrap();
        score.trim().parse().unwrap()
    };
    let agent = score(pid_of(&h.runtime, "h1").to_string());
    let own = score("self".into());
    assert_eq!(agent, (own + 500).min(1000));
}

/// An agent that does not start, and notes each try in the file it returns.
#[cfg(unix)]
fn broken_agent() -> (Harness, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let tries = dir.path().join("tries");
    let spec = LaunchSpec {
        command: "sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "echo try >> {}; echo 'no licence file' >&2; echo >&2; echo 'Node.js v24' >&2; exit 7",
                tries.display()
            ),
        ],
        env: BTreeMap::new(),
    };
    let config = ProviderConfig {
        claude: spec.clone(),
        codex: spec,
        // Count one process per start. The v2 negotiation case is tested below.
        acp_v2: false,
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let (sink, events) = mpsc::channel(64);
    let harness = Harness {
        runtime: Arc::new(AcpProviderRuntime::new(config, sink)),
        events,
        _dir: dir,
    };
    (harness, tries)
}

/// Every message a person sends would start it again.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_keeps_failing_to_start_is_left_alone_for_a_while() {
    let (h, tries) = broken_agent();
    let tried = || std::fs::read_to_string(&tries).unwrap().lines().count();
    let start = async || {
        let request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
        h.runtime.start(request).await.unwrap_err().with_advice()
    };
    let mut why = String::new();
    for _ in 0..6 {
        why = start().await;
    }
    assert_eq!(tried(), 3, "{why}");
    assert!(why.contains("3 times"), "{why}");
    assert!(why.contains("again in"), "{why}");
    assert!(why.contains("exit status: 7"), "the last reason: {why}");
    // Another account's agent is another matter.
    let other = start_request("h2", ProviderKind::Codex, launch("y", &[]));
    h.runtime.start(other).await.unwrap_err();
    assert_eq!(tried(), 4);
    // It gets another chance, and the wait after that one is longer.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let why = start().await;
    assert_eq!(tried(), 5, "{why}");
    start().await;
    assert_eq!(tried(), 5);
}

/// Who signs in again after the refusal does not wait for nothing.
#[cfg(unix)]
#[tokio::test]
async fn a_new_sign_in_lets_the_agent_start_at_once() {
    let (h, tries) = broken_agent();
    let tried = || std::fs::read_to_string(&tries).unwrap().lines().count();
    let home = tempfile::tempdir().unwrap();
    let env = [("CODEX_HOME", home.path().to_str().unwrap())];
    for _ in 0..4 {
        let request = start_request("h1", ProviderKind::Codex, launch("x", &env));
        h.runtime.start(request).await.unwrap_err();
    }
    assert_eq!(tried(), 3);
    std::fs::write(home.path().join("auth.json"), "{}").unwrap();
    let request = start_request("h1", ProviderKind::Codex, launch("x", &env));
    h.runtime.start(request).await.unwrap_err();
    assert_eq!(tried(), 4);
}

/// The reason is what the agent wrote last, which only the log had.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_does_not_start_is_quoted() {
    let (h, _) = broken_agent();
    let request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    let why = h.runtime.start(request).await.unwrap_err().to_string();
    assert!(why.contains("no licence file"), "{why}");
}

/// The chat would say "starting" for good.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_does_not_open_a_session_is_given_up_on() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("mute.sh");
    let mute = FAKE_ADAPTER.replace(
        "    session/new)\n",
        "    session/new) ;;\n    session/never)\n",
    );
    std::fs::write(&script, mute).unwrap();
    let spec = LaunchSpec {
        command: "sh".into(),
        args: vec![script.to_string_lossy().into_owned()],
        env: BTreeMap::new(),
    };
    let config = ProviderConfig {
        codex: spec,
        open_timeout: Duration::from_millis(500),
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let (sink, _events) = mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink);
    let request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
    let started = tokio::time::timeout(Duration::from_secs(10), runtime.start(request));
    let why = started.await.expect("given up").unwrap_err().to_string();
    assert!(why.contains("did not open the session"), "{why}");
    assert!(
        lock(&runtime.processes).is_empty(),
        "its process is stopped"
    );
}

/// The next one that fails is the first again.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_starts_again_has_all_its_tries_back() {
    let dir = tempfile::tempdir().unwrap();
    let tries = dir.path().join("tries");
    // Only the third start works.
    let script = format!(
        "echo try >> {0}; [ $(wc -l < {0}) -eq 3 ] || exit 7\n{FAKE_ADAPTER}",
        tries.display()
    );
    let h = scripted(&dir, &script, Duration::from_secs(60));
    h.offer_acp_v2(false);
    let start = || h.start(start_request("h1", ProviderKind::Codex, launch("x", &[])));
    for works in [false, false, true, false, false, false] {
        assert_eq!(start().await.is_ok(), works);
        if works {
            h.close(&SessionId::new("h1")).await.unwrap();
        }
    }
    let tried = std::fs::read_to_string(&tries).unwrap().lines().count();
    assert_eq!(tried, 6);
}

/// A start can renew the sign-in and still fail, which is no new sign-in.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_that_writes_its_sign_in_and_fails_is_still_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let tries = dir.path().join("tries");
    let script = format!(
        "echo try >> {0}; wc -l < {0} > $CODEX_HOME/auth.json; sleep 0.02; exit 7",
        tries.display()
    );
    let h = scripted(&dir, &script, Duration::from_secs(60));
    h.offer_acp_v2(false);
    let env = [("CODEX_HOME", dir.path().to_str().unwrap())];
    for _ in 0..6 {
        let request = start_request("h1", ProviderKind::Codex, launch("x", &env));
        h.start(request).await.unwrap_err();
    }
    let tried = std::fs::read_to_string(&tries).unwrap().lines().count();
    assert_eq!(tried, 3);
}

/// Several chats ask for the same agent at once.
#[cfg(unix)]
#[tokio::test]
async fn starts_at_the_same_time_do_not_get_around_the_limit() {
    let (h, tries) = broken_agent();
    let mut starts = tokio::task::JoinSet::new();
    for n in 0..10 {
        let runtime = Arc::clone(&h.runtime);
        let request = start_request(&format!("h{n}"), ProviderKind::Codex, launch("x", &[]));
        starts.spawn(async move { runtime.start(request).await });
    }
    while let Some(started) = starts.join_next().await {
        started.unwrap().unwrap_err();
    }
    let tried = std::fs::read_to_string(&tries).unwrap().lines().count();
    assert!(tried <= 3, "{tried}");
}

/// With ACP v2 on, one start can be two processes.
#[cfg(unix)]
#[tokio::test]
async fn an_agent_offered_acp_v2_is_left_alone_as_well() {
    let dir = tempfile::tempdir().unwrap();
    let tries = dir.path().join("tries");
    let script = format!("echo try >> {}; exit 7", tries.display());
    let h = scripted(&dir, &script, Duration::from_secs(60));
    let tried = || std::fs::read_to_string(&tries).unwrap().lines().count();
    let start = || h.start(start_request("h1", ProviderKind::Codex, launch("x", &[])));
    for _ in 0..3 {
        start().await.unwrap_err();
    }
    let before = tried();
    assert_eq!(before, 6, "each failed v2 offer also tried v1");
    let why = start().await.unwrap_err().to_string();
    assert!(why.contains("3 times"), "{why}");
    assert_eq!(tried(), before);
}

#[cfg(unix)]
fn scripted(dir: &tempfile::TempDir, script: &str, open_timeout: Duration) -> AcpProviderRuntime {
    scripted_with_events(dir, script, open_timeout).0
}

#[cfg(unix)]
fn scripted_with_events(
    dir: &tempfile::TempDir,
    script: &str,
    open_timeout: Duration,
) -> (AcpProviderRuntime, mpsc::Receiver<ProviderEvent>) {
    let file = dir.path().join("agent.sh");
    std::fs::write(&file, script).unwrap();
    let config = ProviderConfig {
        codex: LaunchSpec {
            command: "sh".into(),
            args: vec![file.to_string_lossy().into_owned()],
            env: BTreeMap::new(),
        },
        open_timeout,
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let (sink, events) = mpsc::channel(256);
    (AcpProviderRuntime::new(config, sink), events)
}

/// The agent opens the session after the host gave up on it. Nobody has it
/// then, so it is closed, and its history goes to nobody.
#[cfg(unix)]
#[tokio::test]
async fn a_session_that_opens_too_late_is_closed() {
    for how in ["load", "resume", "fork", "fork whose load fails"] {
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        let mut script = FAKE_ADAPTER
            .replace("    session/load)\n", "    session/load)\n      sleep 1\n")
            .replace(
                "    session/close)\n",
                &format!(
                    "    session/fork) ok \"$id\" '{{\"sessionId\":\"s-late\"}}' ;;\n    session/resume) sleep 1; ok \"$id\" '{{}}' ;;\n    session/close)\n      sid_of \"$line\" >> {}; echo >> {0}\n",
                    closed.display()
                ),
            )
            .replace("\\\"list\\\":{}", "\\\"list\\\":{},\\\"resume\\\":{},\\\"fork\\\":{}");
        if how == "fork whose load fails" {
            // The copy is open all the same.
            script = script.replace(
                "      ok \"$id\" '{}' ;;\n    session/prompt)",
                "      printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":1}}\\n' \"$id\" ;;\n    session/prompt)",
            );
            assert!(script.contains("\"error\":{\"code\":1}"));
        }
        if how == "resume" {
            script = script.replace("\\\"loadSession\\\":true,", "");
        }
        let (h, mut events) = scripted_with_events(&dir, &script, Duration::from_millis(300));
        // Another session keeps the agent running.
        let other = start_request("other", ProviderKind::Codex, launch("x", &[]));
        h.start(other).await.unwrap();
        let mut request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
        if how.starts_with("fork") {
            request.fork = Some(ForkPoint {
                provider_session_id: "s-1".into(),
                cursor_id: None,
            });
        } else {
            request.resume = Some("s-late".into());
        }
        let why = h.start(request).await.unwrap_err().to_string();
        assert!(why.contains("did not open the session"), "{how}: {why}");
        let gone = || std::fs::read_to_string(&closed).is_ok_and(|ids| ids.contains("s-late"));
        for _ in 0..300 {
            if gone() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(gone(), "{how}: closed");
        let mut heard = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let ProviderEvent::Notification {
                session_id,
                method,
                params,
            } = event
                && session_id == SessionId::new("h1")
                && method != OFFERS_METHOD
            {
                heard.push((method, params));
            }
        }
        let over = (HISTORY_LOADED_METHOD.to_owned(), json!({"failed": true}));
        assert_eq!(heard.last(), Some(&over), "{how}: {heard:?}");
        assert!(
            !heard.contains(&(HISTORY_LOADED_METHOD.to_owned(), json!({}))),
            "{how}: {heard:?}"
        );
        h.shutdown().await;
    }
}

/// Who tries again gets its own history, not also what still came of the first.
#[cfg(unix)]
#[tokio::test]
async fn a_second_load_does_not_end_with_the_first() {
    let dir = tempfile::tempdir().unwrap();
    // Only the first one is slow.
    let script = FAKE_ADAPTER.replace(
        "    session/load)\n",
        "    session/load)\n      [ $late ] || sleep 1; late=1\n",
    );
    let (h, mut events) = scripted_with_events(&dir, &script, Duration::from_millis(700));
    let other = start_request("other", ProviderKind::Codex, launch("x", &[]));
    h.start(other).await.unwrap();
    let load = || {
        let mut request = start_request("h1", ProviderKind::Codex, launch("x", &[]));
        request.resume = Some("s-late".into());
        h.start(request)
    };
    load().await.unwrap_err();
    load().await.unwrap();
    let mut heard = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::Notification {
            session_id, method, ..
        } = event
            && session_id == SessionId::new("h1")
            && [
                HISTORY_STARTED_METHOD,
                HISTORY_LOADED_METHOD,
                "session/update",
            ]
            .contains(&method.as_str())
        {
            heard.push(method);
        }
    }
    let again = [
        HISTORY_STARTED_METHOD,
        "session/update",
        HISTORY_LOADED_METHOD,
    ];
    assert!(heard.ends_with(&again.map(str::to_owned)), "{heard:?}");
    let ends = heard.iter().filter(|said| *said == HISTORY_LOADED_METHOD);
    assert_eq!(ends.count(), 2, "{heard:?}");
}

/// Harness whose adapters each start `program`, a shell script, in a session of
/// its own. The script writes its process id to `$LABBY_FAKE_SESSION_PID`.
#[cfg(target_os = "linux")]
fn harness_with_session(dir: &std::path::Path, program: &str) -> (Harness, PathBuf) {
    let pid_file = dir.join("session.pid");
    let env = BTreeMap::from([
        ("LABBY_FAKE_SESSION".to_owned(), program.to_owned()),
        (
            "LABBY_FAKE_SESSION_PID".to_owned(),
            pid_file.to_string_lossy().into_owned(),
        ),
    ]);
    (harness_with_env(env), pid_file)
}

/// The process whose id `file` holds, once it does.
#[cfg(unix)]
async fn pid_in(file: &std::path::Path) -> u32 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("adapter did not write its PID within 10 seconds")
}

#[cfg(target_os = "linux")]
const PLAIN: &str = "echo $$ > \"$LABBY_FAKE_SESSION_PID\"; exec sleep 300";

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_stops_what_an_agent_started_in_a_session_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let stubborn = "trap '' TERM; echo $$ > \"$LABBY_FAKE_SESSION_PID\"; \
                    while :; do sleep 1; done";
    for program in [PLAIN, stubborn] {
        let (h, pid_file) = harness_with_session(dir.path(), program);
        h.runtime
            .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
            .await
            .unwrap();
        let pid = pid_in(&pid_file).await;
        assert!(pid_alive(pid).await, "it runs while its agent does");
        h.runtime.shutdown().await;
        // Labby exits next, so it is gone by now, not some time later.
        assert!(!pid_alive(pid).await, "{pid} outlived the agent: {program}");
        std::fs::remove_file(&pid_file).unwrap();
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_agent_that_exits_leaves_nothing_in_a_session_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (h, pid_file) = harness_with_session(dir.path(), PLAIN);
    h.runtime
        .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
        .await
        .unwrap();
    let pid = pid_in(&pid_file).await;
    let died = h
        .runtime
        .request(&SessionId::new("h1"), "test/die", json!({}))
        .await;
    assert!(
        matches!(died, Err(AgentHostError::ProviderExited(_))),
        "{died:?}"
    );
    let mut alive = true;
    for _ in 0..100 {
        alive = pid_alive(pid).await;
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!alive, "{pid} outlived its agent");
    h.runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_waits_for_an_agent_that_is_stopping_already() {
    let dir = tempfile::tempdir().unwrap();
    let slow = "trap 'sleep 0.3; exit' TERM; echo $$ > \"$LABBY_FAKE_SESSION_PID\"; \
                while :; do sleep 0.05; done";
    let (h, pid_file) = harness_with_session(dir.path(), slow);
    // Its only lease ends with the answer, so the agent stops by itself.
    let listed = h
        .runtime
        .list_sessions(ProviderKind::Codex, &launch("x", &[]), json!({}))
        .await;
    assert!(listed.is_ok(), "{listed:?}");
    let pid = pid_in(&pid_file).await;
    lock(&h.runtime.processes).clear();
    h.runtime.shutdown().await;
    assert!(!pid_alive(pid).await, "{pid} outlived the shutdown");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stopping_one_agent_leaves_what_another_one_started() {
    let (one, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (first, first_pid) = harness_with_session(one.path(), PLAIN);
    let (second, second_pid) = harness_with_session(other.path(), PLAIN);
    for h in [&first, &second] {
        h.runtime
            .start(start_request("h1", ProviderKind::Codex, launch("x", &[])))
            .await
            .unwrap();
    }
    let (first_pid, second_pid) = (pid_in(&first_pid).await, pid_in(&second_pid).await);
    first.runtime.shutdown().await;
    assert!(!pid_alive(first_pid).await);
    assert!(pid_alive(second_pid).await, "it is the other agent's");
    second.runtime.shutdown().await;
    assert!(!pid_alive(second_pid).await);
}
