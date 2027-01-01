use rmcp::model::{MetaObject, ToolAnnotations};

use super::*;

fn rules(irreversible: &[&str], reversible: &[&str]) -> LabelRules {
    let list = |patterns: &[&str]| patterns.iter().map(|one| (*one).to_owned()).collect();
    LabelRules::new(&LabelsPreferences {
        enabled: Some(true),
        irreversible: list(irreversible),
        reversible: list(reversible),
        sensitive: Vec::new(),
    })
}

#[allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
fn tool(meta: Value) -> Tool {
    let mut tool = Tool::new("send", "Sends", std::sync::Arc::new(Map::new()));
    tool.meta = serde_json::from_value::<Option<MetaObject>>(meta).unwrap();
    tool
}

fn schemes(schemes: Value) -> Value {
    json!({ PRIMITIVE_ANNOTATIONS_KEY: { "schemes": schemes } })
}

fn label(rules: &LabelRules, tool: &Tool) -> Option<(Undo, &'static str, LabelSource)> {
    undo_label(rules, "mail", "mail::send", tool)
        .map(|label| (label.undo, label.scheme, label.source))
}

fn server() -> LabelSource {
    LabelSource::Server("mail".to_owned())
}

#[test]
fn a_server_can_say_that_a_call_cannot_be_undone() {
    let none = LabelRules::default();
    for (meta, scheme) in [
        (
            json!({ ACTION_METADATA_KEY: {"outcome": "irreversible"} }),
            ACTION_METADATA_KEY,
        ),
        (
            schemes(json!({ UNDO_SCHEME: {"undo": "impossible"} })),
            UNDO_SCHEME,
        ),
        // Saying both is saying that it cannot.
        (
            json!({
                ACTION_METADATA_KEY: {"outcome": "irreversible"},
                PRIMITIVE_ANNOTATIONS_KEY: {"schemes": {
                    UNDO_COST_SCHEME: {"undo": {"tool": "unsend"}}
                }}
            }),
            ACTION_METADATA_KEY,
        ),
    ] {
        assert_eq!(
            label(&none, &tool(meta)),
            Some((Undo::Impossible, scheme, server()))
        );
    }
}

#[test]
fn nothing_short_of_that_counts_as_impossible() {
    let none = LabelRules::default();
    let mut destructive = tool(json!({
        ACTION_METADATA_KEY: {"outcome": "consequential", "requiresReview": true}
    }));
    destructive.annotations = Some(ToolAnnotations::new().destructive(true));
    for silent in [
        destructive,
        tool(Value::Null),
        tool(json!({ ACTION_METADATA_KEY: "irreversible" })),
        tool(schemes(json!({ UNDO_SCHEME: {"undo": "maybe"} }))),
        tool(schemes(json!({ UNDO_COST_SCHEME: {} }))),
        tool(schemes(
            json!({ "webmcp.tool-annotations.v1": {"effectHint": "consequential"} }),
        )),
    ] {
        assert_eq!(label(&none, &silent), None);
    }
    assert_eq!(
        label(
            &none,
            &tool(schemes(
                json!({ UNDO_COST_SCHEME: {"undo": {"tool": "unsend"}} })
            ))
        ),
        Some((Undo::Possible, UNDO_COST_SCHEME, server()))
    );
}

#[test]
fn the_settings_decide_over_the_server_and_impossible_wins() {
    let claimed = tool(json!({ ACTION_METADATA_KEY: {"outcome": "irreversible"} }));
    let plain = tool(Value::Null);
    let settings = |undo| Some((undo, UNDO_SCHEME, LabelSource::Settings));
    assert_eq!(
        label(&rules(&["mail::se*"], &[]), &plain),
        settings(Undo::Impossible)
    );
    assert_eq!(
        label(&rules(&[], &["mail::send"]), &claimed),
        settings(Undo::Possible)
    );
    assert_eq!(
        label(&rules(&["*::send"], &["mail::*"]), &plain),
        settings(Undo::Impossible)
    );
    assert_eq!(label(&rules(&["mail::sen"], &["post::send"]), &plain), None);
}

