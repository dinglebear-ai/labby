//! Gateway support for the MCP files extension (`io.modelcontextprotocol/files`).
//!
//! The extension moves file bytes outside JSON-RPC. An upstream tool that
//! takes a file answers the first `tools/call` with an `input_required`
//! result whose `_meta["io.modelcontextprotocol/files"].uploads` lists signed
//! targets; the client sends the bytes there and retries the call with the
//! echoed `requestState`. A tool that returns a file lists download targets in
//! the completed result's `_meta`. See the working-group draft (SEP-3635) and
//! `docs/surfaces/MCP.md#files-extension-sep-3635`.
//!
//! The gateway has four duties, all enforced here on the upstream proxy tail:
//!
//! - **Only hand out targets a client can use safely.** A `url` target with
//!   `credentials: "omit"` (a presigned URL) passes unchanged by default. A
//!   `path` target is relative to the upstream's MCP address, which the caller
//!   cannot see because Labby fronts many upstreams at one address, and an
//!   `include` target would need a credential the caller must never get. Labby
//!   replaces both with a target of its own and carries the bytes itself (see
//!   [`crate::mcp::files_relay`]), or refuses them when `[mcp.files] relay` is
//!   off. Targets that break the draft's shape and header rules are refused.
//! - **Bind the caller to the state it hands out.** The upstream sees Labby's
//!   credential, not the caller's, so its own `requestState` binding cannot
//!   tell callers apart. Labby encrypts the upstream state and seals it
//!   together with the caller, tool name and arguments, and refuses a retry
//!   whose binding differs with `-32602`. The encryption matters: rmcp's codec
//!   only signs, so a caller who could read the upstream's inner state could
//!   resend it bare and skip both the binding and the one-upload rule.
//! - **Allow one upload request per logical call.** A retry that comes back
//!   with a second upload request ends with `isError: true`.
//! - **Only hand out downloads to clients that declared `download`.**
//!
//! Target URLs, headers, form fields and `requestState` are secrets until they
//! expire, so nothing in this module logs them.

use std::sync::OnceLock;
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, MetaObject,
    RequestMetaObject, RequestStateCodec, SealOptions,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Extension identifier, as advertised in `server/discover` and declared by
/// clients in per-request `clientCapabilities`.
pub(crate) use labby_gateway::upstream::pool::extensions::FILES_EXTENSION_ID;

/// Prefix of a `requestState` that Labby sealed for a files call. Any other
/// state is an upstream's own and passes through as before.
const STATE_PREFIX: &str = "lbfiles1.";

/// Lifetime of a sealed state. The draft wants a state to outlive every
/// target it covers; Claude keeps upload URLs for up to 75 minutes when a call
/// has several targets, so two hours leaves room. An upstream's own shorter
/// expiry still applies when it opens its inner state.
const STATE_TTL: Duration = Duration::from_hours(2);

/// Settings a request declared for the files extension.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DeclaredFiles {
    pub(crate) upload: bool,
    pub(crate) download: bool,
}

impl DeclaredFiles {
    /// Read the declaration from a request's `_meta`. A request of an older
    /// protocol revision carries none and so declares neither direction, and
    /// a declaration naming an unknown `revision` counts as no declaration.
    pub(crate) fn from_meta(meta: Option<&RequestMetaObject>) -> Self {
        meta.and_then(RequestMetaObject::client_capabilities)
            .and_then(|capabilities| capabilities.extensions)
            .and_then(|extensions| extensions.get(FILES_EXTENSION_ID).cloned())
            .map_or_else(Self::default, |settings| Self::from_settings(&settings))
    }

    pub(crate) fn from_settings(settings: &Map<String, Value>) -> Self {
        if settings
            .get("revision")
            .is_some_and(|value| !value.is_null())
        {
            return Self::default();
        }
        Self {
            upload: settings.get("upload").is_some_and(Value::is_object),
            download: settings.get("download").is_some_and(Value::is_object),
        }
    }
}

