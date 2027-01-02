//! Atomic contract-checked tool invocation on one exact upstream peer.

use std::sync::Arc;

use labby_codemode::CodeModeCallError;
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{CallToolRequestParams, CallToolResult};

use super::super::types::UpstreamTool;
use super::UpstreamPool;
use super::capability_call::CapabilityCallError;
use super::catalog_pagination;
use super::checked_call_input::InputCallError;
use super::entries::resolve_request_exposure_policy;
use super::helpers::upstream_tool_limit;
use super::helpers::{DISCOVERY_TIMEOUT, cached_upstream_tool};
use super::logging::{UpstreamRequestLog, log_upstream_request_start};
use super::resource_links::ResourceLinks;

pub(crate) struct CheckedToolCall<T> {
    pub(crate) result: CallToolResult,
    pub(crate) checked: T,
    pub(crate) catalog_revision: String,
}

#[derive(Debug)]
pub(crate) enum CheckedToolCallError {
    Check(Box<CodeModeCallError>),
    Capability(CapabilityCallError),
    /// A forwarded upstream input request got no answer.
    Input(labby_codemode::CodeModeInputError),
    /// The upstream asked for input and this run cannot deliver it.
    InputUnsupported,
    /// The sign-in lapsed between two rounds of the call.
    SignInLapsed(CapabilityCallError),
    /// The server had taken the call as a task before this happened.
    AfterTask(Box<CheckedToolCallError>),
    SubjectRequired,
    Connect(anyhow::Error),
    AuthorityChangedAfterDispatch,
    Catalog {
        kind: &'static str,
        message: String,
    },
    MissingTool,
    Unavailable,
}

impl From<InputCallError> for CheckedToolCallError {
    fn from(error: InputCallError) -> Self {
        match error {
            InputCallError::Capability(error) => Self::Capability(error),
            InputCallError::Input(error) => Self::Input(error),
            InputCallError::InputUnsupported => Self::InputUnsupported,
            InputCallError::SignInLapsed(error) => Self::SignInLapsed(error),
            InputCallError::AfterTask(error) => Self::AfterTask(Box::new(Self::from(*error))),
        }
    }
}

impl UpstreamPool {
    /// Resolve, check, and dispatch against one exact peer while pool drain and
    /// OAuth invalidation wait. A published descriptor is used only with its exact connection incarnation, so
    /// validation and authoritative safety classification cannot be paired with
    /// a later connection generation.
    pub(crate) async fn checked_call_tool<T>(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        params: CallToolRequestParams,
        check: impl FnOnce(&UpstreamTool) -> Result<T, Box<CodeModeCallError>>,
    ) -> Result<CheckedToolCall<T>, CheckedToolCallError> {
        self.checked_call_tool_with_input(
            config,
            oauth_subject,
            params,
            check,
            None,
            None,
            None,
            None,
        )
        .await
    }

