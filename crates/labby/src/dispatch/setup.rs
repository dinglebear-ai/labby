//! Shared dispatch layer for the `setup` Bootstrap orchestrator.
//!
//! `setup` is a synthetic Bootstrap service: no external service URL, no
//! feature gate. All fs I/O lives here (per `labby-apis` SDK purity rule).
//! `setup.draft.commit` invokes `doctor.audit.full` inline; that is the
//! single sanctioned cross-service dispatch call (see the orchestrator
//! exception clause in `crates/labby/src/dispatch/CLAUDE.md`).

pub(crate) mod access_bootstrap;
mod backups;
mod bootstrap;
mod caller;
mod catalog;
mod client;
pub(crate) mod client_bridge;
pub(crate) mod client_evidence;
pub(crate) mod client_registration;
mod constrained_yaml;
mod credentials;
mod dispatch;
mod draft;
pub(crate) mod host_service;
pub(crate) mod identity_move;
mod local_setup;
#[cfg(feature = "gateway")]
pub(crate) mod mcp_verification;
pub(crate) mod owner_link;
mod params;
pub(crate) mod provision;
pub(crate) mod proxy;
pub(crate) use crate::installation::readiness;
pub(crate) mod saved_token;
mod secret_mask;
use crate::installation::secure_file;
mod settings;
mod sign_in;
mod state;
mod token;
mod types;

pub use access_bootstrap::{
    cleanup_prepare, complete_prepare, consume_prepare, inspect_prepare, prepare_access_bootstrap,
    recover_prepare, revoke_prepare, status_prepare,
};
pub(crate) use bootstrap::ensure_encryption_keys;
pub use bootstrap::{
    BootstrapOutcome, bootstrap, bootstrap_action, ensure_oauth_encryption_key_at, should_bootstrap,
};
pub use caller::{SetupCaller, SetupCallerEvidence};
pub use catalog::{ACTIONS, LOCAL_ONLY_ACTIONS};
#[cfg(feature = "gateway")]
pub(crate) use dispatch::refresh_built_in_upstream_registry;
pub use dispatch::{dispatch, dispatch_for_caller};
#[cfg(feature = "gateway")]
pub(super) use settings::suggest::machine::tailnet;
pub(crate) use settings::{is_bind_host, redact_value, settings_fields};
pub use token::generate_mcp_token;
pub use types::{
    AccessBootstrapManifest, AccessBootstrapPrepare, AccessBootstrapPrepareOutcome, CommitOutcome,
    DraftEntry, PrepareJournal, PrepareJournalState, SECRET_SENTINEL, SetupClient, SetupSnapshot,
    SetupState,
};

use labby_primitives::plugin::{Category, EnvVar, PluginMeta};

const OPTIONAL_ENV: &[EnvVar] = &[EnvVar {
    name: "LABBY_ACCESS_MIGRATION_EVIDENCE",
    description: "Path to the source/checkpoint-bound approval evidence for an access-store schema migration",
    example: "/run/labby/access-migration-v7.json",
    secret: false,
    ui: None,
}];

/// Compile-time metadata for the setup Bootstrap service.
pub const META: PluginMeta = PluginMeta {
    name: "setup",
    display_name: "Setup",
    description: "First-run + draft-commit configuration flow",
    category: Category::Bootstrap,
    docs_url: "",
    required_env: &[],
    optional_env: OPTIONAL_ENV,
    default_port: None,
    supports_multi_instance: false,
};
