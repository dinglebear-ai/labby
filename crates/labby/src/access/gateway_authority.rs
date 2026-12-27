use std::time::{SystemTime, UNIX_EPOCH};

use labby_auth::VerifiedIdentity;
use labby_primitives::access::{
    ActionRef, Capability, InstallationId, OwnerScope, ResourceFamily, ResourceId, ResourceRef,
    TeamId,
};
use labby_runtime::authority::{AuthorityLease, AuthoritySafeBoundary};

use super::{
    AccessRuntime, AccessStore, ActionAuthoritySpec, AuthorityCeiling, AuthorityRequest,
    authorize_action,
};
use crate::dispatch::error::ToolError;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GatewayAuthorityClass {
    Public,
    PersonalManage,
    ScopedRead,
    ScopedManage,
    PlatformManage,
}

#[derive(Clone)]
pub(crate) struct GatewayActionAuthorization {
    store: AccessStore,
    identity: VerifiedIdentity,
    owner: OwnerScope,
    capability: Capability,
    /// The admitted decision, kept so it can be taken again later.
    request: AuthorityRequest,
    lease: AuthorityLease,
    action: String,
}

impl GatewayActionAuthorization {
    pub(crate) async fn validate_before_external_effect(&self) -> Result<(), ToolError> {
        let epochs = super::refresh_authority_epochs(
            &self.store,
            self.identity.clone(),
            self.owner.clone(),
            self.capability,
        )
        .await
        .map_err(|error| map_authority_error(&self.action, error))?;
        let now = now_millis()?;
        self.lease
            .validate_at(AuthoritySafeBoundary::BeforeExternalEffect, now, &epochs)
            .map_err(|_| denied())
    }

    /// Take the admission decision again from current durable facts.
    ///
    /// The lease only covers starting work: it expires after seconds, and any
    /// policy change in the installation retires it. Neither says that this
    /// caller lost authority, so a check after the work decides afresh and
    /// requires the same Principal, resource and capability as at admission.
    pub(crate) async fn confirm_current_authority(&self) -> Result<(), ToolError> {
        let current =
            authorize_action(&self.store, self.request.clone().reissued_at(now_millis()?))
                .await
                .map_err(|error| map_authority_error(&self.action, error))?;
        if current.binding() == self.lease.binding() {
            Ok(())
        } else {
            Err(denied())
        }
    }

    /// Fence response disclosure without misclassifying an executed mutation
    /// as a denial before dispatch. No operation result is retained here.
    pub(crate) async fn validate_after_external_effect(&self) -> Result<(), ToolError> {
        use labby_runtime::agent_error::{
            AgentErrorOrigin, AgentRecoveryAction, AgentRecoveryAdvice, AgentSameArgumentsRetry,
            AgentSideEffectRisk,
        };

        self.confirm_current_authority().await.map_err(|error| {
            ToolError::contract(
                "authority_changed",
                "Gateway authority could not be confirmed after the operation executed",
                serde_json::Map::from_iter([
                    ("service".into(), Value::String("gateway".into())),
                    ("action".into(), Value::String(self.action.clone())),
                    ("original_kind".into(), Value::String(error.kind().into())),
                ]),
                Some(AgentErrorOrigin::Policy),
                Some(AgentRecoveryAdvice {
                    action: AgentRecoveryAction::InspectAndEscalate,
                    same_arguments: AgentSameArgumentsRetry::Discouraged,
                    guidance: "Inspect current operation, credential, authorization, and connection state through an authorized operator before retrying; changes may already have committed. Confirm current caller authority before starting another operation.".into(),
                    retry_after_ms: None,
                }),
                Some(AgentSideEffectRisk::Possible),
            )
        })
    }
}

