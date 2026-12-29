//! First-run self-bootstrap: save a generated bearer token in `~/.labby/.env`
//! so the server can start locally. Guided configuration uses `labby setup`.
//! A no-op when the file already holds a token.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::config::env_merge::{self, EnvEntry, MergeRequest};
use crate::dispatch::error::ToolError;

use super::client::env_path;
use super::dispatch::map_merge_err;
use super::saved_token::{SavedToken, ServerAddress};
use super::token::generate_mcp_token;

const TOKEN_ENV: &str = "LABBY_MCP_HTTP_TOKEN";
const TOKEN_ENCRYPTION_KEY_ENV: &str = "LABBY_TOKEN_ENCRYPTION_KEY";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthEncryptionKeyOutcome {
    pub changed: bool,
    pub backup_path: Option<PathBuf>,
}

/// Ensure an existing OAuth environment has its mandatory at-rest key before
/// a service install/restart. The key itself is never returned or logged.
pub fn ensure_oauth_encryption_key_at(env: &Path) -> Result<OAuthEncryptionKeyOutcome, ToolError> {
    let config = crate::config::load_toml_from_fixed_root(&[env.with_file_name("config.toml")])
        .map_err(|_| ToolError::Sdk {
            sdk_kind: "oauth_encryption_preflight_failed".into(),
            message: "Could not check the authorization store location in config.toml".into(),
        })?;
    ensure_encryption_keys(env, &config, None)
}

const UPSTREAM_KEY: &str = "LABBY_OAUTH_ENCRYPTION_KEY";

fn locked_rows(path: &Path, upstream: bool) -> anyhow::Result<bool> {
    anyhow::ensure!(
        !path.as_os_str().is_empty(),
        "Empty authorization store path"
    );
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        result => {
            result?;
        }
    }
    let mut db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.transaction()?;
    // Older stores may predate one or more of these tables.
    let checks: &[(&str, &str)] = if upstream {
        &[("upstream_oauth_credentials", "1")]
    } else {
        &[
            (
                "google_provider_credentials",
                "access_token GLOB 'enc:*' OR access_token GLOB 'enc2:*' OR refresh_token GLOB 'enc:*' OR refresh_token GLOB 'enc2:*'",
            ),
            (
                "refresh_tokens",
                "provider_refresh_token GLOB 'enc:*' OR provider_refresh_token GLOB 'enc2:*'",
            ),
            (
                "authorization_codes",
                "provider_refresh_token GLOB 'enc:*' OR provider_refresh_token GLOB 'enc2:*'",
            ),
            (
                "refresh_token_replays",
                "expires_at > unixepoch() AND (response GLOB 'enc:*' OR response GLOB 'enc2:*')",
            ),
        ]
    };
    for &(table, condition) in checks {
        if tx.table_exists(None, table)?
            && tx.query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {condition})"),
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn ensure_encryption_keys(
    env: &Path,
    config: &crate::config::LabConfig,
    server: Option<&ServerAddress>,
) -> Result<OAuthEncryptionKeyOutcome, ToolError> {
    let hosted = server.is_some();
    let expected_mtime = env_merge::snapshot_mtime(env);
    let read = |key| super::settings::env_file_value_by_name(env, key);
    // The service preflight targets the installation on disk, not the invoking shell.
    let process = |name| {
        hosted
            .then(|| std::env::var(name).ok())
            .flatten()
            .filter(|v| !v.trim().is_empty())
    };
    let auth = config.auth.as_ref();
    let mode = process("LABBY_AUTH_MODE")
        .or(read("LABBY_AUTH_MODE")?)
        .or_else(|| auth.and_then(|a| a.mode.clone()));
    let oauth = mode.is_some_and(|m| m.trim().eq_ignore_ascii_case("oauth"));
    let db = hosted
        .then(|| std::env::var_os("LABBY_AUTH_SQLITE_PATH"))
        .flatten()
        .map(PathBuf::from)
        .or(read("LABBY_AUTH_SQLITE_PATH")?.map(PathBuf::from))
        .or_else(|| auth.and_then(|a| a.sqlite_path.clone()))
        .unwrap_or_else(|| env.with_file_name("auth.db"));
    let mut entries = Vec::new();
    let mut exports = Vec::new();
    for (name, needed) in [(TOKEN_ENCRYPTION_KEY_ENV, oauth), (UPSTREAM_KEY, hosted)] {
        if !needed {
            continue;
        }
        let file = read(name)?;
        let value = process(name).or_else(|| file.clone().filter(|v| !v.trim().is_empty()));
        let key = if let Some(key) = value {
            if name == TOKEN_ENCRYPTION_KEY_ENV {
                labby_auth::at_rest::TokenEncryptionKey::from_encoded(&key).map_err(|_| {
                    ToolError::Sdk {
                        sdk_kind: "oauth_encryption_key_invalid".into(),
                        message: format!("{name} is invalid; refusing to restart OAuth service"),
                    }
                })?;
            }
            key
        } else {
            // Bearer bootstrap will refuse this client file. Leave it untouched.
            if !oauth
                && let Some(own) = server
                && process(TOKEN_ENV).is_none()
                && SavedToken::read(env)?.other_server(own, true).is_some()
            {
                continue;
            }
            if !matches!(locked_rows(&db, name == UPSTREAM_KEY), Ok(false)) {
                let message = format!(
                    "Cannot rule out encrypted data in the authorization store. Restore the original {name}."
                );
                tracing::error!("{message}");
                // A bearer-only gateway can still serve without upstream OAuth.
                if !oauth && name == UPSTREAM_KEY {
                    continue;
                }
                return Err(ToolError::Sdk {
                    sdk_kind: "oauth_encryption_preflight_failed".into(),
                    message,
                });
            }
            let key = if name == UPSTREAM_KEY {
                let mut bytes = [0; 32];
                getrandom::fill(&mut bytes).expect("OS RNG unavailable");
                base64::engine::general_purpose::STANDARD.encode(bytes)
            } else {
                generate_mcp_token()
            };
            let entry = EnvEntry::new(name, &key);
            entries.push(if file.is_some() { entry.force() } else { entry });
            key
        };
        if hosted && process(name).is_none() {
            exports.push((name, key));
        }
    }
    let changed = !entries.is_empty();
    let backup_path = if changed {
        let count = entries.len();
        let outcome = env_merge::merge(
            env,
            MergeRequest {
                entries,
                force: false,
                expected_mtime,
            },
        )
        .map_err(map_merge_err)?;
        if outcome.written != count {
            return Err(ToolError::Sdk {
                sdk_kind: "oauth_encryption_key_provision_failed".into(),
                message: "Encryption keys changed during setup. Check .env and try again.".into(),
            });
        }
        outcome.backup_path
    } else {
        None
    };
    for (name, key) in exports {
        if !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b))
            || dotenvy::from_read_override(format!("{name}={key}").as_bytes()).is_err()
        {
            return Err(ToolError::Sdk {
                sdk_kind: "oauth_encryption_key_invalid".into(),
                message: format!("Cannot load {name}"),
            });
        }
    }
    Ok(OAuthEncryptionKeyOutcome {
        changed,
        backup_path,
    })
}