    /// [`Self::checked_call_tool`] that forwards upstream `input_required`
    /// rounds through `input` (with its unique per-call key prefix) instead of
    /// failing them. Without `input` the behavior is unchanged.
    ///
    /// `linked` is the descriptor of a tool behind a linked Labby. The link
    /// does not list it among its own tools; it resolves the name itself, under
    /// its own rules, when the call arrives.
    pub(crate) async fn checked_call_tool_with_input<T>(
        &self,
        config: &UpstreamConfig,
        oauth_subject: Option<&str>,
        params: CallToolRequestParams,
        check: impl FnOnce(&UpstreamTool) -> Result<T, Box<CodeModeCallError>>,
        input: Option<(&labby_codemode::RunInput, &str)>,
        files: Option<&crate::gateway::code_mode::files::CodeModeFiles>,
        linked: Option<&UpstreamTool>,
        progress: Option<&labby_codemode::CallProgress>,
    ) -> Result<CheckedToolCall<T>, CheckedToolCallError> {
        let _pool_generation = self.invocation_barrier.read().await;
        let tool_name = params.name.to_string();
        if !resolve_request_exposure_policy(&config.name, config.expose_tools.clone())
            .matches(&tool_name)
        {
            return Err(CheckedToolCallError::MissingTool);
        }

        self.drain_oauth_client_capacity_evictions().await;
        let oauth_epoch = if config.oauth.is_some() {
            oauth_subject.and_then(|subject| self.oauth_lifecycle_epoch(&config.name, subject))
        } else {
            None
        };
        let subject = oauth_subject.filter(|_| config.oauth.is_some());
        let (peer, exact_tool, connection_progress) = if config.oauth.is_some() {
            let subject = subject.ok_or(CheckedToolCallError::SubjectRequired)?;
            let (peer, tools) = self
                .acquire_or_connect_subject_guarded(config, subject)
                .await
                .map_err(|error| {
                    self.rate_limited_connect_error(config, subject, &error.to_string())
                        .map_or(
                            CheckedToolCallError::Connect(error),
                            CheckedToolCallError::Capability,
                        )
                })?;
            let cache = self.subject_connections.read().await;
            let entry = cache
                .get(&(config.name.clone(), subject.to_owned()))
                .filter(|entry| Arc::ptr_eq(&entry.tools, &tools))
                .ok_or(CheckedToolCallError::Unavailable)?;
            let tool = linked
                .or_else(|| entry.routed_tool(&config.name, &tool_name, None))
                .ok_or(CheckedToolCallError::MissingTool)?;
            (peer, tool.clone(), entry._connection.progress.clone())
        } else {
            let (peer, cached, progress) = {
                let _binding = self.connection_catalog_binding.read().await;
                let connections = self.connections.read().await;
                let connection = connections
                    .get(&config.name)
                    .filter(|connection| !self.closed_while_held(&config.name, &connection.peer))
                    .ok_or_else(|| {
                        self.held_pool_error(&config.name).map_or(
                            CheckedToolCallError::Unavailable,
                            CheckedToolCallError::Capability,
                        )
                    })?;
                let catalog = self.catalog.read().await;
                let cached = if let Some(linked) = linked {
                    Some(linked.clone())
                } else if connection.incarnation.is_some()
                    && connection.incarnation == catalog.incarnation(&config.name)
                {
                    let entry = catalog
                        .get(&config.name)
                        .filter(|entry| entry.tool_health.is_routable())
                        .ok_or(CheckedToolCallError::Unavailable)?;
                    if !entry.exposure_policy.matches(&tool_name) {
                        return Err(CheckedToolCallError::MissingTool);
                    }
                    Some(
                        entry
                            .tools
                            .get(&tool_name)
                            .ok_or(CheckedToolCallError::MissingTool)?
                            .clone(),
                    )
                } else {
                    None
                };
                (connection.peer.clone(), cached, connection.progress.clone())
            };
            let tool = if let Some(tool) = cached {
                tool
            } else {
                let budget = self.request_timeout.min(DISCOVERY_TIMEOUT);
                let _permit =
                    tokio::time::timeout(budget, self.acquire_upstream_call_permit(&config.name))
                        .await
                        .map_err(|_| CheckedToolCallError::Catalog {
                            kind: "timeout",
                            message: "upstream catalog admission timed out".into(),
                        })?
                        .map_err(|message| CheckedToolCallError::Catalog {
                            kind: "upstream_error",
                            message,
                        })?;
                let tools = catalog_pagination::list_tools(&peer, budget, upstream_tool_limit())
                    .await
                    .map_err(|error| CheckedToolCallError::Catalog {
                        kind: error.kind(),
                        message: error.bounded_text(),
                    })?;
                let tool = tools
                    .into_iter()
                    .find(|candidate| candidate.name.as_ref() == tool_name)
                    .ok_or(CheckedToolCallError::MissingTool)?;
                cached_upstream_tool(tool, &Arc::from(config.name.as_str())).1
            };
            (peer, tool, progress)
        };
        let checked = check(&exact_tool).map_err(CheckedToolCallError::Check)?;

        let event = UpstreamRequestLog::tool(&config.name, &tool_name, config.oauth.is_some());
        log_upstream_request_start(event);
        let files_call = files.map(|files| super::checked_call_input::FilesCall {
            files,
            config,
            oauth_subject: subject,
            oauth_cache: self.oauth_client_cache.as_ref(),
        });
        let route = progress.map(|call| super::pooled_progress::ProgressRoute {
            connection: connection_progress,
            call: call.clone(),
        });
        let result = super::checked_call_input::call_tool_with_input(
            self,
            &config.name,
            &peer,
            &ResourceLinks::for_config(config, &peer),
            params,
            subject,
            event,
            input,
            files_call.as_ref(),
            route.as_ref(),
        )
        .await
        .map_err(CheckedToolCallError::from)?;
        self.oauth_publication_guard(oauth_epoch.as_ref())
            .await
            .map_err(|_| CheckedToolCallError::AuthorityChangedAfterDispatch)?;

        Ok(CheckedToolCall {
            result,
            checked,
            catalog_revision: self.revision_label(),
        })
    }
}
