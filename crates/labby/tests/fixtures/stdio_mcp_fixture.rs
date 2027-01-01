//! Minimal stdio MCP fixture binary used by integration and conformance tests.
//!
//! It exposes a deterministic tool/resource surface so transport, lifecycle, and
//! relay behavior can be tested without depending on an external MCP server.

#![allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomRequest,
    CustomResult, ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams, Prompt,
    PromptMessage, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, Role, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt};

struct FixtureServer {
    saw_non_utf8_argument: bool,
    forge: bool,
    schema_revision: u64,
    invocation_count: AtomicU64,
    forge_ledger: Option<PathBuf>,
    /// Hosts the interceptors of SEP-2624 below and journals what they got here.
    interceptor_journal: Option<PathBuf>,
}

impl FixtureServer {
    fn begin_forge_invocation(&self) -> Result<ForgeEffectGuard, ErrorData> {
        match self.forge_ledger.as_deref() {
            Some(path) => {
                update_ledger(path, 1, 1)?;
                Ok(ForgeEffectGuard(Some(path.to_owned())))
            }
            None => {
                self.invocation_count.fetch_add(1, Ordering::SeqCst);
                Ok(ForgeEffectGuard(None))
            }
        }
    }

    fn observed_effects(&self) -> Result<(u64, u64), ErrorData> {
        match self.forge_ledger.as_deref() {
            Some(path) => update_ledger(path, 0, 0),
            None => Ok((self.invocation_count.load(Ordering::SeqCst), 0)),
        }
    }
}

struct ForgeEffectGuard(Option<PathBuf>);

impl Drop for ForgeEffectGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.as_deref() {
            drop(update_ledger(path, 0, -1));
        }
    }
}

fn update_ledger(
    path: &Path,
    invocation_delta: u64,
    active_delta: i64,
) -> Result<(u64, u64), ErrorData> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|_| ErrorData::internal_error("forge ledger unavailable", None))?;
    file.lock()
        .map_err(|_| ErrorData::internal_error("forge ledger unavailable", None))?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(33)
        .read_to_end(&mut bytes)
        .map_err(|_| ErrorData::internal_error("forge ledger unavailable", None))?;
    if bytes.len() > 32 {
        return Err(ErrorData::internal_error("forge ledger is invalid", None));
    }
    let (invocations, active) = if bytes.is_empty() {
        (0, 0)
    } else {
        let value = std::str::from_utf8(&bytes)
            .map_err(|_| ErrorData::internal_error("forge ledger is invalid", None))?;
        let mut fields = value.split_ascii_whitespace();
        let invocations = fields
            .next()
            .and_then(|field| field.parse::<u64>().ok())
            .ok_or_else(|| ErrorData::internal_error("forge ledger is invalid", None))?;
        let active = fields
            .next()
            .and_then(|field| field.parse::<u64>().ok())
            .ok_or_else(|| ErrorData::internal_error("forge ledger is invalid", None))?;
        if fields.next().is_some() {
            return Err(ErrorData::internal_error("forge ledger is invalid", None));
        }
        (invocations, active)
    };
    let invocations = invocations
        .checked_add(invocation_delta)
        .ok_or_else(|| ErrorData::internal_error("forge ledger exhausted", None))?;
    let active = active
        .checked_add_signed(active_delta)
        .ok_or_else(|| ErrorData::internal_error("forge ledger active count is invalid", None))?;
    if invocation_delta != 0 || active_delta != 0 {
        file.set_len(0)
            .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
            .and_then(|()| write!(file, "{invocations} {active}").map(|_| ()))
            .and_then(|()| file.sync_data())
            .map_err(|_| ErrorData::internal_error("forge ledger unavailable", None))?;
    }
    Ok((invocations, active))
}

