//! `CodeModeBroker<H>`: the per-request driver that wires the JS execution
//! kernel to a [`CodeModeHost`]. A fresh broker is constructed per request, so
//! its run-scoped state (the captured mcp-ui widget link) is naturally scoped
//! to one execution.

use crate::host::{CodeModeHost, ToolsRender};
use crate::types::UiLink;

pub(crate) fn lab_action_unknown_tool_hint() -> String {
    "Code Mode handles host-provided tools only. For Lab actions, call the native \
     Lab service tool with arguments={action:<dotted.action>, params:{...}}. \
     Example: gateway(arguments={action:\"gateway.list\", params:{}})."
        .to_string()
}

/// Drives a single Code Mode execution against an injected [`CodeModeHost`].
///
/// `host` is `Option` so the standalone/no-host path (some tests) can construct
/// a broker that spawns a one-shot runner with an empty catalog and no tool
/// source.
pub struct CodeModeBroker<'a, H: CodeModeHost> {
    pub(crate) host: Option<&'a H>,
    /// Exact catalog render used to build this execution's discovery proxy.
    /// codemode.describe() reads parameter declarations from this snapshot so
    /// it never re-enumerates the broad live catalog after resolving a target.
    pub(crate) discovery_render: std::sync::Arc<std::sync::Mutex<Option<ToolsRender>>>,
    /// Run-scoped sink for the last MCP Apps (mcp-ui) widget link seen during
    /// this execution. Recorded by the host at the `call_tool` boundary
    /// (last-wins), then surfaced in the Code Mode result.
    pub(crate) ui_capture: std::sync::Arc<std::sync::Mutex<Option<UiLink>>>,
    /// Surface-installed broker that forwards upstream input requests
    /// (elicitation) to a person. `None` keeps input requests unsupported.
    pub(crate) input: Option<std::sync::Arc<dyn crate::input::CodeModeInputBroker>>,
    /// The client's A2UI settings (`org.a2ui/ui`), which the host names to each
    /// server it calls. `None` for a client that draws no A2UI.
    pub(crate) a2ui_client: Option<serde_json::Value>,
    /// What this run is doing, for the surface to report.
    pub(crate) progress: crate::progress::RunProgress,
    /// Told of each artifact that the run saves with `writeArtifact`.
    pub(crate) artifact_saved: Option<ArtifactSaved>,
    /// Labels this execution touched.
    pub(crate) labels: crate::labels::RunLabels,
    /// Told of each tool call before it is sent and when it ends.
    pub(crate) recorder: Option<std::sync::Arc<dyn crate::recorder::CodeModeRunRecorder>>,
}

/// Takes the folder of the run, the artifact's path in it, its media type, and
/// whether the chat may keep a copy of it.
/// Answers with the ID that the Stash will know the artifact by, when the chat
/// it shows in keeps it there.
pub type ArtifactSaved =
    std::sync::Arc<dyn Fn(&std::path::Path, &str, &str, bool) -> Option<String> + Send + Sync>;

impl<'a, H: CodeModeHost> CodeModeBroker<'a, H> {
    /// Construct a broker for one execution, optionally backed by a host.
    #[must_use]
    pub fn new(host: Option<&'a H>) -> Self {
        Self {
            host,
            discovery_render: std::sync::Arc::new(std::sync::Mutex::new(None)),
            ui_capture: std::sync::Arc::new(std::sync::Mutex::new(None)),
            input: None,
            a2ui_client: None,
            progress: crate::progress::RunProgress::default(),
            artifact_saved: None,
            labels: crate::labels::RunLabels::default(),
            recorder: None,
        }
    }

    /// Name the client's A2UI settings to each server that this run calls.
    #[must_use]
    pub fn with_a2ui_client(mut self, settings: Option<serde_json::Value>) -> Self {
        self.a2ui_client = settings;
        self
    }

    /// Labels this execution has touched so far, also after it failed. The
    /// surface decides whether to show them.
    #[must_use]
    pub fn labels(&self) -> crate::labels::RunLabels {
        self.labels.clone()
    }

    /// Tell `recorder` of each tool call before it is sent and when it ends.
    #[must_use]
    pub fn with_recorder(
        mut self,
        recorder: std::sync::Arc<dyn crate::recorder::CodeModeRunRecorder>,
    ) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// The recorder for a call, unless it is one of discovery's own.
    pub(crate) fn recorder_for(
        &self,
        internal: bool,
    ) -> Option<std::sync::Arc<dyn crate::recorder::CodeModeRunRecorder>> {
        self.recorder.clone().filter(|_| !internal)
    }

    /// Call `saved` for each artifact that this execution saves.
    #[must_use]
    pub fn with_artifact_saved(mut self, saved: ArtifactSaved) -> Self {
        self.artifact_saved = Some(saved);
        self
    }

    /// Keep `progress` up to date with what this execution is doing.
    #[must_use]
    pub fn with_progress(mut self, progress: crate::progress::RunProgress) -> Self {
        self.progress = progress;
        self
    }

    /// Whether this execution's catalog marks `id` as a tool that only reads.
    pub(crate) fn is_read_only_tool(&self, id: &str) -> bool {
        let render = self
            .discovery_render
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        render.as_ref().is_some_and(|render| {
            render.entries.iter().any(|entry| {
                entry.id == id
                    && entry
                        .safety
                        .as_ref()
                        .is_some_and(|safety| safety.read_only == Some(true))
            })
        })
    }

    /// Forward upstream input requests raised during this run through
    /// `broker`. While a request waits on a person the run's execution budget
    /// is paused.
    #[must_use]
    pub fn with_input_broker(
        mut self,
        broker: std::sync::Arc<dyn crate::input::CodeModeInputBroker>,
    ) -> Self {
        self.input = Some(broker);
        self
    }

    /// Ask the person on `page` before a call that cannot be undone, when their
    /// app cannot show the question.
    #[must_use]
    pub fn with_approval_page(
        mut self,
        page: std::sync::Arc<dyn crate::approval::ApprovalPage>,
    ) -> Self {
        self.labels = self.labels.with_page(page);
        self
    }
}
