use std::sync::Arc;

use rmcp::RoleServer;
use rmcp::model::{
    ArgumentInfo, CompleteRequestParams, CompletionContext, GetPromptRequestParams,
    GetPromptResponse, NumberOrString, Prompt, Reference,
};
use rmcp::service::{RequestContext, RunningService};
use serde_json::{Value, json};

use super::{catalog, close_matches, short, suggestions};
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

#[test]
fn suggestions_put_what_starts_with_the_typed_text_first() {
    let rows =
        ["review-pr", "code-review", "deploy"].map(|name| (name.to_owned(), name.to_owned()));
    assert_eq!(
        suggestions(rows.clone(), "REV").values,
        ["review-pr", "code-review"]
    );
    assert_eq!(
        suggestions(rows, "").values,
        ["code-review", "deploy", "review-pr"]
    );
}

#[test]
fn a_wrong_name_is_matched_by_its_words() {
    assert_eq!(
        close_matches(["pr-notes", "deploy", "review-pr"], "pr review"),
        ["review-pr", "pr-notes"]
    );
}

#[test]
fn long_descriptions_and_catalogs_are_cut_and_say_so() {
    let long = "word ".repeat(200);
    assert!(short(&long).ends_with("word…"));
    assert!(short(&long).chars().count() <= super::MAX_ROW_DESCRIPTION + 1);
    let text = catalog((0..1000).map(|index| format!("row {index} {}", "x".repeat(100))));
    assert!(text.len() < super::MAX_CATALOG_BYTES + 200);
    assert!(text.contains("more that did not fit here"));
}

struct Fixture {
    running: RunningService<RoleServer, LabMcpServer>,
    _directory: tempfile::TempDir,
    _home: crate::dispatch::helpers::TestLabHomeGuard,
    _client: tokio::io::DuplexStream,
}

const OWNER: &str = "owner";

fn identity(subject: &str) -> labby_auth::VerifiedIdentity {
    labby_auth::VerifiedIdentity::external(
        labby_auth::Authenticator::BrowserSession,
        "https://accounts.google.com",
        subject,
    )
    .unwrap()
}

