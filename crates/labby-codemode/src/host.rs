//! `CodeModeHost`: the tool-source-neutral seam between the Code Mode kernel and
//! whatever provides its tools (an MCP proxy pool, a REST client, an in-memory
//! stub — the kernel can't tell).
//!
//! The trait vocabulary is deliberately neutral. A tool is an opaque string
//! `id` (`<namespace>::<tool>`) plus JSON params; a tool descriptor is the
//! neutral [`CatalogDescriptor`]; the visibility filter is the neutral
//! [`ToolScope`]. Each host converts its own tool representation into a
//! `CatalogDescriptor` inside its `CodeModeHost` impl, so the kernel never learns
//! what backs the namespace.

use std::sync::Arc;

use labby_primitives::trace::TraceContext;
use serde_json::Value;

use crate::CodeModeCallError;
use crate::error::ToolError;
use crate::mcp_helpers::{CompletionQuery, EventPoll};
use crate::pool::RunnerPool;
use crate::types::{CatalogDescriptor, CodeModeCaller, CodeModeSurface, ToolScope, UiLink};
use labby_runtime::CodeModeConfig;

/// Bounded search hits and the configured sources that could not be searched.
#[derive(Debug, Default, Clone)]
pub struct ArtifactSearchResult {
    pub entries: Vec<CatalogDescriptor>,
    pub incomplete_sources: Vec<String>,
}

/// Static sources derived from an immutable, fully visible catalog. Withheld
/// summaries, ranking weights, and host-provided capabilities remain per-run.
#[derive(Debug)]
pub struct CatalogProxySources {
    pub(crate) discovery_json: String,
    pub(crate) namespaces: String,
}

/// Optional memoized sources owned by the host's existing catalog revision.
pub type CatalogProxyCache = tokio::sync::OnceCell<CatalogProxySources>;

/// A rendered Code Mode discovery catalog: the descriptors the sandbox's
/// `search`/`describe`/proxy read, plus their pre-serialized JSON form.
///
/// Hosts may serve this from a render cache keyed on a cheap fingerprint of
/// their tool set; the kernel does not require caching and treats this purely
/// as a projection.
///
/// `entries`/`catalog_json` are `Arc`-wrapped so the execution can retain the
/// exact discovery render cheaply. `codemode.describe()` resolves `.dts` from
/// that run-scoped snapshot rather than re-listing the live catalog, so a host
/// cache hit and the broker's retained snapshot are both refcount bumps instead
/// of full catalog clones.
#[derive(Debug, Clone)]
pub struct ToolsRender {
    /// Fingerprint of the live tool set this render was built from (sorted
    /// tool ids + snippet directory state). Hosts key auxiliary per-catalog
    /// caches (e.g. embedding vectors) off this without recomputing it
    /// themselves.
    pub fingerprint: String,
    /// Identity of the semantic ranking corpus (`id` + `description` only).
    /// Safety/schema-only render changes can therefore refresh discovery
    /// without needlessly re-embedding unchanged ranking text.
    pub embedding_fingerprint: String,
    /// The descriptors (tools + snippets) visible to this execution. A boxed
    /// slice, not a `Vec`: nothing ever mutates this in place (the only way
    /// to do so behind an `Arc` is `Arc::get_mut`/`Arc::make_mut`, and no
    /// caller does), so there is no reason to carry `Vec`'s spare-capacity
    /// bookkeeping — this mirrors `catalog_json: Arc<str>` below.
    pub entries: Arc<[CatalogDescriptor]>,
    /// `serde_json::to_string(&entries)` — the `const tools = ...` payload.
    pub catalog_json: Arc<str>,
    /// Serialized catalog size in bytes (for tracing).
    pub serialized_size: usize,
    /// Upstreams whose tools matched this execution's namespace/tool scope
    /// but were withheld by its access mode. Discovery reports these so an
    /// agent learns why a namespace is missing instead of seeing a silently
    /// empty result. Never part of the cached catalog: it depends on the
    /// per-execution scope.
    pub withheld: Arc<[WithheldTools]>,
}

/// Tools from one upstream withheld from a read-only Code Mode catalog
/// because the upstream does not annotate them `readOnlyHint: true`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WithheldTools {
    namespace: String,
    tool_count: usize,
}

impl WithheldTools {
    /// Summary for one upstream; `None` when nothing was withheld, so every
    /// value reports at least one tool.
    #[must_use]
    pub fn new(namespace: impl Into<String>, tool_count: usize) -> Option<Self> {
        (tool_count > 0).then(|| Self {
            namespace: namespace.into(),
            tool_count,
        })
    }

