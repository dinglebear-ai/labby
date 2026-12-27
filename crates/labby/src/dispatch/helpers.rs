//! Shared dispatch helpers used across all service modules.

use std::cell::RefCell;
use std::collections::HashMap;

use labby_primitives::action::ActionSpec;
use serde_json::Value;

use crate::dispatch::error::ToolError;

/// Lexical `..`/absolute-component path-traversal guard.
///
/// The implementation now lives in `labby_runtime::path_safety` (alongside the
/// canonicalizing guards it shares the `path_traversal` kind with) so the
/// standalone gateway crates can use it. It is re-exported here so existing
/// `crate::dispatch::helpers::reject_path_traversal` callers keep working.
pub use labby_runtime::path_safety::reject_path_traversal;

#[cfg(test)]
thread_local! {
    static TEST_LABBY_HOME: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn test_lab_home() -> Option<std::path::PathBuf> {
    TEST_LABBY_HOME.with(|slot| slot.borrow().clone())
}

#[cfg(test)]
pub(crate) fn set_test_lab_home(path: Option<std::path::PathBuf>) {
    TEST_LABBY_HOME.with(|slot| *slot.borrow_mut() = path);
}

/// Thread-affine fixture override with nested, unwind-safe restoration.
///
/// Concurrent test runtimes must never share a mutable home. Blocking setup
/// work explicitly captures and reinstalls the caller's override on its worker.
#[cfg(test)]
pub(crate) struct TestLabHomeGuard {
    previous: Option<std::path::PathBuf>,
    _thread_affinity: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(test)]
impl TestLabHomeGuard {
    pub(crate) fn set(path: std::path::PathBuf) -> Self {
        let previous = TEST_LABBY_HOME.with(|slot| slot.replace(Some(path)));
        Self {
            previous,
            _thread_affinity: std::marker::PhantomData,
        }
    }
}

#[cfg(test)]
impl Drop for TestLabHomeGuard {
    fn drop(&mut self) {
        set_test_lab_home(self.previous.take());
    }
}

/// Resolve the lab home directory: `$LABBY_HOME` if set, else `$HOME/.labby/`.
///
/// Lives in `helpers` (a leaf module) rather than `setup` so peer services
/// can resolve the path without importing the `setup` orchestrator — see
/// `dispatch/CLAUDE.md` § Orchestrator Exception.
#[must_use]
pub fn lab_home() -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(path) = test_lab_home() {
        return path;
    }
    if let Ok(home) = std::env::var("LABBY_HOME")
        && !home.is_empty()
    {
        return std::path::PathBuf::from(home);
    }
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => std::path::PathBuf::from(home).join(".labby"),
        // Fail closed: never anchor token/secret/artifact/DB storage to the
        // process CWD (CWE-426/377). For a daemon the CWD is attacker-influenced
        // and non-durable, so derive a fixed absolute location under the system
        // temp dir instead and WARN so the misconfiguration is visible.
        _ => {
            let fallback = std::env::temp_dir().join("labby");
            tracing::warn!(
                fallback = %fallback.display(),
                "neither LABBY_HOME nor HOME is set; using a temp-dir fallback for lab home instead of the process CWD"
            );
            fallback
        }
    }
}

/// Replace the user's home-directory prefix with literal `~` so paths
/// embedded in log events, response bodies, and error messages don't leak
/// the OS username.
///
/// Preserves per-runtime subdirs (`~/.claude/plugins/` vs `~/.codex/plugins/`
/// vs `~/.labby/bin/<agent_id>/` remain distinguishable). Safe on any input:
/// if `HOME` is unset or the path doesn't sit under it, the input is
/// returned unchanged.
///
/// lab-zxx5.27: promoted to shared helpers so `node/` install paths can
/// call it without reaching into a sibling service's private module.
#[must_use]
pub fn redact_home(path: &str) -> String {
    let Some(home) = std::env::var_os("HOME") else {
        return path.to_string();
    };
    let home = home.to_string_lossy();
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return path.to_string();
    }
    if let Some(rest) = path.strip_prefix(home) {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return "~".to_string();
        }
        return format!("~/{rest}");
    }
    path.to_string()
}