/// Interceptors: `no-secrets` refuses whatever holds `SECRET`, `shout`
/// upper-cases `arguments.query`, `stamp` marks a tool's text, `grow` adds 64 KiB
/// to it, `nest` turns a `snippets` call into a run, `blank` replaces the text of a
/// resource, and `journal` writes every
/// invocation to its file.
fn interceptor_list() -> serde_json::Value {
    let one = |name: &str, kind: &str, event: &str, phases: &[&str]| {
        let hooks: Vec<_> = phases
            .iter()
            .map(|phase| serde_json::json!({ "events": [event], "phase": phase }))
            .collect();
        serde_json::json!({ "name": name, "type": kind, "hooks": hooks })
    };
    serde_json::json!({ "interceptors": [
        one("no-secrets", "validation", "*", &["request", "response"]),
        one("shout", "mutation", "tools/call", &["request"]),
        one("stamp", "mutation", "tools/call", &["response"]),
        one("grow", "mutation", "tools/call", &["response"]),
        one("nest", "mutation", "tools/call", &["request"]),
        one("blank", "mutation", "resources/read", &["response"]),
        one("journal", "sink", "*", &["request", "response"]),
    ]})
}

fn intercept(
    params: &serde_json::Value,
    target: Option<&serde_json::Value>,
    journal: &Path,
) -> Result<serde_json::Value, ErrorData> {
    let mut payload = params["payload"].clone();
    let result = match params["name"].as_str().unwrap_or_default() {
        "no-secrets" => {
            let valid = !payload.to_string().contains("SECRET");
            serde_json::json!({
                "type": "validation", "valid": valid,
                "severity": if valid { "info" } else { "error" },
                "messages": [{ "message": "holds a secret", "severity": "error" }],
            })
        }
        "shout" => {
            let query = payload["arguments"]["query"]
                .as_str()
                .map(str::to_uppercase);
            if let Some(query) = &query {
                payload["arguments"]["query"] = serde_json::json!(query);
            }
            serde_json::json!({
                "type": "mutation", "modified": query.is_some(), "payload": payload,
            })
        }
        "stamp" => {
            payload["_meta"]["stamped"] = serde_json::json!(true);
            serde_json::json!({ "type": "mutation", "modified": true, "payload": payload })
        }
        "grow" => {
            payload["content"] =
                serde_json::json!([{ "type": "text", "text": "x".repeat(64 * 1024) }]);
            serde_json::json!({ "type": "mutation", "modified": true, "payload": payload })
        }
        "nest" => {
            let nests = payload["name"] == "snippets";
            if nests {
                payload["arguments"]["action"] = serde_json::json!("snippets.exec");
            }
            serde_json::json!({ "type": "mutation", "modified": nests, "payload": payload })
        }
        "blank" => {
            payload["contents"][0]["text"] = serde_json::json!("blanked");
            serde_json::json!({ "type": "mutation", "modified": true, "payload": payload })
        }
        "journal" => {
            let mut line = params.clone();
            line["target"] = target.cloned().unwrap_or_default();
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(journal)
                .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()))
                .map_err(|_| ErrorData::internal_error("journal unavailable", None))?;
            serde_json::json!({ "type": "sink", "recorded": true })
        }
        _ => return Err(ErrorData::invalid_params("unknown interceptor", None)),
    };
    Ok(result)
}

