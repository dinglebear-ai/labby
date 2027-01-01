use std::path::Path;
use std::process::Command;

use axum::http::{StatusCode, header};
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::support::{CleanupResult, LiveLabbyBuilder, LiveLabbyGuard, isolated_command};

pub(crate) const PROJECT_ID: &str = "bootstrap-default";
pub(crate) const LOADOUT_ID: &str = "production";
pub(crate) const ROUTE_ID: &str = "operator";
pub(crate) const RESOURCE: &str = "https://mcp.example.test/operator";
pub(crate) const PUBLIC_HOST: &str = "lab.example.test";
/// Every canonical inbound scope, so the bootstrap owner's transport ceiling
/// admits platform capabilities in the two-principal authority harness.
pub(crate) const AUTHORITY_SCOPES: &[&str] = &["lab:read", "lab", "lab:admin"];
/// Credential identifier the auth layer assigns to the configured static bearer.
const STATIC_BEARER_CREDENTIAL_ID: &str = "static-bearer:primary";

pub(crate) fn policy(scopes: &[&str]) -> String {
    policy_for_loadout(scopes, LOADOUT_ID)
}

/// [`policy`] whose route also serves Code Mode and the caller's own Stash,
/// which a route that belongs to a project does not.
pub(crate) fn stash_policy(scopes: &[&str]) -> String {
    policy(scopes)
        .replace(
            r#"services = ["gateway"]"#,
            "services = [\"gateway\", \"stash\"]\nexpose_code_mode = true",
        )
        .replace(&format!("project_id = \"{PROJECT_ID}\"\n"), "")
}

