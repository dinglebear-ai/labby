//! Host-brokered artifact writes for Code Mode.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use crate::error::ToolError;
use crate::util::{lab_home, redact_home};
use labby_runtime::path_safety::reject_existing_symlink_ancestors;

const DEFAULT_CONTENT_TYPE: &str = "text/plain";
mod budget;
mod config;
mod path;
pub(crate) mod publication;
pub use config::install_artifact_config_defaults;
pub(crate) use config::{artifact_max_bytes, artifact_max_store_bytes, artifact_retention_runs};
mod read;
mod retention;
use path::normalize_artifact_path;
pub(crate) use read::MAX_DOWNLOAD_BYTES;
pub use read::read_receipted_artifact;

/// Upper bound on the `content_type` metadata string.
///
/// This is the one artifact field that *does* reach the model: unlike `content`
/// (written to disk, never returned), `content_type` rides the receipt back into
/// the execution response and the truncation marker. So it gets a context-bound
/// cap; a snippet can't bloat the response with a megabyte `contentType`.
const MAX_CONTENT_TYPE_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CodeModeArtifactWrite {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub content_type: Option<String>,
    /// `base64` for binary content; absent for UTF-8 text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

impl CodeModeArtifactWrite {
    /// The bytes to store: the text itself, or the decoded base64.
    fn bytes(&self) -> Result<std::borrow::Cow<'_, [u8]>, ToolError> {
        match self.encoding.as_deref() {
            None | Some("utf8") => Ok(std::borrow::Cow::Borrowed(self.content.as_bytes())),
            Some("base64") => {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .decode(self.content.as_bytes())
                    .or_else(|_| {
                        base64::engine::general_purpose::URL_SAFE_NO_PAD
                            .decode(self.content.trim_end_matches('=').as_bytes())
                    })
                    .map(std::borrow::Cow::Owned)
                    .map_err(|_| ToolError::InvalidParam {
                        message: "artifact content is not valid base64".into(),
                        param: "content".into(),
                    })
            }
            Some(_) => Err(ToolError::InvalidParam {
                message: "artifact encoding must be \"utf8\" or \"base64\"".into(),
                param: "encoding".into(),
            }),
        }
    }
}

/// Receipt for one successfully persisted artifact. `bytes`/`sha256`/
/// `content_type` are always derived together from the same content that was
/// written. Fields are module-visible (not `pub`), so no code outside the
/// `code_mode` module can mint a receipt; within the module,
/// [`write_code_mode_artifact`] is by convention the sole producer, which keeps
/// the digest and byte-count honest. serde serializes the fields into the
/// execution response regardless of their visibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodeModeArtifactReceipt {
    /// Opaque retrieval identifier; absent on legacy or restricted writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) artifact_id: Option<String>,
    pub(crate) path: String,
    #[serde(skip)]
    pub(crate) absolute_path: String,
    pub(crate) content_type: String,
    pub(crate) bytes: usize,
    pub(crate) sha256: String,
    /// Where the host's Stash keeps a copy, or why it has none though the
    /// script asked for one. Absent when nothing was to be kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stash: Option<serde_json::Value>,
}

impl CodeModeArtifactReceipt {
    /// Opaque storage identity derived from the broker-minted receipt. Authorize
    /// the execution before using it to resolve retained artifact bytes.
    #[must_use]
    pub fn storage_run_id(&self) -> Option<String> {
        let suffix = format!("/{}", self.path);
        let absolute = self.absolute_path.replace('\\', "/");
        let parent = absolute.strip_suffix(&suffix)?;
        let (store, id) = parent.rsplit_once('/')?;
        if !store.ends_with("/code-mode-artifacts")
            || id.is_empty()
            || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        {
            return None;
        }
        Some(id.to_owned())
    }
}

fn artifact_store_root() -> PathBuf {
    lab_home().join("code-mode-artifacts")
}

#[must_use]
pub(crate) fn code_mode_artifact_root(run_id: &str) -> PathBuf {
    artifact_store_root().join(run_id)
}