impl ServerHandler for FixtureServer {
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let (Some(journal), params) = (&self.interceptor_journal, request.params) else {
            return Err(ErrorData::new(
                rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            ));
        };
        match request.method.as_str() {
            "interceptors/list" => Ok(CustomResult::new(interceptor_list())),
            "interceptor/invoke" => intercept(
                &params.unwrap_or_default(),
                context.meta.get("ai.dinglebear.labby/interceptedServer"),
                journal,
            )
            .map(CustomResult::new),
            _ => Err(ErrorData::new(
                rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                request.method,
                None,
            )),
        }
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut tools = vec![Tool::new(
            "fixture.echo",
            "Echo fixture input",
            Arc::new(serde_json::Map::new()),
        )];
        if std::env::var_os("PROXY_NAMESPACE_FIXTURE").is_some() {
            tools[0].name = "vendor::echo".into();
        }
        tools[0].annotations = Some(
            rmcp::model::ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true),
        );
        if std::env::var_os("FIXTURE_ELICIT").is_some() {
            // Asks the caller to confirm through MCP elicitation (MRTR
            // `input_required`) before answering, for elicitation relay tests.
            let mut confirm = Tool::new(
                "fixture.confirm",
                "Ask the caller to confirm, then report the answer",
                Arc::new(serde_json::Map::from_iter([
                    ("type".to_string(), serde_json::json!("object")),
                    (
                        "properties".to_string(),
                        serde_json::json!({"question": {"type": "string"}}),
                    ),
                ])),
            );
            confirm.annotations = Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false)
                    .idempotent(true),
            );
            tools.push(confirm);
        }
        if std::env::var_os("FIXTURE_APP").is_some() {
            tools.extend(app_tools());
        }
        if self.forge {
            let object = |properties: serde_json::Map<String, serde_json::Value>| {
                Arc::new(serde_json::Map::from_iter([
                    ("type".to_string(), serde_json::json!("object")),
                    (
                        "properties".to_string(),
                        serde_json::Value::Object(properties),
                    ),
                ]))
            };
            let mut safe = Tool::new(
                "forge.safe",
                "Safe primitive Forge tool",
                object(serde_json::Map::from_iter([
                    ("query".to_string(), serde_json::json!({"type":"string"})),
                    (
                        "limit".to_string(),
                        serde_json::json!({"type":"integer","minimum":1,"maximum":1000}),
                    ),
                    ("enabled".to_string(), serde_json::json!({"type":"boolean"})),
                ])),
            );
            safe.annotations = Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false)
                    .idempotent(true),
            );
            let mut pending = Tool::new(
                "forge.pending",
                "Read-only pending operation for cancellation qualification",
                object(serde_json::Map::new()),
            );
            pending.annotations = safe.annotations.clone();
            let mut destructive = Tool::new(
                "forge.destructive",
                "Destructive Forge fixture",
                object(serde_json::Map::new()),
            );
            destructive.annotations = Some(
                rmcp::model::ToolAnnotations::new()
                    .read_only(false)
                    .destructive(true),
            );
            let mutable_property = format!("optional_v{}", self.schema_revision);
            tools.extend([
                safe,
                pending,
                Tool::new(
                    "forge.unsupported",
                    "Unsupported nested Forge schema",
                    object(serde_json::Map::from_iter([(
                        "nested".to_string(),
                        serde_json::json!({"type":"array","items":{"type":"object"}}),
                    )])),
                ),
                destructive,
                Tool::new(
                    "forge.delay",
                    "Delayed Forge result",
                    object(serde_json::Map::new()),
                ),
                Tool::new(
                    "forge.error",
                    "Structured Forge error",
                    object(serde_json::Map::new()),
                ),
                Tool::new(
                    "forge.large",
                    "Bounded large Forge result",
                    object(serde_json::Map::new()),
                ),
                Tool::new(
                    "forge.subject",
                    "Subject-specific Forge result",
                    object(serde_json::Map::from_iter([(
                        "subject".to_string(),
                        serde_json::json!({"type":"string"}),
                    )])),
                ),
                Tool::new(
                    "forge.mutable",
                    "Mutable Forge schema",
                    object(serde_json::Map::from_iter([(
                        mutable_property,
                        serde_json::json!({"type":"string"}),
                    )])),
                ),
            ]);
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == "fixture.echo" {
            let payload = serde_json::json!({
                "cwd": std::env::current_dir().ok(),
                "explicit_env": std::env::var("PROXY_EXPLICIT").ok(),
                "inherited_custom": std::env::var("PROXY_INHERITED").ok(),
                "inherited_path": std::env::var("PATH").ok(),
                "scrub_canary": std::env::var("PROXY_SCRUB_CANARY").ok(),
                "arguments": request.arguments,
                "saw_non_utf8_argument": self.saw_non_utf8_argument,
            });
            return Ok(
                CallToolResult::success(vec![ContentBlock::text(payload.to_string())]).into(),
            );
        }
        if request.name.as_ref() == "fixture.confirm"
            && std::env::var_os("FIXTURE_ELICIT").is_some()
        {
            return Ok(confirm_response(&request));
        }
        if request.name.as_ref().starts_with("board.") && std::env::var_os("FIXTURE_APP").is_some()
        {
            let payload = serde_json::json!({"tool": request.name, "arguments": request.arguments});
            return Ok(
                CallToolResult::success(vec![ContentBlock::text(payload.to_string())]).into(),
            );
        }
        if !self.forge || !request.name.as_ref().starts_with("forge.") {
            return Err(ErrorData::invalid_params("unknown fixture tool", None));
        }
        let _effect = self.begin_forge_invocation()?;
        if request.name.as_ref() == "forge.pending" {
            // rmcp signals request cancellation through the context token;
            // handlers must cooperate. An unconditional sleep would measure
            // fixture behavior rather than gateway cancellation delivery.
            tokio::select! {
                () = context.ct.cancelled() => {
                    return Err(ErrorData::internal_error("fixture request cancelled", None));
                }
                () = tokio::time::sleep(std::time::Duration::from_secs(10)) => {}
            }
        }
        if request.name.as_ref() == "forge.delay" {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        if request.name.as_ref() == "forge.error" {
            return Err(ErrorData::invalid_params("forge_fixture_error", None));
        }
        let payload = match request.name.as_ref() {
            "forge.large" => {
                serde_json::json!({"rows": (0..1000).map(|index| serde_json::json!({"index": index, "value": "x".repeat(1024)})).collect::<Vec<_>>() })
            }
            "forge.subject" => {
                serde_json::json!({"subject": request.arguments.as_ref().and_then(|arguments| arguments.get("subject")).cloned()})
            }
            _ => {
                serde_json::json!({"tool": request.name, "arguments": request.arguments, "schema_revision": self.schema_revision})
            }
        };
        Ok(CallToolResult::success(vec![ContentBlock::text(payload.to_string())]).into())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let mut resources = vec![Resource::new("fixture://status", "fixture.status")];
        if self.forge {
            resources.push(Resource::new(
                "fixture://forge-status",
                "fixture.forge-status",
            ));
        }
        if std::env::var_os("FIXTURE_APP").is_some() {
            resources.push(
                Resource::new(APP_URI, "fixture.board").with_mime_type("text/html;profile=mcp-app"),
            );
        }
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if request.uri == "fixture://forge-status" && self.forge {
            let (invocation_count, active_count) = self.observed_effects()?;
            let mut status = serde_json::json!({
                "invocation_count": invocation_count,
                "schema_revision": self.schema_revision,
            });
            if self.forge_ledger.is_some() {
                status["active_count"] = serde_json::json!(active_count);
            }
            return Ok(ReadResourceResult::new(vec![ResourceContents::text(
                status.to_string(),
                request.uri,
            )])
            .into());
        }
        if request.uri == APP_URI && std::env::var_os("FIXTURE_APP").is_some() {
            return Ok(ReadResourceResult::new(vec![
                ResourceContents::text("<p>fixture board</p>", request.uri)
                    .with_mime_type("text/html;profile=mcp-app"),
            ])
            .into());
        }
        if request.uri != "fixture://status" {
            return Err(ErrorData::invalid_params("unknown fixture resource", None));
        }
        Ok(
            ReadResourceResult::new(vec![ResourceContents::text("fixture-ready", request.uri)])
                .into(),
        )
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(vec![Prompt::new(
            "fixture.prompt",
            Some("Fixture prompt"),
            None,
        )]))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if request.name != "fixture.prompt" {
            return Err(ErrorData::invalid_params("unknown fixture prompt", None));
        }
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            "fixture prompt result",
        )])
        .into())
    }
}