/// What Labby advertises to one caller, from the files settings of the
/// upstreams the caller's route may see. `None` when none of them advertises
/// the extension, so Labby advertises nothing.
///
/// Labby offers `upload` only where an upstream does: the draft lets a gateway
/// advertise `upload` only if it implements it and the server advertised it. An
/// upstream declaring an unknown `revision` counts as not advertising, and
/// settings Labby does not know are ignored. `maxInlineBytes` stays out: the
/// upstreams' limits differ and Labby cannot tell a client which upstream a
/// tool belongs to before it calls, so clients send files out of band only.
/// `download` is a client-only setting.
pub(crate) fn advertised_settings<'a>(
    upstreams: impl IntoIterator<Item = &'a Map<String, Value>>,
) -> Option<Map<String, Value>> {
    let mut advertised = None;
    for settings in upstreams {
        if settings
            .get("revision")
            .is_some_and(|value| !value.is_null())
        {
            continue;
        }
        let entry = advertised.get_or_insert_with(Map::new);
        if settings.get("upload").is_some_and(Value::is_object) {
            entry.insert("upload".to_owned(), Value::Object(Map::new()));
        }
    }
    advertised
}

/// The caller, tool and arguments one logical call is bound to.
#[derive(Debug, Clone)]
pub(crate) struct FilesCallBinding {
    associated_data: Vec<u8>,
}

impl FilesCallBinding {
    /// Bind to the verified caller (`subject` plus the per-actor key when one
    /// exists), the tool name the caller used, and its arguments.
    pub(crate) fn new(
        subject: &str,
        actor_key: Option<&str>,
        tool: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> Self {
        let mut canonical = String::new();
        match arguments {
            Some(arguments) => write_canonical_object(arguments, &mut canonical),
            None => canonical.push_str("{}"),
        }
        let digest = hex::encode(Sha256::digest(canonical.as_bytes()));
        // Tuple encoding keeps the three fields apart without delimiters a
        // caller could smuggle into one of them.
        let associated_data =
            serde_json::to_vec(&("lbfiles1", subject, actor_key, tool, digest)).unwrap_or_default();
        Self { associated_data }
    }
}

/// Where a call stands in a files logical call, from its incoming state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilesRetry {
    /// The call carries no Labby files state: a first call, or an unrelated
    /// MRTR retry whose state is the upstream's own.
    None,
    /// The call is a retry inside a files logical call.
    Retry { upload_issued: bool },
}

#[derive(Debug, Serialize, Deserialize)]
struct SealedState {
    /// The upstream's own `requestState`, echoed back to it on retry.
    #[serde(rename = "s", default, skip_serializing_if = "Option::is_none")]
    upstream: Option<String>,
    /// Whether this logical call already issued an upload request.
    #[serde(rename = "u")]
    upload_issued: bool,
}

/// File name of the installation's files-extension key, kept in the
/// installation root.
pub(crate) const STATE_KEY_FILE: &str = "files-state.key";

/// Default relay size limits.
const DEFAULT_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
const DEFAULT_MAX_CALL_BYTES: u64 = 1024 * 1024 * 1024;

/// Resolved `[mcp.files]` settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FilesSettings {
    pub(crate) relay: crate::config::FilesRelayMode,
    pub(crate) max_file_bytes: u64,
    pub(crate) max_call_bytes: u64,
    pub(crate) target_policy: labby_gateway::files_transfer::TargetPolicy,
}

impl Default for FilesSettings {
    fn default() -> Self {
        Self::from_preferences(None)
    }
}

impl FilesSettings {
    pub(crate) fn from_preferences(prefs: Option<&crate::config::McpFilesPreferences>) -> Self {
        let prefs = prefs.cloned().unwrap_or_default();
        Self {
            relay: prefs.relay.unwrap_or_default(),
            max_file_bytes: prefs.max_file_bytes.unwrap_or(DEFAULT_MAX_FILE_BYTES),
            max_call_bytes: prefs.max_call_bytes.unwrap_or(DEFAULT_MAX_CALL_BYTES),
            target_policy: labby_gateway::files_transfer::TargetPolicy {
                allow_private_url_targets: prefs.allow_private_url_targets.unwrap_or(false),
            },
        }
    }
}

static SETTINGS: OnceLock<FilesSettings> = OnceLock::new();
static STATE_KEY_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Install this process's files settings and the directory that holds the
/// installation's key. Called once at startup, before any MCP request; later
/// calls change nothing. A process that never calls it (tests, embedders)
/// gets the defaults and a key that lives only as long as the process.
pub(crate) fn configure(
    prefs: Option<&crate::config::McpFilesPreferences>,
    state_dir: Option<&std::path::Path>,
) {
    SETTINGS.set(FilesSettings::from_preferences(prefs)).ok();
    if let Some(dir) = state_dir {
        STATE_KEY_PATH.set(dir.join(STATE_KEY_FILE)).ok();
    }
}