impl Fixture {
    async fn new(route_scope: McpRouteScope, code_mode: bool, menu: &[&str]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let home = crate::dispatch::helpers::TestLabHomeGuard::set(directory.path().join("home"));
        crate::dispatch::snippets::store::create_user_snippet(
            &directory.path().join("home"),
            "weekly-report",
            "---\nname: weekly-report\ndescription: Write the weekly report\ninputs:\n  week:\n    type: integer\n    required: true\n    description: Week number\n  draft:\n    type: boolean\n    default: true\n---\n```js\nasync () => 1\n```",
            None,
            false,
        )
        .unwrap();

        let access = Arc::new(
            crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
        );
        access
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity(OWNER), "Local", "Default")
                    .unwrap(),
            )
            .await
            .unwrap();
        let stash = Arc::new(
            crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash")).await,
        );

        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                directory.path().join("config.toml"),
                crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
            ),
        );
        let mut config = crate::config::LabConfig::default();
        config.code_mode.enabled = code_mode;
        config.gateway.prompt_menu = menu.iter().map(|entry| (*entry).to_owned()).collect();
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        let server = LabMcpServer {
            noted_caller: Default::default(),
            installation_id: None,
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: access,
            file_stash_runtime: stash,
            code_mode_app_state: manager.code_mode_app_state(),
            gateway_manager: Some(manager),
            peers: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            transport_label: "http",
            route_scope,
            relay_session_id: 0,
            code_mode_widget_callbacks_enabled_for_test: false,
        };
        let (transport, client) = tokio::io::duplex(64 * 1024);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        Self {
            running,
            _directory: directory,
            _home: home,
            _client: client,
        }
    }

    fn context(&self, subject: &str, scopes: &[&str]) -> RequestContext<RoleServer> {
        let mut context =
            RequestContext::new(NumberOrString::Number(1), self.running.peer().clone());
        let mut parts = axum::http::Request::new(()).into_parts().0;
        parts.extensions.insert(identity(subject));
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: subject.to_owned(),
                issuer: "https://accounts.google.com".to_owned(),
                scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
                actor_key: None,
                email: None,
                via_session: false,
                csrf_token: None,
            });
        context.extensions.insert(parts);
        context
    }

    async fn save(&self, folder: &str, name: &str) -> String {
        self.running
            .service()
            .dispatch_caller_bound_service(
                "stash",
                "stash.save_text",
                json!({ "filename": name, "content": name, "folder": folder }),
                &self.context(OWNER, &["lab:admin"]),
            )
            .await
            .unwrap()["file_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn menu(&self, scopes: &[&str]) -> Vec<Prompt> {
        self.running
            .service()
            .list_prompts_impl(None, self.context(OWNER, scopes))
            .await
            .unwrap()
            .prompts
    }

    async fn names(&self, scopes: &[&str]) -> Vec<String> {
        self.menu(scopes)
            .await
            .into_iter()
            .map(|prompt| prompt.name)
            .collect()
    }

    async fn get_as(
        &self,
        scopes: &[&str],
        name: &str,
        arguments: Value,
    ) -> Result<String, rmcp::ErrorData> {
        let mut request = GetPromptRequestParams::new(name);
        request.arguments = arguments.as_object().cloned();
        let response = self
            .running
            .service()
            .get_prompt_impl(request, self.context(OWNER, scopes))
            .await?;
        let GetPromptResponse::Complete(result) = response else {
            panic!("a prompt of Labby's own never asks for input");
        };
        let message = serde_json::to_value(&result.messages[0]).unwrap();
        Ok(message["content"]["text"].as_str().unwrap().to_owned())
    }

    async fn get(&self, name: &str, arguments: Value) -> Result<String, rmcp::ErrorData> {
        self.get_as(&["lab:admin"], name, arguments).await
    }

    async fn suggest_as(
        &self,
        context: RequestContext<RoleServer>,
        reference: Reference,
        argument: &str,
        typed: &str,
        chosen: &[(&str, &str)],
    ) -> Vec<String> {
        let mut request = CompleteRequestParams::new(reference, ArgumentInfo::new(argument, typed));
        if !chosen.is_empty() {
            request.context = Some(CompletionContext::with_arguments(
                chosen
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
            ));
        }
        self.running
            .service()
            .complete_impl(request, context)
            .await
            .unwrap()
            .completion
            .values
    }

    async fn suggest(
        &self,
        prompt: &str,
        argument: &str,
        typed: &str,
        chosen: &[(&str, &str)],
    ) -> Vec<String> {
        self.suggest_as(
            self.context(OWNER, &["lab:admin"]),
            Reference::for_prompt(prompt),
            argument,
            typed,
            chosen,
        )
        .await
    }
}

#[tokio::test]
async fn the_menu_holds_pinned_items_first_and_only_what_the_caller_can_open() {
    let fixture = Fixture::new(
        McpRouteScope::Root,
        true,
        &[
            "snippet:weekly-report",
            "skill:using-labby",
            "skill:missing",
            "nonsense",
            "skill:using-labby",
        ],
    )
    .await;
    assert_eq!(
        fixture.names(&["lab:admin"]).await,
        [
            "snippet-weekly-report",
            "skill-using-labby",
            "use-skill",
            "run-snippet",
            "use-file",
            "run-action"
        ]
    );
    // Someone who may only read runs nothing.
    let read_only = fixture.names(&["lab:read"]).await;
    assert!(
        !read_only.iter().any(|name| name.contains("snippet")),
        "{read_only:?}"
    );
    assert!(read_only.contains(&"skill-using-labby".to_owned()));
    // A user's own snippet is for administrators, so its pin is too.
    let member = fixture.names(&["lab"]).await;
    assert!(
        !member.contains(&"snippet-weekly-report".to_owned()),
        "{member:?}"
    );
    assert!(member.contains(&"run-snippet".to_owned()), "{member:?}");

    for prompt in fixture.menu(&["lab:admin"]).await {
        assert!(prompt.title.is_some(), "{}", prompt.name);
        assert!(prompt.description.is_some_and(|text| !text.is_empty()));
    }
}