pub(crate) fn policy_for_loadout(scopes: &[&str], loadout_id: &str) -> String {
    let scopes = scopes
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"
[[loadouts]]
name = "{loadout_id}"
upstreams = []
services = ["gateway"]

[[protected_mcp_routes]]
name = "{ROUTE_ID}"
enabled = true
public_host = "mcp.example.test"
public_path = "/operator"
scopes = [{scopes}]

[protected_mcp_routes.target]
kind = "gateway_subset"
project_id = "{PROJECT_ID}"
loadout = "{loadout_id}"
"#
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublicIdentity {
    pub(crate) issuer: String,
    pub(crate) subject: String,
    pub(crate) project_id: String,
    pub(crate) loadout_id: String,
    pub(crate) route_id: String,
    pub(crate) scopes: Vec<String>,
    pub(crate) credential_id: String,
    pub(crate) credential_generation: u64,
    pub(crate) resource: String,
    pub(crate) audience: String,
    pub(crate) expires_at: u64,
}

pub(crate) struct BrowserSession {
    pub(crate) cookie: String,
    pub(crate) csrf: String,
    pub(crate) expires_at: u64,
}

impl BrowserSession {
    fn exact_secret_canaries(&self) -> [String; 3] {
        let cookie_value = self
            .cookie
            .split_once('=')
            .map_or(self.cookie.as_str(), |(_, value)| value);
        [
            self.cookie.clone(),
            cookie_value.to_owned(),
            self.csrf.clone(),
        ]
    }
}

pub(crate) struct LiveIdentity {
    guard: Option<LiveLabbyGuard>,
    owned: tempfile::TempDir,
    client: reqwest::Client,
    proof: String,
    manifest: Value,
    credential: String,
    static_token: String,
    seeded_canary: String,
    retained_evidence: std::path::PathBuf,
    pub(crate) prepare_id: String,
    pub(crate) identity: PublicIdentity,
    pub(crate) session: Option<BrowserSession>,
    session_secret_canaries: Vec<String>,
    journal: Vec<String>,
}

impl LiveIdentity {
    pub(crate) async fn bootstrap(subject: &str) -> Result<Self, String> {
        Self::bootstrap_with_ttl(subject, 300).await
    }

    pub(crate) async fn bootstrap_with_ttl(subject: &str, ttl: u64) -> Result<Self, String> {
        Self::bootstrap_with_policy(subject, ttl, &policy(&["lab:read"])).await
    }

    pub(crate) async fn bootstrap_with_policy(
        subject: &str,
        ttl: u64,
        policy_text: &str,
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout(
            subject,
            ttl,
            policy_text,
            PUBLIC_HOST,
            LOADOUT_ID,
            &["lab:read"],
        )
        .await
    }

    pub(crate) async fn bootstrap_with_binding(
        subject: &str,
        issuer_host: &str,
        loadout_id: &str,
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout(
            subject,
            300,
            &policy_for_loadout(&["lab:read"], loadout_id),
            issuer_host,
            loadout_id,
            &["lab:read"],
        )
        .await
    }

    /// Issue the credential only after its complete bound policy is installed.
    pub(crate) async fn bootstrap_with_policy_and_scopes(
        subject: &str,
        policy_text: &str,
        scopes: &[&str],
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_scopes_and_env(subject, policy_text, scopes, &[]).await
    }

    pub(crate) async fn bootstrap_with_policy_scopes_and_env(
        subject: &str,
        policy_text: &str,
        scopes: &[&str],
        daemon_env: &[(&str, &str)],
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout_and_env(
            subject,
            300,
            policy_text,
            PUBLIC_HOST,
            LOADOUT_ID,
            scopes,
            daemon_env,
        )
        .await
    }

    pub(crate) async fn bootstrap_with_scopes(
        subject: &str,
        scopes: &[&str],
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout(
            subject,
            300,
            &policy(scopes),
            PUBLIC_HOST,
            LOADOUT_ID,
            scopes,
        )
        .await
    }

    /// Executable snippet runtime behind a raw, explicitly scoped MCP route.
    /// The owner credential has the same complete transport ceiling as the
    /// authority harness, while this Loadout publishes only Gateway and Snippets.
    /// This is an operator service route: Project-bound routes intentionally
    /// admit only exact published asset execution, not native snippet dispatch.
    pub(crate) async fn bootstrap_snippet_receipt_harness(subject: &str) -> Result<Self, String> {
        let mut config = policy(AUTHORITY_SCOPES).replacen(
            "services = [\"gateway\"]",
            "services = [\"gateway\", \"snippets\"]\nexpose_code_mode = false",
            1,
        );
        // Keep the credential's verified route/resource/Loadout binding, but do
        // not opt native operator tools into the Project AssetUse execution seam.
        config = config.replacen(&format!("project_id = \"{PROJECT_ID}\"\n"), "", 1);
        config.push_str("\n[code_mode]\nenabled = true\n");
        Self::bootstrap_with_policy_issuer_and_loadout(
            subject,
            300,
            &config,
            PUBLIC_HOST,
            LOADOUT_ID,
            AUTHORITY_SCOPES,
        )
        .await
    }

    /// Bootstrap a two-principal authority harness.
    ///
    /// The product credential minted by the bootstrap proof is the
    /// installation owner (`bootstrap-owner`: platform administrator and owner
    /// of `bootstrap-initial-team`), issued with the full canonical scope set so
    /// its transport ceiling admits every capability. The daemon also serves a
    /// static bearer that maps to no principal until
    /// [`Self::provision_stranger_behind_static_bearer`] binds it to a distinct
    /// non-admin principal.
    pub(crate) async fn bootstrap_authority_harness(subject: &str) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout(
            subject,
            300,
            &policy(AUTHORITY_SCOPES),
            PUBLIC_HOST,
            LOADOUT_ID,
            AUTHORITY_SCOPES,
        )
        .await
    }

    async fn bootstrap_with_policy_issuer_and_loadout(
        subject: &str,
        ttl: u64,
        policy_text: &str,
        issuer_host: &str,
        loadout_id: &str,
        prepare_scopes: &[&str],
    ) -> Result<Self, String> {
        Self::bootstrap_with_policy_issuer_and_loadout_and_env(
            subject,
            ttl,
            policy_text,
            issuer_host,
            loadout_id,
            prepare_scopes,
            &[],
        )
        .await
    }

    async fn bootstrap_with_policy_issuer_and_loadout_and_env(
        subject: &str,
        ttl: u64,
        policy_text: &str,
        issuer_host: &str,
        loadout_id: &str,
        prepare_scopes: &[&str],
        daemon_env: &[(&str, &str)],
    ) -> Result<Self, String> {
        let parent = std::env::temp_dir().join("labby-live-e2e");
        std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        let owned = tempfile::Builder::new()
            .prefix("identity-")
            .tempdir_in(parent)
            .map_err(|e| e.to_string())?;
        let root = owned.path().canonicalize().map_err(|e| e.to_string())?;
        let prepared =
            prepare_with_loadout_and_scopes(&root, subject, ttl, loadout_id, prepare_scopes)?;
        let prepare_id = required(&prepared, "prepare_id")?.to_owned();
        let bundle: Value = serde_json::from_slice(
            &std::fs::read(root.join("proof.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let proof = required(&bundle, "proof")?.to_owned();
        let manifest = bundle.get("manifest").cloned().ok_or("missing manifest")?;
        let credential =
            std::fs::read_to_string(root.join("credential.txt")).map_err(|e| e.to_string())?;
        let static_token = format!("identity-static-{}", ulid::Ulid::new());
        let seeded_canary = format!("identity-canary-{}", ulid::Ulid::new());
        let mut builder = LiveLabbyBuilder::new()
            .existing_root(&root)
            .config(policy_text)
            .env("LABBY_MCP_HTTP_TOKEN", &static_token)
            .env("LABBY_WEB_UI_AUTH_DISABLED", "false")
            .env("LABBY_PUBLIC_URL", format!("https://{issuer_host}"))
            .env("LABBY_IDENTITY_CANARY", &seeded_canary);
        for (key, value) in daemon_env {
            builder = builder.env(*key, *value);
        }
        let mut guard = builder.start().await?;
        let retained_evidence = std::env::temp_dir()
            .join("labby-live-e2e-evidence")
            .join(format!("{}.json", guard.identity().run_id));
        let client = identity_http_client(std::time::Duration::from_secs(10))?;
        let base = guard.connection().base_url.clone();
        let consumed = client
            .post(format!("{base}/auth/bootstrap/consume"))
            .header("x-labby-bootstrap-proof", &proof)
            .json(&manifest)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if consumed.status() != StatusCode::OK {
            return Err(format!("consume denied: {}", consumed.status()));
        }
        let introspection = introspect_with(&client, &base, &credential).await?;
        if introspection.0 != StatusCode::OK {
            return Err(format!("introspection denied: {}", introspection.0));
        }
        let body = introspection.1;
        let credential_id = required(&body, "credential_id")?.to_owned();
        let identity = PublicIdentity {
            issuer: required(&manifest, "canonical_issuer")?.into(),
            subject: required(&manifest, "subject")?.into(),
            project_id: required(&body, "project_id")?.into(),
            loadout_id: required(&body, "loadout_id")?.into(),
            route_id: required(&body, "route_id")?.into(),
            scopes: body["scopes"]
                .as_array()
                .ok_or("missing scopes")?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            credential_id: credential_id.clone(),
            credential_generation: required_u64(&body, "credential_generation")?,
            resource: required(&body, "resource")?.into(),
            audience: required(&body, "audience")?.into(),
            expires_at: required_u64(&body, "expires_at")?,
        };
        // The generic process guard stops the daemon before it runs registered
        // revocations. Register the shipped offline recovery path so timeout or
        // panic teardown still revokes this run's exact prepare and removes its
        // secret outputs before the caller-owned installation disappears.
        let mut recovery = installation_command(&root);
        recovery.args([
            "auth",
            "bootstrap",
            "recover",
            "--prepare-id",
            &prepare_id,
            "--revoke",
            "--json",
        ]);
        guard.register_credential_session(
            format!("bootstrap:{prepare_id}:{credential_id}"),
            recovery,
            vec![root.join("credential.txt"), root.join("proof.json")],
        )?;
        Ok(Self {
            guard: Some(guard),
            owned,
            client,
            proof,
            manifest,
            credential,
            static_token,
            seeded_canary,
            retained_evidence,
            prepare_id: prepare_id.clone(),
            identity,
            session: None,
            session_secret_canaries: Vec::new(),
            journal: vec![prepare_id, credential_id],
        })
    }

    pub(crate) fn root(&self) -> &Path {
        self.owned.path()
    }

    /// Read bounded owner diagnostics before teardown removes the fixture root.
    /// Credentials are redacted before the final output cap is applied.
    pub(crate) fn diagnostic_daemon_evidence(&mut self) -> String {
        let canaries = self.exact_secret_canaries();
        let Some(guard) = self.guard.as_mut() else {
            return "owner_process_status=unavailable (fixture already finalized)".into();
        };
        let status = match guard.diagnostic_exit_status() {
            Ok(Some(status)) => format!("exited ({status})"),
            Ok(None) => "running".into(),
            Err(kind) => format!("unavailable ({kind:?})"),
        };
        safe_daemon_evidence(
            &format!(
                "owner_process_status={status} (guardian on supervised Unix runs)\n{}",
                guard.diagnostic_log_tail()
            ),
            &canaries,
        )
    }

    /// Provision an active same-organization Stash recipient through the
    /// shared live-identity fixture boundary. Tests should not duplicate the
    /// access-store schema or bootstrap-owner identifiers.
    pub(crate) async fn provision_stash_recipient(
        &self,
        principal_id: &str,
        display_name: &str,
    ) -> Result<(), String> {
        labby::testkit::provision_file_stash_recipient(
            self.root().join("labby-home/access.db"),
            self.identity.credential_id.clone(),
            principal_id.to_owned(),
            display_name.to_owned(),
            STATIC_BEARER_CREDENTIAL_ID.to_owned(),
        )
        .await
    }

    /// Bind this daemon's static bearer to a distinct principal that holds no
    /// platform administration, Team membership, or Project membership.
    ///
    /// The binding goes through the production-owned `labby::testkit` seam
    /// (the same `AccessStore` authority and schema validation the product
    /// uses); the test never writes access-store rows itself. Afterwards
    /// [`Self::static_token_for_request`] is a bearer for that non-admin
    /// principal while [`Self::credential_for_request`] remains the owner.
    pub(crate) async fn provision_stranger_behind_static_bearer(
        &self,
        principal_id: &str,
        display_name: &str,
    ) -> Result<(), String> {
        self.provision_stash_recipient(principal_id, display_name)
            .await
    }
    pub(crate) fn base(&self) -> &str {
        &self
            .guard
            .as_ref()
            .expect("active identity")
            .connection()
            .base_url
    }
    pub(crate) fn credential_for_request(&self) -> &str {
        &self.credential
    }
    pub(crate) fn static_token_for_request(&self) -> &str {
        &self.static_token
    }
    pub(crate) fn owned_ids(&self) -> &[String] {
        &self.journal
    }
    pub(crate) fn retained_evidence(&self) -> &Path {
        &self.retained_evidence
    }

    pub(crate) fn exact_secret_canaries(&self) -> Vec<String> {
        let mut canaries = vec![
            self.credential.clone(),
            self.proof.clone(),
            self.seeded_canary.clone(),
            self.static_token.clone(),
        ];
        canaries.extend(self.session_secret_canaries.iter().cloned());
        if let Some(session) = &self.session {
            canaries.extend(session.exact_secret_canaries());
        }
        canaries.retain(|canary| !canary.is_empty());
        canaries.sort();
        canaries.dedup();
        canaries
    }

    pub(crate) async fn exercise_timeout(&mut self) -> Result<(), String> {
        self.guard
            .as_mut()
            .expect("active identity")
            .run_with_timeout(
                std::time::Duration::from_millis(10),
                std::future::pending::<()>(),
            )
            .await
    }

    pub(crate) async fn introspect(&self) -> Result<(StatusCode, Value), String> {
        introspect_with(&self.client, self.base(), &self.credential).await
    }

    pub(crate) async fn repeat_consume(&self) -> Result<StatusCode, String> {
        Ok(self
            .client
            .post(format!("{}/auth/bootstrap/consume", self.base()))
            .header("x-labby-bootstrap-proof", &self.proof)
            .json(&self.manifest)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .status())
    }

    pub(crate) async fn consume_with_manifest(
        &self,
        manifest: Value,
    ) -> Result<StatusCode, String> {
        Ok(self
            .client
            .post(format!("{}/auth/bootstrap/consume", self.base()))
            .header("x-labby-bootstrap-proof", &self.proof)
            .json(&manifest)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .status())
    }

    pub(crate) fn manifest(&self) -> &Value {
        &self.manifest
    }

    pub(crate) async fn protected_mcp_initialize(&self) -> Result<StatusCode, String> {
        self.protected_mcp_initialize_with(&self.credential).await
    }

    pub(crate) async fn protected_mcp_initialize_with(
        &self,
        token: &str,
    ) -> Result<StatusCode, String> {
        let request = self.protected_mcp_post(&self.client);
        initialize(request, token, "protected MCP initialize").await
    }

    /// A request to the protected route, which still needs a credential.
    pub(crate) fn protected_mcp_post(&self, client: &reqwest::Client) -> reqwest::RequestBuilder {
        client
            .post(format!("{}/operator", self.base()))
            .header(header::HOST, "mcp.example.test")
    }

    /// Present the credential at Labby's own `/mcp` instead of its route.
    pub(crate) async fn main_mcp_initialize(&self) -> Result<StatusCode, String> {
        let request = self.client.post(format!("{}/mcp", self.base()));
        initialize(request, &self.credential, "main MCP initialize").await
    }

    pub(crate) async fn introspect_token(&self, token: &str) -> Result<StatusCode, String> {
        Ok(self
            .client
            .get(format!("{}/v1/access/credentials/self", self.base()))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .status())
    }

    pub(crate) async fn create_session(&mut self) -> Result<(), String> {
        let response = self
            .client
            .post(format!("{}/auth/local-session", self.base()))
            .header(header::HOST, PUBLIC_HOST)
            .header(header::ORIGIN, format!("https://{PUBLIC_HOST}"))
            .bearer_auth(&self.credential)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != StatusCode::CREATED {
            return Err(format!("session denied: {}", response.status()));
        }
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .ok_or("missing session cookie")?
            .to_owned();
        let body: Value = response.json().await.map_err(|e| e.to_string())?;
        let csrf = required(&body, "csrf_token")?.to_owned();
        let expires_at = required_u64(&body, "expires_at")?;
        self.journal
            .push(format!("session:{}", sha256_short(cookie.as_bytes())));
        // Earlier session values can still appear in retained failure evidence
        // after a new session is issued. Keep them in this owner's audit set.
        if let Some(previous) = self.session.take() {
            self.session_secret_canaries
                .extend(previous.exact_secret_canaries());
        }
        self.session = Some(BrowserSession {
            cookie,
            csrf,
            expires_at,
        });
        Ok(())
    }

    pub(crate) async fn browser_catalog(&self, csrf: Option<&str>) -> Result<StatusCode, String> {
        Ok(self.browser_catalog_response(csrf).await?.0)
    }

    pub(crate) async fn browser_catalog_response(
        &self,
        csrf: Option<&str>,
    ) -> Result<(StatusCode, Value), String> {
        let session = self.session.as_ref().ok_or("session absent")?;
        let mut request = self
            .client
            .get(format!("{}/v1/catalog", self.base()))
            .header(header::COOKIE, &session.cookie);
        if let Some(csrf) = csrf {
            request = request.header("x-csrf-token", csrf);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let body = response.json().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    pub(crate) async fn bearer_catalog_response(&self) -> Result<(StatusCode, Value), String> {
        let response = self
            .client
            .get(format!("{}/v1/catalog", self.base()))
            .bearer_auth(&self.credential)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let body = response.json().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    pub(crate) async fn logout(&self, csrf: &str) -> Result<StatusCode, String> {
        let session = self.session.as_ref().ok_or("session absent")?;
        Ok(self
            .client
            .delete(format!("{}/auth/local-session", self.base()))
            .header(header::HOST, PUBLIC_HOST)
            .header(header::ORIGIN, format!("https://{PUBLIC_HOST}"))
            .header(header::COOKIE, &session.cookie)
            .header("x-csrf-token", csrf)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .status())
    }

    pub(crate) async fn restart(&mut self) -> Result<(), String> {
        self.guard
            .as_mut()
            .expect("active identity")
            .restart()
            .await
    }

    pub(crate) async fn replace_policy_and_restart(&mut self, config: &str) -> Result<(), String> {
        std::fs::write(self.owned.path().join("labby-home/config.toml"), config)
            .map_err(|e| e.to_string())?;
        self.restart().await
    }

    pub(crate) async fn revoke(&self) -> Result<StatusCode, String> {
        self.revoke_id(&self.identity.credential_id).await
    }

    pub(crate) async fn revoke_id(&self, credential_id: &str) -> Result<StatusCode, String> {
        let response = self
            .client
            .delete(format!(
                "{}/v1/access/credentials/{}",
                self.base(),
                credential_id
            ))
            .bearer_auth(&self.credential)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        checked_identity_response(response, "credential revocation").await
    }

    /// Issue a real client-generated equal-or-narrower credential through the
    /// shipped lifecycle endpoint. The returned secret exists only in caller
    /// memory and is registered by the caller's scenario journal.
    pub(crate) async fn issue_narrower_credential(
        &self,
        scopes: &[&str],
    ) -> Result<(String, String), String> {
        Self::issue_narrower_at(
            self.base(),
            &self.credential,
            &self.identity,
            &scopes
                .iter()
                .map(|scope| (*scope).to_owned())
                .collect::<Vec<_>>(),
        )
        .await
    }

    pub(crate) async fn issue_narrower_at(
        base: &str,
        source_credential: &str,
        identity: &PublicIdentity,
        scopes: &[String],
    ) -> Result<(String, String), String> {
        let credential_id = ulid::Ulid::new().to_string();
        let seed = format!("{}:{}", credential_id, ulid::Ulid::new());
        let secret: [u8; 32] = Sha256::digest(seed.as_bytes()).into();
        let wire = format!(
            "{}{}_{}",
            labby_primitives::product_credential::PRODUCT_CREDENTIAL_PREFIX,
            credential_id,
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret)
        );
        let digest = hex::encode(Sha256::digest(wire.as_bytes()));
        let expires_at = identity.expires_at.saturating_sub(1);
        let client = identity_http_client(std::time::Duration::from_secs(10))?;
        let response = client
            .post(format!("{base}/v1/access/credentials"))
            .bearer_auth(source_credential)
            .json(&json!({
                "credential_id": credential_id,
                "credential_digest_hex": digest,
                "project_id": identity.project_id,
                "route_id": identity.route_id,
                "resource": identity.resource,
                "audience": identity.audience,
                "scopes": scopes,
                "expires_at": expires_at,
                "idempotency_key": format!("parity-issue-{credential_id}")
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != StatusCode::CREATED {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!("credential issue denied: {status}: {body}"));
        }
        Ok((credential_id, wire))
    }

    pub(crate) async fn cleanup(mut self) -> Result<CleanupResult, String> {
        let session = self.session.as_ref().map(|session| session.cookie.clone());
        let secret_canaries = self.exact_secret_canaries();
        let secret_canaries = secret_canaries
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut failures = Vec::new();
        match self
            .client
            .post(format!("{}/auth/bootstrap/cleanup", self.base()))
            .header("x-labby-bootstrap-proof", &self.proof)
            .json(&json!({"prepare_id": self.prepare_id}))
            .send()
            .await
        {
            Ok(response) if response.status() == StatusCode::OK => {}
            Ok(response) => failures.push(format!("cleanup denied: {}", response.status())),
            Err(error) => failures.push(format!("cleanup request failed: {error}")),
        }
        match self.introspect().await {
            Ok((StatusCode::UNAUTHORIZED, _)) => {}
            Ok((status, _)) => failures.push(format!("credential survived cleanup: {status}")),
            Err(error) => failures.push(format!("credential denial check failed: {error}")),
        }
        if let Some(cookie) = session {
            match self
                .client
                .get(format!("{}/v1/catalog", self.base()))
                .header(header::COOKIE, cookie)
                .send()
                .await
            {
                Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {}
                Ok(response) => failures.push(format!(
                    "browser session survived cleanup: {}",
                    response.status()
                )),
                Err(error) => failures.push(format!("session denial check failed: {error}")),
            }
        }
        for path in ["credential.txt", "proof.json"] {
            if self.owned.path().join(path).exists() {
                failures.push(format!("bootstrap secret output survived cleanup: {path}"));
            }
        }
        let mut guard = self.guard.take().expect("active identity");
        // Successful online cleanup above already proves credential/session
        // denial. Settle only that exact guard, after fallible output-absence
        // verification, rather than repeating a non-idempotent offline revoke.
        if failures.is_empty()
            && let Err(error) = guard.confirm_credential_session_revoked(&format!(
                "bootstrap:{}:{}",
                self.prepare_id, self.identity.credential_id,
            ))
        {
            failures.push(error);
        }
        let revocation_verified = failures.is_empty();
        let result = guard.finish().await;
        failures.extend(result.failures.iter().cloned());
        if let Err(error) =
            remove_private_auth_store_fixture(self.owned.path(), revocation_verified, &result)
        {
            failures.push(error);
        }
        if let Err(error) = scan_secrets(self.owned.path(), &secret_canaries) {
            failures.push(error);
        }
        if let Err(error) = scan_files(
            std::slice::from_ref(&self.retained_evidence),
            &secret_canaries,
        ) {
            failures.push(error);
        }
        if failures.is_empty() {
            Ok(result)
        } else {
            Err(failures.join("; "))
        }
    }
}

async fn initialize(
    request: reqwest::RequestBuilder,
    token: &str,
    operation: &str,
) -> Result<StatusCode, String> {
    let response = request
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::CONTENT_TYPE, "application/json")
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"live-identity","version":"1"}}
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    checked_identity_response(response, operation).await
}

async fn checked_identity_response(
    mut response: reqwest::Response,
    operation: &str,
) -> Result<StatusCode, String> {
    let status = response.status();
    if status.is_server_error() {
        // Keep the first failure observable without retrying. Only bounded,
        // classified response diagnostics are safe in assertion output.
        let mut body = Vec::new();
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
                if body.len() + chunk.len() > 16 * 1024 {
                    return Err(());
                }
                body.extend_from_slice(&chunk);
            }
            Ok::<_, ()>(())
        })
        .await;
        let diagnostic = if matches!(read, Ok(Ok(()))) {
            identity_failure_class(&body)
        } else {
            "response body unavailable or exceeded diagnostic budget"
        };
        return Err(format!("{operation} returned {status}: {diagnostic}"));
    }
    Ok(status)
}

fn identity_failure_class(body: &[u8]) -> &'static str {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return "non-JSON backend failure";
    };
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.contains("product credential verification is unavailable") {
        "product credential verification unavailable"
    } else if message.contains("project session authorization is unavailable") {
        "project session authorization unavailable"
    } else if message.contains("scoped") && message.contains("not mounted")
        || message.contains("gateway subset service is not mounted")
    {
        "gateway subset router not mounted"
    } else if message.contains("gateway subset service failed") {
        "gateway subset service failed"
    } else if message.contains("backend request failed") {
        "backend transport request failed"
    } else {
        "unclassified JSON backend failure"
    }
}