/// The settings [`configure`] installed, or the defaults.
pub(crate) fn settings() -> FilesSettings {
    SETTINGS.get().copied().unwrap_or_default()
}

/// The installation's key, and what Labby derives from it.
pub(crate) struct StateKey {
    codec: RequestStateCodec,
    /// Encrypts the upstream's inner state before `codec` seals it: the codec
    /// only signs, so without this a caller could read the inner state and
    /// resend it bare, skipping the binding and the one-upload rule.
    state_cipher: ChaCha20Poly1305,
    /// Encrypts relay tickets, which carry upstream targets the caller must
    /// not read. Derived from the installation key, so every process on the
    /// installation can open every other's tickets.
    pub(crate) ticket_key: [u8; 32],
}

/// The files-extension key: loaded from the installation's key file, so a
/// state or relay ticket survives a restart and works across every process of
/// the installation. Fails closed (`None`) when the file cannot be read or
/// created, or does not hold exactly 32 bytes; callers then refuse the call
/// rather than fall back to a key another process would not share, and the
/// next call tries again. Nothing about the key is logged.
pub(crate) fn state_key() -> Option<&'static StateKey> {
    static KEY: OnceLock<StateKey> = OnceLock::new();
    state_key_in(&KEY, STATE_KEY_PATH.get().map(std::path::PathBuf::as_path))
}

fn state_key_in<'a>(
    cell: &'a OnceLock<StateKey>,
    path: Option<&std::path::Path>,
) -> Option<&'a StateKey> {
    if let Some(key) = cell.get() {
        return Some(key);
    }
    let key = match path {
        Some(path) => load_or_create_key(path)
            .inspect_err(|error| {
                tracing::error!(
                    surface = "mcp",
                    service = "files",
                    action = "files.state_key",
                    path = %path.display(),
                    error = %error,
                    "files extension key file could not be read or created; file uploads and relays are refused until it is fixed"
                );
            })
            .ok()?,
        None => random_key().ok()?,
    };
    let codec = RequestStateCodec::new_with_keyring("i1", [("i1", key)]).ok()?;
    let mut derive_state = Sha256::new();
    derive_state.update(b"labby files request state v1");
    derive_state.update(key);
    let state_key: [u8; 32] = derive_state.finalize().into();
    let state_cipher = ChaCha20Poly1305::new_from_slice(&state_key).ok()?;
    let mut derive = Sha256::new();
    derive.update(b"labby files relay ticket v1");
    derive.update(key);
    Some(cell.get_or_init(|| StateKey {
        codec,
        state_cipher,
        ticket_key: derive.finalize().into(),
    }))
}

fn random_key() -> std::io::Result<[u8; 32]> {
    let mut key = [0_u8; 32];
    getrandom::fill(&mut key).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(key)
}

/// The codec, which binds and expires a state, and the cipher, which keeps
/// the upstream's inner state unreadable to the caller.
fn state_codec() -> Option<(&'static RequestStateCodec, &'static ChaCha20Poly1305)> {
    state_key().map(|key| (&key.codec, &key.state_cipher))
}

/// Read the 32-byte key at `path`, creating it (owner-only) when missing.
/// Creation is race-free across processes: the key is written to a private
/// temporary file and linked into place, and a process that loses the race
/// reads the winner's key.
///
/// # Errors
///
/// The I/O error, or `InvalidData` when the file does not hold 32 bytes.
pub(crate) fn load_or_create_key(path: &std::path::Path) -> std::io::Result<[u8; 32]> {
    let read = || {
        <[u8; 32]>::try_from(std::fs::read(path)?).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the file does not hold exactly 32 bytes",
            )
        })
    };
    match read() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        result => return result,
    }
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let key = random_key()?;
    let temp = dir.join(format!(
        ".{STATE_KEY_FILE}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let written = (|| {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(&key)?;
        file.sync_all()
    })();
    let linked = written.and_then(|()| std::fs::hard_link(&temp, path));
    drop(std::fs::remove_file(&temp));
    match linked {
        Ok(()) => Ok(key),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read(),
        Err(error) => Err(error),
    }
}

fn invalid_state() -> ErrorData {
    ErrorData::invalid_params(
        "requestState is invalid, expired, or does not match this call; start the call again",
        None,
    )
}