#[tokio::test]
async fn a_loadout_without_skills_or_stash_offers_neither() {
    let mut scope = McpRouteScope::protected_subset("ops", ["alpha"], ["gateway"], true);
    let McpRouteScope::ProtectedSubset { expose_skills, .. } = &mut scope else {
        unreachable!("a protected subset");
    };
    *expose_skills = false;
    let fixture = Fixture::new(scope, true, &["skill:using-labby", "snippet:weekly-report"]).await;
    assert_eq!(fixture.names(&["lab:admin"]).await, ["run-action"]);
    for prompt in ["skill-using-labby", "use-skill", "run-snippet", "use-file"] {
        let error = fixture.get(prompt, json!({})).await.unwrap_err();
        assert_eq!(error.data.unwrap()["kind"], "not_found", "{prompt}");
    }
    assert_eq!(
        fixture.suggest("run-action", "service", "", &[]).await,
        ["gateway"]
    );
    assert_eq!(
        fixture.suggest("use-skill", "skill", "", &[]).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn a_project_connection_gets_none_of_labbys_own_prompts() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &["skill:using-labby"]).await;
    let mut context = fixture.context(OWNER, &["lab:admin"]);
    context
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .insert(crate::mcp::bound_access::ProjectAccessObservation::Unavailable);
    let listed = fixture
        .running
        .service()
        .list_prompts_impl(None, context)
        .await
        .unwrap();
    assert!(listed.prompts.is_empty(), "{:?}", listed.prompts);
}

#[tokio::test]
async fn skill_text_stays_closed_where_resources_are_off() {
    let mut scope = McpRouteScope::protected_subset("ops", ["alpha"], ["gateway"], false);
    let McpRouteScope::ProtectedSubset {
        expose_resources, ..
    } = &mut scope
    else {
        unreachable!("a protected subset");
    };
    *expose_resources = false;
    let fixture = Fixture::new(scope, true, &["skill:using-labby"]).await;
    assert_eq!(fixture.names(&["lab:admin"]).await, ["run-action"]);
    for prompt in ["skill-using-labby", "use-skill"] {
        let error = fixture
            .get(prompt, json!({ "skill": "using-labby" }))
            .await
            .unwrap_err();
        assert_eq!(error.data.unwrap()["kind"], "not_found", "{prompt}");
    }
}

#[tokio::test]
async fn another_labby_gets_none_of_labbys_own_prompts() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &["skill:using-labby"]).await;
    let mut context = fixture.context(OWNER, &["lab:admin"]);
    context.meta.0.0.insert(
        "ai.dinglebear.labby/linked".to_owned(),
        json!({ "via": ["another-labby"] }),
    );
    let listed = fixture
        .running
        .service()
        .list_prompts_impl(None, context)
        .await
        .unwrap();
    assert!(listed.prompts.is_empty(), "{:?}", listed.prompts);
}

#[tokio::test]
async fn prompts_name_the_tool_that_the_client_really_has() {
    let call = json!({ "service": "gateway", "action": "gateway.list" });
    let code_mode = Fixture::new(McpRouteScope::Root, true, &[]).await;
    let text = code_mode.get("run-action", call.clone()).await.unwrap();
    assert!(text.contains("`codemode` tool"), "{text}");
    assert!(text.contains("callTool(\"labby::gateway\""), "{text}");

    let direct = Fixture::new(McpRouteScope::Root, false, &[]).await;
    let text = direct.get("run-action", call).await.unwrap();
    assert!(text.contains("Labby's `gateway` tool"), "{text}");
    assert!(!text.contains("codemode"), "{text}");
}

#[tokio::test]
async fn run_action_checks_the_service_action_and_details() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &[]).await;
    let choices = fixture
        .get("run-action", json!({ "service": "gateway" }))
        .await
        .unwrap();
    assert!(choices.contains("`gateway.list`"), "{choices}");
    assert!(choices.contains("\"schema\""), "{choices}");

    for (arguments, param) in [
        (json!({ "service": "nope" }), "service"),
        (
            json!({ "service": "gateway", "action": "gateway.lists" }),
            "action",
        ),
        (
            json!({ "service": "gateway", "action": "gateway.list", "params": "[1]" }),
            "params",
        ),
    ] {
        let error = fixture.get("run-action", arguments).await.unwrap_err();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        let data = error.data.unwrap();
        assert_eq!(data["kind"], "invalid_param", "{data}");
        assert_eq!(data["param"], param);
    }
}