    /// Configured upstream name (the `callTool` namespace).
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Number of tools withheld from this upstream (at least one).
    #[must_use]
    pub fn tool_count(&self) -> usize {
        self.tool_count
    }
}

impl ToolsRender {
    /// An empty render — the shared shape every "no catalog available"
    /// fallback (a host with nothing configured, a fail-open degrade on a
    /// host error) should construct, rather than each call site duplicating
    /// the same field literal and risking drift between them.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            fingerprint: String::new(),
            embedding_fingerprint: String::new(),
            entries: Arc::from([]),
            catalog_json: Arc::from("[]"),
            serialized_size: 2,
            withheld: Arc::from([]),
        }
    }
}

/// A snippet resolved by the host: its canonical name plus the JS source and
/// the merged input the runner should execute it with.
#[derive(Debug, Clone)]
pub struct ResolvedSnippet {
    /// Canonical snippet name.
    pub name: String,
    /// JavaScript source executed by the runner.
    pub code: String,
    /// Validated and default-merged snippet input.
    pub input: Value,
}

/// The result of one host-brokered tool call: the unwrapped JSON value plus an
/// optional captured MCP Apps (mcp-ui) widget link (last-wins across the run).
#[derive(Debug, Clone)]
pub struct ToolCallOutcome {
    /// Original successful MCP envelope, before convenient-value unwrapping.
    /// Absent for host-native operations that do not return MCP results.
    pub full_result: Option<Value>,
    /// Unwrapped JSON value returned by the host tool.
    pub value: Value,
    /// Optional MCP App link captured from the tool result.
    pub ui: Option<UiLink>,
}

/// Per-call execution context threaded from the runner drive layer into
/// [`CodeModeHost`] hooks. Carries the protocol `seq` for this call, the
/// durable-run `execution_id` (None on the write-free/standalone path), and,
/// for a `codemode.step` boundary, the parent-derived `step_ordinal` (a
/// monotonic count of step_begin events — the journal key ordinate, distinct
/// from `seq`).
#[derive(Debug, Clone)]
pub struct ExecCtx {
    /// Runner protocol sequence number for this call.
    pub seq: u64,
    /// Durable execution identifier when journaling is active.
    pub execution_id: Option<Arc<str>>,
    /// Monotonic host-brokered call ordinal, aligned with `response.calls[]`.
    pub call_ordinal: Option<u64>,
    /// Request-owned trace context inherited from the outer MCP call.
    pub trace_context: Option<Arc<TraceContext>>,
    /// Monotonic durable-step ordinal for a `codemode.step` boundary.
    pub step_ordinal: Option<u64>,
    /// Forwards an upstream's `input_required` requests to a person, pausing
    /// the run's budget while waiting. `None` when the surface installed no
    /// broker: the host then reports the input request as unsupported.
    pub input: Option<crate::input::RunInput>,
    /// The client's A2UI settings, for the server that this call reaches.
    pub a2ui_client: Option<Value>,
    /// Where the host passes on the server's own progress for this call.
    pub progress: Option<crate::progress::CallProgress>,
    /// The run's artifacts, for files-extension file arguments and saved
    /// downloads. `None` outside a runner-driven call.
    pub artifacts: Option<crate::file_handles::RunArtifacts>,
    /// Where the host notes the labels of tools this run calls and of answers
    /// it reads.
    pub labels: crate::labels::RunLabels,
}

impl ExecCtx {
    /// The write-free context used when no durable run is active.
    #[must_use]
    pub fn none() -> Self {
        Self {
            seq: 0,
            execution_id: None,
            call_ordinal: None,
            trace_context: None,
            step_ordinal: None,
            input: None,
            a2ui_client: None,
            progress: None,
            artifacts: None,
            labels: crate::labels::RunLabels::default(),
        }
    }
}

/// The host decision for one `codemode.step(name, fn)` boundary, returned by
/// [`CodeModeHost::decide_step`] BEFORE the sandbox runs `fn`.
///
/// The current Labby host always returns `Execute`; `Replay` and `Error` remain
/// reserved protocol seams for future caller-initiated replay work. They are
/// not a public pause, confirmation, or resume mechanism.
#[derive(Debug, Clone)]
pub enum StepDecision {
    /// Reserved for future replay support: return `value`, do NOT run `fn`.
    Replay(Value),
    /// Run `fn` for real, then call [`CodeModeHost::record_step`].
    Execute,
    /// Reject the step in the sandbox with this `(kind, message)` (mirrors a
    /// rejected `callTool`). Reserved for future replay divergence handling.
    Error {
        /// Stable machine-readable rejection kind.
        kind: String,
        /// Human-readable rejection message.
        message: String,
    },
    /// Reject the call with this complete error.
    Refuse(Box<CodeModeCallError>),
}

