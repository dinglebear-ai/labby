//! Explicit operator OAuth sessions for a single remote Labby authority.
//!
//! Reuses the encrypted OAuth store, PKCE callback and refresh implementation.
//! A saved session never selects a server and never overrides an explicit token.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use failure::{Doing, Failure};
use labby_auth::config::AuthConfig;
use labby_auth::upstream::runtime::build_upstream_oauth_runtime_with_redirect;
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamOauthRegistration};
use sha2::{Digest, Sha256};
use url::{Host, Url};

pub(crate) mod failure;
mod native_login;
mod profile_store;
#[cfg(test)]
pub(crate) mod test_support;

pub(crate) fn is_loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

const SUBJECT: &str = "gateway";
/// What the lock file says while somebody signs in.
const SIGNING_IN: &str = "signing-in";
/// No command holds a saved sign-in longer: a sign-in ends after five minutes.
const MAX_HOLD: Duration = Duration::from_mins(6);

#[derive(serde::Serialize, serde::Deserialize)]
struct SessionProfile {
    registration: UpstreamOauthRegistration,
    upstream_name: String,
}

fn fresh_upstream_name() -> Result<String> {
    let mut bytes = [0_u8; 18];
    getrandom::fill(&mut bytes).context("generate CLI login identity")?;
    Ok(format!(
        "operator-server-{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

pub(crate) const CLIENT_METADATA_PATH: &str = "/.well-known/labby-cli-client.json";

/// Public native-client identity. It conveys no access authority or credentials.
pub(crate) fn client_metadata(server: &Url) -> Result<serde_json::Value> {
    Ok(serde_json::json!({
        "client_id": server.join(CLIENT_METADATA_PATH)?.as_str(),
        "client_name": "Labby CLI",
        "redirect_uris": ["http://127.0.0.1/auth/upstream/callback"],
        "token_endpoint_auth_method": "none",
        "application_type": "native",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"]
    }))
}

fn default_registration(
    server: &Url,
    supports_cimd: bool,
    supports_dynamic: bool,
) -> Result<UpstreamOauthRegistration> {
    if supports_cimd {
        return Ok(UpstreamOauthRegistration::ClientMetadataDocument {
            url: server.join(CLIENT_METADATA_PATH)?.to_string(),
        });
    }
    ensure!(
        supports_dynamic,
        "the server takes no new clients by itself; ask its owner for a client id and pass it with --client-id"
    );
    Ok(UpstreamOauthRegistration::Dynamic)
}

mod address_copy;

pub(crate) fn server_url(raw: &str) -> Result<Url> {
    server_url_with_copy(raw, address_copy::BROWSER_SIGN_IN)
}

pub(crate) fn setup_server_url(raw: &str) -> Result<Url> {
    server_url_with_copy(raw, address_copy::CLIENT_SETUP)
}

fn server_url_with_copy(raw: &str, copy: address_copy::AddressCopy) -> Result<Url> {
    let refused = |why: &str| {
        failure::with_next(
            "invalid_param",
            labby_runtime::agent_error::AgentRecoveryAction::ReviseAndRetry,
            format!("{why}."),
            copy.guidance.into(),
        )
    };
    let url = Url::parse(raw)
        .map_err(|error| refused(&format!("The server is not a web address: {error}")))?;
    let local = url.scheme() == "http" && is_loopback_url(&url);
    if !(url.scheme() == "https" || local) || url.host_str().is_none() {
        return Err(refused(copy.https).into());
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(refused(copy.origin).into());
    }
    Ok(url)
}

fn profile_path(server: &Url) -> Result<PathBuf> {
    let root = crate::installation::InstallationPaths::resolve()?;
    profile_path_for_root(root.root(), server)
}

fn profile_path_for_root(root: &Path, server: &Url) -> Result<PathBuf> {
    let root = crate::installation::InstallationPaths::from_root(root)?;
    let key = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(server.as_str().as_bytes()));
    Ok(root.root().join("cli-sessions").join(key))
}

async fn choose_registration(
    server: &Url,
    metadata: &rmcp::transport::auth::AuthorizationMetadata,
) -> Result<UpstreamOauthRegistration> {
    // A client metadata document needs an https address of its own.
    let supported = server.scheme() == "https"
        && metadata
            .additional_fields
            .get("client_id_metadata_document_supported")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
    let available = if supported {
        let client_id = server.join(CLIENT_METADATA_PATH)?;
        match labby_auth::upstream::http_client::fetch_client_metadata_document(
            server.as_str(),
            client_id.as_str(),
        )
        .await?
        {
            Some(document) => {
                ensure!(
                    document
                        .get("redirect_uris")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|uris| uris
                            .iter()
                            .any(|uri| uri.as_str()
                                == Some("http://127.0.0.1/auth/upstream/callback")))
                        && document
                            .get("token_endpoint_auth_method")
                            .and_then(serde_json::Value::as_str)
                            .is_none_or(|method| method == "none"),
                    "published CLI client metadata is incompatible with native login; use --client-id or --client-metadata-url"
                );
                true
            }
            None => false,
        }
    } else {
        false
    };
    default_registration(server, available, metadata.registration_endpoint.is_some())
}

fn check_client_metadata_url(raw: &str) -> Result<()> {
    let url = Url::parse(raw).context("invalid client metadata URL")?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() != "/",
        "client metadata must have a public HTTPS URL without credentials, query or fragment"
    );
    Ok(())
}