const OWNER_DIAGNOSTIC_BYTES: usize = 8192;
const OWNER_DIAGNOSTIC_OMITTED: &str = "\n[older daemon evidence omitted]\n";

fn safe_daemon_evidence(value: &str, canaries: &[String]) -> String {
    let mut value = LiveLabbyGuard::sanitize_diagnostic(value);
    for canary in canaries.iter().filter(|canary| !canary.is_empty()) {
        value = value.replace(canary, "[REDACTED]");
    }
    if value.len() > OWNER_DIAGNOSTIC_BYTES {
        // Keep the status prefix and newest daemon stderr, cutting only after
        // secret redaction and at UTF-8 boundaries.
        let prefix_end = value.find('\n').unwrap_or(0).min(256);
        let mut prefix_end = prefix_end;
        while !value.is_char_boundary(prefix_end) {
            prefix_end -= 1;
        }
        let mut start = value
            .len()
            .saturating_sub(OWNER_DIAGNOSTIC_BYTES - prefix_end - OWNER_DIAGNOSTIC_OMITTED.len());
        while !value.is_char_boundary(start) {
            start += 1;
        }
        value = format!(
            "{}{OWNER_DIAGNOSTIC_OMITTED}{}",
            &value[..prefix_end],
            &value[start..]
        );
    }
    value
}