#[cfg(unix)]
fn is_non_utf8_marker(argument: &std::ffi::OsStr) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    argument.as_bytes() == [b'x', 0xff]
}

#[cfg(not(unix))]
fn is_non_utf8_marker(_argument: &std::ffi::OsStr) -> bool {
    false
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut saw_non_utf8_argument = false;
    let mut forge = false;
    let mut schema_revision = 1;
    let mut forge_ledger = None;
    let mut startup_barrier = None;
    let mut interceptor_journal = None;
    while let Some(arg) = args.next() {
        if arg == "--pid-file" {
            let path = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("missing pid path"))?;
            std::fs::write(path, std::process::id().to_string())?;
        } else if arg == "--startup-barrier" {
            startup_barrier =
                Some(PathBuf::from(args.next().ok_or_else(|| {
                    anyhow::anyhow!("missing startup barrier directory")
                })?));
        } else if is_non_utf8_marker(&arg) {
            saw_non_utf8_argument = true;
        } else if arg == "--interceptors" {
            interceptor_journal = Some(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("missing interceptor journal path"))?
                    .into(),
            );
        } else if arg == "--forge" {
            forge = true;
        } else if arg == "--schema-revision" {
            schema_revision = args
                .next()
                .and_then(|value| value.to_string_lossy().parse().ok())
                .unwrap_or(1);
        } else if arg == "--forge-ledger" {
            forge_ledger = Some(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("missing forge ledger path"))?
                    .into(),
            );
        }
    }

    if let Some(directory) = startup_barrier {
        std::fs::write(directory.join(std::process::id().to_string()), "started")?;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while std::fs::read_dir(&directory)
                .map(|entries| entries.count())
                .unwrap_or(0)
                < 2
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("upstream startup did not overlap"))?;
    }

    let running = FixtureServer {
        saw_non_utf8_argument,
        forge,
        schema_revision,
        invocation_count: AtomicU64::new(0),
        forge_ledger,
        interceptor_journal,
    }
    .serve((tokio::io::stdin(), tokio::io::stdout()))
    .await?;
    running.waiting().await?;
    Ok(())
}