/// Open a Labby files state on an incoming retry and put the upstream's own
/// state back in its place.
///
/// # Errors
///
/// Returns a `-32602` error, without detail, when the state is not Labby's
/// to open or was sealed for another caller, tool or argument set.
pub(crate) fn open_request_state(
    request: &mut CallToolRequestParams,
    binding: &FilesCallBinding,
) -> Result<FilesRetry, ErrorData> {
    let Some(state) = request.request_state.as_deref() else {
        return Ok(FilesRetry::None);
    };
    let Some(sealed) = state.strip_prefix(STATE_PREFIX) else {
        return Ok(FilesRetry::None);
    };
    let (codec, cipher) = state_codec().ok_or_else(invalid_state)?;
    let encrypted = codec
        .open_with(sealed, &binding.associated_data)
        .map_err(|_| invalid_state())?;
    let (nonce, ciphertext) = encrypted.split_at_checked(12).ok_or_else(invalid_state)?;
    let payload = cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| invalid_state())?;
    let opened: SealedState = serde_json::from_slice(&payload).map_err(|_| invalid_state())?;
    request.request_state = opened.upstream;
    Ok(FilesRetry::Retry {
        upload_issued: opened.upload_issued,
    })
}

fn seal_state(
    binding: &FilesCallBinding,
    upstream: Option<String>,
    upload_issued: bool,
) -> Option<String> {
    let (codec, cipher) = state_codec()?;
    let payload = serde_json::to_vec(&SealedState {
        upstream,
        upload_issued,
    })
    .ok()?;
    let mut nonce = [0_u8; 12];
    getrandom::fill(&mut nonce).ok()?;
    let mut encrypted = nonce.to_vec();
    encrypted.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), payload.as_slice())
            .ok()?,
    );
    let sealed = codec.seal_with(
        &encrypted,
        &SealOptions::new()
            .associated_data(&binding.associated_data)
            .ttl(STATE_TTL),
    );
    Some(format!("{STATE_PREFIX}{sealed}"))
}

/// What Labby knows about whether an upstream call reached the tool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum UpstreamOutcome {
    /// The upstream answered, or Labby never sent the call.
    #[default]
    Known,
    /// The call was sent and no usable answer came back: the tool may have
    /// run. An upstream's own `-32602` is an answer, and passes through.
    Unknown,
}

/// What the upstream proxy tail learned about one call, for the files
/// extension: whether the tool may have run, and which upstream (and OAuth
/// subject) served it, so relay targets can name them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UpstreamTrace {
    pub(crate) outcome: UpstreamOutcome,
    pub(crate) upstream: Option<String>,
    pub(crate) oauth_subject: Option<String>,
}

/// The result for a files retry whose outcome is unknown. The draft requires
/// `isError: true` saying so; Labby does not resend the retry, and the text
/// claims nothing about whether the tool ran or the bytes were kept.
pub(crate) fn unknown_outcome() -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(
        "The outcome is unknown: the upstream server gave no usable answer to this retry, so the \
         tool may have run, in whole or in part. Labby did not resend it. Check whether it took \
         effect before calling the tool again.",
    )])
    .into()
}

fn tool_did_not_run(reason: &str) -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(format!(
        "The tool did not run: {reason}"
    ))])
    .into()
}

/// Make a response safe for a client on stdio, which has no HTTP address to
/// resolve a `path` target against and holds no Labby credential to send:
/// the draft lets a stdio server issue only presigned `url` targets with
/// `credentials: "omit"`. An upload request with any other target becomes
/// "the tool did not run"; such download targets are removed with a note.
/// Used where a stdio connection relays answers from an HTTP Labby (the
/// stdio bridge), whose relay targets name the daemon's own address.
pub(crate) fn for_stdio_client(response: CallToolResponse) -> CallToolResponse {
    use crate::config::FilesRelayMode;
    match response {
        CallToolResponse::InputRequired(mut result) => {
            let Some(uploads) = take_files_member(result.meta.as_mut(), "uploads") else {
                return CallToolResponse::InputRequired(result);
            };
            if let Err(reason) =
                validate_targets_for(&uploads, TargetKind::Upload, FilesRelayMode::Off)
            {
                return tool_did_not_run(&format!(
                    "this stdio connection can't use the upload target because {reason}."
                ));
            }
            put_files_member(&mut result.meta, "uploads", uploads);
            CallToolResponse::InputRequired(result)
        }
        CallToolResponse::Complete(mut result) => {
            let Some(downloads) = take_files_member(result.meta.as_mut(), "downloads") else {
                return CallToolResponse::Complete(result);
            };
            match validate_targets_for(&downloads, TargetKind::Download, FilesRelayMode::Off) {
                Ok(()) => put_files_member(&mut result.meta, "downloads", downloads),
                Err(reason) => result.content.push(ContentBlock::text(format!(
                    "The tool offered a file, but this stdio connection can't download it \
                     because {reason}."
                ))),
            }
            CallToolResponse::Complete(result)
        }
        other => other,
    }
}