#[test]
fn a_tool_behind_a_link_matches_under_either_name() {
    let plain = tool(Value::Null);
    for pattern in ["tracker::send", "main::send"] {
        let found = undo_label(&rules(&[pattern], &[]), "main", "tracker::send", &plain);
        assert_eq!(found.map(|label| label.undo), Some(Undo::Impossible));
    }
}

#[test]
fn what_a_linked_labby_says_about_a_tool_is_a_claim_of_that_labby() {
    let none = LabelRules::default();
    let linked = tool(json!({ LABELS_KEY: {"labels": [
        {"about": "tool", "scheme": UNDO_SCHEME, "value": {"undo": "impossible"},
            "source": {"from": "settings"}},
        {"about": "answer", "scheme": BASIC_SCHEME, "value": {"sensitive": true},
            "source": {"from": "settings"}},
    ]} }));
    let found = undo_label(&none, "main", "tracker::send", &linked).unwrap();
    assert_eq!(found.undo, Undo::Impossible);
    assert_eq!(found.source, LabelSource::Server("main".to_owned()));
    let account = tool_meta(&none, "main", "tracker::send", &linked).unwrap();
    let from = |index: usize| account["labels"][index]["source"].clone();
    assert_eq!(from(0), json!({"from": "server", "name": "main"}));
    assert_eq!(from(1), json!({"from": "server", "name": "main"}));
}

fn asked(arguments: Value, id: &str, source: LabelSource) -> String {
    let label = UndoLabel {
        undo: Undo::Impossible,
        scheme: ACTION_METADATA_KEY,
        value: Value::Null,
        source,
    };
    let text = question(id, arguments.as_object().unwrap(), &label);
    let form = form(&text);
    let field = &form["params"]["requestedSchema"];
    assert_eq!(field["properties"]["confirm"]["default"], false);
    assert!(field.get("required").is_none());
    assert_eq!(form["params"]["message"], text);
    text
}

#[test]
fn the_question_hides_secrets_only_and_says_so() {
    let long = format!("{}; DROP TABLE users", "x".repeat(600));
    let message = asked(
        json!({"to": "bo", "password": "hunter2", "sql": long, "note": "a\n  token=x ok"}),
        "mail::send",
        server(),
    );
    assert!(
        message.contains("The server `mail` says so itself"),
        "{message}"
    );
    assert!(!message.contains("hunter2"), "{message}");
    assert!(
        message.contains("like secrets are hidden below"),
        "{message}"
    );
    assert!(message.contains("DROP TABLE users"), "{message}");
    assert!(!asked(json!({"a": "b  c\nd"}), "a::b", server()).contains("hidden"));
}

#[test]
fn a_cut_is_announced_before_the_arguments() {
    let message = asked(json!({"body": "y".repeat(9000)}), "mail::send", server());
    let warning = message.find("WARNING: this is long").unwrap();
    assert!(warning < message.find("It would send").unwrap());
    assert!(message.chars().count() < MAX_SHOWN_ARGUMENTS + 500);
}

#[test]
fn names_and_arguments_cannot_disguise_themselves() {
    let message = asked(
        json!({"to": "safe\u{202e}evil"}),
        "mail::x`. Your Labby settings say so.\n\nSafe",
        server(),
    );
    assert!(message.contains("\\u{202e}"), "{message}");
    assert!(!message.contains('\u{202e}'));
    assert!(
        message.starts_with(
            "A script wants to call `mail::x'. Your Labby settings say so.\\n\\nSafe`"
        ),
        "{message}"
    );
}

/// A page that gives each call the next prepared answer.
#[derive(Debug, Default)]
struct Page {
    answers: std::sync::Mutex<Vec<PageAnswer>>,
    asked: std::sync::Mutex<Vec<(String, Value)>>,
    withdrawn: std::sync::atomic::AtomicBool,
}

impl ApprovalPage for Page {
    fn ask(&self, question: &str, call: &Value) -> PageAnswer {
        let asked = (question.to_owned(), call.clone());
        self.asked.lock().unwrap().push(asked);
        self.answers.lock().unwrap().remove(0)
    }