/// Gateway policy is team-manageable; host configuration and process/credential
/// lifecycle are installation authority. Unknown actions fail closed.
pub(crate) fn gateway_authority_class(action: &str) -> Option<GatewayAuthorityClass> {
    Some(match action {
        "help" | "schema" => GatewayAuthorityClass::Public,
        "gateway.oauth.authorize" => GatewayAuthorityClass::PersonalManage,
        "gateway.loadout.list"
        | "gateway.loadout.list_state"
        | "gateway.loadout.get"
        | "gateway.protected_route.list"
        | "gateway.protected_route.list_state"
        | "gateway.protected_route.get" => GatewayAuthorityClass::ScopedRead,
        action
            if action.starts_with("gateway.loadout.")
                || action.starts_with("gateway.protected_route.") =>
        {
            GatewayAuthorityClass::ScopedManage
        }
        action if action.starts_with("gateway.") => GatewayAuthorityClass::PlatformManage,
        _ => return None,
    })
}

/// OAuth transport scopes are only the outer admission ceiling. Team-scoped
/// policy actions are authorized by the domain evaluator below and therefore
/// must not be pre-emptively classified as platform-admin operations.
pub(crate) fn gateway_transport_requires_admin(action: &str) -> bool {
    matches!(
        gateway_authority_class(action),
        Some(GatewayAuthorityClass::PlatformManage)
    )
}

pub(crate) async fn prepare_gateway_action_params(
    authority: Option<&GatewayActionAuthorization>,
    action: &str,
    team_id: Option<&str>,
    params: Value,
    reserved_upstreams: &std::collections::BTreeSet<String>,
) -> Result<Value, ToolError> {
    if let Some(team) = team_id
        && crate::dispatch::gateway::team_scoped_gateway_action(action)
    {
        let grant = authority.ok_or_else(denied)?;
        crate::dispatch::gateway::validate_team_scoped_upstream_references(
            &grant.store,
            team,
            action,
            &params,
            reserved_upstreams,
        )
        .await?;
    }
    qualify_team_gateway_params(action, team_id, params)
}

fn qualify_team_gateway_params(
    action: &str,
    team_id: Option<&str>,
    mut params: Value,
) -> Result<Value, ToolError> {
    if team_id.is_some()
        && matches!(action, "gateway.add" | "gateway.update")
        && params
            .get("protected_route")
            .is_some_and(|change| !change.is_null())
    {
        return Err(ToolError::InvalidParam {
            param: "protected_route".into(),
            message: "Combined upstream and protected-route saves require installation scope. Use the separately scoped protected-route workflow for Team routes, then save the upstream without a protected_route mutation.".into(),
        });
    }
    if !matches!(
        gateway_authority_class(action),
        Some(GatewayAuthorityClass::ScopedRead | GatewayAuthorityClass::ScopedManage)
    ) {
        return Ok(params);
    }
    // Without a selected Team the action targets installation-wide policy,
    // which `authorize_gateway_action` gates on platform authority.
    let Some(team_id) = team_id else {
        return Ok(params);
    };
    TeamId::new(team_id).map_err(|_| denied())?;
    let prefix = format!("team:{team_id}:");
    qualify_named_fields(&mut params, &prefix);
    Ok(params)
}

pub(crate) fn gateway_runtime_subject(
    action: &str,
    team_id: Option<&str>,
    subject: Option<&str>,
) -> Option<String> {
    let subject = subject?;
    if matches!(
        gateway_authority_class(action),
        Some(GatewayAuthorityClass::ScopedRead | GatewayAuthorityClass::ScopedManage)
    ) {
        // Membership is checked before this point. All members of one Team
        // deliberately select its shared custodied credential, while sibling
        // teams retain distinct pool/cache identities.
        return team_id.map(|team| format!("team:{team}"));
    }
    Some(subject.to_owned())
}

fn qualify_named_fields(value: &mut Value, prefix: &str) {
    match value {
        Value::Object(object) => {
            // `team_id` is an authorization selector, not part of any Gateway
            // action schema. Consume it at this boundary so strict dispatch
            // deserializers do not reject otherwise-authorized MCP requests.
            object.remove("team_id");
            for (key, child) in object {
                if matches!(key.as_str(), "name" | "loadout") {
                    if let Some(name) = child.as_str() {
                        if !name.starts_with(prefix) {
                            *child = Value::String(format!("{prefix}{name}"));
                        }
                    } else {
                        // `loadout` is a string selector on read/delete actions,
                        // but an object containing its own `name` on create and
                        // update actions. Walk the object form instead of
                        // treating the key itself as a terminal field.
                        qualify_named_fields(child, prefix);
                    }
                } else {
                    qualify_named_fields(child, prefix);
                }
            }
        }
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| qualify_named_fields(value, prefix)),
        _ => {}
    }
}