fn upstream(server: &Url, registration: &UpstreamOauthRegistration) -> Result<UpstreamConfig> {
    if let UpstreamOauthRegistration::ClientMetadataDocument { url } = registration {
        check_client_metadata_url(url)?;
    }
    Ok(serde_json::from_value(serde_json::json!({
        "name": "operator-server", "url": server.join("mcp")?.as_str(),
        "oauth": {"mode": "authorization_code_pkce", "registration": registration,
                  "scopes": ["lab:read", "lab", "lab:admin"]}
    }))?)
}

/// Hold this saved sign-in alone. The holder leaves its process id and what it
/// does in the lock file, so a command that waits in vain can name it.
async fn lock_profile(path: &Path, doing: Doing) -> Result<std::fs::File> {
    let mut lock = labby_auth::util::open_restricted_lock_file(&path.join("session.lock"))?;
    // Under the ten seconds that a command gives a connection to answer.
    for _ in 0..80 {
        match lock.try_lock() {
            Ok(()) => {
                let word = match doing {
                    Doing::SigningIn => SIGNING_IN,
                    Doing::Using => "using",
                };
                // Best effort: it only words another command's error.
                drop(
                    lock.set_len(0)
                        .and_then(|()| write!(lock, "{} {word}", std::process::id())),
                );
                return Ok(lock);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    // Unreadable on Windows while it is locked. A holder that wrote nothing, such
    // as an older Labby, leaves the words of one long gone.
    let mut holder = String::new();
    let written = lock.metadata().and_then(|file| file.modified());
    if written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < MAX_HOLD)) {
        drop((&lock).take(64).read_to_string(&mut holder));
    }
    let mut words = holder.split_whitespace();
    let pid = words.next().and_then(|pid| pid.parse().ok());
    let doing = match words.next() {
        Some(SIGNING_IN) => Doing::SigningIn,
        _ => Doing::Using,
    };
    Err(Failure::Busy { doing, pid }.into())
}

fn private_key(path: &Path, create: bool) -> Result<String> {
    let key_path = path.join("encryption.key");
    if !key_path.try_exists()? && create {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).context("generate CLI credential encryption key")?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut file = labby_auth::util::create_restricted_secret_file(&key_path)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
    }
    // The restricted opener rejects links, unexpected owners and unsafe ancestors.
    ensure!(key_path.try_exists()?, "its encryption key is missing");
    let mut file = labby_auth::util::open_restricted_lock_file(&key_path)?;
    ensure!(
        file.metadata()?.len() == 44,
        "invalid CLI credential encryption key"
    );
    let mut key = String::new();
    file.read_to_string(&mut key)?;
    Ok(key)
}

fn auth_config(path: &Path) -> AuthConfig {
    AuthConfig {
        sqlite_path: path.join("oauth.db"),
        ..AuthConfig::default()
    }
}

fn read_profile(path: &Path) -> Result<Option<SessionProfile>> {
    let path = path.join("client.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut file = labby_auth::util::open_restricted_lock_file(&path)?;
    ensure!(
        file.metadata()?.len() <= 8192,
        "invalid CLI registration profile"
    );
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    parse_profile(&bytes)
}

fn parse_profile(bytes: &[u8]) -> Result<Option<SessionProfile>> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    // Accept the initial CLI profile while preserving its exact client binding.
    if let Some(url) = value.as_str() {
        return Ok(Some(SessionProfile {
            registration: UpstreamOauthRegistration::ClientMetadataDocument {
                url: url.to_owned(),
            },
            upstream_name: "operator-server".into(),
        }));
    }
    if value.is_null() {
        return Ok(None);
    }
    let profile = if value.get("upstream_name").is_some() {
        serde_json::from_value::<SessionProfile>(value)?
    } else {
        SessionProfile {
            registration: serde_json::from_value(value)?,
            upstream_name: "operator-server".into(),
        }
    };
    ensure!(
        profile.upstream_name.starts_with("operator-server")
            && profile.upstream_name.len() <= 64
            && profile
                .upstream_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "invalid CLI session identity"
    );
    Ok(Some(profile))
}

fn previous_profile_for_login(path: &Path) -> Result<Option<SessionProfile>> {
    match read_profile(path) {
        // An explicit sign-in may repair malformed JSON. Filesystem safety and
        // identity-validation errors still fail closed; never clean an unknown row.
        Err(error) if error.downcast_ref::<serde_json::Error>().is_some() => Ok(None),
        result => result,
    }
}

fn publish_profile(path: &Path, profile: &SessionProfile) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path)?;
    labby_auth::util::harden_secret_file(file.path())?;
    file.write_all(&serde_json::to_vec(profile)?)?;
    file.as_file().sync_all()?;
    file.persist(path.join("client.json"))?;
    #[cfg(unix)]
    std::fs::File::open(path)?.sync_all()?;
    Ok(())
}

/// Interactive sign-in is only entered by the explicit login command.
pub(crate) async fn login(
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
) -> Result<()> {
    login_with_output(
        server,
        selection,
        crate::output::OutputFormat::from_json_flag(
            false,
            crate::output::ColorPolicy::Plain,
            crate::output::RenderEnv::stderr(),
        ),
    )
    .await
}

/// Sign in using the initiating CLI's color and output policy.
pub(crate) async fn login_with_output(
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
    format: crate::output::OutputFormat,
) -> Result<()> {
    let started = std::time::Instant::now();
    let origin = failure::shown(server);
    // This target is logged by default and stays off the console.
    tracing::info!(target: "labby::cli::audit", surface = "cli", service = "auth",
        action = "login", %origin, "sign-in started");
    match login_to_profile(server, selection, format).await {
        Ok(()) => {
            tracing::info!(target: "labby::cli::audit", surface = "cli", service = "auth",
                action = "login", %origin,
                elapsed_ms = started.elapsed().as_millis(), "signed in");
            Ok(())
        }
        Err(error) => {
            let logged = failure::for_log(&error);
            let error = match own_address(server, &error).await {
                Some(own) => failure::other_address(server, &own),
                None => failure::of_login(server, &error),
            };
            tracing::warn!(target: "labby::cli::audit", surface = "cli", service = "auth",
                action = "login", %origin,
                elapsed_ms = started.elapsed().as_millis(), kind = error.kind(),
                cause = logged, "sign-in failed");
            Err(error.into())
        }
    }
}