#[cfg(test)]
pub(crate) async fn prune_fixture_store(store: &tempfile::TempDir) {
    let _reservation = publication::lock_store(store.path()).await.unwrap();
    prune_artifact_runs_locked(
        store.path(),
        1,
        None,
        &HashSet::new(),
        &crate::artifact_access::retention_owner(
            &crate::CodeModeCaller::TrustedLocal,
            &crate::ToolScope::default(),
            store.path(),
        ),
        None,
    )
    .await;
}

/// Process-global set of run ids whose execution is still in flight.
///
/// The artifact store is shared across all concurrent Code Mode executions, and
/// pruning runs on the first write of *any* run. Without this set, a run with a
/// low `retain` could `remove_dir_all` a *different* concurrent run's directory
/// while that run is still writing into it. Membership here makes a run's
/// directory un-prunable for as long as it is executing — see
/// [`ActiveArtifactRun`].
fn active_runs() -> &'static Mutex<HashMap<String, usize>> {
    static ACTIVE: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Snapshot the currently-active run ids so a prune pass can exclude them.
pub(crate) fn active_artifact_runs_snapshot() -> HashSet<String> {
    active_runs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys()
        .cloned()
        .collect()
}

/// RAII registration of an in-flight run id. Nested guards share ownership;
/// hold it for the whole run; `Drop` removes the id so the directory becomes
/// eligible for pruning only after the run has finished.
pub(crate) struct ActiveArtifactRun {
    run_id: String,
}

impl ActiveArtifactRun {
    pub(crate) fn register(run_id: &str) -> Self {
        *active_runs()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(run_id.to_string())
            .or_default() += 1;
        Self {
            run_id: run_id.to_string(),
        }
    }
}

impl Drop for ActiveArtifactRun {
    fn drop(&mut self) {
        let mut runs = active_runs().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(owners) = runs.get_mut(&self.run_id) {
            *owners -= 1;
            if *owners == 0 {
                runs.remove(&self.run_id);
            }
        }
    }
}

/// Split runs, in their order, into those where an artifact was saved on
/// purpose and those with automatic copies only.
async fn by_intent(store_root: &Path, runs: Vec<String>) -> (Vec<String>, Vec<String>) {
    let (mut deliberate, mut automatic) = (Vec::new(), Vec::new());
    for name in runs {
        let marker = store_root
            .join(&name)
            .join(crate::artifact_access::METADATA_DIR)
            .join(crate::artifact_access::DELIBERATE_MARKER);
        if tokio::fs::try_exists(marker).await.unwrap_or(false) {
            deliberate.push(name);
        } else {
            automatic.push(name);
        }
    }
    (deliberate, automatic)
}