/// The error for an option or environment variable that names a file or folder
/// Labby cannot use. `input` is spelled as the caller writes it (`--bundle`).
///
/// A path that is missing, unreadable or refused by a check is the caller's to
/// correct, so the error is `invalid_param`. Any other I/O failure, such as a
/// failing disk, is no input mistake and stays unclassified. Use this only for
/// checks that run before the operation changes anything.
pub(crate) fn path_input_error(
    input: &str,
    path: &std::path::Path,
    error: anyhow::Error,
) -> anyhow::Error {
    use std::io::ErrorKind;

    let named = format!("{input} {}", path.display());
    let caller_can_correct = error.downcast_ref::<std::io::Error>().is_none_or(|error| {
        // `Other` is what Labby's own file checks return; the operating system
        // never does.
        matches!(
            error.kind(),
            ErrorKind::NotFound
                | ErrorKind::PermissionDenied
                | ErrorKind::NotADirectory
                | ErrorKind::IsADirectory
                | ErrorKind::InvalidInput
                | ErrorKind::InvalidData
                | ErrorKind::Other
        ) || is_symlink_refusal(error)
    });
    if caller_can_correct {
        crate::config::cli::invalid(format!("{named}: {error:#}")).into()
    } else {
        error.context(named)
    }
}

/// Whether a file was not opened because its path is a symbolic link.
fn is_symlink_refusal(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(nix::libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

/// Read an environment variable, returning `None` if absent or empty.
pub fn env_non_empty(name: &str) -> Option<String> {
    ENV_OVERRIDE
        .with(|override_map| {
            override_map
                .borrow()
                .as_ref()
                .and_then(|values| values.get(name).cloned())
        })
        .or_else(|| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
}

thread_local! {
    static ENV_OVERRIDE: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
}

pub fn with_env_override<T>(values: HashMap<String, String>, f: impl FnOnce() -> T) -> T {
    ENV_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(values));
        let result = f();
        slot.replace(previous);
        result
    })
}

thread_local! {
    static ENV_KEYS_OUTSIDE_DOTENV_OVERRIDE: RefCell<Option<std::collections::BTreeSet<String>>> =
        const { RefCell::new(None) };
}

/// Whether `name` is controlled by the process environment rather than by
/// `.env`; see [`crate::config::env_key_set_outside_dotenv`]. A thread-local
/// override lets tests model a service-manager-set variable.
pub fn env_set_outside_dotenv(name: &str) -> bool {
    ENV_KEYS_OUTSIDE_DOTENV_OVERRIDE
        .with(|slot| slot.borrow().as_ref().map(|keys| keys.contains(name)))
        .unwrap_or_else(|| crate::config::env_key_set_outside_dotenv(name))
}

pub fn with_env_keys_set_outside_dotenv<T>(
    keys: std::collections::BTreeSet<String>,
    f: impl FnOnce() -> T,
) -> T {
    ENV_KEYS_OUTSIDE_DOTENV_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(keys));
        let result = f();
        slot.replace(previous);
        result
    })
}

/// Serialize any `Serialize` value to `serde_json::Value`.
pub fn to_json<T: serde::Serialize>(v: T) -> Result<Value, ToolError> {
    serde_json::to_value(v).map_err(|e| ToolError::Sdk {
        sdk_kind: "decode_error".to_string(),
        message: e.to_string(),
    })
}

/// Rough byte-based token estimator for dispatch telemetry logs.
///
/// Uses the conventional ~4-bytes-per-token heuristic — cheap, dependency-free,
/// and accurate enough for capacity/cost tracking; do NOT use for LLM budget
/// enforcement. Lives in this shared dispatch leaf so the MCP, HTTP, and CLI
/// surfaces can all attribute tokens without crossing the `api -> mcp` boundary.
#[must_use]
pub fn estimate_tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// Count compact JSON bytes without retaining a second serialized payload.
fn serialized_json_bytes<T: serde::Serialize>(value: &T) -> usize {
    #[derive(Default)]
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter::default();
    if serde_json::to_writer(&mut counter, value).is_ok() {
        counter.0
    } else {
        0
    }
}

/// Token estimate for a JSON value, computed against its serialized form.
#[must_use]
pub fn estimate_tokens_value(value: &Value) -> usize {
    serialized_json_bytes(value).div_ceil(4)
}