/// The address `server` signs people in at, when that is not the one asked.
async fn own_address(server: &Url, error: &anyhow::Error) -> Option<Url> {
    use labby_auth::upstream::{manager::published_resource, types::OauthError};
    if !matches!(error.downcast_ref(), Some(OauthError::ResourceMismatch(_))) {
        return None;
    }
    let mut own = published_resource(server.join("mcp").ok()?.as_str()).await?;
    own.set_path("/");
    server_url(own.as_str()).ok().filter(|own| own != server)
}

async fn login_to_profile(
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
    format: crate::output::OutputFormat,
) -> Result<()> {
    // Refuse a mistyped option before anything is saved or sent.
    if let Some(UpstreamOauthRegistration::ClientMetadataDocument { url }) = &selection {
        check_client_metadata_url(url).map_err(|error| {
            crate::config::cli::invalid(format!("--client-metadata-url: {error:#}"))
        })?;
    }
    let path = profile_path(server)?;
    let root = crate::installation::InstallationPaths::resolve()?;
    root.prepare_root()?;
    crate::installation::InstallationPaths::from_root(root.root().join("cli-sessions"))?
        .prepare_root()?;
    crate::installation::InstallationPaths::from_root(&path)?.prepare_root()?;
    let _lock = lock_profile(&path, Doing::SigningIn).await?;
    let key = private_key(&path, true)?;
    login_locked(&path, &key, server, selection, format).await
}

async fn login_locked(
    path: &Path,
    key: &str,
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
    format: crate::output::OutputFormat,
) -> Result<()> {
    let metadata =
        labby_auth::upstream::manager::discover_published_metadata(server.join("mcp")?.as_str())
            .await?
            .ok_or(Failure::NoBrowserSignIn)?;
    let previous = previous_profile_for_login(path)?;
    let selection = native_login::preserve_client_selection(
        server,
        selection,
        previous.as_ref().map(|saved| &saved.registration),
    )?;
    let native = native_login::plan(server, &metadata, selection.as_ref())?;
    if let Some(native) = native {
        let registration = UpstreamOauthRegistration::Dynamic;
        let mut config = upstream(server, &registration)?;
        config.name = fresh_upstream_name()?;
        let runtime = build_upstream_oauth_runtime_with_redirect(
            std::slice::from_ref(&config),
            &auth_config(path),
            Some(key),
            native.callback_uri().to_owned(),
        )
        .await?
        .context("CLI OAuth runtime unavailable")?;
        let result = native_login::authorize(
            &runtime,
            &config,
            native,
            crate::output::theme::CliTheme::from_context(format.render_context()),
        )
        .await;
        return finish_login(
            path,
            &runtime.sqlite,
            SessionProfile {
                registration,
                upstream_name: config.name,
            },
            previous,
            result,
        )
        .await;
    }
    let selection = match selection {
        Some(selection) => selection,
        None => match previous.as_ref() {
            Some(saved) => saved.registration.clone(),
            None => choose_registration(server, &metadata).await?,
        },
    };
    let mut config = upstream(server, &selection)?;
    config.name = fresh_upstream_name()?;
    if matches!(selection, UpstreamOauthRegistration::Dynamic) {
        ensure!(
            metadata.registration_endpoint.is_some(),
            "the server takes no new clients by itself; pass --client-metadata-url or --client-id"
        );
    }
    let runtime = super::upstream_stdio::build_stdio_upstream_oauth_runtime_with_theme(
        std::slice::from_ref(&config),
        &auth_config(path),
        Some(key),
        crate::output::theme::CliTheme::from_context(format.render_context()),
    )
    .await?
    .context("CLI OAuth runtime unavailable")?;
    // A new upstream identity stages encrypted credentials independently.
    // Existing credentials and their binding stay usable on cancellation or error.
    let result = runtime.cache.get_or_build(&config, SUBJECT).await;
    let authorization: Result<()> = match result {
        Ok(client) => client
            .get_access_token()
            .await
            .map(|_| ())
            .map_err(Into::into),
        Err(error) => Err(error.into()),
    };
    finish_login(
        path,
        &runtime.sqlite,
        SessionProfile {
            registration: selection,
            upstream_name: config.name,
        },
        previous,
        authorization,
    )
    .await
}

async fn finish_login(
    path: &Path,
    sqlite: &labby_auth::sqlite::SqliteStore,
    staged: SessionProfile,
    previous: Option<SessionProfile>,
    authorization: Result<()>,
) -> Result<()> {
    if let Err(error) = authorization {
        drop(
            sqlite
                .clear_upstream_oauth_identity(&staged.upstream_name, SUBJECT)
                .await,
        );
        return Err(error);
    }
    publish_profile(path, &staged)?;
    if let Some(previous) = previous
        && sqlite
            .clear_upstream_oauth_identity(&previous.upstream_name, SUBJECT)
            .await
            .is_err()
    {
        tracing::warn!("signed in; old encrypted CLI identity cleanup deferred");
    }
    Ok(())
}