/// Whether a [`CodeModeHost::resource_operation`] changes the resource.
#[must_use]
pub fn changes_resource(operation: &str) -> bool {
    matches!(operation, "write_resource" | "delete_resource")
}

/// Injects the tool source into the Code Mode kernel.
///
/// Implementations live entirely outside this crate. Methods take the neutral
/// [`ToolScope`] / [`CodeModeCaller`] / [`CodeModeSurface`]; how those map onto
/// a concrete credential or connection model is the host's business.
pub trait CodeModeHost: Send + Sync {
    /// Project the host's tool source into the in-sandbox discovery catalog the
    /// `tools` proxy + in-sandbox `search`/`describe` read. Pure projection; no
    /// transport implied.
    fn list_tools(
        &self,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        include_snippets: bool,
        use_cache: bool,
    ) -> impl Future<Output = Result<ToolsRender, ToolError>> + Send;

    /// Route a `callTool(id, params)` to the host's tool source and return the
    /// unwrapped result (plus any captured widget link). The kernel has already
    /// checked the id against `scope`.
    ///
    /// `ctx` carries the protocol `seq` for this call.
    fn call_tool(
        &self,
        id: &str,
        params: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
        ctx: ExecCtx,
    ) -> impl Future<Output = Result<ToolCallOutcome, CodeModeCallError>> + Send;