/// Apply the gateway's files-extension duties to an upstream's response.
pub(crate) fn finish_response(
    response: CallToolResponse,
    binding: &FilesCallBinding,
    declared: DeclaredFiles,
    retry: FilesRetry,
    relay: Option<&crate::mcp::files_relay::RelayIssuer<'_>>,
) -> CallToolResponse {
    let mode = relay.map_or(crate::config::FilesRelayMode::Off, |relay| {
        relay.settings.relay
    });
    match response {
        CallToolResponse::InputRequired(mut result) => {
            let uploads = take_files_member(result.meta.as_mut(), "uploads");
            let Some(uploads) = uploads else {
                // Not an upload request. Inside a files logical call the
                // state still has to stay bound to this caller.
                if let FilesRetry::Retry { upload_issued } = retry {
                    match seal_state(binding, result.request_state.take(), upload_issued) {
                        Some(state) => result.request_state = Some(state),
                        None => {
                            return tool_did_not_run("Labby could not secure the request state.");
                        }
                    }
                }
                return CallToolResponse::InputRequired(result);
            };
            if matches!(
                retry,
                FilesRetry::Retry {
                    upload_issued: true
                }
            ) {
                return tool_did_not_run(
                    "the upstream server asked for the files a second time, which the files \
                     extension does not allow.",
                );
            }
            if !declared.upload {
                return tool_did_not_run(
                    "the upstream server asked for a file upload this client did not offer.",
                );
            }
            if result
                .input_requests
                .as_ref()
                .is_some_and(|requests| !requests.is_empty())
            {
                return tool_did_not_run(
                    "the upstream server mixed an upload request with other input requests.",
                );
            }
            if result.request_state.is_none() {
                return tool_did_not_run(
                    "the upstream server's upload request had no requestState.",
                );
            }
            if let Err(reason) = validate_targets_for(&uploads, TargetKind::Upload, mode) {
                return tool_did_not_run(&format!(
                    "Labby can't pass this upload on to the client because {reason}."
                ));
            }
            let uploads = match relay_targets(uploads, TargetKind::Upload, mode, relay) {
                Ok(uploads) => uploads,
                Err(reason) => {
                    return tool_did_not_run(&format!(
                        "Labby can't relay this upload because {reason}."
                    ));
                }
            };
            let Some(state) = seal_state(binding, result.request_state.take(), true) else {
                return tool_did_not_run("Labby could not secure the request state.");
            };
            result.request_state = Some(state);
            put_files_member(&mut result.meta, "uploads", uploads);
            CallToolResponse::InputRequired(result)
        }
        CallToolResponse::Complete(mut result) => {
            let Some(downloads) = take_files_member(result.meta.as_mut(), "downloads") else {
                return CallToolResponse::Complete(result);
            };
            if !declared.download {
                result.content.push(ContentBlock::text(
                    "The upstream server offered a file, but this client can't download files, \
                     so Labby left it out.",
                ));
                return CallToolResponse::Complete(result);
            }
            let downloads = match validate_targets_for(&downloads, TargetKind::Download, mode)
                .and_then(|()| relay_targets(downloads, TargetKind::Download, mode, relay))
            {
                Ok(downloads) => downloads,
                Err(reason) => {
                    result.content.push(ContentBlock::text(format!(
                        "The upstream server offered a file, but Labby left it out because \
                         {reason}."
                    )));
                    return CallToolResponse::Complete(result);
                }
            };
            put_files_member(&mut result.meta, "downloads", downloads);
            CallToolResponse::Complete(result)
        }
        other => other,
    }
}

/// Remove `_meta[FILES].<member>` and return it, dropping the extension key
/// when nothing else is left in it.
fn take_files_member(meta: Option<&mut MetaObject>, member: &str) -> Option<Value> {
    let meta = meta?;
    let files = meta.0.get_mut(FILES_EXTENSION_ID)?.as_object_mut()?;
    let value = files.remove(member);
    if files.is_empty() {
        meta.0.remove(FILES_EXTENSION_ID);
    }
    value.filter(|value| !value.is_null())
}