#[cfg(test)]
mod key_tests;

/// Result of a first-run bootstrap attempt.
///
/// `Created` and `AlreadyPresent` carry the saved token so callers (serve) can
/// make it authoritative in-process without depending on an env reload.
/// A saved token is never replaced (the don't-clobber-operator-creds safety
/// property).
pub enum BootstrapOutcome {
    Created {
        env_path: PathBuf,
        token: String,
    },
    AlreadyPresent {
        env_path: PathBuf,
        token: String,
    },
    /// The file belongs to another setup, so no token was saved in it.
    Declined {
        reason: String,
    },
}

/// Decide whether `labby serve` should self-bootstrap: only when there is no
/// MCP bearer token configured AND OAuth is not the active mode. `oauth_mode`
/// is `true` when `LABBY_AUTH_MODE=oauth`.
#[must_use]
pub fn should_bootstrap(token_configured: bool, oauth_mode: bool) -> bool {
    !token_configured && !oauth_mode
}

/// Save a generated bearer token in `~/.labby/.env` for the server at `own`,
/// unless the file already holds one. Every other setting is preserved.
pub fn bootstrap(own: &ServerAddress) -> Result<BootstrapOutcome, ToolError> {
    bootstrap_at(&env_path(), own)
}

/// MCP/CLI dispatch adapter: create a missing `~/.labby/.env` and serialize to
/// the stable JSON envelope
/// `{ "created": bool, "env_path": string, "token": string|null }`.
/// An existing file is left untouched: only `labby serve` knows whether the
/// effective configuration calls for a static token.
pub fn bootstrap_action() -> Result<Value, ToolError> {
    let env = env_path();
    if !env.exists()
        && let BootstrapOutcome::Created { env_path, token } = bootstrap(&ServerAddress::default())?
    {
        return Ok(json!({
            "created": true,
            "env_path": env_path.display().to_string(),
            "token": token,
        }));
    }
    Ok(json!({
        "created": false,
        "env_path": env.display().to_string(),
        "token": Value::Null,
    }))
}