/// Core prune over an explicit store root (so tests need no `$LABBY_HOME`).
///
/// Removes the oldest run directories that fall outside *either* the run-count
/// cap (`retain`, newest-N of the runs that saved something on purpose, and
/// newest-N of the others) *or* the total-byte budget (`max_store_bytes`,
/// newest-fits-first). `retain == 0` disables the count rule and
/// `max_store_bytes == 0` disables the byte rule; with both off this is a no-op.
///
/// Only directories whose names parse as ULIDs — i.e. run directories this
/// feature created — are ever considered for removal, so an operator's stray
/// file or directory under the store can never be collected. Run ids in
/// `active` are skipped unconditionally (even past either limit) so a concurrent
/// run's directory is never deleted while it is still writing. Errors are
/// swallowed (best-effort, debug-logged); pruning must never fail a run.
async fn prune_artifact_runs_locked(
    store_root: &Path,
    retain: usize,
    byte_budget: Option<(u64, &budget::RunTotals)>,
    active: &HashSet<String>,
    owner: &str,
    incoming: Option<&str>,
) {
    let count_pruning = retain > 0;
    let byte_pruning = byte_budget.is_some();
    if !count_pruning && !byte_pruning {
        return;
    }
    let mut entries = match tokio::fs::read_dir(store_root).await {
        Ok(entries) => entries,
        // Store not created yet (no artifact has ever been written): nothing to prune.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        // Any other read failure (EACCES, EIO, store replaced by a file, …)
        // disables retention for this run; surface it so unbounded growth is
        // diagnosable rather than silent.
        Err(err) => {
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode",
                error = %err,
                "code-mode artifact retention disabled: cannot read store directory"
            );
            return;
        }
    };
    let mut run_dirs: Vec<String> = Vec::new();
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            // A mid-enumeration failure can leave `run_dirs` short and skip
            // pruning entirely; log it so under-pruning isn't silent.
            Err(err) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "codemode",
                    error = %err,
                    "code-mode artifact retention: store enumeration interrupted; store may be under-pruned"
                );
                break;
            }
        };
        let is_dir = entry
            .file_type()
            .await
            .map(|file_type| file_type.is_dir())
            .unwrap_or(false);
        if !is_dir {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if Ulid::from_string(&name).is_ok() && budget::owned_run(&entry.path(), owner).await {
            run_dirs.push(name);
        }
    }
    if let Some(name) = incoming
        && !run_dirs.iter().any(|existing| existing == name)
    {
        run_dirs.push(name.to_owned());
    }
    run_dirs.sort(); // ascending: oldest ULID first
    // Runs that hold only automatic copies come last and are counted on their
    // own, so however many there are, they never push out what was saved on
    // purpose.
    let (deliberate, automatic) = by_intent(store_root, run_dirs).await;
    let deliberate_runs = deliberate.len();
    let newest_first: Vec<String> = deliberate
        .into_iter()
        .rev()
        .chain(automatic.into_iter().rev())
        .collect();

    // Admission already measured every payload under the mutation guard.
    let run_bytes = |name: &str| {
        byte_budget
            .and_then(|(_, runs)| runs.get(name))
            .map_or(0, |(bytes, _)| *bytes)
    };

    // Active payloads have priority regardless of ULID order. Reserve their
    // bytes before selecting inactive runs, so a newer inactive run cannot
    // consume space that an older protected execution already occupies.
    let mut cumulative: u64 = if byte_pruning {
        newest_first
            .iter()
            .filter(|name| active.contains(*name))
            .map(|name| run_bytes(name))
            .fold(0, u64::saturating_add)
    } else {
        0
    };
    let mut to_remove: Vec<String> = Vec::new();
    for (idx, name) in newest_first.iter().enumerate() {
        if active.contains(name) {
            continue;
        }
        let candidate = if byte_pruning {
            cumulative.saturating_add(run_bytes(name))
        } else {
            cumulative
        };
        let rank = idx.checked_sub(deliberate_runs).unwrap_or(idx);
        let within_count = !count_pruning || rank < retain;
        let within_bytes = byte_budget.is_none_or(|(limit, _)| candidate <= limit);
        if within_count && within_bytes {
            cumulative = candidate;
        } else {
            to_remove.push(name.clone());
        }
    }

    for name in to_remove {
        let path = store_root.join(&name);
        if let Err(err) = tokio::fs::remove_dir_all(&path).await {
            tracing::debug!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode",
                error = %err,
                "failed to prune old code-mode artifact directory"
            );
        }
    }
}