fn put_files_member(meta: &mut Option<MetaObject>, member: &str, value: Value) {
    let meta = meta.get_or_insert_with(|| MetaObject(Map::new()));
    let files = meta
        .0
        .entry(FILES_EXTENSION_ID)
        .or_insert_with(|| Value::Object(Map::new()));
    if !files.is_object() {
        *files = Value::Object(Map::new());
    }
    if let Some(files) = files.as_object_mut() {
        files.insert(member.to_owned(), value);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    Upload,
    Download,
}

const MAX_TARGETS: usize = 64;

/// Replace each target Labby relays under `mode` with its own.
fn relay_targets(
    targets: Value,
    kind: TargetKind,
    mode: crate::config::FilesRelayMode,
    relay: Option<&crate::mcp::files_relay::RelayIssuer<'_>>,
) -> Result<Value, &'static str> {
    let Value::Array(targets) = targets else {
        return Err("its target list is not an array");
    };
    let mut relayed_bytes = 0_u64;
    let mut out = Vec::with_capacity(targets.len());
    for target in targets {
        let Value::Object(object) = &target else {
            return Err("a target is not an object");
        };
        if !crate::mcp::files_relay::should_relay(object, mode) {
            out.push(target);
            continue;
        }
        let relay = relay.ok_or("Labby has no relay for this upstream")?;
        out.push(match kind {
            TargetKind::Upload => relay.relay_upload(object, &mut relayed_bytes)?,
            TargetKind::Download => relay.relay_download(object, &mut relayed_bytes)?,
        });
    }
    Ok(Value::Array(out))
}

/// Check targets under the client rules, except that a target Labby relays under `mode` may
/// be a `path` target or use `credentials: "include"`: Labby, not the
/// caller, sends those, and the transfer applies the client rules again.
pub(crate) fn validate_targets_for(
    targets: &Value,
    kind: TargetKind,
    mode: crate::config::FilesRelayMode,
) -> Result<(), &'static str> {
    validate_target_list(targets, kind, |target| {
        crate::mcp::files_relay::should_relay(target, mode)
    })
}

/// Validate a list of upload or download targets against the draft's target
/// rules, plus the gateway rules that apply to a pass-through gateway.
///
/// # Errors
///
/// Returns a short, secret-free reason for the first target Labby refuses.
#[cfg(test)]
pub(crate) fn validate_targets(targets: &Value, kind: TargetKind) -> Result<(), &'static str> {
    validate_target_list(targets, kind, |_| false)
}

fn validate_target_list(
    targets: &Value,
    kind: TargetKind,
    relayed: impl Fn(&Map<String, Value>) -> bool,
) -> Result<(), &'static str> {
    let targets = targets
        .as_array()
        .ok_or("its target list is not an array")?;
    if targets.is_empty() {
        return Err("its target list is empty");
    }
    if targets.len() > MAX_TARGETS {
        return Err("it lists too many targets");
    }
    let mut file_ids = std::collections::HashSet::new();
    for target in targets {
        let target = target.as_object().ok_or("a target is not an object")?;
        validate_target(target, kind, relayed(target))?;
        if kind == TargetKind::Upload {
            let file_id = present(target, "fileId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !file_ids.insert(file_id) {
                return Err("two targets name the same file");
            }
        }
    }
    Ok(())
}

/// A member counts as absent when it is missing or `null`.
fn present<'a>(target: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    target.get(key).filter(|value| !value.is_null())
}