/// Path-parameterized core of [`bootstrap`]. Kept separate so unit tests can
/// drive it against a temp path without mutating `LABBY_HOME` — the crate forbids
/// `unsafe_code`, so env mutation inside tests is unavailable (see `state.rs`).
pub(crate) fn bootstrap_at(env: &Path, own: &ServerAddress) -> Result<BootstrapOutcome, ToolError> {
    let token = generate_mcp_token();
    // Another writer may save a token between the read and the merge; read the
    // file again then, so that its token is the one both sides use.
    for _ in 0..3 {
        let expected_mtime = env_merge::snapshot_mtime(env);
        let saved = SavedToken::read(env)?;
        if let Some(url) = saved.other_server(own, true) {
            return Ok(BootstrapOutcome::Declined {
                reason: saved.other_server_message(url),
            });
        }
        if let Some(token) = saved.token() {
            return Ok(BootstrapOutcome::AlreadyPresent {
                env_path: env.to_path_buf(),
                token: token.to_string(),
            });
        }
        if let Some(mode) = saved
            .auth_mode()
            .filter(|mode| !mode.eq_ignore_ascii_case("bearer"))
        {
            return Ok(BootstrapOutcome::Declined {
                reason: format!(
                    "{} selects LABBY_AUTH_MODE={mode}, so no static bearer token was added to it",
                    env.display()
                ),
            });
        }

        // The listener stays out of this file: these variables override
        // config.toml, so a copy of the defaults would replace the operator's
        // choice from the next start on.
        let mut token_entry = EnvEntry::new(TOKEN_ENV, token.clone());
        // Replace only an assignment that was just read as blank; the mtime
        // check fences that read.
        token_entry.force = saved.has_blank_token();
        // `env_merge::merge` creates the parent dir (`create_dir_all`) and applies
        // 0600 perms on Unix, so no manual create_dir_all is needed here. Reuse the
        // canonical merge-error mapper so failures carry the stable `kind` from
        // docs/dev/ERRORS.md (merge_write_conflict, merge_temp_create, …).
        match env_merge::merge(
            env,
            MergeRequest {
                entries: vec![token_entry, EnvEntry::new("LABBY_AUTH_MODE", "bearer")],
                force: false,
                expected_mtime,
            },
        ) {
            Ok(outcome) if !outcome.skipped.iter().any(|key| key.contains(TOKEN_ENV)) => {
                return Ok(BootstrapOutcome::Created {
                    env_path: env.to_path_buf(),
                    token,
                });
            }
            Ok(_) | Err(env_merge::MergeError::WriteConflict { .. }) => {}
            Err(error) => return Err(map_merge_err(error)),
        }
    }
    Err(ToolError::Sdk {
        sdk_kind: "merge_write_conflict".into(),
        message: format!("{} keeps changing; try again", env.display()),
    })
}

#[cfg(test)]
#[allow(clippy::panic)]
#[path = "bootstrap"]
mod tests {
    mod regressions;

    use super::{
        BootstrapOutcome, ServerAddress, ensure_oauth_encryption_key_at, should_bootstrap,
    };

    fn bootstrap_at(env: &std::path::Path) -> Result<BootstrapOutcome, super::ToolError> {
        let own = ServerAddress {
            host: Some("127.0.0.1".into()),
            port: Some(9321),
            public_url: None,
        };
        super::bootstrap_at(env, &own)
    }

    #[test]
    fn should_bootstrap_only_without_token_and_oauth() {
        assert!(should_bootstrap(false, false));
        assert!(!should_bootstrap(true, false));
        assert!(!should_bootstrap(false, true));
        assert!(!should_bootstrap(true, true));
    }

    #[test]
    fn bootstrap_creates_env_with_token_then_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_file = dir.path().join(".env");

        let first = bootstrap_at(&env_file).expect("first bootstrap");
        let token = match first {
            BootstrapOutcome::Created { token, .. } => token,
            _ => panic!("expected Created on first run"),
        };
        assert_eq!(token.len(), 64);

        let body = std::fs::read_to_string(&env_file).expect("read .env");
        assert!(body.contains("LABBY_MCP_HTTP_TOKEN="));
        assert!(body.contains("LABBY_AUTH_MODE=bearer"));
        for listener in [
            "LABBY_MCP_TRANSPORT",
            "LABBY_MCP_HTTP_HOST",
            "LABBY_MCP_HTTP_PORT",
        ] {
            assert!(
                !body.contains(listener),
                "{listener} belongs to config.toml"
            );
        }