#[tokio::test]
async fn actions_are_suggested_for_the_chosen_service_only() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &[]).await;
    let chosen = [("service", "snippets")];
    let actions = fixture.suggest("run-action", "action", "", &chosen).await;
    assert!(actions.contains(&"snippets.list".to_owned()));
    assert!(
        actions.iter().all(|action| action.starts_with("snippets.")
            || action == "help"
            || action == "schema"),
        "{actions:?}"
    );
    assert_eq!(
        fixture
            .suggest("run-action", "action", "", &[("service", "nope")])
            .await,
        Vec::<String>::new()
    );
    // An app that does not say what was chosen still gets suggestions.
    let all = fixture
        .suggest("run-action", "action", "gateway.list", &[])
        .await;
    assert!(all.contains(&"gateway.list".to_owned()), "{all:?}");

    let reader = fixture
        .suggest_as(
            fixture.context(OWNER, &["lab:read"]),
            Reference::for_prompt("run-action"),
            "action",
            "stash.",
            &[("service", "stash")],
        )
        .await;
    assert!(reader.contains(&"stash.read_text".to_owned()), "{reader:?}");
    assert!(!reader.contains(&"stash.delete".to_owned()), "{reader:?}");

    // An administrator's actions are not offered to others.
    let member = fixture
        .suggest_as(
            fixture.context(OWNER, &["lab"]),
            Reference::for_prompt("run-action"),
            "action",
            "",
            &[("service", "snippets")],
        )
        .await;
    assert!(
        !member.contains(&"snippets.receipt".to_owned()),
        "{member:?}"
    );
    assert!(actions.contains(&"snippets.receipt".to_owned()));
}

#[tokio::test]
async fn a_skill_is_pasted_in_with_the_way_to_its_other_files() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &["skill:using-labby"]).await;
    for (prompt, arguments) in [
        (
            "use-skill",
            json!({ "skill": "using-labby", "task": "tidy my servers" }),
        ),
        ("skill-using-labby", json!({ "task": "tidy my servers" })),
        (
            "use-skill",
            json!({ "skill": "skill://labby/using-labby/SKILL.md", "task": "tidy my servers" }),
        ),
    ] {
        let text = fixture.get(prompt, arguments).await.unwrap();
        assert!(text.contains("tidy my servers"), "{text}");
        assert!(text.contains("<skill>\n---\nname: using-labby"), "{text}");
        assert!(text.contains("codemode.readSkill"), "{text}");
    }
    let choices = fixture
        .get("use-skill", json!({ "skill": null, "task": null }))
        .await
        .unwrap();
    assert!(!choices.contains("null"), "{choices}");
    assert!(
        choices.contains("`using-codemode` (skill://labby/using-codemode/SKILL.md)"),
        "{choices}"
    );
    let error = fixture
        .get("use-skill", json!({ "skill": "labby-using" }))
        .await
        .unwrap_err();
    assert!(error.message.contains("`using-labby`"), "{}", error.message);
    assert_eq!(
        fixture.suggest("use-skill", "skill", "using-l", &[]).await,
        ["using-labby"]
    );
}