fn validate_target(
    target: &Map<String, Value>,
    kind: TargetKind,
    relayed: bool,
) -> Result<(), &'static str> {
    let allowed: &[&str] = match kind {
        TargetKind::Upload => &[
            "fileId",
            "url",
            "path",
            "method",
            "form",
            "headers",
            "credentials",
            "expiresAt",
            "_meta",
        ],
        TargetKind::Download => &[
            "name",
            "mimeType",
            "size",
            "digest",
            "url",
            "path",
            "headers",
            "credentials",
            "expiresAt",
            "_meta",
        ],
    };
    if target
        .iter()
        .any(|(key, value)| !value.is_null() && !allowed.contains(&key.as_str()))
    {
        return Err("a target has a member the extension does not define");
    }

    match (present(target, "url"), present(target, "path")) {
        (Some(_), Some(_)) | (None, None) => {
            return Err("a target must give exactly one of url and path");
        }
        (None, Some(path)) if relayed => {
            if !path
                .as_str()
                .is_some_and(labby_gateway::files_transfer::is_valid_target_path)
            {
                return Err("a target's path is not valid");
            }
        }
        (None, Some(_)) => {
            return Err(
                "it uses a path target, which points at the upstream's own address and needs a \
                 gateway that carries the bytes itself",
            );
        }
        // Labby sends a relayed url itself and checks its scheme and address
        // then, under the operator's target policy.
        (Some(url), None) if relayed => validate_relayed_url(url)?,
        (Some(url), None) => validate_url(url)?,
    }

    match present(target, "credentials").and_then(Value::as_str) {
        Some("omit") => {}
        Some("include") if relayed => {}
        Some("include") => {
            return Err("it asks the client to send its credential to the upstream's storage");
        }
        _ => return Err("a target's credentials is missing or not omit or include"),
    }

    if let Some(expires) = present(target, "expiresAt")
        && !expires
            .as_str()
            .is_some_and(|value| value.parse::<jiff::Timestamp>().is_ok())
    {
        return Err("a target's expiresAt is not an RFC 3339 time");
    }
    if let Some(meta) = present(target, "_meta")
        && !meta.is_object()
    {
        return Err("a target's _meta is not an object");
    }

    let has_form = present(target, "form").is_some();
    if let Some(headers) = present(target, "headers") {
        validate_headers(headers, has_form)?;
    }

    match kind {
        TargetKind::Upload => validate_upload_members(target),
        TargetKind::Download => validate_download_members(target),
    }
}

fn validate_url(url: &Value) -> Result<(), &'static str> {
    let url = url.as_str().ok_or("a target's url is not a string")?;
    if url.len() > 8192 {
        return Err("a target's url is too long");
    }
    let parsed = url::Url::parse(url).map_err(|_| "a target's url is not an absolute URL")?;
    if parsed.scheme() != "https" {
        return Err("a target's url is not https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("a target's url carries a user name or password");
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("a target's url has no host");
    }
    Ok(())
}

fn validate_relayed_url(url: &Value) -> Result<(), &'static str> {
    let url = url.as_str().ok_or("a target's url is not a string")?;
    if url.len() > 8192 {
        return Err("a target's url is too long");
    }
    let parsed = url::Url::parse(url).map_err(|_| "a target's url is not an absolute URL")?;
    let allow_http = settings().target_policy.allow_private_url_targets;
    if !(parsed.scheme() == "https" || (allow_http && parsed.scheme() == "http")) {
        return Err("a target's url is not https");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("a target's url carries a user name or password");
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("a target's url has no host");
    }
    Ok(())
}

/// Fetch "forbidden request headers", plus headers the client sets itself.
const FORBIDDEN_HEADERS: &[&str] = &[
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "authorization",
    "connection",
    "content-length",
    "cookie",
    "cookie2",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "referer",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "via",
];

/// Headers that must not appear beside a multipart `form`, because the client
/// builds the body and its framing.
const FORM_FORBIDDEN_HEADERS: &[&str] = &[
    "content-type",
    "content-encoding",
    "content-range",
    "content-digest",
    "repr-digest",
];

const MAX_HEADERS: usize = 16;

fn validate_headers(headers: &Value, has_form: bool) -> Result<(), &'static str> {
    let headers = headers
        .as_object()
        .ok_or("a target's headers is not an object")?;
    if headers.len() > MAX_HEADERS {
        return Err("a target has too many headers");
    }
    for (name, value) in headers {
        let value = value
            .as_str()
            .ok_or("a target header value is not a string")?;
        if name.is_empty() || name.len() > 128 || !name.bytes().all(is_header_token_byte) {
            return Err("a target header name is not valid");
        }
        if value.len() > 4096
            || value
                .bytes()
                .any(|byte| matches!(byte, b'\r' | b'\n' | 0) || (byte < 0x20 && byte != b'\t'))
        {
            return Err("a target header value is not valid");
        }
        let lower = name.to_ascii_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str())
            || lower.starts_with("proxy-")
            || lower.starts_with("sec-")
        {
            return Err("a target sets a header the client must set itself");
        }
        if has_form && FORM_FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            return Err("a form target sets a header that conflicts with its form");
        }
    }
    Ok(())
}

