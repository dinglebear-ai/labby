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
use labby_auth::upstream::dpop::ProofHttpClient;
use labby_auth::upstream::runtime::build_upstream_oauth_runtime_with_redirect;
use labby_runtime::gateway_config::{UpstreamConfig, UpstreamOauthRegistration};
use sha2::{Digest, Sha256};
use url::{Host, Url};

pub mod failure;
mod native_login;
mod profile_store;
#[cfg(all(target_os = "linux", any(test, feature = "testkit")))]
pub mod test_support;

pub fn is_loopback_url(url: &Url) -> bool {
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

pub const CLIENT_METADATA_PATH: &str = "/.well-known/labby-cli-client.json";

/// Public native-client identity. It conveys no access authority or credentials.
pub fn client_metadata(server: &Url) -> Result<serde_json::Value> {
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

pub fn server_url(raw: &str) -> Result<Url> {
    server_url_with_copy(raw, address_copy::BROWSER_SIGN_IN)
}

pub fn setup_server_url(raw: &str) -> Result<Url> {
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
    let root = labby_core::installation::InstallationPaths::resolve()?;
    profile_path_for_root(root.root(), server)
}

fn profile_path_for_root(root: &Path, server: &Url) -> Result<PathBuf> {
    let root = labby_core::installation::InstallationPaths::from_root(root)?;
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
pub async fn login(server: &Url, selection: Option<UpstreamOauthRegistration>) -> Result<()> {
    login_with_output(
        server,
        selection,
        labby_output::OutputFormat::from_json_flag(
            false,
            labby_output::ColorPolicy::Plain,
            labby_output::RenderEnv::stderr(),
        ),
    )
    .await
}

/// Sign in using the initiating CLI's color and output policy.
pub async fn login_with_output(
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
    format: labby_output::OutputFormat,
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
    format: labby_output::OutputFormat,
) -> Result<()> {
    // Refuse a mistyped option before anything is saved or sent.
    if let Some(UpstreamOauthRegistration::ClientMetadataDocument { url }) = &selection {
        check_client_metadata_url(url).map_err(|error| {
            labby_core::config::cli::invalid(format!("--client-metadata-url: {error:#}"))
        })?;
    }
    let path = profile_path(server)?;
    let root = labby_core::installation::InstallationPaths::resolve()?;
    root.prepare_root()?;
    labby_core::installation::InstallationPaths::from_root(root.root().join("cli-sessions"))?
        .prepare_root()?;
    labby_core::installation::InstallationPaths::from_root(&path)?.prepare_root()?;
    let _lock = lock_profile(&path, Doing::SigningIn).await?;
    let key = private_key(&path, true)?;
    login_locked(&path, &key, server, selection, format).await
}

async fn login_locked(
    path: &Path,
    key: &str,
    server: &Url,
    selection: Option<UpstreamOauthRegistration>,
    format: labby_output::OutputFormat,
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
            labby_output::theme::CliTheme::from_context(format.render_context()),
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
        labby_output::theme::CliTheme::from_context(format.render_context()),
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
pub fn stored_identity(server: &Url) -> Result<Option<String>> {
    let Ok(server) = server_url(server.as_str()) else {
        return Ok(None);
    };
    let path = profile_path(&server)?.join("client.json");
    let raw = labby_core::config::host_write::read_config_snapshot(&path)?;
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
pub fn status(server: &Url) -> Result<serde_json::Value> {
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
pub async fn logout(server: &Url) -> Result<bool> {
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
    labby_core::installation::InstallationPaths::from_root(path)?;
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

/// Returns no session only when none is saved for this authority.
/// Broken/expired sessions fail closed and do not launch a browser implicitly.
pub async fn token(server: &Url) -> Result<Option<String>> {
    let Ok(server) = server_url(server.as_str()) else {
        // Mounted-base targets do not support this login profile; preserve
        // their explicit-token/anonymous behavior.
        return Ok(None);
    };
    let root = labby_core::installation::InstallationPaths::resolve()?;
    token_for_root(root.root(), &server).await
}

/// Read or refresh this exact authority's grant from the explicitly selected root.
/// Never consult another installation, select a destination, or initiate login.
pub async fn token_for_root(root: &Path, server: &Url) -> Result<Option<String>> {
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
pub async fn auth_client_for_root(
    root: &Path,
    server: &Url,
    http_client: reqwest::Client,
) -> Result<Option<rmcp::transport::auth::AuthClient<ProofHttpClient>>> {
    let server = server_url(server.as_str())?;
    client_at_profile(&profile_path_for_root(root, &server)?, &server, http_client)
        .await
        .map_err(|error| saved_unusable(&server, &error))
}

async fn client_at_profile(
    path: &Path,
    server: &Url,
    http_client: reqwest::Client,
) -> Result<Option<rmcp::transport::auth::AuthClient<ProofHttpClient>>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    labby_core::installation::InstallationPaths::from_root(path)?.prepare_root()?;
    let _lock = lock_profile(path, Doing::Using).await?;
    // A sign-in that never finished, or one that was signed out, leaves the folder.
    let Some(profile) = read_profile(path)? else {
        return Ok(None);
    };
    let key = private_key(path, false)?;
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
    let client = manager
        .build_auth_client_with(SUBJECT, ProofHttpClient(http_client))
        .await?;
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
mod tests;