pub(crate) fn filter_team_gateway_projection(team_id: Option<&str>, value: &mut Value) {
    let Some(team_id) = team_id else { return };
    let prefix = format!("team:{team_id}:");
    filter_projection(value, &prefix);
}

fn filter_projection(value: &mut Value, prefix: &str) -> bool {
    match value {
        Value::Array(values) => {
            values.retain_mut(|value| filter_projection(value, prefix));
            true
        }
        Value::Object(object) => {
            if let Some(name) = object
                .get_mut("name")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
            {
                if !name.starts_with(prefix) {
                    return false;
                }
                object.insert(
                    "name".into(),
                    Value::String(name[prefix.len()..].to_owned()),
                );
            }
            for child in object.values_mut() {
                filter_projection(child, prefix);
            }
            true
        }
        _ => true,
    }
}

pub(crate) async fn authorize_gateway_action(
    runtime: &AccessRuntime,
    identity: VerifiedIdentity,
    ceiling: AuthorityCeiling,
    installation_id: Option<&str>,
    team_id: Option<&str>,
    action: &str,
) -> Result<Option<GatewayActionAuthorization>, ToolError> {
    let mut class = gateway_authority_class(action).ok_or_else(denied)?;
    // Team policy without a selected Team is installation-wide policy: the
    // platform administrator (the installation owner) manages it by default.
    if team_id.is_none()
        && matches!(
            class,
            GatewayAuthorityClass::ScopedRead | GatewayAuthorityClass::ScopedManage
        )
    {
        class = GatewayAuthorityClass::PlatformManage;
    }
    if class == GatewayAuthorityClass::Public {
        return Ok(None);
    }
    // Every runtime-lifecycle failure shares the canonical mapping so all
    // surfaces agree on the kind, the caller-facing message, and the
    // server-side log level: a never-initialized store is a deterministic
    // setup gate, an integrity-blocked store is an ERROR-level outage.
    let store = runtime.store().await.map_err(|error| {
        crate::dispatch::access_errors::map_action_runtime_error("gateway", action, error)
    })?;
    let (owner, capability, resource_id) = match class {
        GatewayAuthorityClass::PersonalManage => {
            let owner = super::resolve_personal_owner(&store, identity.clone())
                .await
                .map_err(|error| map_authority_error(action, error))?;
            let resource_id = owner.id().to_owned();
            (owner, Capability::ScopeManage, resource_id)
        }
        GatewayAuthorityClass::ScopedRead | GatewayAuthorityClass::ScopedManage => {
            let team_id = team_id.ok_or_else(denied)?;
            let owner = OwnerScope::Team(TeamId::new(team_id).map_err(|_| denied())?);
            let capability = if class == GatewayAuthorityClass::ScopedRead {
                Capability::ScopeRead
            } else {
                Capability::ScopeManage
            };
            (owner, capability, team_id.to_owned())
        }
        GatewayAuthorityClass::PlatformManage => {
            let id = match installation_id {
                Some(id) => id.to_owned(),
                None => store
                    .installation_id()
                    .await
                    .map_err(|error| map_authority_error(action, error))?
                    .unwrap_or_else(|| "installation".into()),
            };
            (
                OwnerScope::Installation(InstallationId::new(&id).map_err(|_| denied())?),
                Capability::PlatformManage,
                id,
            )
        }
        GatewayAuthorityClass::Public => unreachable!(),
    };
    let action_ref = ActionRef::new("gateway", action).map_err(|_| denied())?;
    let resource = ResourceRef::new(
        owner.clone(),
        ResourceFamily::Gateway,
        ResourceId::new(resource_id).map_err(|_| denied())?,
    );
    let now = now_millis()?;
    let request = AuthorityRequest::new(
        identity.clone(),
        ActionAuthoritySpec::SCHEMA_VERSION,
        action_ref.clone(),
        resource,
        ceiling,
        None,
        now,
        vec![
            AuthoritySafeBoundary::BeforeDispatch,
            AuthoritySafeBoundary::BeforeExternalEffect,
        ],
        vec![ActionAuthoritySpec::new(
            action_ref,
            ResourceFamily::Gateway,
            capability,
        )],
    );
    let lease = authorize_action(&store, request.clone())
        .await
        .map_err(|error| map_authority_error(action, error))?;
    Ok(Some(GatewayActionAuthorization {
        store,
        identity,
        owner,
        capability,
        request,
        lease,
        action: action.to_owned(),
    }))
}