/// Token estimate for an MCP arguments map (`request.arguments`).
#[must_use]
pub fn estimate_tokens_args(arguments: &serde_json::Map<String, Value>) -> usize {
    serialized_json_bytes(arguments).div_ceil(4)
}

/// Check the `params` of an `action` + `params` request: an object, or absent
/// (`null`). Param parsers read missing keys as defaults, so any other value
/// would run the action as if nothing had been passed.
pub fn require_params_object(params: &Value) -> Result<(), ToolError> {
    if params.is_null() || params.is_object() {
        return Ok(());
    }
    Err(ToolError::InvalidParam {
        message: "params must be an object".to_string(),
        param: "params".to_string(),
    })
}

/// Extract a required string parameter from a JSON object.
pub fn require_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    match params.get(key) {
        None => Err(ToolError::MissingParam {
            message: format!("missing required parameter `{key}`"),
            param: key.to_string(),
        }),
        Some(value) => value.as_str().ok_or_else(|| ToolError::InvalidParam {
            message: format!("parameter `{key}` must be a string"),
            param: key.to_string(),
        }),
    }
}

#[cfg(test)]
#[test]
fn required_string_reports_absent_or_wrong_type() {
    let missing = require_str(&serde_json::json!({}), "title").unwrap_err();
    assert_eq!(missing.kind(), "missing_param");
    assert_eq!(missing.user_message(), "missing required parameter `title`");

    for value in [
        serde_json::json!(null),
        serde_json::json!(12),
        serde_json::json!(false),
        serde_json::json!([]),
        serde_json::json!({}),
    ] {
        let params = serde_json::json!({"title": value});
        let invalid = require_str(&params, "title").unwrap_err();
        assert_eq!(invalid.kind(), "invalid_param");
        assert_eq!(invalid.user_message(), "parameter `title` must be a string");
    }
    for value in ["example", ""] {
        let params = serde_json::json!({"title": value});
        assert_eq!(require_str(&params, "title").unwrap(), value);
    }
}

/// Extract an optional boolean parameter; `null` counts as absent.
pub fn optional_bool(params: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ToolError::InvalidParam {
            message: format!("parameter `{key}` must be a boolean"),
            param: key.to_string(),
        }),
    }
}

/// Extract an optional string parameter from a JSON object.
///
/// Empty strings are rejected as `invalid_param` so callers do not silently
/// treat `instance=` as if the field were absent.
pub fn optional_str<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, ToolError> {
    match params.get(key) {
        None => Ok(None),
        Some(v) => {
            let value = v.as_str().ok_or_else(|| ToolError::InvalidParam {
                message: format!("parameter `{key}` must be a string"),
                param: key.to_string(),
            })?;
            if value.is_empty() {
                Err(ToolError::InvalidParam {
                    message: format!("parameter `{key}` must not be empty"),
                    param: key.to_string(),
                })
            } else {
                Ok(Some(value))
            }
        }
    }
}

/// Build the standard `help` response payload for a service.
///
/// Produces the canonical `{ service, actions: [...] }` shape returned by every
/// service dispatcher when `action == "help"`.
pub fn help_payload(service: &str, actions: &[ActionSpec]) -> Value {
    serde_json::json!({
        "service": service,
        "actions": actions.iter().map(|spec| crate::catalog::ActionEntry::from(spec).dispatch_value("name")).collect::<Vec<_>>(),
    })
}

/// Return the schema for one named action.
///
/// Used to implement the `"schema"` built-in action in every service dispatcher.
/// Returns `ToolError::UnknownAction` if `action_name` is not in `actions`.
pub fn action_schema(actions: &[ActionSpec], action_name: &str) -> Result<Value, ToolError> {
    let spec = actions
        .iter()
        .find(|a| a.name == action_name)
        .ok_or_else(|| ToolError::UnknownAction {
            message: format!("no schema for unknown action `{action_name}`"),
            valid: actions.iter().map(|a| a.name.to_string()).collect(),
            hint: None,
        })?;
    Ok(crate::catalog::ActionEntry::from(spec).dispatch_value("action"))
}