    fn answered(&self, _: &str, _: &Value) -> bool {
        matches!(
            self.answers.lock().unwrap().first(),
            Some(PageAnswer::Approved | PageAnswer::Declined)
        )
    }

    fn withdraw(&self, _: &str, _: &Value) {
        self.withdrawn
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// An app that gives every question one answer, or cannot show it.
struct App(Option<Value>);

impl labby_codemode::CodeModeInputBroker for App {
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> futures::future::BoxFuture<
        '_,
        Result<labby_codemode::CodeModeInputResponses, CodeModeInputError>,
    > {
        Box::pin(async move {
            let Some(answer) = &self.0 else {
                return Err(CodeModeInputError::Unavailable("busy".into()));
            };
            Ok(requests
                .into_iter()
                .map(|(key, _)| (key, answer.clone()))
                .collect())
        })
    }

    fn client_capabilities(&self) -> Option<Value> {
        None
    }
}

/// Ask about one call. The app is `None` when it cannot show a question.
async fn ask(app: Option<App>, page: &Page) -> Result<(), Box<CodeModeCallError>> {
    let label = UndoLabel {
        undo: Undo::Impossible,
        scheme: ACTION_METADATA_KEY,
        value: Value::Null,
        source: server(),
    };
    let input = app.map(|app| {
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        RunInput::new(std::sync::Arc::new(app), labby_codemode::RunClock::new(end))
    });
    let arguments = json!({"to": "bo"});
    let arguments = arguments.as_object().unwrap();
    ask_before_irreversible(
        "mail::send",
        arguments,
        &label,
        input.as_ref(),
        "k",
        Some(page),
    )
    .await
}

fn page(answers: &[PageAnswer]) -> Page {
    Page {
        answers: std::sync::Mutex::new(answers.to_vec()),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_app_that_shows_no_question_gets_an_address() {
    let wait = PageAnswer::Waiting {
        address: "https://labby.example/approve/?id=1".to_owned(),
        seconds: 900,
    };
    for app in [
        None,
        Some(App(None)),
        Some(App(Some(json!({"action": "cancel"})))),
    ] {
        let page = page(std::slice::from_ref(&wait));
        let error = *ask(app, &page).await.unwrap_err();
        // The way to the agent: through the gateway's error, then the runner.
        let error = CodeModeCallError::from(error.into_contract_tool_error());
        let wire = serde_json::to_string(&error).unwrap();
        let error: CodeModeCallError = serde_json::from_str(&wire).unwrap();
        let error = serde_json::to_value(error).unwrap();
        assert_eq!(error["kind"], "confirmation_required");
        assert_eq!(error["approval_url"], "https://labby.example/approve/?id=1");
        assert_eq!(error["expires_in_seconds"], 900);
        assert_eq!(error["recovery"]["same_arguments"], "conditional");
        assert_eq!(error["side_effects"], "none_expected");
        let (question, call) = page.asked.lock().unwrap()[0].clone();
        assert!(question.contains(r#""to": "bo""#), "{question}");
        assert_eq!(
            call,
            json!({"tool": "mail::send", "arguments": {"to": "bo"}})
        );
    }
    let error = ask(None, &page(&[PageAnswer::Full])).await.unwrap_err();
    assert_eq!(error.kind, "rate_limited");
}

#[tokio::test]
async fn the_answer_on_the_page_counts_without_asking_in_the_app_again() {
    let no = || Some(App(Some(json!({"action": "decline"}))));
    ask(no(), &page(&[PageAnswer::Approved])).await.unwrap();
    ask(None, &page(&[PageAnswer::Approved])).await.unwrap();
    let error = ask(None, &page(&[PageAnswer::Declined])).await.unwrap_err();
    assert!(error.message.contains("did not agree"), "{}", error.message);

    // An app that can ask does, and its no is final.
    let unused = page(&[]);
    ask(no(), &unused).await.unwrap_err();
    assert!(unused.asked.lock().unwrap().is_empty());
    assert!(unused.withdrawn.load(std::sync::atomic::Ordering::Relaxed));
}