/// RFC 9110 `tchar`.
fn is_header_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn validate_upload_members(target: &Map<String, Value>) -> Result<(), &'static str> {
    let file_id = present(target, "fileId")
        .and_then(Value::as_str)
        .ok_or("an upload target has no fileId")?;
    if file_id.is_empty() || file_id.chars().count() > 128 {
        return Err("an upload target's fileId is not 1 to 128 characters");
    }
    let method = match present(target, "method") {
        None => "PUT",
        Some(method) => method
            .as_str()
            .ok_or("an upload target's method is not a string")?,
    };
    if !matches!(method, "PUT" | "POST") {
        return Err("an upload target's method is not PUT or POST");
    }
    if let Some(form) = present(target, "form") {
        if method != "POST" {
            return Err("an upload form target does not use POST");
        }
        validate_form(form)?;
    }
    Ok(())
}

fn validate_form(form: &Value) -> Result<(), &'static str> {
    let form = form
        .as_object()
        .ok_or("an upload target's form is not an object")?;
    if form
        .iter()
        .any(|(key, value)| !value.is_null() && !matches!(key.as_str(), "fields" | "fileField"))
    {
        return Err("an upload form has a member the extension does not define");
    }
    let file_field = present(form, "fileField")
        .and_then(Value::as_str)
        .ok_or("an upload form has no fileField")?;
    if !is_form_name(file_field) {
        return Err("an upload form's fileField is not valid");
    }
    let fields = present(form, "fields")
        .and_then(Value::as_array)
        .ok_or("an upload form's fields is not an array")?;
    if fields.len() > 32 {
        return Err("an upload form has too many fields");
    }
    let mut total = 0_usize;
    for field in fields {
        let field = field
            .as_object()
            .ok_or("an upload form field is not an object")?;
        if field
            .iter()
            .any(|(key, value)| !value.is_null() && !matches!(key.as_str(), "name" | "value"))
        {
            return Err("an upload form field has a member the extension does not define");
        }
        let name = present(field, "name")
            .and_then(Value::as_str)
            .ok_or("an upload form field has no name")?;
        let value = present(field, "value")
            .and_then(Value::as_str)
            .ok_or("an upload form field has no value")?;
        if !is_form_name(name) || name.len() > 128 || name == file_field {
            return Err("an upload form field name is not valid");
        }
        if value.len() > 8192 || value.bytes().any(|byte| matches!(byte, b'\r' | b'\n' | 0)) {
            return Err("an upload form field value is not valid");
        }
        total += name.len() + value.len();
    }
    if total > 65_536 {
        return Err("an upload form is too large");
    }
    Ok(())
}

fn is_form_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
}

fn validate_download_members(target: &Map<String, Value>) -> Result<(), &'static str> {
    if !present(target, "mimeType").is_some_and(Value::is_string) {
        return Err("a download target has no mimeType");
    }
    if !present(target, "size").is_some_and(Value::is_u64) {
        return Err("a download target has no valid size");
    }
    if let Some(name) = present(target, "name")
        && !name.is_string()
    {
        return Err("a download target's name is not a string");
    }
    if let Some(digest) = present(target, "digest") {
        let digest = digest
            .as_object()
            .ok_or("a download target's digest is not an object")?;
        let algorithm = present(digest, "algorithm").and_then(Value::as_str);
        let value = present(digest, "value").and_then(Value::as_str);
        if algorithm != Some("sha-256") || value.is_none() {
            return Err("a download target's digest is not a sha-256 digest");
        }
        if digest
            .iter()
            .any(|(key, value)| !value.is_null() && !matches!(key.as_str(), "algorithm" | "value"))
        {
            return Err("a download target's digest has a member the extension does not define");
        }
    }
    Ok(())
}

/// Write `value` as JSON with object members sorted and numbers normalized,
/// so two argument sets that are equal as JSON instances (member order and
/// number spelling aside) produce the same text.
fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&canonical_number(number)),
        Value::String(text) => {
            out.push_str(&serde_json::to_string(text).unwrap_or_default());
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(object) => write_canonical_object(object, out),
    }
}

fn write_canonical_object(object: &Map<String, Value>, out: &mut String) {
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    out.push('{');
    for (index, key) in keys.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key).unwrap_or_default());
        out.push(':');
        if let Some(value) = object.get(key) {
            write_canonical(value, out);
        }
    }
    out.push('}');
}

fn canonical_number(number: &serde_json::Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    match number.as_f64() {
        // Whole floats that fit an i64 compare equal to the integer.
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        Some(value) if value.fract() == 0.0 && value.abs() < 9.0e15 => (value as i64).to_string(),
        Some(value) => value.to_string(),
        None => number.to_string(),
    }
}

#[cfg(test)]
#[path = "files_extension_tests.rs"]
mod tests;