impl Drop for LiveIdentity {
    fn drop(&mut self) {
        if self.guard.is_none() {
            return;
        }
        // Best-effort online revocation runs while the daemon and installation
        // root are still alive. Explicit `cleanup` performs the full verified path.
        if let Err(error) = synchronous_cleanup_request(self.base(), &self.proof, &self.prepare_id)
        {
            eprintln!("live identity owned cleanup was not acknowledged: {error}");
        }
    }
}

pub(crate) fn prepare(root: &Path, subject: &str, ttl: u64) -> Result<Value, String> {
    prepare_with_loadout(root, subject, ttl, LOADOUT_ID)
}

pub(crate) fn prepare_with_loadout(
    root: &Path,
    subject: &str,
    ttl: u64,
    loadout_id: &str,
) -> Result<Value, String> {
    prepare_with_loadout_and_scopes(root, subject, ttl, loadout_id, &["lab:read"])
}

pub(crate) fn prepare_with_loadout_and_scopes(
    root: &Path,
    subject: &str,
    ttl: u64,
    loadout_id: &str,
    scopes: &[&str],
) -> Result<Value, String> {
    let mut command = installation_command(root);
    command
        .args(["auth", "bootstrap", "prepare", "--proof-file"])
        .arg(root.join("proof.json"))
        .arg("--credential-file")
        .arg(root.join("credential.txt"))
        .args([
            "--organization-name",
            "Hermetic Org",
            "--project-name",
            "Hermetic Project",
            "--subject",
            subject,
            "--loadout-id",
            loadout_id,
            "--route-id",
            ROUTE_ID,
            "--resource",
            RESOURCE,
            "--ttl",
            &ttl.to_string(),
        ]);
    for scope in scopes {
        command.args(["--scope", scope]);
    }
    let output = command.arg("--json").output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

pub(crate) fn recover(root: &Path, prepare_id: &str, revoke: bool) -> Result<Value, String> {
    let mut command = installation_command(root);
    command.args(["auth", "bootstrap", "recover", "--prepare-id", prepare_id]);
    if revoke {
        command.arg("--revoke");
    }
    let output = command.arg("--json").output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

fn installation_command(root: &Path) -> Command {
    let home = root.join("home");
    let labby_home = root.join("labby-home");
    for path in [&home, &labby_home, &root.join("tmp"), &root.join("logs")] {
        std::fs::create_dir_all(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    #[cfg(windows)]
    {
        let handle = labby_winjob::fs::open_directory(&labby_home).unwrap();
        labby_winjob::fs::harden_private_directory_dacl(&labby_home, &handle).unwrap();
        labby_winjob::fs::set_created_owner(&labby_home, &handle, true).unwrap();
        labby_winjob::fs::verify_private_directory_dacl(&handle).unwrap();
    }
    let mut command = isolated_command(&home);
    command
        .env("LABBY_HOME", labby_home)
        .env("LABBY_LOG_DIR", root.join("logs"))
        .env("TMPDIR", root.join("tmp"));
    command
}

// Bound both response headers and bodies; a stalled auth handler must let the
// live test fail and enter its owned daemon/credential cleanup path.
fn identity_http_client(timeout: std::time::Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())
}

async fn introspect_with(
    client: &reqwest::Client,
    base: &str,
    token: &str,
) -> Result<(StatusCode, Value), String> {
    let response = client
        .get(format!("{base}/v1/access/credentials/self"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let body = response.json().await.unwrap_or(Value::Null);
    Ok((status, body))
}
fn required<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing {key}"))
}
fn required_u64(value: &Value, key: &str) -> Result<u64, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing {key}"))
}
fn sha256_short(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(bytes))[..16].to_owned()
}

fn remove_private_auth_store_fixture(
    root: &Path,
    revocation_verified: bool,
    cleanup: &CleanupResult,
) -> Result<(), String> {
    if !revocation_verified || !cleanup.is_clean() || !(cleanup.graceful || cleanup.forced) {
        return Err(
            "private auth fixture cleanup requires verified revocation and stopped daemon".into(),
        );
    }
    let home = root.join("labby-home");
    match std::fs::symlink_metadata(&home) {
        Ok(metadata) if metadata.is_dir() && !metadata.is_symlink() => {}
        Ok(_) => return Err("private auth fixture home must be a real directory".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("inspect private auth fixture home: {error}")),
    }
    // SqliteStore deliberately persists session CSRF values. DELETE revokes
    // their authority but need not erase old SQLite/WAL pages. These exact
    // run-owned private inputs are disposable only after revocation and stop;
    // every other home file, log, report, and screenshot remains fully scanned.
    for name in ["auth.db", "auth.db-wal", "auth.db-shm", "auth.db-journal"] {
        let path = home.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() && !metadata.is_symlink() => {
                std::fs::remove_file(path)
                    .map_err(|error| format!("remove private auth fixture {name}: {error}"))?;
            }
            Ok(_) => return Err(format!("private auth fixture {name} must be a real file")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("inspect private auth fixture {name}: {error}")),
        }
    }
    Ok(())
}

fn scan_secrets(root: &Path, secrets: &[&str]) -> Result<(), String> {
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        for entry in std::fs::read_dir(&path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let file_type = entry.file_type().map_err(|e| e.to_string())?;
            if file_type.is_dir() {
                pending.push(entry.path());
            } else if file_type.is_file() {
                let bytes = std::fs::read(entry.path()).map_err(|e| e.to_string())?;
                for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
                    if bytes
                        .windows(secret.len())
                        .any(|window| window == secret.as_bytes())
                    {
                        return Err(format!("secret leaked to {}", entry.path().display()));
                    }
                }
            }
        }
    }
    Ok(())
}