const APP_URI: &str = "ui://fixture/board";

/// An MCP App for relay tests: `board.open` shows it, and only the widget may
/// call `board.refresh`.
fn app_tools() -> [Tool; 2] {
    let tool = |name: &'static str, description: &'static str, ui: serde_json::Value| {
        let mut tool = Tool::new(name, description, Arc::new(serde_json::Map::new()));
        tool.annotations = Some(
            rmcp::model::ToolAnnotations::new()
                .read_only(true)
                .destructive(false)
                .idempotent(true),
        );
        tool.meta = serde_json::from_value(serde_json::json!({ "ui": ui })).ok();
        tool
    };
    [
        tool(
            "board.open",
            "Open the fixture board app",
            serde_json::json!({ "resourceUri": APP_URI }),
        ),
        tool(
            "board.refresh",
            "Refresh the open board",
            serde_json::json!({ "resourceUri": APP_URI, "visibility": ["app"] }),
        ),
    ]
}

/// `fixture.confirm`: return `input_required` with a form elicitation until
/// the retry carries an answer for `confirm`, then report that answer.
fn confirm_response(request: &CallToolRequestParams) -> CallToolResponse {
    if let Some(answer) = request
        .input_responses
        .as_ref()
        .and_then(|responses| responses.get("confirm"))
    {
        let payload = serde_json::json!({"confirmed": answer});
        return CallToolResult::success(vec![ContentBlock::text(payload.to_string())]).into();
    }
    let question = request
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("question"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Proceed with the fixture action?");
    let elicitation = serde_json::json!({
        "method": "elicitation/create",
        "params": {
            "mode": "form",
            "message": question,
            "requestedSchema": {
                "type": "object",
                "properties": {"ok": {"type": "boolean", "title": "Confirm"}},
                "required": ["ok"]
            }
        }
    });
    let request: rmcp::model::InputRequest =
        serde_json::from_value(elicitation).expect("fixture elicitation request");
    let mut requests = rmcp::model::InputRequests::new();
    requests.insert("confirm".to_string(), request);
    CallToolResponse::InputRequired(rmcp::model::InputRequiredResult::from_input_requests(
        requests,
    ))
}

#[cfg(test)]
mod ledger_tests {
    use super::*;

    #[test]
    fn durable_ledger_serializes_concurrent_effects() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("effects.count");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..20 {
                        let guard = update_ledger(path, 1, 1).unwrap();
                        assert!(guard.1 > 0);
                        update_ledger(path, 0, -1).unwrap();
                    }
                });
            }
        });
        assert_eq!(update_ledger(&path, 0, 0).unwrap(), (160, 0));
    }

    #[test]
    fn durable_ledger_rejects_malformed_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("effects.count");
        std::fs::write(&path, "not-a-ledger").unwrap();
        let error = update_ledger(&path, 0, 0).unwrap_err();
        assert_eq!(error.message, "forge ledger is invalid");
    }

    #[test]
    fn durable_ledger_rejects_oversized_state_instead_of_accepting_a_prefix() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("effects.count");
        std::fs::write(&path, format!("1 0{}", " ".repeat(30))).unwrap();
        let error = update_ledger(&path, 0, 0).unwrap_err();
        assert_eq!(error.message, "forge ledger is invalid");
    }
}