/// Refuse an action that `service` does not have.
///
/// For services that decide a caller's authority from the action's name: they
/// ask this first, so that a mistyped action is reported as one and not as
/// something the caller may not do. `help` and `schema` belong to every service.
pub(crate) fn require_known_action(
    service: &str,
    actions: &[ActionSpec],
    action: &str,
) -> Result<(), ToolError> {
    let bare = action
        .strip_prefix(service)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(action);
    if matches!(bare, "help" | "schema") || actions.iter().any(|spec| spec.name == action) {
        return Ok(());
    }
    Err(ToolError::UnknownAction {
        message: format!("unknown action `{action}` for service `{service}`"),
        valid: actions
            .iter()
            .map(|spec| spec.name)
            .chain(["help", "schema"])
            .map(str::to_owned)
            .collect(),
        hint: None,
    })
}

/// Handle the `help` and `schema` built-in actions that every service dispatcher
/// must respond to **before** resolving any service-specific client or manager.
///
/// # Contract (shared dispatch rule)
/// Create a database file with Unix 0600 permissions if it does not already exist.
///
/// This is a no-op when the file already exists (uses `create_new`, so an
/// `AlreadyExists` error is silently swallowed). On platforms that do not
/// support `OpenOptionsExt`, this function is not compiled and callers must
/// ensure appropriate permissions by other means.
///
/// # Security
///
/// Must be called **before** opening the file via the connection pool so that
/// the creation and permission assignment happen atomically. Subsequent opens
/// by the pool do not change permissions.
#[cfg(unix)]
#[allow(dead_code)]
pub fn create_db_file_0600(path: &std::path::PathBuf) {
    use std::os::unix::fs::OpenOptionsExt;
    // Only set mode on creation; if the file already exists, leave perms
    // alone. Any other failure (permission denied, parent missing, EROFS,
    // etc.) is logged at WARN — silently swallowing every error here can
    // hide real misconfigurations of the secure-DB-file path.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to pre-create secure DB file with 0600 permissions"
            );
        }
    }
}

#[cfg(test)]
mod test_home;

#[cfg(test)]
mod path_input_tests {
    use super::*;
    use std::io::ErrorKind;
    use std::path::Path;

    #[test]
    fn a_wrong_path_is_invalid_input_and_a_failing_disk_is_not() {
        let refused = |error| path_input_error("--bundle", Path::new("/backup"), error);
        for mistake in [
            anyhow::Error::from(std::io::Error::from(ErrorKind::NotFound)),
            anyhow::Error::from(std::io::Error::from(ErrorKind::NotFound)).context("open"),
            anyhow::Error::from(std::io::Error::other("not a regular file")),
            anyhow::anyhow!("symlink path rejected"),
        ] {
            let error = refused(mistake);
            let error = error.downcast_ref::<ToolError>().expect("typed error");
            assert_eq!(error.kind(), "invalid_param");
            assert!(error.user_message().starts_with("--bundle /backup: "));
        }

        let disk = refused(std::io::Error::from(ErrorKind::StorageFull).into());
        assert!(disk.downcast_ref::<ToolError>().is_none());
        assert!(format!("{disk:#}").starts_with("--bundle /backup: "));
    }
}

#[cfg(test)]
mod telemetry_count_tests {
    use super::*;

    #[test]
    fn compact_byte_estimates_preserve_escaped_unicode_and_large_payloads() {
        for value in [
            serde_json::json!(null),
            serde_json::json!({"unicode": "é👋", "escape": "\n\t\"\\", "nested": [true, 0, -1.5]}),
            serde_json::json!({"body": "é\"".repeat(1024 * 1024)}),
        ] {
            let compact = serde_json::to_string(&value).unwrap();
            assert_eq!(serialized_json_bytes(&value), compact.len());
            assert_eq!(estimate_tokens_value(&value), compact.len().div_ceil(4));
            if let Some(arguments) = value.as_object() {
                assert_eq!(estimate_tokens_args(arguments), compact.len().div_ceil(4));
            }
        }
    }

    #[test]
    fn failed_serialization_discards_partial_count() {
        struct Fails;
        impl serde::Serialize for Fails {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq as _;
                let mut sequence = serializer.serialize_seq(Some(2))?;
                sequence.serialize_element("partial output")?;
                Err(serde::ser::Error::custom("test failure"))
            }
        }
        assert_eq!(serialized_json_bytes(&Fails), 0);
    }
}