/// Read only the non-secret session binding, without refresh, chmod, locks, or network I/O.
/// The random identity changes after a new login and disappears on logout.
pub(crate) fn stored_identity(server: &Url) -> Result<Option<String>> {
    let Ok(server) = server_url(server.as_str()) else {
        return Ok(None);
    };
    let path = profile_path(&server)?.join("client.json");
    let raw = crate::config::host_write::read_config_snapshot(&path)?;
    if raw.is_empty() {
        return Ok(None);
    }
    ensure!(
        raw.len() <= 8192,
        "CLI session metadata exceeds its size limit"
    );
    Ok(parse_profile(raw.as_bytes())?.map(|profile| profile.upstream_name))
}

/// Stored presence is not proof of an unexpired or authorized remote session.
pub(crate) fn status(server: &Url) -> Result<serde_json::Value> {
    let configured = stored_identity(server)?.is_some();
    Ok(
        serde_json::json!({"server":server.as_str(),"saved_session":configured,"verified_online":false,
        "guidance":if configured { "A local OAuth session is saved. This offline check did not refresh credentials or verify remote authorization." } else { "No saved OAuth session exists for this destination. Use labby auth login --server URL." }}),
    )
}

async fn clear_profile_credentials(
    path: &Path,
    store: &labby_auth::sqlite::SqliteStore,
) -> Result<bool> {
    let Some(profile) = read_profile(path)? else {
        return Ok(false);
    };
    store
        .clear_upstream_oauth_identity(&profile.upstream_name, SUBJECT)
        .await?;
    std::fs::remove_file(path.join("client.json"))?;
    #[cfg(unix)]
    std::fs::File::open(path)?.sync_all()?;
    Ok(true)
}

/// Sign out locally from one exact authority. Does not revoke provider-wide credentials.
pub(crate) async fn logout(server: &Url) -> Result<bool> {
    let server = server_url(server.as_str())?;
    let path = profile_path(&server)?;
    logout_of_profile(&path)
        .await
        .map_err(|error| saved_unusable(&server, &error))
}

async fn logout_of_profile(path: &Path) -> Result<bool> {
    if !path.try_exists()? || !path.join("client.json").try_exists()? {
        return Ok(false);
    }
    crate::installation::InstallationPaths::from_root(path)?;
    let _lock = lock_profile(path, Doing::Using).await?;
    if read_profile(path)?.is_none() {
        return Ok(false);
    }
    let key = private_key(path, false)?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(key)?;
    let key = labby_auth::at_rest::TokenEncryptionKey::from_encoded(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
    )?;
    let store =
        labby_auth::sqlite::SqliteStore::open_with_key(path.join("oauth.db"), Some(key)).await?;
    clear_profile_credentials(path, &store).await
}

/// Returns no session only when this authority has never been configured.
/// Broken/expired sessions fail closed and do not launch a browser implicitly.
pub(crate) async fn token(server: &Url) -> Result<Option<String>> {
    let Ok(server) = server_url(server.as_str()) else {
        // Mounted-base targets do not support this login profile; preserve
        // their explicit-token/anonymous behavior.
        return Ok(None);
    };
    let root = crate::installation::InstallationPaths::resolve()?;
    token_for_root(root.root(), &server).await
}

/// Read or refresh this exact authority's grant from the explicitly selected root.
/// Never consult another installation, select a destination, or initiate login.
pub(crate) async fn token_for_root(root: &Path, server: &Url) -> Result<Option<String>> {
    let server = server_url(server.as_str())?;
    let path = profile_path_for_root(root, &server)?;
    let token = token_at_profile(&path, &server).await;
    token.map_err(|error| saved_unusable(&server, &error))
}

/// Say, also in the log, why the sign-in saved for `server` cannot be used.
fn saved_unusable(server: &Url, error: &anyhow::Error) -> anyhow::Error {
    let logged = failure::for_log(error);
    let error = failure::of_saved(server, error);
    tracing::warn!(target: "labby::cli::audit", service = "auth", action = "saved_session", origin = %failure::shown(server),
        kind = error.kind(), cause = logged, "a saved sign-in could not be used");
    error.into()
}

async fn token_at_profile(path: &Path, server: &Url) -> Result<Option<String>> {
    let Some(client) = client_at_profile(path, server, reqwest::Client::new()).await? else {
        return Ok(None);
    };
    Ok(Some(client.get_access_token().await?))
}

/// Use the saved grant for every request, including refresh during long-lived MCP sessions.
/// The caller must already have selected this exact authority without a token override.
pub(crate) async fn auth_client_for_root(
    root: &Path,
    server: &Url,
    http_client: reqwest::Client,
) -> Result<Option<rmcp::transport::auth::AuthClient<reqwest::Client>>> {
    let server = server_url(server.as_str())?;
    client_at_profile(&profile_path_for_root(root, &server)?, &server, http_client)
        .await
        .map_err(|error| saved_unusable(&server, &error))
}