fn now_millis() -> Result<u64, ToolError> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| denied())?
            .as_millis(),
    )
    .map_err(|_| denied())
}

fn map_authority_error(action: &str, error: crate::access::AccessStoreError) -> ToolError {
    match error {
        crate::access::AccessStoreError::NotAuthorized
        | crate::access::AccessStoreError::IdentityUnavailable
        | crate::access::AccessStoreError::ProjectAccessUnavailable
        | crate::access::AccessStoreError::TeamUnavailable => denied(),
        other => {
            tracing::warn!(
                service = "gateway",
                action,
                error = %other,
                kind = "service_unavailable",
                "Gateway authorization could not be evaluated"
            );
            unavailable()
        }
    }
}

fn denied() -> ToolError {
    ToolError::Forbidden {
        message: "Gateway operation is not authorized".into(),
        required_scopes: Vec::new(),
    }
}

/// A store outage is not a denial: the caller retries, and the log carries
/// the typed cause.
fn unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "Gateway authority is temporarily unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_oauth_does_not_inherit_team_or_platform_authority() {
        assert!(!gateway_transport_requires_admin("gateway.oauth.authorize"));
        assert_eq!(
            gateway_runtime_subject("gateway.oauth.authorize", Some("team-a"), Some("caller")),
            Some("caller".into())
        );
        assert_eq!(
            qualify_team_gateway_params(
                "gateway.oauth.authorize",
                None,
                serde_json::json!({"upstream":"linear"})
            )
            .unwrap(),
            serde_json::json!({"upstream":"linear"})
        );
        assert!(gateway_transport_requires_admin("gateway.oauth.start"));
        assert!(gateway_transport_requires_admin("gateway.oauth.clear"));
    }

    #[test]
    fn team_policy_is_distinct_from_host_authority() {
        assert_eq!(
            gateway_authority_class("gateway.loadout.add"),
            Some(GatewayAuthorityClass::ScopedManage)
        );
        assert_eq!(
            gateway_authority_class("gateway.protected_route.get"),
            Some(GatewayAuthorityClass::ScopedRead)
        );
        for action in [
            "gateway.add",
            "gateway.update",
            "gateway.remove",
            "gateway.reload",
            "gateway.oauth.clear",
            "gateway.mcp.restart",
            "gateway.service_config.set",
        ] {
            assert_eq!(
                gateway_authority_class(action),
                Some(GatewayAuthorityClass::PlatformManage),
                "{action}"
            );
        }
        assert_eq!(
            gateway_authority_class("gateway.unknown"),
            Some(GatewayAuthorityClass::PlatformManage)
        );
        assert_eq!(gateway_authority_class("other.action"), None);
        assert!(!gateway_transport_requires_admin("gateway.loadout.add"));
        assert!(gateway_transport_requires_admin("gateway.add"));
    }

    fn static_bearer_identity() -> VerifiedIdentity {
        VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .unwrap()
    }

    async fn authorize_against(runtime: &AccessRuntime, action: &str) -> ToolError {
        authorize_gateway_action(
            runtime,
            static_bearer_identity(),
            AuthorityCeiling::trusted_local(),
            Some("installation"),
            None,
            action,
        )
        .await
        .err()
        .expect("authorization must fail without a ready access store")
    }

    /// Field report (v1.20.1, bearer-only): a never-initialized access store
    /// surfaced as a retryable upstream-transport outage. It is a setup gate.
    #[tokio::test]
    async fn uninitialized_access_store_reports_setup_required_not_an_outage() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("access.db");
        let runtime = AccessRuntime::initialize(path).await;
        assert!(matches!(
            runtime.status().await,
            crate::access::AccessRuntimeStatus::SetupRequired(_)
        ));

        for action in [
            "gateway.oauth.start",
            "gateway.oauth.status",
            "gateway.list",
            "gateway.mcp.list",
            "gateway.oauth.authorize",
            "gateway.loadout.list",
        ] {
            let error = if action.starts_with("gateway.loadout.") {
                authorize_gateway_action(
                    &runtime,
                    static_bearer_identity(),
                    AuthorityCeiling::trusted_local(),
                    Some("installation"),
                    Some("alpha"),
                    action,
                )
                .await
                .err()
                .unwrap()
            } else {
                authorize_against(&runtime, action).await
            };
            assert_eq!(error.kind(), "access_setup_required", "{action}");
            let envelope = error.to_agent_value();
            assert_eq!(envelope["origin"], "validation", "{action}");
            assert_eq!(envelope["side_effects"], "none_expected", "{action}");
            assert_eq!(envelope["recovery"]["action"], "start_dependency");
            assert_eq!(envelope["recovery"]["same_arguments"], "never");
            let message = envelope["message"].as_str().unwrap();
            assert!(message.contains("access setup is required"), "{message}");
        }
    }

    fn capture_logs() -> (crate::test_support::SharedBuf, tracing::Dispatch) {
        use tracing_subscriber::layer::SubscriberExt as _;
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        (logs, tracing::Dispatch::new(subscriber))
    }

    #[tokio::test]
    async fn public_gateway_action_is_allowed_on_an_uninitialized_store() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("access.db");
        let runtime = AccessRuntime::initialize(path).await;
        for action in ["help", "schema"] {
            let decision = authorize_gateway_action(
                &runtime,
                static_bearer_identity(),
                AuthorityCeiling::trusted_local(),
                Some("installation"),
                None,
                action,
            )
            .await
            .expect("public gateway actions never consult the access store");
            assert!(decision.is_none(), "{action}");
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn setup_required_log_names_the_gateway_action() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap().join("access.db");
        let runtime = AccessRuntime::initialize(path).await;

        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let (logs, dispatch) = capture_logs();
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        crate::test_support::rebuild_tracing_interest_cache();

        let error = authorize_against(&runtime, "gateway.mcp.list").await;
        assert_eq!(error.kind(), "access_setup_required");
        let output = crate::test_support::captured_logs(&logs);
        assert!(output.contains("access_setup_required"), "{output}");
        assert!(output.contains("gateway.mcp.list"), "{output}");
    }

    /// Integrity-class blocked stores share the canonical ERROR-level
    /// operator-action log instead of a local WARN.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn corrupt_access_store_logs_operator_action_at_error_level() {
        let runtime = AccessRuntime::blocked_for_test(crate::access::AccessBlockedReason::Corrupt);

        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let (logs, dispatch) = capture_logs();
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        crate::test_support::rebuild_tracing_interest_cache();

        let error = authorize_against(&runtime, "gateway.oauth.start").await;
        assert_eq!(error.kind(), "service_unavailable");
        let output = crate::test_support::captured_logs(&logs);
        assert!(output.contains("ERROR"), "{output}");
        assert!(output.contains("operator action required"), "{output}");
        assert!(output.contains("gateway.oauth.start"), "{output}");
    }

    #[tokio::test]
    async fn blocked_access_store_remains_a_service_outage() {
        for reason in [
            crate::access::AccessBlockedReason::Locked,
            crate::access::AccessBlockedReason::Corrupt,
            crate::access::AccessBlockedReason::Unavailable,
        ] {
            let runtime = AccessRuntime::blocked_for_test(reason);
            let error = authorize_against(&runtime, "gateway.oauth.start").await;
            assert_eq!(error.kind(), "service_unavailable", "{reason:?}");
            assert_eq!(error.user_message(), "access store is unavailable");
        }
    }

    #[test]
    fn atomic_gateway_save_rejects_selected_team_before_dispatch() {
        for action in ["gateway.add", "gateway.update"] {
            let params = serde_json::json!({"name":"platform-upstream", "protected_route":{"operation":"remove","name":"route"}});
            let error = qualify_team_gateway_params(action, Some("alpha"), params.clone())
                .expect_err("combined saves must not silently bypass Team route authority");
            assert_eq!(error.kind(), "invalid_param");
            assert_eq!(
                qualify_team_gateway_params(action, None, params.clone()).unwrap(),
                params
            );
            assert!(
                qualify_team_gateway_params(
                    action,
                    Some("alpha"),
                    serde_json::json!({"name":"platform-upstream"})
                )
                .is_ok()
            );
            assert!(
                qualify_team_gateway_params(
                    action,
                    Some("alpha"),
                    serde_json::json!({"name":"platform-upstream", "protected_route":null})
                )
                .is_ok()
            );
        }
    }

    /// The installation owner manages installation-wide routes and Loadouts
    /// without selecting a Team; anyone else still needs a Team.
    #[tokio::test]
    async fn owner_manages_installation_routes_without_a_team() {
        let directory = crate::access::test_support::secure_tempdir();
        let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
        runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(
                    static_bearer_identity(),
                    "Local",
                    "Default",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        for action in [
            "gateway.protected_route.list_state",
            "gateway.protected_route.add",
            "gateway.loadout.list",
        ] {
            let grant = authorize_gateway_action(
                &runtime,
                static_bearer_identity(),
                AuthorityCeiling::trusted_local(),
                None,
                None,
                action,
            )
            .await
            .unwrap_or_else(|error| panic!("{action}: {error:?}"));
            assert!(grant.is_some(), "{action}");
            let stranger = VerifiedIdentity::local_credential(
                labby_auth::Authenticator::StaticBearer,
                "static-bearer:stranger",
            )
            .unwrap();
            let error = authorize_gateway_action(
                &runtime,
                stranger,
                AuthorityCeiling::trusted_local(),
                None,
                None,
                action,
            )
            .await
            .err()
            .expect("a non-owner has no installation authority");
            assert_eq!(error.kind(), "forbidden", "{action}");
        }
        let params = serde_json::json!({"name":"route"});
        assert_eq!(
            qualify_team_gateway_params("gateway.protected_route.add", None, params.clone())
                .unwrap(),
            params
        );
    }

    /// Work may outlast the lease, and others may change policy meanwhile.
    /// Neither takes the caller's authority, so the outcome stays theirs.
    #[tokio::test]
    async fn finished_work_is_refused_only_when_authority_is_really_gone() {
        let directory = crate::access::test_support::secure_tempdir();
        let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
        runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(
                    static_bearer_identity(),
                    "Local",
                    "Default",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let store = runtime.store().await.unwrap();
        let admit = async |team: Option<&str>, action: &str| {
            authorize_gateway_action(
                &runtime,
                static_bearer_identity(),
                AuthorityCeiling::trusted_local(),
                None,
                team,
                action,
            )
            .await
            .unwrap()
            .unwrap()
        };
        let mut slow = admit(None, "gateway.add").await;
        let team = admit(Some("bootstrap-initial-team"), "gateway.loadout.add").await;
        let personal = admit(None, "gateway.oauth.authorize").await;

        store
            .create_team(
                crate::access::CreateTeamInput::new(static_bearer_identity(), "other", "Other")
                    .unwrap(),
            )
            .await
            .unwrap();
        let epochs = crate::access::refresh_authority_epochs(
            &store,
            static_bearer_identity(),
            slow.owner.clone(),
            slow.capability,
        )
        .await
        .unwrap();
        let now = now_millis().unwrap();
        slow.lease = AuthorityLease::new(
            slow.lease.binding().clone(),
            &epochs,
            now - 60_000,
            now - 30_000,
            [AuthoritySafeBoundary::BeforeExternalEffect],
        )
        .unwrap();
        for grant in [&slow, &team, &personal] {
            grant
                .validate_after_external_effect()
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", grant.action));
        }
        // Starting work still needs the unexpired, unchanged lease.
        assert_eq!(
            slow.validate_before_external_effect()
                .await
                .unwrap_err()
                .kind(),
            "forbidden"
        );

        store
            .execute_test_statement(
                "UPDATE platform_administrators SET status='revoked', revoked_at=11;
                 UPDATE groups SET status='suspended' WHERE group_id='bootstrap-initial-team';",
            )
            .await
            .unwrap();
        for grant in [&slow, &team] {
            let error = grant.validate_after_external_effect().await.unwrap_err();
            assert_eq!(error.kind(), "authority_changed", "{}", grant.action);
            assert_eq!(error.to_agent_value()["original_kind"], "forbidden");
        }
        personal.validate_after_external_effect().await.unwrap();
        store
            .execute_test_statement("UPDATE principals SET status='disabled', updated_at=12")
            .await
            .unwrap();
        assert_eq!(
            personal
                .validate_after_external_effect()
                .await
                .unwrap_err()
                .kind(),
            "authority_changed"
        );
    }

    /// The same sign-in may come to name another account while work runs. That
    /// account's authority does not cover what the first one started.
    #[tokio::test]
    async fn finished_work_belongs_to_the_principal_that_started_it() {
        let directory = crate::access::test_support::secure_tempdir();
        let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
        runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(
                    static_bearer_identity(),
                    "Local",
                    "Default",
                )
                .unwrap(),
            )
            .await
            .unwrap();
        let grant = authorize_gateway_action(
            &runtime,
            static_bearer_identity(),
            AuthorityCeiling::trusted_local(),
            None,
            None,
            "gateway.add",
        )
        .await
        .unwrap()
        .unwrap();
        runtime
            .store()
            .await
            .unwrap()
            .execute_test_statement(
                "INSERT INTO principals(principal_id,organization_id,kind,status,display_name,created_at,updated_at)
                   VALUES('second-admin','bootstrap-local','user','active',NULL,2,2);
                 INSERT INTO platform_administrators(principal_id,status,authority_epoch,granted_by,created_at,updated_at,revoked_at)
                   VALUES('second-admin','active',1,'bootstrap-owner',2,2,NULL);
                 UPDATE principal_links SET principal_id='second-admin';",
            )
            .await
            .unwrap();
        assert_eq!(
            grant
                .validate_after_external_effect()
                .await
                .unwrap_err()
                .kind(),
            "authority_changed"
        );
    }

    #[test]
    fn team_names_are_qualified_and_other_team_rows_are_removed() {
        let params = qualify_team_gateway_params(
            "gateway.loadout.add",
            Some("alpha"),
            serde_json::json!({"team_id":"alpha","loadout":{"name":"prod","upstreams":["shared"]}}),
        )
        .unwrap();
        assert_eq!(params["loadout"]["name"], "team:alpha:prod");
        assert!(params.get("team_id").is_none());

        let selector = qualify_team_gateway_params(
            "gateway.loadout.get",
            Some("alpha"),
            serde_json::json!({"loadout":"prod"}),
        )
        .unwrap();
        assert_eq!(selector["loadout"], "team:alpha:prod");
        let mut rows = serde_json::json!([{"name":"team:alpha:prod"},{"name":"team:beta:prod"}]);
        filter_team_gateway_projection(Some("alpha"), &mut rows);
        assert_eq!(rows, serde_json::json!([{"name":"prod"}]));
        assert_ne!(
            gateway_runtime_subject("gateway.loadout.get", Some("alpha"), Some("user")),
            gateway_runtime_subject("gateway.loadout.get", Some("beta"), Some("user")),
        );
        assert_eq!(
            gateway_runtime_subject("gateway.loadout.get", Some("alpha"), Some("first")),
            gateway_runtime_subject("gateway.loadout.get", Some("alpha"), Some("second")),
        );
    }
}