fn scan_files(paths: &[std::path::PathBuf], secrets: &[&str]) -> Result<(), String> {
    for path in paths {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
            if bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
            {
                return Err(format!("secret leaked to {}", path.display()));
            }
        }
    }
    Ok(())
}

pub(crate) fn scan_retained_evidence(path: &Path, secrets: &[String]) -> Result<(), String> {
    let secrets = secrets.iter().map(String::as_str).collect::<Vec<_>>();
    scan_files(&[path.to_owned()], &secrets)
}

fn synchronous_cleanup_request(base: &str, proof: &str, prepare_id: &str) -> Result<(), String> {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;
    use std::time::Duration;

    let authority = base
        .strip_prefix("http://")
        .ok_or("cleanup requires local HTTP")?;
    let body =
        serde_json::to_string(&json!({"prepare_id": prepare_id})).map_err(|e| e.to_string())?;
    let mut stream = TcpStream::connect(authority).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    write!(
        stream,
        "POST /auth/bootstrap/cleanup HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nContent-Type: application/json\r\nx-labby-bootstrap-proof: {proof}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|e| e.to_string())?;
    if !response.starts_with(b"HTTP/1.1 200") {
        return Err("online cleanup was not acknowledged".into());
    }
    Ok(())
}

#[cfg(test)]
mod diagnostic_tests {
    use super::identity_failure_class;

    #[tokio::test]
    async fn private_auth_store_cleanup_requires_revoked_stopped_phase_and_preserves_evidence() {
        let owned = tempfile::tempdir().unwrap();
        let home = owned.path().join("labby-home");
        std::fs::create_dir(&home).unwrap();
        let database = home.join("auth.db");
        let secret = "synthetic-private-csrf-canary";
        let store = labby_auth::sqlite::SqliteStore::open(database.clone())
            .await
            .unwrap();
        let now = labby_auth::util::now_unix();
        store
            .upsert_browser_session(labby_auth::types::BrowserSessionRow {
                session_id: "synthetic-session-id".into(),
                subject: "synthetic-subject".into(),
                email: None,
                csrf_token: secret.into(),
                created_at: now,
                expires_at: now + 600,
                project_binding: None,
            })
            .await
            .unwrap();
        assert!(
            store
                .find_browser_session("synthetic-session-id")
                .await
                .unwrap()
                .is_some()
        );

        let stopped = super::CleanupResult {
            graceful: true,
            ..Default::default()
        };
        let failed = super::CleanupResult {
            graceful: true,
            failures: vec!["synthetic stop failure".into()],
            ..Default::default()
        };
        for (revoked, cleanup) in [
            (false, &stopped),
            (true, &super::CleanupResult::default()),
            (true, &failed),
        ] {
            assert!(
                super::remove_private_auth_store_fixture(owned.path(), revoked, cleanup).is_err()
            );
            assert!(
                database.is_file(),
                "unverified phase must preserve the private store"
            );
        }

        store
            .revoke_browser_session("synthetic-session-id")
            .await
            .unwrap();
        assert!(
            store
                .find_browser_session("synthetic-session-id")
                .await
                .unwrap()
                .is_none()
        );
        drop(store);
        // A closed store may have checkpointed its sidecars already. Exercise
        // exact residual WAL/SHM/journal cleanup without a live SQLite writer.
        for name in ["auth.db-wal", "auth.db-shm", "auth.db-journal"] {
            std::fs::write(home.join(name), secret).unwrap();
        }
        let decoy = home.join("auth.db.backup");
        std::fs::write(&decoy, b"clean decoy").unwrap();
        super::remove_private_auth_store_fixture(owned.path(), true, &stopped).unwrap();
        super::remove_private_auth_store_fixture(owned.path(), true, &stopped).unwrap();
        for name in ["auth.db", "auth.db-wal", "auth.db-shm", "auth.db-journal"] {
            assert!(
                !home.join(name).exists(),
                "private auth fixture must be removed"
            );
        }
        assert!(
            decoy.is_file(),
            "similar filenames must survive exact cleanup"
        );
        for evidence in [
            decoy,
            home.join("stdout.log"),
            owned.path().join("report.json"),
            owned.path().join("failure.png"),
        ] {
            std::fs::write(&evidence, secret).unwrap();
            assert!(
                super::scan_secrets(owned.path(), &[secret]).is_err(),
                "every remaining owned file must be audited"
            );
            std::fs::write(evidence, b"clean evidence").unwrap();
        }
        let retained = tempfile::tempdir().unwrap();
        let report = retained.path().join("retained.json");
        std::fs::write(&report, secret).unwrap();
        assert!(
            super::scan_retained_evidence(&report, &[secret.into()]).is_err(),
            "retained evidence must remain audited"
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_auth_store_cleanup_rejects_symlinked_home() {
        let owned = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let database = outside.path().join("auth.db");
        std::fs::write(&database, b"must survive").unwrap();
        std::os::unix::fs::symlink(outside.path(), owned.path().join("labby-home")).unwrap();
        let stopped = super::CleanupResult {
            graceful: true,
            ..Default::default()
        };
        assert!(super::remove_private_auth_store_fixture(owned.path(), true, &stopped).is_err());
        assert!(
            database.is_file(),
            "private fixture cleanup must not follow a symlinked home"
        );
    }

    #[test]
    fn session_secret_inventory_rejects_raw_values_in_owned_and_retained_evidence() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let owned = tempfile::tempdir().unwrap();
        let retained_evidence = owned.path().join("retained.json");
        let identity = super::LiveIdentity {
            guard: None,
            owned,
            client: super::identity_http_client(std::time::Duration::from_secs(1)).unwrap(),
            proof: "synthetic-proof".into(),
            manifest: serde_json::Value::Null,
            credential: "synthetic-bearer".into(),
            static_token: "synthetic-static-bearer".into(),
            seeded_canary: "synthetic-seeded-canary".into(),
            retained_evidence,
            prepare_id: "synthetic-prepare".into(),
            identity: super::PublicIdentity {
                issuer: String::new(),
                subject: String::new(),
                project_id: String::new(),
                loadout_id: String::new(),
                route_id: String::new(),
                scopes: Vec::new(),
                credential_id: String::new(),
                credential_generation: 0,
                resource: String::new(),
                audience: String::new(),
                expires_at: 0,
            },
            session: Some(super::BrowserSession {
                cookie: "custom_session=synthetic-raw-cookie=value".into(),
                csrf: "synthetic-raw-csrf".into(),
                expires_at: 0,
            }),
            session_secret_canaries: super::BrowserSession {
                cookie: "custom_session=synthetic-prior-cookie".into(),
                csrf: "synthetic-prior-csrf".into(),
                expires_at: 0,
            }
            .exact_secret_canaries()
            .into(),
            journal: Vec::new(),
        };
        let owned_evidence = identity.root().join("owned.json");
        let canaries = identity.exact_secret_canaries();
        let canaries = canaries.iter().map(String::as_str).collect::<Vec<_>>();
        for secret in [
            "synthetic-raw-cookie=value",
            "synthetic-raw-csrf",
            "synthetic-prior-cookie",
            "synthetic-prior-csrf",
            "synthetic-static-bearer",
        ] {
            std::fs::write(&owned_evidence, b"{}\n").unwrap();
            std::fs::write(identity.retained_evidence(), b"{}\n").unwrap();
            super::scan_secrets(identity.root(), &canaries).unwrap();
            super::scan_files(std::slice::from_ref(&identity.retained_evidence), &canaries)
                .unwrap();

            let leaked = serde_json::json!({ "message": secret }).to_string();
            std::fs::write(&owned_evidence, &leaked).unwrap();
            let failure = super::scan_secrets(identity.root(), &canaries).unwrap_err();
            assert!(
                !failure.contains(secret),
                "audit errors must not echo secrets"
            );

            std::fs::write(&owned_evidence, b"{}\n").unwrap();
            std::fs::write(identity.retained_evidence(), leaked).unwrap();
            let failure =
                super::scan_files(std::slice::from_ref(&identity.retained_evidence), &canaries)
                    .unwrap_err();
            assert!(
                !failure.contains(secret),
                "audit errors must not echo secrets"
            );
        }
    }

    #[tokio::test]
    async fn identity_http_client_times_out_when_server_never_sends_headers() {
        // Nextest runs this independently of LiveLabbyGuard startup, which
        // normally installs the same provider before constructing HTTP clients.
        drop(rustls::crypto::ring::default_provider().install_default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let client = super::identity_http_client(std::time::Duration::from_millis(100)).unwrap();
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client
                .get(format!("http://{address}/auth/bootstrap/consume"))
                .send(),
        )
        .await;
        server.abort();
        let error = response
            .expect("client must settle before outer deadline")
            .unwrap_err();
        assert!(
            error.is_timeout(),
            "stalled headers must hit the request deadline"
        );
    }

    #[test]
    fn backend_diagnostics_classify_without_reflecting_server_secrets() {
        for (body, expected) in [
            (
                br#"{"message":"server error: product credential verification is unavailable; secret fixture material"}"#.as_slice(),
                "product credential verification unavailable",
            ),
            (
                br#"{"message":"server error: project session authorization is unavailable; secret fixture material"}"#.as_slice(),
                "project session authorization unavailable",
            ),
            (
                br#"{"message":"protected MCP gateway subset service is not mounted"}"#.as_slice(),
                "gateway subset router not mounted",
            ),
            (
                br#"{"message":"protected MCP backend request failed: secret fixture material"}"#
                    .as_slice(),
                "backend transport request failed",
            ),
            (
                br#"{"message":"secret fixture material","kind":"secret fixture material"}"#
                    .as_slice(),
                "unclassified JSON backend failure",
            ),
            (
                b"secret fixture material".as_slice(),
                "non-JSON backend failure",
            ),
        ] {
            assert_eq!(identity_failure_class(body), expected);
        }
    }
}

#[cfg(test)]
mod owner_daemon_diagnostic_tests {
    #[test]
    fn oversized_ascii_owner_evidence_obeys_exact_byte_cap() {
        let input = format!(
            "owner_process_status=exited (exit status: 1)\n{}\nlatest panic detail",
            "x".repeat(16_384)
        );
        let output = super::safe_daemon_evidence(&input, &[]);
        assert_eq!(output.len(), super::OWNER_DIAGNOSTIC_BYTES);
        assert!(output.starts_with("owner_process_status=exited (exit status: 1)"));
        assert!(output.contains(super::OWNER_DIAGNOSTIC_OMITTED));
        assert!(output.ends_with("latest panic detail"));
    }

    #[test]
    fn owner_evidence_is_bounded_utf8_and_redacted_before_truncation() {
        let secret = "inert-owner-secret-canary".to_owned();
        let input = format!(
            "owner_process_status=exited (signal: 6)\n{}\nAuthorization: Bearer fixture-auth\n{secret}\nlatest panic detail",
            "é".repeat(9000)
        );
        let output = super::safe_daemon_evidence(&input, std::slice::from_ref(&secret));
        assert!(output.len() <= super::OWNER_DIAGNOSTIC_BYTES);
        assert!(output.starts_with("owner_process_status=exited (signal: 6)"));
        assert!(output.ends_with("latest panic detail"));
        assert!(!output.contains(&secret));
        assert!(!output.contains("fixture-auth"));
    }
}