#[tokio::test]
async fn a_snippet_takes_its_own_inputs_as_arguments() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &["snippet:weekly-report"]).await;
    let menu = fixture.menu(&["lab:admin"]).await;
    let arguments = menu[0].arguments.as_ref().unwrap();
    let required: Vec<_> = arguments
        .iter()
        .map(|argument| (argument.name.as_str(), argument.required))
        .collect();
    assert_eq!(required, [("week", Some(true)), ("draft", Some(false))]);

    let text = fixture
        .get(
            "snippet-weekly-report",
            json!({ "week": "12", "draft": "no" }),
        )
        .await
        .unwrap();
    assert!(text.contains("\"snippets.exec\""), "{text}");
    assert!(text.contains("\"week\": 12"), "{text}");
    assert!(text.contains("\"draft\": false"), "{text}");

    for (arguments, kind) in [
        (json!({}), "missing_param"),
        (json!({ "week": "soon" }), "invalid_param"),
    ] {
        let data = fixture
            .get("snippet-weekly-report", arguments)
            .await
            .unwrap_err()
            .data
            .unwrap();
        assert_eq!(data["kind"], kind);
        assert_eq!(data["param"], "week");
    }
    assert_eq!(
        fixture
            .suggest("snippet-weekly-report", "draft", "f", &[])
            .await,
        ["false"]
    );

    let general = fixture
        .get("run-snippet", json!({ "snippet": "weekly-report" }))
        .await
        .unwrap();
    assert!(general.contains("Still needed: `week`"), "{general}");
    let error = fixture
        .get(
            "run-snippet",
            json!({ "snippet": "weekly-report", "inputs": "{\"month\": 1}" }),
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("`month`"), "{}", error.message);
    let choices = fixture.get("run-snippet", json!({})).await.unwrap();
    assert!(
        choices
            .contains("`weekly-report`: Write the weekly report Inputs: draft, week (required)."),
        "{choices}"
    );
    assert_eq!(
        fixture
            .suggest("run-snippet", "snippet", "weekly", &[])
            .await,
        ["weekly-report"]
    );
}

#[tokio::test]
async fn stash_files_are_suggested_by_name_to_those_who_can_open_them() {
    let fixture = Fixture::new(McpRouteScope::Root, true, &[]).await;
    let report = fixture.save("reports", "january.md").await;
    fixture.save("", "notes.md").await;
    let first = fixture.save("old", "plan.md").await;
    fixture.save("new", "plan.md").await;

    assert_eq!(
        fixture.suggest("use-file", "file", "JAN", &[]).await,
        ["reports/january.md"]
    );
    assert_eq!(
        fixture.suggest("use-file", "file", "reports/", &[]).await,
        ["reports/january.md"]
    );
    assert_eq!(fixture.suggest("use-file", "file", "", &[]).await.len(), 4);

    let template = || Reference::for_resource("stash://me/files/{file_id}");
    let owner = || fixture.context(OWNER, &["lab:admin"]);
    for typed in ["january", &report[..12]] {
        let ids = fixture
            .suggest_as(owner(), template(), "file_id", typed, &[])
            .await;
        assert!(ids.contains(&report), "{typed}: {ids:?}");
    }

    // A file outside folders is its bare name, also when a folder has one too.
    let root = fixture.save("", "january.md").await;
    let text = fixture
        .get("use-file", json!({ "file": "january.md" }))
        .await
        .unwrap();
    assert!(text.contains(&root), "{text}");

    // Someone else's files stay out of both, and cannot be named.
    for (reference, argument) in [
        (Reference::for_prompt("use-file"), "file"),
        (template(), "file_id"),
    ] {
        let stranger = fixture.context("stranger", &["lab:admin"]);
        assert_eq!(
            fixture
                .suggest_as(stranger, reference, argument, "", &[])
                .await,
            Vec::<String>::new()
        );
    }

    let text = fixture
        .get(
            "use-file",
            json!({ "file": "reports/january.md", "task": "sum it up" }),
        )
        .await
        .unwrap();
    assert!(text.contains("sum it up"), "{text}");
    assert!(
        text.contains(&format!(
            "codemode.readResource(\"stash://me/files/{report}\")"
        )),
        "{text}"
    );
    let error = fixture
        .get("use-file", json!({ "file": "plan.md" }))
        .await
        .unwrap_err();
    assert!(error.message.contains("old/plan.md ["), "{}", error.message);
    let text = fixture
        .get(
            "use-file",
            json!({ "file": format!("old/plan.md [{first}]") }),
        )
        .await
        .unwrap();
    assert!(text.contains(&first), "{text}");
    let newest = fixture.get("use-file", json!({})).await.unwrap();
    assert!(newest.contains("`reports/january.md`"), "{newest}");
}