        // Second call must be a no-op (the token is already saved).
        let second = bootstrap_at(&env_file).expect("second bootstrap");
        assert!(
            matches!(second, BootstrapOutcome::AlreadyPresent { token: saved, .. } if saved == token),
            "expected AlreadyPresent on second run"
        );
    }

    #[test]
    fn bootstrap_never_clobbers_an_existing_operator_env() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_file = dir.path().join(".env");
        std::fs::write(
            &env_file,
            "LABBY_MCP_HTTP_TOKEN=preexisting-operator-token\n",
        )
        .expect("seed operator .env");

        let outcome = bootstrap_at(&env_file).expect("bootstrap over existing file");
        assert!(
            matches!(outcome, BootstrapOutcome::AlreadyPresent { .. }),
            "must not create over an existing operator .env"
        );

        let body = std::fs::read_to_string(&env_file).expect("read .env");
        assert!(
            body.contains("preexisting-operator-token"),
            "operator credentials must be preserved byte-for-byte"
        );
    }

    #[test]
    fn oauth_upgrade_provisions_key_with_backup_and_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        std::fs::write(
            &env,
            "# operator comment\nLABBY_AUTH_MODE=oauth\nLABBY_GOOGLE_CLIENT_ID=id\n",
        )
        .expect("seed OAuth env");

        let first = ensure_oauth_encryption_key_at(&env).expect("provision key");
        assert!(first.changed);
        let backup = first.backup_path.expect("existing env must be backed up");
        let backup_body = std::fs::read_to_string(backup).expect("read backup");
        assert!(!backup_body.contains("TOKEN_ENCRYPTION_KEY"));
        let body = std::fs::read_to_string(&env).expect("read updated env");
        assert!(body.contains("# operator comment"));
        let key = dotenvy::from_path_iter(&env)
            .unwrap()
            .filter_map(Result::ok)
            .find_map(|(key, value)| (key == "LABBY_TOKEN_ENCRYPTION_KEY").then_some(value))
            .expect("generated key");
        assert!(labby_auth::at_rest::TokenEncryptionKey::from_encoded(&key).is_ok());

        let before = body;
        let second = ensure_oauth_encryption_key_at(&env).expect("idempotent preflight");
        assert!(!second.changed);
        assert!(second.backup_path.is_none());
        assert_eq!(std::fs::read_to_string(env).unwrap(), before);
    }

    #[test]
    fn bearer_upgrade_does_not_generate_oauth_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        std::fs::write(&env, "LABBY_AUTH_MODE=bearer\n").unwrap();
        let outcome = ensure_oauth_encryption_key_at(&env).unwrap();
        assert!(!outcome.changed);
        assert!(
            !std::fs::read_to_string(env)
                .unwrap()
                .contains("TOKEN_ENCRYPTION_KEY")
        );
    }

    #[test]
    fn oauth_upgrade_replaces_confirmed_empty_key_with_backup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        let original = "# operator comment\nLABBY_AUTH_MODE=oauth\nLABBY_TOKEN_ENCRYPTION_KEY=\n";
        std::fs::write(&env, original).expect("seed OAuth env with empty key");

        let outcome = ensure_oauth_encryption_key_at(&env).expect("replace empty key");
        assert!(outcome.changed);
        let backup = outcome.backup_path.expect("existing env must be backed up");
        assert_eq!(std::fs::read_to_string(backup).unwrap(), original);

        let body = std::fs::read_to_string(&env).expect("read updated env");
        assert!(body.contains("# operator comment"));
        let key = dotenvy::from_path_iter(&env)
            .unwrap()
            .filter_map(Result::ok)
            .find_map(|(key, value)| (key == "LABBY_TOKEN_ENCRYPTION_KEY").then_some(value))
            .expect("generated replacement key");
        assert!(labby_auth::at_rest::TokenEncryptionKey::from_encoded(&key).is_ok());
    }

    #[test]
    fn invalid_existing_oauth_key_fails_preflight_without_rewrite() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env = dir.path().join(".env");
        let original = "LABBY_AUTH_MODE=oauth\nLABBY_TOKEN_ENCRYPTION_KEY=invalid\n";
        std::fs::write(&env, original).unwrap();
        let error = ensure_oauth_encryption_key_at(&env).unwrap_err();
        assert_eq!(error.kind(), "oauth_encryption_key_invalid");
        assert_eq!(std::fs::read_to_string(env).unwrap(), original);
    }
}
