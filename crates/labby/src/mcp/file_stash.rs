use std::sync::Arc;

use base64::Engine as _;
use labby_runtime::agent_error::{AgentErrorContext, AgentSideEffectRisk};
use rmcp::model::{
    Annotations, ErrorCode, ReadResourceResult, Resource, ResourceContents, ResourceTemplate, Role,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use tokio::io::AsyncReadExt;

use crate::dispatch::error::ToolError;
use crate::dispatch::file_stash::{
    FileStashService, FileView, Question, ResourceOpError, ResourceTarget, parse_stash_uri,
};
use crate::file_stash::PrincipalId;
use crate::mcp::agent_error::protocol_error_data;
use crate::mcp::context::{
    auth_context_from_extensions, propagated_caller_auth, resolve_caller_authorization,
    verified_identity_from_extensions,
};
use crate::mcp::server::LabMcpServer;

mod changes;
pub(crate) use changes::{handed_over, tell_stash_changes};
#[cfg(feature = "gateway")]
mod keeping;
#[cfg(feature = "gateway")]
pub(crate) use keeping::kept_answer;

pub(crate) const TEMPLATE_URI: &str = "stash://me/files/{file_id}";
/// Request-scoped Stash owner selection. This value chooses a scope; it grants
/// no authority and is always re-evaluated against the verified caller.
pub(crate) const OWNER_META_KEY: &str = "ai.dinglebear.labby/stashOwner";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StashOwnerSelection {
    kind: String,
    #[serde(default)]
    id: Option<String>,
}

impl LabMcpServer {
    fn route_stash_owner<'a>(
        &'a self,
        kind: Option<&'a str>,
        id: Option<&'a str>,
    ) -> Result<(Option<&'a str>, Option<&'a str>), ToolError> {
        let Some(team) = self.route_scope.bound_team_id() else {
            return Ok((kind, id));
        };
        if kind.is_some_and(|kind| kind != "team") || id.is_some_and(|id| id != team) {
            return Err(ToolError::InvalidParam {
                param: "owner_id".into(),
                message: "File Stash owner does not match the route's Team".into(),
            });
        }
        Ok((Some("team"), Some(team)))
    }

    pub(crate) fn file_stash_caller_bound(&self) -> bool {
        self.registry.dispatch_capability("stash")
            == Some(crate::registry::DispatchCapability::CallerBound)
    }

    pub(super) fn file_stash_resources_visible(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> bool {
        #[cfg(feature = "gateway")]
        if !matches!(
            super::bound_access::project_execution_binding(
                &context.extensions,
                std::time::SystemTime::now()
            ),
            super::bound_access::ProjectExecutionBinding::Legacy
        ) {
            return false;
        }
        #[cfg(not(feature = "gateway"))]
        let _ = context;
        self.file_stash_caller_bound()
            && self.route_scope.exposes_resources()
            && self.service_visible_on_mcp("stash")
    }

    /// Transport authority ceiling for the caller. Absent auth is trusted as
    /// local operator authority only on transports that genuinely imply local
    /// stdio (see [`LabMcpServer::absent_auth_trust`]); everywhere else an
    /// absent context yields no ceiling and the caller is denied.
    pub(crate) fn caller_ceiling(
        &self,
        auth: Option<&labby_auth::auth_context::AuthContext>,
    ) -> Option<crate::access::AuthorityCeiling> {
        match (auth, self.absent_auth_trust()) {
            (Some(auth), _) => Some(crate::access::AuthorityCeiling::from_auth_context(auth)),
            (None, crate::mcp::context::AbsentAuth::TrustedLocal) => {
                Some(crate::access::AuthorityCeiling::trusted_local())
            }
            (None, crate::mcp::context::AbsentAuth::Untrusted) => None,
        }
    }

    fn authority_ceiling(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<crate::access::AuthorityCeiling, ToolError> {
        self.caller_ceiling(auth_context_from_extensions(&context.extensions))
            .ok_or_else(forbidden)
    }

    /// What the person is asked before an agent's stash action runs; `None` for
    /// an action that needs no question. An action that cannot succeed fails
    /// here with its own error, so nobody is asked about it.
    pub(crate) async fn file_stash_question(
        &self,
        action: &str,
        params: &serde_json::Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<(Question, PrincipalId)>, ToolError> {
        // A public link runs on the caller's own authority: its owner can list it
        // and turn it off, and a file that is off for agents cannot get one.
        if !matches!(action, "stash.delete" | "stash.grants.create") {
            return Ok(None);
        }
        let identity = verified_identity_from_extensions(&context.extensions)
            .cloned()
            .ok_or_else(forbidden)?;
        let (kind, id) = self.route_stash_owner(
            params.get("owner_kind").and_then(serde_json::Value::as_str),
            params.get("owner_id").and_then(serde_json::Value::as_str),
        )?;
        let owner = crate::dispatch::file_stash::authorize_owner(
            &self.access_runtime,
            identity.clone(),
            self.authority_ceiling(context)?,
            kind,
            id,
            action,
        )
        .await?;
        let person = self
            .access_runtime
            .resolve_file_stash_principal(identity.clone())
            .await
            .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
        let service = self.file_stash_service();
        if action == "stash.delete" {
            return service
                .delete_question(&owner, params.clone())
                .await
                .map(|question| Some((question, person)));
        }
        let (_, recipient, _lease) = self
            .access_runtime
            .resolve_and_lease_file_stash_participants(identity, grantee(params)?.to_owned())
            .await
            .map_err(|_| forbidden())?;
        let name = self
            .access_runtime
            .file_stash_recipient_name(recipient.clone())
            .await
            .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
        service
            .share_question(
                &owner,
                params.clone(),
                name.as_deref().unwrap_or(recipient.as_str()),
            )
            .await
            .map(|question| Some((question, person)))
    }

    pub(crate) async fn dispatch_caller_bound_service(
        &self,
        service: &str,
        action: &str,
        mut params: serde_json::Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<serde_json::Value, ToolError> {
        match service {
            "stash" => {
                let recipient = if action == "stash.grants.create" {
                    Some(grantee(&params)?.to_owned())
                } else {
                    None
                };
                let identity = verified_identity_from_extensions(&context.extensions)
                    .cloned()
                    .ok_or_else(forbidden)?;
                let (kind, id) = self.route_stash_owner(
                    params.get("owner_kind").and_then(serde_json::Value::as_str),
                    params.get("owner_id").and_then(serde_json::Value::as_str),
                )?;
                let principal = crate::dispatch::file_stash::authorize_owner(
                    &self.access_runtime,
                    identity.clone(),
                    self.authority_ceiling(context)?,
                    kind,
                    id,
                    action,
                )
                .await?;
                #[cfg(feature = "gateway")]
                let watcher = identity.clone();
                let validated_grantee = match recipient {
                    Some(recipient) => {
                        let (_owner, recipient, lease) = self
                            .access_runtime
                            .resolve_and_lease_file_stash_participants(identity, recipient)
                            .await
                            .map_err(|_| forbidden())?;
                        Some((recipient, lease))
                    }
                    None => None,
                };
                principal
                    .validate_before_commit()
                    .await
                    .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
                let service = self.file_stash_service();
                service.check_loadout(action)?;
                // A watch tells the caller's own inbox, which only the
                // authenticated connection can name.
                #[cfg(feature = "gateway")]
                let service = if action == "stash.watch" {
                    let still_allowed = crate::dispatch::file_stash::still_allowed(
                        &self.access_runtime,
                        watcher,
                        self.authority_ceiling(context)?,
                        kind,
                        id,
                        "stash.watch",
                    );
                    service.with_inbox(self.stash_watch_inbox(context).await?, still_allowed)
                } else {
                    service
                };
                if action == "stash.save_file" {
                    params = with_run_artifact(params, context).await?;
                }
                #[cfg(feature = "gateway")]
                let service = if context
                    .extensions
                    .get::<labby_codemode::file_handles::RunArtifacts>()
                    .is_some_and(labby_codemode::file_handles::RunArtifacts::is_unasked)
                {
                    service.unasked()
                } else {
                    service
                };
                if crate::dispatch::file_stash::saves_a_file(action)
                    || action == "stash.upload_link"
                {
                    // A client that named itself nowhere in a sessionless
                    // request gets the SDK's own name, which says nothing.
                    let app = context
                        .client_info()
                        .filter(|app| *app != rmcp::model::Implementation::default())
                        .map(|app| app.name);
                    params = with_saver(params, app.as_deref())?;
                }
                if crate::dispatch::file_stash::saves_a_file(action) {
                    let action = action.to_owned();
                    return tokio::spawn(async move {
                        checked_stash_action(
                            &service,
                            principal,
                            &action,
                            params,
                            validated_grantee,
                        )
                        .await
                    })
                    .await
                    .map_err(|_| ToolError::Sdk {
                        sdk_kind: "service_unavailable".into(),
                        message: "Context save task failed; check Stash before retrying".into(),
                    })?;
                }
                checked_stash_action(&service, principal, action, params, validated_grantee).await
            }
            "memory" => self.dispatch_memory(action, params, context).await,
            _ => Err(ToolError::Sdk {
                sdk_kind: "service_unavailable".to_owned(),
                message: "caller-bound service adapter is unavailable".to_owned(),
            }),
        }
    }

    pub(crate) fn file_stash_service(&self) -> FileStashService {
        let page_limit = self.file_stash_runtime.page_limit();
        let max_query_bytes = self.file_stash_runtime.max_query_bytes();
        let service = FileStashService::new(
            Arc::clone(&self.file_stash_runtime),
            Arc::clone(&self.access_runtime),
            page_limit,
            max_query_bytes,
        )
        // Whoever calls Labby over MCP is an agent.
        .for_agents();
        let service = match self.route_scope.only_files() {
            Some(files) => service.holding_only(files),
            None => service,
        };
        #[cfg(feature = "gateway")]
        let service = service.with_notices(&self.route_runtime.code_mode_notifications);
        service
    }

    /// The caller's notification inbox, made if it has none yet. It is the
    /// same inbox a Code Mode call registers, so the agent reads stash notices
    /// where it reads every other notice.
    #[cfg(feature = "gateway")]
    async fn stash_watch_inbox(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<String, ToolError> {
        use crate::dispatch::codemode_notices::NoticeError;
        use crate::mcp::notice_identity::{legacy_notice_recipient, notice_recipient};
        let failed = |error: NoticeError| ToolError::Sdk {
            sdk_kind: error.kind().to_owned(),
            message: format!("stash.watch found no notification inbox: {error}"),
        };
        let store = &self.route_runtime.code_mode_notifications;
        if !store.is_enabled() {
            return Err(ToolError::Sdk {
                sdk_kind: "service_unavailable".to_owned(),
                message: "stash.watch needs agent notifications, which are off on this Labby"
                    .to_owned(),
            });
        }
        let recipient =
            legacy_notice_recipient(self, context).ok_or_else(|| failed(NoticeError::Identity))?;
        let alternate = notice_recipient(self, context).filter(|verified| *verified != recipient);
        let (inbox, _) = store
            .controls_for_recipients(recipient, alternate, true, None)
            .await
            .map_err(failed)?;
        inbox
            .map(|inbox| inbox.id)
            .ok_or_else(|| failed(NoticeError::Unavailable))
    }

    pub(crate) async fn file_stash_principal(
        &self,
        context: &RequestContext<RoleServer>,
        meta: Option<&rmcp::model::RequestMetaObject>,
    ) -> Result<crate::access::FileStashOwnerAuthorization, ToolError> {
        self.file_stash_owner(context, meta, "stash.resources.read")
            .await
    }

    /// Whose Stash the request is for, if its caller may do `action` there.
    pub(crate) async fn file_stash_owner(
        &self,
        context: &RequestContext<RoleServer>,
        meta: Option<&rmcp::model::RequestMetaObject>,
        action: &str,
    ) -> Result<crate::access::FileStashOwnerAuthorization, ToolError> {
        let caller = resolve_caller_authorization(
            auth_context_from_extensions(&context.extensions),
            self.absent_auth_trust(),
            propagated_caller_auth(meta),
        );
        if !caller.can_read() {
            return Err(forbidden());
        }
        if let Some(identity) = verified_identity_from_extensions(&context.extensions) {
            let (kind, id) = selected_stash_owner(meta)?;
            let (kind, id) = self.route_stash_owner(kind.as_deref(), id.as_deref())?;
            return crate::dispatch::file_stash::authorize_owner(
                &self.access_runtime,
                identity.clone(),
                self.authority_ceiling(context)?,
                kind,
                id,
                action,
            )
            .await;
        }
        Err(forbidden())
    }

    pub(crate) async fn file_stash_resources(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Resource>, ErrorData> {
        let caller = resolve_caller_authorization(
            auth_context_from_extensions(&context.extensions),
            self.absent_auth_trust(),
            propagated_caller_auth(Some(&context.meta)),
        );
        // Resource listing is additive across services. A caller without the
        // Stash read scope should simply not see Stash resources; once the
        // caller is authorized, identity/storage failures remain observable.
        if !caller.can_read() {
            return Ok(Vec::new());
        }
        let Some(identity) = verified_identity_from_extensions(&context.extensions).cloned() else {
            return Ok(Vec::new());
        };
        crate::dispatch::file_stash::observe_result(
            "mcp",
            "stash.resources.list",
            None,
            None,
            None,
            false,
            async {
                if !self.file_stash_resources_visible(context) {
                    return Ok(Vec::new());
                }
                let principal = {
                    let (kind, id) = selected_stash_owner(Some(&context.meta))?;
                    let (kind, id) = self.route_stash_owner(kind.as_deref(), id.as_deref())?;
                    match crate::dispatch::file_stash::authorize_owner(
                        &self.access_runtime,
                        identity,
                        self.authority_ceiling(context)?,
                        kind,
                        id,
                        "stash.resources.read",
                    )
                    .await
                    {
                        Ok(authority) => authority,
                        // Resource listing is additive. A verified identity
                        // without durable Stash authority in the selected scope
                        // contributes no Stash resources without hiding other
                        // providers. Storage failures stay observable.
                        Err(error) if error.kind() == "not_found" => return Ok(Vec::new()),
                        Err(error) => return Err(error),
                    }
                };
                if principal.validate_before_commit().await.is_err() {
                    return Ok(Vec::new());
                }
                let mut resources = collect_file_stash_resources(
                    &self.file_stash_service(),
                    &principal,
                    self.file_stash_runtime.page_limit(),
                    self.stash_changes_served(),
                )
                .await?;
                if super::resource_operations::is_enabled() {
                    resources.insert(0, super::resource_operations::root_resource());
                }
                Ok(resources)
            },
        )
        .await
        .map_err(|error| list_error(&error))
    }

    /// One page of the files this caller's agent may read, newest first, or of
    /// those that match `query`. `None` where the caller has no Stash here.
    #[cfg(feature = "gateway")]
    pub(super) async fn file_stash_page(
        &self,
        context: &RequestContext<RoleServer>,
        query: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Option<crate::dispatch::file_stash::FilePage>, ToolError> {
        if !self.file_stash_resources_visible(context)
            || verified_identity_from_extensions(&context.extensions).is_none()
        {
            return Ok(None);
        }
        crate::dispatch::file_stash::observe_result(
            "mcp",
            LIST_ACTION,
            None,
            None,
            None,
            false,
            async {
                let principal = match self
                    .file_stash_principal(context, Some(&context.meta))
                    .await
                {
                    Ok(principal) => principal,
                    Err(error) if error.kind() == "not_found" => return Ok(None),
                    Err(error) => return Err(error),
                };
                let limit = limit.min(self.file_stash_runtime.page_limit());
                let page = self
                    .file_stash_service()
                    .list_in_folder(&principal, query, cursor, Some(limit), None)
                    .await?;
                principal
                    .validate_before_commit()
                    .await
                    .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
                Ok(Some(page))
            },
        )
        .await
    }

    /// Open a file for an MCP read as the request's caller: resolve the
    /// Stash principal, authorize `stash.resources.read`, and open the file
    /// under the MCP read budget. Every MCP path that hands a file's bytes
    /// to a caller goes through here, so they cannot drift apart.
    async fn open_file_stash_read(
        &self,
        file_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<(FileView, crate::file_stash::OpenedBlob), ToolError> {
        let principal = self
            .file_stash_principal(context, Some(&context.meta))
            .await?;
        let opened = self
            .file_stash_service()
            .open_download(&principal, file_id, true)
            .await?;
        principal
            .validate_before_commit()
            .await
            .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
        Ok(opened)
    }

    /// Copy a file the caller may read into a private temporary file, for
    /// Code Mode to hand to an upstream tool. The checks are those of a
    /// resource read (see [`Self::open_file_stash_read`]), and so is the size
    /// limit: the MCP read budget. The copy is removed when the returned
    /// value is dropped.
    #[cfg(feature = "gateway")]
    pub(crate) async fn open_file_stash_handover(
        &self,
        file_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<labby_gateway::gateway::code_mode::native::StashHandover, ToolError> {
        crate::dispatch::file_stash::observe_result(
            "mcp",
            "stash.handover",
            // Named once the id has passed validation and the checks.
            None,
            None,
            None,
            false,
            async {
                use sha2::Digest as _;
                use tokio::io::AsyncWriteExt as _;
                let unavailable = || ToolError::Sdk {
                    sdk_kind: "service_unavailable".to_owned(),
                    message: "File Stash operation failed".to_owned(),
                };
                let (metadata, mut blob) = self.open_file_stash_read(file_id, context).await?;
                // `tempfile` creates the file for this user only.
                let (spool, path) = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
                    .await
                    .map_err(|_| unavailable())?
                    .map_err(|_| unavailable())?
                    .into_parts();
                let mut spool = tokio::fs::File::from_std(spool);
                let mut hasher = sha2::Sha256::new();
                let mut buffer = vec![0_u8; 64 * 1024];
                let mut total = 0_u64;
                // One byte past the size it was admitted at shows a file that
                // grew; it is refused rather than copied without end.
                let size = blob.size;
                let mut reader = (&mut blob).take(size.saturating_add(1));
                loop {
                    let read = reader.read(&mut buffer).await.map_err(|_| unavailable())?;
                    if read == 0 {
                        break;
                    }
                    total += read as u64;
                    hasher.update(&buffer[..read]);
                    spool
                        .write_all(&buffer[..read])
                        .await
                        .map_err(|_| unavailable())?;
                }
                spool.flush().await.map_err(|_| unavailable())?;
                if total != size {
                    return Err(ToolError::Sdk {
                        sdk_kind: "integrity_error".to_owned(),
                        message: "File Stash operation failed".to_owned(),
                    });
                }
                crate::dispatch::file_stash::capture_observation_details(
                    Some(file_id),
                    None,
                    Some(total),
                );
                Ok(labby_gateway::gateway::code_mode::native::StashHandover {
                    name: metadata.display_name,
                    content_type: metadata.content_type,
                    size: total,
                    sha256: base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .encode(hasher.finalize()),
                    spool: path,
                })
            },
        )
        .await
    }

    /// The file at an address, which may be a path in the caller's folders.
    async fn file_stash_id_at(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<String, ToolError> {
        let missing = || ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "File Stash operation failed".to_owned(),
        };
        let target = ResourceTarget::parse(uri).map_err(|_| missing())?;
        let principal = self
            .file_stash_principal(context, Some(&context.meta))
            .await?;
        self.file_stash_service()
            .resource_file_id(&principal, &target)
            .await
            .map_err(|error| match error {
                ResourceOpError::Failed(error) => error,
                _ => missing(),
            })
    }

    pub(crate) async fn read_file_stash_resource(
        &self,
        uri: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, ErrorData> {
        let observed_file_id = parse_stash_uri(uri).ok();
        crate::dispatch::file_stash::observe_result(
            "mcp",
            "stash.resource.read",
            observed_file_id.as_deref(),
            None,
            None,
            false,
            async {
                let paths = super::resource_operations::is_enabled();
                let file_id = if paths {
                    self.file_stash_id_at(uri, context).await?
                } else {
                    parse_stash_uri(uri)?
                };
                let (metadata, mut blob) = self.open_file_stash_read(&file_id, context).await?;
                let revision = paths.then(|| FileStashService::resource_revision(&metadata));
                let capacity = usize::try_from(blob.size).map_err(|_| ToolError::Sdk {
                    sdk_kind: "quota_exceeded".to_owned(),
                    message: "File Stash operation failed".to_owned(),
                })?;
                let mut bytes = Vec::with_capacity(capacity);
                let read_limit = blob.size.saturating_add(1);
                (&mut blob)
                    .take(read_limit)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(|_| ToolError::Sdk {
                        sdk_kind: "service_unavailable".to_owned(),
                        message: "File Stash operation failed".to_owned(),
                    })?;
                if bytes.len() != capacity {
                    return Err(ToolError::Sdk {
                        sdk_kind: "integrity_error".to_owned(),
                        message: "File Stash operation failed".to_owned(),
                    });
                }
                crate::dispatch::file_stash::capture_observation_details(
                    Some(&file_id),
                    None,
                    Some(u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
                );
                // By its path a file reads as it can be written: text as text.
                let mut contents = if matches!(
                    metadata.content_type.as_str(),
                    "text/markdown" | "text/plain"
                ) || (uri.starts_with("stash://me/tree/")
                    && super::resource_operations::is_text_type(&metadata.content_type)
                    && std::str::from_utf8(&bytes).is_ok())
                {
                    let text = String::from_utf8(bytes).map_err(|_| ToolError::Sdk {
                        sdk_kind: "integrity_error".into(),
                        message: "Context document is not UTF-8".into(),
                    })?;
                    ResourceContents::text(text, uri.to_owned())
                        .with_mime_type(metadata.content_type)
                } else {
                    ResourceContents::blob(
                        base64::engine::general_purpose::STANDARD.encode(bytes),
                        uri.to_owned(),
                    )
                    .with_mime_type(metadata.content_type)
                };
                if let Some(revision) = revision {
                    let meta = rmcp::model::MetaObject(serde_json::Map::from_iter([(
                        super::resource_operations::REVISION_META.to_owned(),
                        revision.into(),
                    )]));
                    contents = contents.with_meta(meta);
                }
                Ok(ReadResourceResult::new(vec![contents]).into())
            },
        )
        .await
        .map_err(|error| map_resource_read_error(&error, uri))
    }
}

fn grantee(params: &serde_json::Value) -> Result<&str, ToolError> {
    params
        .get("grantee_principal_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ToolError::InvalidParam {
            param: "grantee_principal_id".into(),
            message: "invalid File Stash parameter".into(),
        })
}

/// Add the app that saves to whatever `saved_by` says.
fn with_saver(
    mut params: serde_json::Value,
    app: Option<&str>,
) -> Result<serde_json::Value, ToolError> {
    if let Some(params) = params.as_object_mut() {
        let named = params
            .get("saved_by")
            .map(|named| {
                named.as_str().ok_or_else(|| ToolError::InvalidParam {
                    param: "saved_by".into(),
                    message: "must be a string".into(),
                })
            })
            .transpose()?;
        if let Some(saver) = crate::dispatch::file_stash::saver(named, app)? {
            params.insert("saved_by".into(), saver.into());
        }
    }
    Ok(params)
}

/// Replace `stash.save_file`'s `artifact` with the artifact's bytes. Only a
/// Code Mode run carries artifacts, and it opens none but the caller's own.
async fn with_run_artifact(
    params: serde_json::Value,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ToolError> {
    #[cfg(feature = "gateway")]
    if let Some(id) = params.get("artifact")
        && let Some(artifacts) = context
            .extensions
            .get::<labby_codemode::file_handles::RunArtifacts>()
    {
        let invalid = |message: &str| ToolError::InvalidParam {
            param: "artifact".into(),
            message: message.into(),
        };
        if params.get("data").is_some() {
            return Err(invalid("give either artifact or data, not both"));
        }
        // `{artifact: id}` is how Code Mode passes a file to any other tool.
        let id = id
            .as_str()
            .or_else(|| id.get("artifact").and_then(serde_json::Value::as_str))
            .ok_or_else(|| invalid("must be an artifact ID"))?;
        let file = artifacts.open(id).await?;
        let bytes = tokio::fs::read(&file.path)
            .await
            .map_err(|_| ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "the artifact could not be read".into(),
            })?;
        return Ok(crate::dispatch::file_stash::with_artifact(
            params,
            &file.name,
            &file.content_type,
            &bytes,
        ));
    }
    #[cfg(not(feature = "gateway"))]
    let _ = context;
    Ok(params)
}

/// Keep the caller and any grantee leases alive through the shared commit gate.
async fn checked_stash_action(
    service: &FileStashService,
    principal: crate::access::FileStashOwnerAuthorization,
    action: &str,
    params: serde_json::Value,
    validated_grantee: Option<(PrincipalId, crate::access::ActiveFileStashPrincipalLease)>,
) -> Result<serde_json::Value, ToolError> {
    let owner = (*principal).clone();
    let grantee = validated_grantee
        .as_ref()
        .map(|(recipient, _)| recipient.clone());
    crate::dispatch::file_stash::dispatch_with_final_check(
        service,
        &owner,
        "mcp",
        action,
        params,
        grantee.as_ref(),
        async move {
            principal
                .validate_before_commit()
                .await
                .map_err(crate::dispatch::file_stash::map_principal_resolution)?;
            Ok((principal, validated_grantee))
        },
    )
    .await
}

/// Parse the optional `_meta` owner selection into `(owner_kind, owner_id)`
/// strings. Malformed selections are rejected before any authority lookup.
pub(super) fn selected_stash_owner(
    meta: Option<&rmcp::model::RequestMetaObject>,
) -> Result<(Option<String>, Option<String>), ToolError> {
    let Some(value) = meta.and_then(|meta| meta.get(OWNER_META_KEY)) else {
        return Ok((None, None));
    };
    let selection: StashOwnerSelection =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidParam {
            param: OWNER_META_KEY.to_owned(),
            message: "invalid File Stash owner selection".to_owned(),
        })?;
    Ok((Some(selection.kind), selection.id))
}

const LIST_ACTION: &str = "stash.resources.list";
const READ_ACTION: &str = "stash.resources.read";

/// Context for a Stash resource listing or read. Neither changes any state.
fn resource_error_context(action: &str) -> AgentErrorContext {
    AgentErrorContext {
        side_effects: Some(AgentSideEffectRisk::NoneExpected),
        ..AgentErrorContext::for_service_action("stash", action)
    }
}

fn setup_required_error(error: &ToolError, action: &str) -> ErrorData {
    ErrorData::invalid_request(
        error.user_message().to_owned(),
        Some(error.to_agent_value_with_context(&resource_error_context(action))),
    )
}

pub(super) fn list_error(error: &ToolError) -> ErrorData {
    if error.kind() == "access_setup_required" {
        return setup_required_error(error, LIST_ACTION);
    }
    crate::mcp::agent_error::internal(
        error.kind(),
        "File Stash resources could not be listed",
        None,
        &resource_error_context(LIST_ACTION),
    )
}

/// Map a failed read to its wire error.
///
/// A malformed URI, a denied caller and an absent file get one identical
/// answer, so a read never tells whether a file exists. The answer repeats
/// nothing but the caller's own URI.
fn map_resource_read_error(error: &ToolError, uri: &str) -> ErrorData {
    let (code, kind, message) = match error.kind() {
        "access_setup_required" => return setup_required_error(error, READ_ACTION),
        "invalid_param" | "forbidden" | "not_found" => (
            ErrorCode::RESOURCE_NOT_FOUND,
            "not_found",
            "File Stash resource is unavailable",
        ),
        "quota_exceeded" => (
            ErrorCode::INVALID_REQUEST,
            "quota_exceeded",
            "File Stash resource exceeds the MCP read limit",
        ),
        "busy" => (
            ErrorCode::INTERNAL_ERROR,
            "busy",
            "File Stash resource capacity is busy",
        ),
        "integrity_error" => (
            ErrorCode::INTERNAL_ERROR,
            "integrity_error",
            "File Stash resource could not be read",
        ),
        _ => (
            ErrorCode::INTERNAL_ERROR,
            "service_unavailable",
            "File Stash resource could not be read",
        ),
    };
    let mut context = resource_error_context(READ_ACTION);
    context.resource = Some(uri.to_owned());
    let extra = serde_json::json!({ "uri": uri });
    let data = protocol_error_data(kind, message, Some(&extra), &context);
    ErrorData::new(code, message, Some(data))
}

async fn collect_file_stash_resources(
    service: &FileStashService,
    principal: &PrincipalId,
    page_limit: usize,
    subscribable: bool,
) -> Result<Vec<Resource>, ToolError> {
    let mut cursor = None;
    let mut files = Vec::new();
    while files.len() < crate::mcp::pagination::MCP_RETAINED_LIST_ITEM_CAP {
        let remaining = crate::mcp::pagination::MCP_RETAINED_LIST_ITEM_CAP - files.len();
        let limit = remaining.min(page_limit);
        let page = service
            .list(principal, cursor.as_deref(), Some(limit))
            .await?;
        files.extend(page.files);
        let Some(next) = page.next_cursor else { break };
        if cursor.as_deref() == Some(next.as_str()) {
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_cursor".to_owned(),
                message: "File Stash returned a non-advancing cursor".to_owned(),
            });
        }
        cursor = Some(next);
    }
    Ok(files
        .into_iter()
        .map(|file| resource_for_file(file, subscribable))
        .collect())
}

pub(super) fn resource_for_file(file: FileView, subscribable: bool) -> Resource {
    let mut annotations = Annotations::default()
        .with_audience(vec![Role::User, Role::Assistant])
        .with_priority(0.5);
    annotations.last_modified = jiff::Timestamp::from_second(file.updated_at)
        .ok()
        .map(|changed| changed.to_string());
    let name = if file.folder.is_empty() {
        file.display_name
    } else {
        format!("{}/{}", file.folder, file.display_name)
    };
    let mut resource = super::native_metadata::native_resource(
        Resource::new(file.uri, name)
            .with_description(if file.owned {
                "File Stash file owned by the caller"
            } else {
                "File Stash file shared with the caller"
            })
            .with_mime_type(file.content_type)
            .with_size(file.size_bytes)
            .with_annotations(annotations),
    );
    super::native_metadata::mark_subscribable(&mut resource, subscribable);
    resource
}

pub(crate) fn template() -> ResourceTemplate {
    // The template covers both saved text and binary uploads. Each concrete
    // resource and read response supplies its own MIME type.
    super::native_metadata::native_resource_template(
        ResourceTemplate::new(TEMPLATE_URI, "stash/file")
            .with_description("Caller-authorized File Stash object by opaque ULID"),
    )
}

fn forbidden() -> ToolError {
    ToolError::Forbidden {
        message: "File Stash requires a verified caller identity".to_owned(),
        required_scopes: vec![
            "lab:read".to_owned(),
            "lab".to_owned(),
            "lab:admin".to_owned(),
        ],
    }
}

#[cfg(all(test, target_os = "linux", feature = "gateway"))]
mod agent_tests;
#[cfg(all(test, target_os = "linux", feature = "gateway"))]
mod changes_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_agent_contract(data: &serde_json::Value, kind: &str, origin: &str, action: &str) {
        assert_eq!(data["contract_version"], 1, "{data}");
        assert_eq!(data["kind"], kind);
        assert_eq!(data["origin"], origin);
        assert_eq!(data["recovery"]["action"], action);
        assert_eq!(data["side_effects"], "none_expected");
        assert_eq!(data["service"], "stash");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn saved_context_reads_as_native_text_for_another_authenticated_session() {
        assert!(
            serde_json::to_value(template())
                .unwrap()
                .get("mimeType")
                .is_none()
        );
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let access = Arc::new(
            crate::access::AccessRuntime::initialize(directory.path().join("access.db")).await,
        );
        let identity = labby_auth::VerifiedIdentity::external(
            labby_auth::Authenticator::BrowserSession,
            "https://accounts.google.com",
            "owner",
        )
        .unwrap();
        access
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity.clone(), "Local", "Default")
                    .unwrap(),
            )
            .await
            .unwrap();
        let principal = access
            .resolve_file_stash_principal(identity.clone())
            .await
            .unwrap();
        let runtime = Arc::new(
            crate::file_stash::FileStashRuntime::initialize(directory.path().join("stash")).await,
        );
        let server = LabMcpServer {
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: access,
            installation_id: None,
            file_stash_runtime: Arc::clone(&runtime),
            #[cfg(feature = "gateway")]
            gateway_manager: None,
            peers: Default::default(),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            #[cfg(feature = "gateway")]
            client_registry: Default::default(),
            transport_label: "http",
            route_scope: crate::mcp::route_scope::McpRouteScope::Root,
            relay_session_id: 0,
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        };
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context_for = |request_id, identity: labby_auth::VerifiedIdentity| {
            let mut context = RequestContext::new(
                rmcp::model::NumberOrString::Number(request_id),
                running.peer().clone(),
            );
            let (mut parts, _) = axum::http::Request::new(()).into_parts();
            parts.extensions.insert(identity);
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: "owner".into(),
                    issuer: "https://accounts.google.com".into(),
                    scopes: vec!["lab".into()],
                    actor_key: None,
                    email: None,
                    via_session: false,
                    csrf_token: None,
                });
            context.extensions.insert(parts);
            context
        };
        let content = "# Handoff\nExact café 🦀 context\n";
        let writer = context_for(1, identity.clone());
        let saved = running.service().dispatch_caller_bound_service("stash", "stash.save_text", serde_json::json!({"filename":"handoff.md","content":content,"folder":"dinglebear-ai/labby"}), &writer).await.unwrap();
        let uri = saved["uri"].as_str().unwrap();
        #[cfg(feature = "gateway")]
        {
            let mut unavailable = context_for(4, identity.clone());
            assert!(running.service().file_stash_resources_visible(&unavailable));
            unavailable
                .extensions
                .get_mut::<axum::http::request::Parts>()
                .unwrap()
                .extensions
                .insert(crate::mcp::bound_access::ProjectAccessObservation::Unavailable);
            assert_eq!(
                running
                    .service()
                    .file_stash_resources(&unavailable)
                    .await
                    .unwrap(),
                []
            );
            let denied = running
                .service()
                .read_resource_impl(
                    rmcp::model::ReadResourceRequestParams::new(uri),
                    unavailable,
                )
                .await
                .unwrap_err();
            assert!(!serde_json::to_string(&denied).unwrap().contains(content));
            assert_eq!(denied.code, ErrorCode::RESOURCE_NOT_FOUND);
        }
        let reader = context_for(2, identity);
        let result = running
            .service()
            .read_file_stash_resource(uri, &reader)
            .await
            .unwrap();
        let rmcp::model::ReadResourceResponse::Complete(result) = result else {
            panic!("expected complete resource")
        };
        let json = serde_json::to_value(result).unwrap();
        assert_eq!(json["contents"][0]["text"], content);
        assert_eq!(json["contents"][0]["mimeType"], "text/markdown");
        assert!(json["contents"][0].get("blob").is_none());
        let service = running.service().file_stash_service();
        let resources = collect_file_stash_resources(&service, &principal, 50, true)
            .await
            .unwrap();
        let descriptor = serde_json::to_value(&resources[0]).unwrap();
        assert_eq!(descriptor["name"], "dinglebear-ai/labby/handoff.md");
        assert_eq!(descriptor["uri"], uri);
        assert_eq!(descriptor["mimeType"], "text/markdown");

        let (reservation, admission) = service
            .reserve_upload(&principal, "binary.md", 2)
            .await
            .unwrap();
        let binary_id = service
            .finalize_upload(
                reservation,
                admission,
                &b"\xff\x00"[..],
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        let binary_uri = format!("stash://me/files/{binary_id}");
        let result = running
            .service()
            .read_file_stash_resource(&binary_uri, &reader)
            .await
            .unwrap();
        let rmcp::model::ReadResourceResponse::Complete(result) = result else {
            panic!("expected complete resource")
        };
        let json = serde_json::to_value(result).unwrap();
        assert_eq!(json["contents"][0]["blob"], "/wA=");
        assert_eq!(json["contents"][0]["mimeType"], "application/octet-stream");
        let stranger = context_for(
            3,
            labby_auth::VerifiedIdentity::external(
                labby_auth::Authenticator::BrowserSession,
                "https://accounts.google.com",
                "stranger",
            )
            .unwrap(),
        );
        // A denied, a missing and a malformed file differ only in the URI the
        // caller sent.
        let mut answers = Vec::new();
        for (uri, context) in [
            (uri, &stranger),
            ("stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV", &reader),
            ("stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV", &stranger),
            ("stash://me/files/not-an-id", &reader),
            ("stash://", &reader),
        ] {
            let error = running
                .service()
                .read_file_stash_resource(uri, context)
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND);
            let mut answer = serde_json::to_value(error).unwrap();
            assert_agent_contract(&answer["data"], "not_found", "discovery", "rediscover");
            for key in ["uri", "resource"] {
                assert_eq!(answer["data"][key], uri);
                answer["data"][key] = "<uri>".into();
            }
            answers.push(answer.to_string());
        }
        assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
        running.cancel().await.unwrap();
        runtime.shutdown().await;
    }

    #[test]
    fn coco_stash_setup_gate_keeps_actionable_error_on_list_and_read() {
        use crate::access::{
            AccessRuntimeError, AccessSetupReason, FileStashPrincipalResolutionError,
        };
        for reason in [
            AccessSetupReason::Missing,
            AccessSetupReason::Uninitialized,
            AccessSetupReason::MigrationRequired { found: 8 },
            AccessSetupReason::ProofPending,
        ] {
            let error = crate::dispatch::file_stash::map_principal_resolution(
                FileStashPrincipalResolutionError::Runtime(AccessRuntimeError::SetupRequired(
                    reason,
                )),
            );
            assert_eq!(error.kind(), "access_setup_required");
            for response in [
                list_error(&error),
                map_resource_read_error(&error, "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            ] {
                let data = response.data.expect("actionable setup error");
                assert_eq!(data["kind"], "access_setup_required");
                assert_eq!(data["contract_version"], 1);
                assert!(data["recovery"].is_object());
                assert!(
                    response.message.contains("setup") || response.message.contains("bootstrap")
                );
            }
        }
    }

    #[test]
    fn coco_stash_blocked_stores_remain_outages_not_setup_or_empty_catalogs() {
        use crate::access::{
            AccessBlockedReason, AccessRuntimeError, FileStashPrincipalResolutionError,
        };
        for reason in [
            AccessBlockedReason::Corrupt,
            AccessBlockedReason::Insecure,
            AccessBlockedReason::NewerSchema,
            AccessBlockedReason::Locked,
            AccessBlockedReason::ReadOnly,
            AccessBlockedReason::Unavailable,
        ] {
            let error = crate::dispatch::file_stash::map_principal_resolution(
                FileStashPrincipalResolutionError::Runtime(AccessRuntimeError::Blocked(reason)),
            );
            assert_eq!(error.kind(), "service_unavailable");
            assert_eq!(
                list_error(&error).data.unwrap()["kind"],
                "service_unavailable"
            );
            assert_eq!(
                map_resource_read_error(&error, "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV")
                    .data
                    .unwrap()["kind"],
                "service_unavailable"
            );
        }
    }

    #[test]
    fn malformed_and_noncanonical_stash_uris_are_rejected_before_dispatch() {
        for uri in [
            "stash://me/files/not-an-id",
            "stash://me/files/01arz3ndektsv4rrffq69g5fav",
            "stash://other/files/01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV/extra",
        ] {
            assert!(parse_stash_uri(uri).is_err(), "{uri}");
        }
    }

    #[test]
    fn operational_failures_carry_the_agent_error_contract() {
        let uri = "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let outage = ("service_unavailable", "upstream_transport", "retry_later");
        for (kind, (reported, origin, action)) in [
            ("busy", ("busy", "budget", "retry_later")),
            (
                "quota_exceeded",
                ("quota_exceeded", "budget", "reduce_work"),
            ),
            (
                "integrity_error",
                ("integrity_error", "runtime", "inspect_and_escalate"),
            ),
            ("service_unavailable", outage),
            // A kind that Stash does not document stays a plain outage.
            ("internal_error", outage),
        ] {
            let error = ToolError::Sdk {
                sdk_kind: kind.to_owned(),
                message: "private detail".to_owned(),
            };
            let read = map_resource_read_error(&error, uri);
            let data = read.data.expect("read error data");
            assert_agent_contract(&data, reported, origin, action);
            assert_eq!(data["uri"], uri);
            assert_eq!(data["resource"], uri);
            assert_eq!(data["action"], "stash.resources.read");
            assert_eq!(data["message"], read.message.as_ref());
            assert!(!data.to_string().contains("private detail"));

            let listed = list_error(&error);
            let data = listed.data.expect("list error data");
            assert_eq!(data["kind"], kind);
            assert_eq!(data["contract_version"], 1);
            assert!(data["recovery"].is_object());
            assert_eq!(data["side_effects"], "none_expected");
            assert_eq!(data["action"], "stash.resources.list");
            assert!(!data.to_string().contains("private detail"));
        }
    }

    #[test]
    fn resource_read_validation_auth_and_absence_are_non_enumerating() {
        let uri = "stash://me/files/01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let errors = [
            ToolError::InvalidParam {
                param: "uri".to_owned(),
                message: "invalid File Stash parameter".to_owned(),
            },
            forbidden(),
            ToolError::Sdk {
                sdk_kind: "not_found".to_owned(),
                message: "File Stash operation failed".to_owned(),
            },
        ];
        let responses = errors.map(|error| map_resource_read_error(&error, uri));
        for response in &responses {
            assert_eq!(response.code, ErrorCode::RESOURCE_NOT_FOUND);
            assert_eq!(response.message, "File Stash resource is unavailable");
            let data = response.data.as_ref().expect("read error data");
            assert_eq!(data["uri"], uri);
            assert_agent_contract(data, "not_found", "discovery", "rediscover");
            assert_eq!(
                serde_json::to_string(response).unwrap(),
                serde_json::to_string(&responses[0]).unwrap()
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn resource_snapshot_walks_beyond_the_service_page_limit() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
            .expect("secure temporary directory");
        let preferences = crate::config::FileStashPreferences {
            page_size: 2,
            ..crate::config::FileStashPreferences::default()
        };
        let runtime = Arc::new(
            crate::file_stash::FileStashRuntime::initialize_with_preferences(
                directory.path().join("stash"),
                preferences,
            )
            .await,
        );
        let store = runtime.store().await.expect("ready stash store");
        for index in 0..3 {
            let reservation = store
                .reserve_upload(
                    "principal-1".into(),
                    format!("file-{index}"),
                    format!("file-{index}"),
                    0,
                    i64::MAX,
                    u64::MAX,
                    u64::MAX,
                    10,
                )
                .await
                .expect("reserve");
            store
                .mark_blob_published(reservation.upload_id.clone())
                .await
                .expect("publish");
            store
                .commit_upload(reservation.upload_id)
                .await
                .expect("commit");
        }
        let service = FileStashService::new(
            Arc::clone(&runtime),
            Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            2,
            64,
        );
        let principal = PrincipalId::for_test("principal-1");
        let resources = collect_file_stash_resources(&service, &principal, 2, true)
            .await
            .expect("resources");
        assert_eq!(resources.len(), 3, "must not freeze the first service page");
        let page = rmcp::model::ListResourcesResult::with_all_items(resources);
        assert!(!serde_json::to_string(&page).unwrap().contains("data:image"));
        runtime.shutdown().await;
    }
}