    /// Keep a copy of an artifact that the run just saved in the caller's
    /// Stash, and answer with what the script is told of it. `None` means that
    /// there is no place for it, which is fine where the script did not ask.
    fn keep_artifact(
        &self,
        keep: crate::ArtifactToKeep,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _artifacts: crate::file_handles::RunArtifacts,
    ) -> impl Future<Output = Result<Option<Value>, ToolError>> + Send {
        async move {
            if keep.choice == crate::StashChoice::Unsaid {
                return Ok(None);
            }
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "this run has no Stash to keep the artifact in".to_string(),
            })
        }
    }

    /// List resources for one upstream, returning read-ready URIs under the
    /// same caller and namespace restrictions as resource reads.
    fn list_resources(
        &self,
        _upstream: String,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode resource discovery is not available".to_string(),
            })
        }
    }

    /// Read a resource through the host's resource source. The URI is passed
    /// unchanged so the host can apply its own routing and authorization
    /// rules. The returned value is the serialized MCP `ReadResourceResult`.
    ///
    /// Hosts that do not expose resources reject the call by default.
    /// The host calls `seen` with the answer as its server sent it, before an
    /// interceptor can change or withhold it.
    fn read_resource(
        &self,
        _uri: String,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _seen: &(dyn Fn(&Value) + Sync),
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode resource reads are not available".to_string(),
            })
        }
    }

    /// The connected server that answers for PROMPT, when that is not the one
    /// its id starts with.
    fn prompt_server(
        &self,
        _prompt: &str,
        _caller: &CodeModeCaller,
        _scope: &ToolScope,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }

    /// Look up, list, search, write or delete a resource. `operation` is one of
    /// `stat_resource`, `list_directory`, `search_resources`, `write_resource`
    /// and `delete_resource`; `params` holds the `uri` and what the operation
    /// needs. Hosts that serve none reject the call by default.
    fn resource_operation(
        &self,
        _operation: &str,
        _params: Value,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _ctx: ExecCtx,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "operations on resources are not available".to_string(),
            })
        }
    }

    /// List one upstream's resource templates as `{ resourceTemplates }`, with
    /// each `uriTemplate` in the form that [`Self::read_resource`] takes once
    /// it is filled in. Same restrictions as [`Self::list_resources`].
    fn list_resource_templates(
        &self,
        _upstream: String,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode resource templates are not available".to_string(),
            })
        }
    }

    /// Ask for suggested values for one template variable or prompt argument.
    /// The returned value is the serialized MCP `CompleteResult`.
    fn complete(
        &self,
        _query: CompletionQuery,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode completion is not available".to_string(),
            })
        }
    }

    /// List the events the caller may read as `{ events }`: one upstream's, or
    /// all of them.
    fn list_events(
        &self,
        _upstream: Option<String>,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode events are not available".to_string(),
            })
        }
    }

    /// Read one event's occurrences, waiting for the first if asked to. The
    /// returned value has the fields of an MCP `events/poll` result.
    fn poll_events(
        &self,
        _poll: EventPoll,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode events are not available".to_string(),
            })
        }
    }

    /// Resolve one caller-visible MCP Prompt through the host's existing
    /// exposure and OAuth routing policy. `prompt` accepts the stable catalog
    /// id (`prompt::<upstream>::<name>`) or the gateway's
    /// `<upstream>/<name>` spelling.
    /// The host calls `seen` with the answer as its server sent it, before an
    /// interceptor can change or withhold it.
    fn get_prompt(
        &self,
        _prompt: String,
        _arguments: Value,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _seen: &(dyn Fn(&Value) + Sync),
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Prompt retrieval is not available".to_string(),
            })
        }
    }

    /// Send METHOD, which belongs to an MCP extension the host does not
    /// implement itself, to UPSTREAM with the caller's own sign-in. The host
    /// must require execution authority, apply the scope, and refuse every
    /// method of the core protocol and of extensions it implements.
    fn extension_request(
        &self,
        _upstream: String,
        _method: String,
        _params: Value,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _ctx: ExecCtx,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode extension requests are not available".to_string(),
            })
        }
    }

    /// List caller-visible Agent Skills through the product host's canonical
    /// Skills registry. The returned value is a compact metadata envelope.
    fn list_skills(
        &self,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Skill discovery is not available".to_string(),
            })
        }
    }

    /// Resolve one caller-visible Skill entry by published URI.
    fn get_skill(
        &self,
        _uri: String,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Skill lookup is not available".to_string(),
            })
        }
    }

    /// Read one manifest-bound verified file from a caller-visible Skill.
    fn read_skill(
        &self,
        _uri: String,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<Value, ToolError>> + Send {
        async {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "Code Mode Skill reads are not available".to_string(),
            })
        }
    }

    /// Decide whether to execute a `codemode.step(name, fn)` boundary at
    /// `(execution_id, seq)`, BEFORE the sandbox runs `fn`. The step consumes a
    /// `seq` from the same monotonic spine as `call_tool`.
    ///
    /// The default impl always returns [`StepDecision::Execute`], so `fn` runs
    /// normally. The current gateway host does not override this hook.
    fn decide_step(&self, ctx: ExecCtx, name: &str) -> impl Future<Output = StepDecision> + Send {
        let _ = (&ctx, name);
        async { StepDecision::Execute }
    }

    /// Record the value a step's `fn` produced after it executed. The current
    /// gateway host buffers a bounded, redacted audit record; it does not read
    /// that record to resume or replay a run. `name` + `ctx.step_ordinal` +
    /// `ctx.execution_id` form the journal identity.
    ///
    /// The default impl is a no-op `Ok(())`.
    fn record_step(
        &self,
        ctx: ExecCtx,
        name: &str,
        value: &Value,
    ) -> impl Future<Output = Result<(), ToolError>> + Send {
        let _ = (&ctx, name, value);
        async { Ok(()) }
    }

    /// Decide replay-vs-execute for a runner-reserved LOCAL provider call
    /// (`state::*` / `git::*`) at `(execution_id, seq)`, journaling it as an
    /// **ephemeral** durable entry.
    ///
    /// Local providers dispatch inside the runner crate (not via `call_tool`),
    /// so this hook is where a future durable-journaling host would keep them
    /// aligned with the `seq` spine and divergence-check their tool_id/args.
    ///
    /// `id` is the reserved `<namespace>::<method>` id; `params` are the call
    /// args (the divergence key). The default impl returns [`StepDecision::Execute`]
    /// so local calls dispatch unchanged. The gateway overrides it to ask the
    /// person before a call its settings mark as impossible to undo.
    fn decide_local(
        &self,
        ctx: ExecCtx,
        id: &str,
        params: &Value,
    ) -> impl Future<Output = StepDecision> + Send {
        let _ = (&ctx, id, params);
        async { StepDecision::Execute }
    }

    /// Record that a local-provider call was applied (marks the ephemeral entry
    /// `applied`). Because the entry is ephemeral it re-executes on replay
    /// regardless, so the recorded value is a marker, not a replay source. The
    /// default impl is a no-op `Ok(())` for the write-free path.
    fn record_local(
        &self,
        ctx: ExecCtx,
        value: &Value,
    ) -> impl Future<Output = Result<(), ToolError>> + Send {
        let _ = (&ctx, value);
        async { Ok(()) }
    }

    /// Resolve a Code Mode snippet by name (engine lives in-crate; only the
    /// source lookup is host-provided so policy/visibility stays host-side).
    fn resolve_snippet(
        &self,
        name: &str,
        input: Value,
    ) -> impl Future<Output = Result<ResolvedSnippet, ToolError>> + Send;

    /// [`Self::resolve_snippet`] for one run, for hosts where who asks decides
    /// what is found. The default ignores the caller.
    fn resolve_snippet_for(
        &self,
        name: &str,
        input: Value,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> impl Future<Output = Result<ResolvedSnippet, ToolError>> + Send {
        let _ = (caller, surface, scope);
        self.resolve_snippet(name, input)
    }

    /// Count one `codemode.run(name)` call after the runner has settled its
    /// outcome, including a budget refusal of the resolved code. `name` is the
    /// resolved snippet name, or `None` when nothing resolved. The elapsed time
    /// covers the resolve only: the script runs the snippet code itself. Hosts
    /// without usage telemetry keep the default no-op.
    fn record_snippet_call(&self, name: Option<&str>, outcome: &str, elapsed: std::time::Duration) {
        let _ = (name, outcome, elapsed);
    }

    /// Rank the host's Code Mode catalog by semantic similarity to `query`,
    /// for the exact same `caller`/`surface`/`scope` that would be passed to
    /// `list_tools`/`call_tool` for this execution. Returns `(entry_id,
    /// similarity)` pairs, descending by similarity, capped to `top_k`.
    ///
    /// Hosts with no embedding service configured (or currently in a failure
    /// cooldown) MUST return `Ok(Vec::new())` rather than an `Err` — an empty
    /// result is the fail-open signal `codemode.search()` uses to skip
    /// semantic scoring for that call. `Err` is reserved for genuine
    /// host-side bugs, not for "the embedding service is unreachable".
    ///
    /// Implementations must only ever return ids that are members of the
    /// SAME scope-filtered entry set `list_tools` would return for these
    /// exact `caller`/`surface`/`scope` — this is a security invariant, not
    /// an optimization: the caller (`call_tool_id`) intentionally does not
    /// re-check `scope.allows()` on this method's results.
    fn semantic_rank(
        &self,
        query: String,
        top_k: usize,
        kinds: &[crate::CodeModeCatalogKind],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
        scope: &ToolScope,
    ) -> impl Future<Output = Result<Vec<(String, f32)>, ToolError>> + Send;

    /// Query host-backed artifact providers without materializing their full
    /// catalogs in the execution preamble. The host must enforce caller
    /// authorization and return no more than `limit` descriptors.
    fn search_artifacts(
        &self,
        _query: String,
        _limit: usize,
        _kinds: &[crate::CodeModeCatalogKind],
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> impl Future<Output = Result<ArtifactSearchResult, ToolError>> + Send {
        std::future::ready(Ok(ArtifactSearchResult::default()))
    }

    /// Return storage owned by this exact immutable descriptor snapshot.
    fn catalog_proxy_cache(
        &self,
        _render: &ToolsRender,
    ) -> impl Future<Output = Option<Arc<CatalogProxyCache>>> + Send {
        std::future::ready(None)
    }

    /// Code Mode configuration (timeouts, log/response caps).
    fn config(&self) -> impl Future<Output = CodeModeConfig> + Send;

    /// The host-owned warm runner pool the kernel checks runners out of.
    fn runner_pool(&self) -> &RunnerPool;

    /// The host-owned registry of loaded OpenAPI specs for the `openapi` local
    /// provider. REQUIRED (no default): a missed override is a compile error, not
    /// a silent feature disable. Hosts with no specs return
    /// `OpenApiRegistry::default()` (empty).
    fn openapi_registry(&self) -> labby_openapi::OpenApiRegistry;

    /// The host-owned hardened `reqwest` client for `openapi` dispatch. REQUIRED
    /// (no default). Tests return `labby_openapi::http::build_dispatch_client()`.
    fn openapi_http_client(&self) -> reqwest::Client;

    /// Resolve a per-caller OpenAPI credential after the sandbox boundary.
    /// Hosts return no credential for specs that do not use caller-bound auth.
    fn resolve_openapi_credential(
        &self,
        _label: &str,
        _operation_id: &str,
        _caller: &CodeModeCaller,
    ) -> impl Future<Output = Result<Option<labby_openapi::OpenApiCredential>, ToolError>> + Send
    {
        std::future::ready(Ok(None))
    }
}

/// A no-op host used by tests that drive the runner kernel directly without a
/// real tool source: it exposes no tools, rejects all tool/snippet calls, and
/// owns its own warm pool. Never constructed in the production build.
#[cfg(test)]
pub(crate) struct NoopHost {
    pool: RunnerPool,
}

#[cfg(test)]
impl Default for NoopHost {
    fn default() -> Self {
        Self {
            pool: RunnerPool::from_env().expect("test process must expose current executable"),
        }
    }
}

#[cfg(test)]
impl CodeModeHost for NoopHost {
    async fn list_tools(
        &self,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _include_snippets: bool,
        _use_cache: bool,
    ) -> Result<ToolsRender, ToolError> {
        Ok(ToolsRender {
            fingerprint: "noop".to_string(),
            embedding_fingerprint: "noop".to_string(),
            entries: Arc::from([]),
            catalog_json: Arc::from("[]"),
            serialized_size: 2,
            withheld: Arc::from([]),
        })
    }

    async fn call_tool(
        &self,
        _id: &str,
        _params: Value,
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
        _ctx: ExecCtx,
    ) -> Result<ToolCallOutcome, CodeModeCallError> {
        Err(ToolError::Sdk {
            sdk_kind: "unknown_tool".to_string(),
            message: "NoopHost exposes no tools".to_string(),
        }
        .into())
    }

    async fn resolve_snippet(
        &self,
        _name: &str,
        _input: Value,
    ) -> Result<ResolvedSnippet, ToolError> {
        Err(ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: "NoopHost exposes no snippets".to_string(),
        })
    }

    async fn semantic_rank(
        &self,
        _query: String,
        _top_k: usize,
        _kinds: &[crate::CodeModeCatalogKind],
        _caller: &CodeModeCaller,
        _surface: CodeModeSurface,
        _scope: &ToolScope,
    ) -> Result<Vec<(String, f32)>, ToolError> {
        Ok(Vec::new())
    }

    async fn config(&self) -> CodeModeConfig {
        CodeModeConfig::default()
    }

    fn runner_pool(&self) -> &RunnerPool {
        &self.pool
    }

    fn openapi_registry(&self) -> labby_openapi::OpenApiRegistry {
        labby_openapi::OpenApiRegistry::default()
    }

    fn openapi_http_client(&self) -> reqwest::Client {
        labby_openapi::http::build_dispatch_client().expect("test dispatch client")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_ctx_none_is_write_free() {
        let ctx = ExecCtx::none();
        assert_eq!(ctx.seq, 0);
        assert!(ctx.execution_id.is_none());
        assert!(ctx.call_ordinal.is_none());
        assert!(ctx.trace_context.is_none());
        assert!(ctx.step_ordinal.is_none());
    }

    #[test]
    fn exec_ctx_carries_execution_id_and_ordinal() {
        let ctx = ExecCtx {
            seq: 7,
            execution_id: Some(Arc::from("exec_abc")),
            call_ordinal: Some(3),
            trace_context: None,
            step_ordinal: Some(2),
            input: None,
            a2ui_client: None,
            progress: None,
            artifacts: None,
            labels: crate::labels::RunLabels::default(),
        };
        assert_eq!(ctx.seq, 7);
        assert_eq!(ctx.execution_id.as_deref(), Some("exec_abc"));
        assert_eq!(ctx.call_ordinal, Some(3));
        assert!(ctx.trace_context.is_none());
        assert_eq!(ctx.step_ordinal, Some(2));
    }

    /// A host that does not override the journaling hooks (`NoopHost`) uses the
    /// trait DEFAULT impls: `decide_step`/`decide_local` return `Execute` and
    /// `record_step`/`record_local` are no-op `Ok(())`, so `codemode.step`'s `fn`
    /// and local provider calls run normally without any durable journaling.
    #[tokio::test]
    async fn default_step_and_local_hooks_execute_and_noop() {
        let host = NoopHost::default();
        assert!(matches!(
            host.decide_step(ExecCtx::none(), "s").await,
            StepDecision::Execute
        ));
        assert!(
            host.record_step(ExecCtx::none(), "s", &Value::Null)
                .await
                .is_ok()
        );
        assert!(matches!(
            host.decide_local(ExecCtx::none(), "state::writeFile", &Value::Null)
                .await,
            StepDecision::Execute
        ));
        assert!(
            host.record_local(ExecCtx::none(), &Value::Null)
                .await
                .is_ok()
        );
    }
}