pub(crate) async fn write_code_mode_artifact(
    root: &Path,
    request: &CodeModeArtifactWrite,
    max_bytes: usize,
    owner: &str,
) -> Result<CodeModeArtifactReceipt, ToolError> {
    let rel_path = normalize_artifact_path(&request.path)?;
    let content_type = normalize_content_type(request.content_type.as_deref())?;
    let bytes = request.bytes()?;
    let bytes: &[u8] = &bytes;
    if bytes.len() > max_bytes {
        return Err(ToolError::InvalidParam {
            message: format!(
                "artifact content is {} bytes; maximum is {max_bytes} bytes",
                bytes.len(),
            ),
            param: "content".to_string(),
        });
    }

    let destination = root.join(&rel_path);
    reject_existing_symlink_ancestors(root, &destination)?;
    let _reservation = publication::lock_store(root.parent().ok_or_else(|| {
        budget::accounting_error(std::io::Error::other("artifact run has no store root"))
    })?)
    .await?;
    let marker = root.join(crate::artifact_access::METADATA_DIR).join(owner);
    reject_existing_symlink_ancestors(root, &marker)?;
    let owned = budget::owned_run(root, owner).await;
    if !owned
        && tokio::fs::try_exists(root)
            .await
            .map_err(budget::accounting_error)?
    {
        return Err(ToolError::Sdk {
            sdk_kind: "forbidden".into(),
            message: "artifact run belongs to a different or unknown owner".into(),
        });
    }
    budget::admit(root, bytes.len(), artifact_max_store_bytes(), owner).await?;
    if !owned {
        tokio::fs::create_dir_all(root.join(crate::artifact_access::METADATA_DIR))
            .await
            .map_err(budget::accounting_error)?;
        publication::publish(&marker, &[]).await?;
    }

    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| ToolError::Sdk {
                sdk_kind: "internal_error".to_string(),
                message: format!("failed to create artifact directory: {err}"),
            })?;
    }
    reject_existing_symlink_ancestors(root, &destination)?;

    publication::publish(&destination, bytes).await?;

    let sha256 = Sha256::digest(bytes);

    Ok(CodeModeArtifactReceipt {
        artifact_id: None,
        path: rel_path,
        absolute_path: redact_home(&destination.display().to_string()),
        content_type,
        bytes: bytes.len(),
        sha256: hex::encode(sha256),
        stash: None,
    })
}

/// Whether `value` is a content type an artifact receipt accepts as is.
pub(crate) fn is_valid_content_type(value: &str) -> bool {
    normalize_content_type(Some(value)).is_ok_and(|normalized| normalized == value)
}

/// Normalize and validate the artifact receipt `content_type`.
///
/// The receipt (and the truncation marker) carry this string into the model's
/// context, so unlike the on-disk content it needs a small fixed cap and a
/// conservative media-type grammar.
fn normalize_content_type(content_type: Option<&str>) -> Result<String, ToolError> {
    let Some(value) = content_type else {
        return Ok(DEFAULT_CONTENT_TYPE.to_string());
    };
    if value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(invalid_content_type(
            "artifact content_type must not contain ASCII control characters",
        ));
    }

    let trimmed = value.trim_matches(' ');
    if trimmed.is_empty() {
        return Ok(DEFAULT_CONTENT_TYPE.to_string());
    }
    if trimmed.len() > MAX_CONTENT_TYPE_BYTES {
        return Err(ToolError::InvalidParam {
            message: format!(
                "artifact content_type is {} bytes; maximum is {MAX_CONTENT_TYPE_BYTES} bytes",
                trimmed.len(),
            ),
            param: "content_type".to_string(),
        });
    }
    if !trimmed.is_ascii() {
        return Err(invalid_content_type(
            "artifact content_type must be ASCII type/subtype",
        ));
    }
    if trimmed.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(invalid_content_type(
            "artifact content_type must not contain embedded whitespace",
        ));
    }

    let Some((media_type, subtype)) = trimmed.split_once('/') else {
        return Err(invalid_content_type(
            "artifact content_type must use type/subtype syntax",
        ));
    };
    if media_type.is_empty() || subtype.is_empty() || subtype.contains('/') {
        return Err(invalid_content_type(
            "artifact content_type must use type/subtype syntax",
        ));
    }
    if !media_type.bytes().all(is_content_type_token_char)
        || !subtype.bytes().all(is_content_type_token_char)
    {
        return Err(invalid_content_type(
            "artifact content_type must contain only token characters",
        ));
    }

    Ok(trimmed.to_string())
}

fn invalid_content_type(message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: "content_type".to_string(),
    }
}

fn is_content_type_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
        )
}

#[cfg(test)]
mod active_guard_tests;