async fn client_at_profile(
    path: &Path,
    server: &Url,
    http_client: reqwest::Client,
) -> Result<Option<rmcp::transport::auth::AuthClient<reqwest::Client>>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    crate::installation::InstallationPaths::from_root(path)?.prepare_root()?;
    let _lock = lock_profile(path, Doing::Using).await?;
    let key = private_key(path, false)?;
    let profile = read_profile(path)?;
    // A sign-in that never finished, or one that was signed out, leaves the folder.
    let profile = profile.ok_or_else(|| failure::not_signed_in(server))?;
    let mut config = upstream(server, &profile.registration)?;
    config.name = profile.upstream_name;
    let runtime = build_upstream_oauth_runtime_with_redirect(
        std::slice::from_ref(&config),
        &auth_config(path),
        Some(&key),
        "http://127.0.0.1/auth/upstream/callback".to_owned(),
    )
    .await?
    .context("CLI OAuth runtime unavailable")?;
    let manager = runtime
        .managers
        .get(&config.name)
        .context("CLI OAuth manager unavailable")?
        .clone();
    if !manager.has_credentials(SUBJECT).await? {
        return Err(rmcp::transport::auth::AuthError::AuthorizationRequired.into());
    }
    let client = manager.build_auth_client_with(SUBJECT, http_client).await?;
    // Startup refresh is covered by the profile lock above. Subsequent SDK
    // refreshes must use that same cross-process lock through the durable store.
    client.auth_manager.lock().await.set_credential_store(
        profile_store::ProfileCredentialStore::new(
            path.to_owned(),
            config.name.clone(),
            labby_auth::upstream::store::SqliteCredentialStore::new(
                runtime.sqlite.clone(),
                labby_auth::upstream::encryption::load_key(&key)?,
                config.name,
                SUBJECT,
            ),
        ),
    );
    Ok(Some(client))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn explicit_root_and_exact_origin_never_borrow_another_profile() {
        // Unit tests bypass the entrypoint that installs our TLS provider.
        drop(rustls::crypto::ring::default_provider().install_default());
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let origin = server_url("https://one.example").unwrap();
        let path = profile_path_for_root(first.path(), &origin).unwrap();
        crate::installation::InstallationPaths::from_root(&path)
            .unwrap()
            .prepare_root()
            .unwrap();
        private_key(&path, true).unwrap();
        publish_profile(
            &path,
            &SessionProfile {
                registration: UpstreamOauthRegistration::Dynamic,
                upstream_name: "operator-server-isolated".into(),
            },
        )
        .unwrap();
        assert!(
            token_for_root(second.path(), &origin)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            token_for_root(first.path(), &server_url("https://two.example").unwrap())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            token_for_root(Path::new("relative"), &origin)
                .await
                .is_err()
        );
        assert!(
            token_for_root(first.path(), &Url::parse("http://one.example").unwrap())
                .await
                .is_err()
        );
        assert!(!second.path().join("cli-sessions").exists());
        assert_eq!(
            read_profile(&path).unwrap().unwrap().upstream_name,
            "operator-server-isolated"
        );
    }

    #[test]
    fn hosted_login_prefers_native_dynamic_registration_and_preserves_explicit_clients() {
        let server = server_url("https://lab.example").unwrap();
        let mut metadata: rmcp::transport::auth::AuthorizationMetadata = serde_json::from_value(
            serde_json::json!({
                "issuer": "https://lab.example", "authorization_endpoint":"https://lab.example/authorize",
                "token_endpoint":"https://lab.example/token", "registration_endpoint":"https://lab.example/register",
                "native_callback_endpoint":"https://lab.example/native/callback",
                "native_poll_endpoint_v2":"https://lab.example/native/poll",
                "native_authorization_start_media_type":"application/vnd.labby.native-oauth-start+json"
            })
        ).unwrap();
        assert!(
            native_login::plan(&server, &metadata, None)
                .unwrap()
                .is_some()
        );
        assert!(
            native_login::plan(
                &server,
                &metadata,
                Some(&UpstreamOauthRegistration::Dynamic)
            )
            .unwrap()
            .is_some()
        );
        for selection in [
            UpstreamOauthRegistration::Preregistered {
                client_id: "existing-client".into(),
                client_secret_env: None,
            },
            UpstreamOauthRegistration::ClientMetadataDocument {
                url: "https://client.example/metadata.json".into(),
            },
        ] {
            assert!(
                native_login::plan(&server, &metadata, Some(&selection))
                    .unwrap()
                    .is_none()
            );
        }
        metadata.additional_fields.remove("native_poll_endpoint_v2");
        assert!(
            native_login::plan(&server, &metadata, None).is_err(),
            "partial advertised extension must not silently downgrade"
        );
        metadata.additional_fields.clear();
        assert!(
            native_login::plan(&server, &metadata, None)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn selected_profile_refreshes_expired_grant_and_fails_closed_on_rejection() {
        use oauth2::{AccessToken, RefreshToken, basic::BasicTokenType};
        use rmcp::transport::auth::{
            CredentialStore, OAuthTokenResponse, StoredCredentials, VendorExtraTokenFields,
        };
        use wiremock::{
            Mock, ResponseTemplate,
            matchers::{body_string_contains, method, path as route},
        };
        // Unit tests bypass the entrypoint that installs our TLS provider.
        drop(rustls::crypto::ring::default_provider().install_default());
        for approved in [true, false] {
            let server = wiremock::MockServer::start().await;
            for (path, body) in [
                (
                    "/.well-known/oauth-protected-resource/mcp",
                    serde_json::json!({"resource":format!("{}/mcp",server.uri()),"authorization_servers":[server.uri()]}),
                ),
                (
                    "/.well-known/oauth-authorization-server",
                    serde_json::json!({"issuer":server.uri(),"authorization_endpoint":format!("{}/authorize",server.uri()),"token_endpoint":format!("{}/token",server.uri()),"code_challenge_methods_supported":["S256"]}),
                ),
            ] {
                Mock::given(route(path))
                    .respond_with(ResponseTemplate::new(200).set_body_json(body))
                    .mount(&server)
                    .await;
            }
            Mock::given(route("/token")).and(method("POST")).and(body_string_contains("grant_type=refresh_token")).and(body_string_contains("refresh_token=selected-refresh"))
                .respond_with(if approved {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"access_token":"fresh-selected-token","refresh_token":"rotated-selected-grant","token_type":"Bearer","expires_in":3600}))
                } else { ResponseTemplate::new(400).set_body_json(serde_json::json!({"error":"invalid_grant"})) }).expect(1).mount(&server).await;
            if approved {
                Mock::given(route("/token"))
                    .and(method("POST"))
                    .and(body_string_contains("refresh_token=rotated-selected-grant"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "access_token":"bridge-refreshed-token", "refresh_token":"bridge-rotated-grant",
                        "token_type":"Bearer", "expires_in":3600
                    })))
                    .expect(1).mount(&server).await;
            }
            let dir = tempfile::tempdir().unwrap();
            let key = private_key(dir.path(), true).unwrap();
            publish_profile(
                dir.path(),
                &SessionProfile {
                    registration: UpstreamOauthRegistration::Preregistered {
                        client_id: "selected-client".into(),
                        client_secret_env: None,
                    },
                    upstream_name: "operator-server-selected".into(),
                },
            )
            .unwrap();
            let key_bytes = base64::engine::general_purpose::STANDARD
                .decode(&key)
                .unwrap();
            let store = labby_auth::sqlite::SqliteStore::open_with_key(
                dir.path().join("oauth.db"),
                Some(
                    labby_auth::at_rest::TokenEncryptionKey::from_encoded(
                        &base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key_bytes),
                    )
                    .unwrap(),
                ),
            )
            .await
            .unwrap();
            let credentials = labby_auth::upstream::store::SqliteCredentialStore::new(
                store.clone(),
                labby_auth::upstream::encryption::load_key(&key).unwrap(),
                "operator-server-selected",
                SUBJECT,
            );
            let mut token = OAuthTokenResponse::new(
                AccessToken::new("expired-selected-token".into()),
                BasicTokenType::Bearer,
                VendorExtraTokenFields::default(),
            );
            token.set_expires_in(Some(&Duration::from_secs(1)));
            token.set_refresh_token(Some(RefreshToken::new("selected-refresh".into())));
            credentials
                .save(
                    StoredCredentials::new("selected-client".into(), Some(token), vec![], Some(1))
                        .with_issuer(Some(server.uri())),
                )
                .await
                .unwrap();
            // HTTP is confined to the local fixture; the public selected-root API requires HTTPS.
            let result = token_at_profile(dir.path(), &Url::parse(&server.uri()).unwrap()).await;
            if approved {
                assert_eq!(result.unwrap().as_deref(), Some("fresh-selected-token"));
                let client = client_at_profile(
                    dir.path(),
                    &Url::parse(&server.uri()).unwrap(),
                    reqwest::Client::new(),
                )
                .await
                .unwrap()
                .unwrap();
                // A bridge remains alive while another CLI process updates the grant.
                // Its next request must reload and refresh rather than freeze startup's bearer.
                let mut saved = credentials.load().await.unwrap().unwrap();
                saved.token_received_at = Some(1);
                credentials.save(saved).await.unwrap();
                assert_eq!(
                    client.get_access_token().await.unwrap(),
                    "bridge-refreshed-token"
                );
                // Another process logs out. A fresh store instance holds no loaded
                // row, so its clear removes whatever is current.
                labby_auth::upstream::store::SqliteCredentialStore::new(
                    store,
                    labby_auth::upstream::encryption::load_key(&key).unwrap(),
                    "operator-server-selected",
                    SUBJECT,
                )
                .clear()
                .await
                .unwrap();
                assert!(matches!(
                    client.get_access_token().await,
                    Err(rmcp::transport::auth::AuthError::AuthorizationRequired)
                ));
            } else {
                assert!(
                    result.is_err(),
                    "rejected refresh must not return stale credentials"
                );
            }
        }
    }

    #[tokio::test]
    async fn logout_clears_only_the_selected_identity_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = labby_auth::sqlite::SqliteStore::open(dir.path().join("oauth.db"))
            .await
            .unwrap();
        publish_profile(
            dir.path(),
            &SessionProfile {
                registration: UpstreamOauthRegistration::Dynamic,
                upstream_name: "operator-server-selected".into(),
            },
        )
        .unwrap();
        for name in ["operator-server-selected", "operator-server-other"] {
            store
                .save_dynamic_client_registration(name, SUBJECT, name)
                .await
                .unwrap();
        }
        assert!(clear_profile_credentials(dir.path(), &store).await.unwrap());
        assert!(!dir.path().join("client.json").exists());
        assert!(
            store
                .find_dynamic_client_registration("operator-server-selected", SUBJECT)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .find_dynamic_client_registration("operator-server-other", SUBJECT)
                .await
                .unwrap()
                .as_deref(),
            Some("operator-server-other")
        );
        assert!(!clear_profile_credentials(dir.path(), &store).await.unwrap());
    }

    #[tokio::test]
    async fn a_sign_in_that_never_finished_is_not_a_broken_one() {
        // Unit tests bypass the entrypoint that installs our TLS provider.
        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let server = server_url("https://labby.example").unwrap();
        let path = profile_path_for_root(root.path(), &server).unwrap();
        crate::installation::InstallationPaths::from_root(&path)
            .unwrap()
            .prepare_root()
            .unwrap();
        private_key(&path, true).unwrap();
        let error = client_at_profile(&path, &server, reqwest::Client::new())
            .await
            .err()
            .unwrap();
        let error = failure::of_saved(&server, &error);
        assert_eq!(error.kind(), "auth_required");
        assert!(error.user_message().contains("not signed in"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_that_waits_in_vain_names_what_holds_the_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        for held in [Doing::SigningIn, Doing::Using] {
            let holder = lock_profile(dir.path(), held).await.unwrap();
            let error = lock_profile(dir.path(), Doing::Using).await.unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(Failure::Busy { doing, pid: Some(pid) })
                    if *doing == held && *pid == std::process::id()
            ));
            drop(holder);
        }
        // An older Labby holds it and wrote nothing: the words are of one before.
        drop(lock_profile(dir.path(), Doing::SigningIn).await.unwrap());
        let holder =
            labby_auth::util::open_restricted_lock_file(&dir.path().join("session.lock")).unwrap();
        holder
            .set_modified(std::time::SystemTime::now() - MAX_HOLD)
            .unwrap();
        holder.try_lock().unwrap();
        let error = lock_profile(dir.path(), Doing::Using).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(Failure::Busy {
                doing: Doing::Using,
                pid: None
            })
        ));
    }

    #[test]
    fn explicit_login_can_repair_malformed_profile_contents() {
        let dir = tempfile::tempdir().unwrap();
        let mut file =
            labby_auth::util::create_restricted_secret_file(&dir.path().join("client.json"))
                .unwrap();
        file.write_all(b"{truncated").unwrap();
        assert!(read_profile(dir.path()).is_err());
        assert!(previous_profile_for_login(dir.path()).unwrap().is_none());
        assert_eq!(
            std::fs::read(dir.path().join("client.json")).unwrap(),
            b"{truncated"
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_login_does_not_ignore_unsafe_profile_access() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("other.json");
        std::fs::write(&target, b"{truncated").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("client.json")).unwrap();
        assert!(previous_profile_for_login(dir.path()).is_err());
        assert_eq!(std::fs::read(target).unwrap(), b"{truncated");
    }

    #[tokio::test]
    async fn missing_builtin_cimd_uses_advertised_dynamic_registration() {
        let server = wiremock::MockServer::start().await;
        let metadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": format!("{}/authorize", server.uri()),
            "token_endpoint": format!("{}/token", server.uri()),
            "registration_endpoint": format!("{}/register", server.uri()),
            "client_id_metadata_document_supported": true
        }))
        .unwrap();
        assert!(matches!(
            choose_registration(&Url::parse(&server.uri()).unwrap(), &metadata)
                .await
                .unwrap(),
            UpstreamOauthRegistration::Dynamic
        ));
    }

    #[tokio::test]
    async fn failed_replacement_preserves_active_profile_and_encrypted_credentials() {
        use wiremock::{Mock, ResponseTemplate, matchers::path as route};
        let server = wiremock::MockServer::start().await;
        Mock::given(route("/.well-known/oauth-protected-resource/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "resource": format!("{}/mcp", server.uri()),
                "authorization_servers": [server.uri()]
            })))
            .mount(&server)
            .await;
        Mock::given(route("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": server.uri(),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let key = private_key(dir.path(), true).unwrap();
        publish_profile(
            dir.path(),
            &SessionProfile {
                registration: UpstreamOauthRegistration::Preregistered {
                    client_id: "working-client".into(),
                    client_secret_env: None,
                },
                upstream_name: "operator-server".into(),
            },
        )
        .unwrap();
        let before = std::fs::read(dir.path().join("client.json")).unwrap();
        let store =
            labby_auth::sqlite::SqliteStore::open_with_key(dir.path().join("oauth.db"), None)
                .await
                .unwrap();
        store
            .upsert_upstream_oauth_credentials(labby_auth::types::UpstreamOauthCredentialRow {
                upstream_name: "operator-server".into(),
                subject: "gateway".into(),
                client_id: "working-client".into(),
                granted_scopes_json: "[]".into(),
                token_blob: vec![17, 29, 41],
                token_blob_nonce: vec![0; 12],
                token_received_at: 100,
                access_token_expires_at: 200,
                refresh_token_present: true,
            })
            .await
            .unwrap();
        let error = login_locked(
            dir.path(),
            &key,
            &Url::parse(&server.uri()).unwrap(),
            Some(UpstreamOauthRegistration::Preregistered {
                client_id: "replacement".into(),
                client_secret_env: Some("LABBY_TEST_ABSENT_CLI_SECRET_2AB7F1".into()),
            }),
            crate::output::OutputFormat::from_json_flag(
                false,
                crate::output::ColorPolicy::Plain,
                crate::output::RenderEnv::stderr(),
            ),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("LABBY_TEST_ABSENT_CLI_SECRET_2AB7F1"),
            "{error:#}"
        );
        assert_eq!(
            std::fs::read(dir.path().join("client.json")).unwrap(),
            before
        );
        let row = store
            .find_upstream_oauth_credentials("operator-server", "gateway")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.client_id, "working-client");
        assert_eq!(row.token_blob, [17, 29, 41]);
        assert!(row.refresh_token_present);
    }

    #[tokio::test]
    async fn login_completion_cleans_retired_identity_and_preserves_active_session() {
        for authorized in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let store =
                labby_auth::sqlite::SqliteStore::open_with_key(dir.path().join("oauth.db"), None)
                    .await
                    .unwrap();
            let profile = |name: &str| SessionProfile {
                registration: UpstreamOauthRegistration::Dynamic,
                upstream_name: name.into(),
            };
            publish_profile(dir.path(), &profile("operator-server-active")).unwrap();
            for name in ["operator-server-active", "operator-server-staged"] {
                store
                    .save_dynamic_client_registration(name, SUBJECT, name)
                    .await
                    .unwrap();
                store
                    .upsert_upstream_oauth_credentials(
                        labby_auth::types::UpstreamOauthCredentialRow {
                            upstream_name: name.into(),
                            subject: SUBJECT.into(),
                            client_id: name.into(),
                            granted_scopes_json: "[]".into(),
                            token_blob: vec![17, 29, 41],
                            token_blob_nonce: vec![0; 12],
                            token_received_at: 100,
                            access_token_expires_at: 200,
                            refresh_token_present: true,
                        },
                    )
                    .await
                    .unwrap();
            }
            let result = finish_login(
                dir.path(),
                &store,
                profile("operator-server-staged"),
                Some(profile("operator-server-active")),
                if authorized {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("authorization denied"))
                },
            )
            .await;
            assert_eq!(result.is_ok(), authorized);
            let (active, retired) = if authorized {
                ("operator-server-staged", "operator-server-active")
            } else {
                ("operator-server-active", "operator-server-staged")
            };
            assert_eq!(
                read_profile(dir.path()).unwrap().unwrap().upstream_name,
                active
            );
            assert!(
                store
                    .find_upstream_oauth_credentials(active, SUBJECT)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                store
                    .find_dynamic_client_registration(active, SUBJECT)
                    .await
                    .unwrap()
                    .as_deref(),
                Some(active)
            );
            assert!(
                store
                    .find_upstream_oauth_credentials(retired, SUBJECT)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                store
                    .find_dynamic_client_registration(retired, SUBJECT)
                    .await
                    .unwrap()
                    .is_none(),
                "retired dynamic registration must be removed (authorized={authorized})"
            );
        }
    }

    #[test]
    fn registration_prefers_cimd_and_falls_back_only_when_advertised() {
        let server = server_url("https://lab.example").unwrap();
        assert!(matches!(default_registration(&server, true, true).unwrap(),
            UpstreamOauthRegistration::ClientMetadataDocument { url }
                if url == "https://lab.example/.well-known/labby-cli-client.json"));
        assert!(matches!(
            default_registration(&server, false, true).unwrap(),
            UpstreamOauthRegistration::Dynamic
        ));
        assert!(default_registration(&server, false, false).is_err());
    }

    #[test]
    fn client_document_is_public_and_bound_to_the_configured_origin() {
        let doc = client_metadata(&server_url("https://lab.example").unwrap()).unwrap();
        assert_eq!(
            doc,
            serde_json::json!({
                "client_id": "https://lab.example/.well-known/labby-cli-client.json",
                "client_name": "Labby CLI",
                "redirect_uris": ["http://127.0.0.1/auth/upstream/callback"],
                "token_endpoint_auth_method": "none", "application_type": "native",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"]
            })
        );
    }

    #[test]
    fn registration_profiles_preserve_client_binding_without_storing_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let selection = UpstreamOauthRegistration::Preregistered {
            client_id: "known-client".into(),
            client_secret_env: Some("CLI_SECRET".into()),
        };
        let mut file = labby_auth::util::create_restricted_secret_file(&path).unwrap();
        file.write_all(&serde_json::to_vec(&selection).unwrap())
            .unwrap();
        assert!(
            matches!(read_profile(dir.path()).unwrap().unwrap().registration,
            UpstreamOauthRegistration::Preregistered { client_id, client_secret_env }
                if client_id == "known-client" && client_secret_env.as_deref() == Some("CLI_SECRET"))
        );
        file.set_len(0).unwrap();
        drop(file);
        std::fs::write(&path, br#""https://client.example/id""#).unwrap();
        assert!(
            matches!(read_profile(dir.path()).unwrap().unwrap().registration,
            UpstreamOauthRegistration::ClientMetadataDocument { url } if url == "https://client.example/id")
        );
    }

    #[tokio::test]
    async fn non_login_targets_keep_existing_transport_behavior() {
        drop(rustls::crypto::ring::default_provider().install_default());
        assert!(
            token(&Url::parse("http://127.0.0.1:8765/").unwrap())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            token(&Url::parse("https://example.com/gateway/").unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sessions_for_different_servers_are_isolated() {
        let a = profile_path(&server_url("https://one.example").unwrap()).unwrap();
        let b = profile_path(&server_url("https://two.example").unwrap()).unwrap();
        assert_ne!(a, b);
        assert_eq!(
            a,
            profile_path(&server_url("https://ONE.example:443/").unwrap()).unwrap()
        );
    }

    #[test]
    fn missing_key_is_not_silently_replaced() {
        let dir = tempfile::tempdir().unwrap();
        assert!(private_key(dir.path(), false).is_err());
        assert!(!dir.path().join("encryption.key").exists());
    }

    #[cfg(unix)]
    #[test]
    fn key_symlink_is_rejected_without_changing_its_target() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "preserve me").unwrap();
        symlink(&target, dir.path().join("encryption.key")).unwrap();
        assert!(private_key(dir.path(), true).is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "preserve me");
    }

    #[test]
    fn server_origins_are_canonical_and_credentials_are_rejected() {
        assert_eq!(
            server_url("https://EXAMPLE.com:443").unwrap().as_str(),
            "https://example.com/"
        );
        for raw in [
            "http://example.com",
            "https://user:secret@example.com",
            "https://example.com/mcp",
            "https://example.com/?token=secret",
            "https://example.com/#fragment",
        ] {
            assert!(server_url(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn upstream_uses_the_exact_server_resource_and_operator_scopes() {
        let config = upstream(
            &server_url("https://lab.example").unwrap(),
            &UpstreamOauthRegistration::Dynamic,
        )
        .unwrap();
        assert_eq!(config.url.as_deref(), Some("https://lab.example/mcp"));
        assert_eq!(
            config.oauth.unwrap().scopes.unwrap(),
            ["lab:read", "lab", "lab:admin"]
        );
    }
}
