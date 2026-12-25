//! Shared dispatch layer for the agent host's account actions.
//!
//! Accounts are the owner's own Claude and Codex logins that AHP sessions run
//! under (see `docs/services/AGENT_HOST.md`). The runtime lives in
//! `labby_agent_host::accounts`; this module owns the actions, the
//! installation's account file and the sealer built on Labby's at-rest key
//! (`labby_auth::upstream::encryption`, the same AEAD and key handling as
//! `dispatch/agent_events.rs`).
//!
//! [`installation_host`] starts the installation's one agent host the first
//! time a client connects, with the adapters `[agent_host]` configures.
//!
//! Every action is caller-bound: the surface that mounts the agent host binds
//! the verified owner into [`AgentHostDispatchContext`]. Without one,
//! [`dispatch_unbound`] serves only `help` and `schema`.

use std::path::Path;
use std::sync::Arc;

use labby_agent_host::accounts::{Accounts, SecretSealer, SignInFor};
use labby_agent_host::host::{Connector, Dispatcher, Host, Limits};
use labby_agent_host::map::AcpMapper;
use labby_agent_host::provider::{AcpProviderRuntime, ProviderConfig};
use labby_agent_host::store::SqliteSessionStore;
use labby_agent_host::{AccountId, AgentHostError, OwnerId, ProviderKind, SecretValue};
use labby_auth::upstream::encryption::{EncryptionKey, open_with_aad, seal_with_aad};
use labby_primitives::action::{ActionSpec, ParamSpec};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::config::AgentHostPreferences;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, optional_str, require_str, to_json};

pub mod mcp_tokens;
mod moves;
pub mod peers;

/// Service name.
pub const SERVICE: &str = "agent_host";

const ACCOUNT_ID: ParamSpec = ParamSpec {
    name: "account_id",
    ty: "string",
    required: true,
    description: "Account id from agent_host.accounts.list",
};

const SIGN_IN_ID: ParamSpec = ParamSpec {
    name: "sign_in_id",
    ty: "string",
    required: true,
    description: "Sign-in id from agent_host.accounts.sign_in",
};

const LINKED_LABBY: ParamSpec = ParamSpec {
    name: "upstream",
    ty: "string",
    required: true,
    description: "Name of the linked Labby in gateway.list",
};

/// The action that needs the installation's running host.
pub const MOVE_SESSION: &str = "agent_host.sessions.move";

/// Action catalog for the agent host's accounts and linked Labbys.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: MOVE_SESSION,
        description: "Move one of your Claude or Codex sessions to a linked Labby, or from it to this one, as the same session with its history, settings, MCP servers and instructions. It stops here first and can then only go on there. Project files are not copied. Ask again to finish a move that broke off",
        destructive: true,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "session",
                ty: "string",
                required: true,
                description: "The session's id or ahp-session URI",
            },
            ParamSpec {
                name: "to",
                ty: "string",
                required: false,
                description: "Name of the linked Labby that gets the session. Give this or from",
            },
            ParamSpec {
                name: "from",
                ty: "string",
                required: false,
                description: "Name of the linked Labby that has the session. Give this or to",
            },
            ParamSpec {
                name: "working_directory",
                ty: "string",
                required: false,
                description: "Existing folder on the machine that gets the session, as an absolute path. Without it, the same path below the home folder there",
            },
            ParamSpec {
                name: "account_id",
                ty: "string",
                required: false,
                description: "Account on the Labby that gets the session. Without it, your default there",
            },
        ],
        returns: "MovedSession",
        output_schema: None,
    },
    ActionSpec {
        name: "help",
        description: "Show this action catalog",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "Catalog",
        output_schema: None,
    },
    ActionSpec {
        name: "schema",
        description: "Return the parameter schema for a named action",
        destructive: false,
        requires_admin: false,
        params: &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
        returns: "Schema",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.list",
        description: "List your Claude and Codex accounts for agent sessions, defaults first",
        destructive: false,
        requires_admin: true,
        params: &[ParamSpec {
            name: "provider",
            ty: "string",
            required: false,
            description: "Only this provider: claude or codex",
        }],
        returns: "Account[]",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in",
        description: "Start Claude's or Codex's own login on this Labby and return the link to approve it on; finish it with agent_host.accounts.sign_in_finish. Replaces a sign-in you already started",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "provider",
                ty: "string",
                required: false,
                description: "For a new account: claude or codex",
            },
            ParamSpec {
                name: "label",
                ty: "string",
                required: false,
                description: "For a new account: your name for it, unique per provider",
            },
            ParamSpec {
                name: "account_id",
                ty: "string",
                required: false,
                description: "Instead of provider and label: the account to sign in again",
            },
        ],
        returns: "SignIn",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in_finish",
        description: "Finish a sign-in: hand over the code Claude's page showed, or without a code wait up to 20 seconds for the owner to approve. Answers `waiting` or `done` with the account",
        destructive: false,
        requires_admin: true,
        params: &[
            SIGN_IN_ID,
            ParamSpec {
                name: "code",
                ty: "string",
                required: false,
                description: "Claude only: the code its page showed; never stored or returned",
            },
        ],
        returns: "SignInStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in_cancel",
        description: "Stop a sign-in that is still waiting",
        destructive: false,
        requires_admin: true,
        params: &[SIGN_IN_ID],
        returns: "{ cancelled }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.add",
        description: "Add an account without the sign-in: Claude from a `claude setup-token` token, Codex with the command that signs it in on the host, or either from the login the host already has",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "provider",
                ty: "string",
                required: true,
                description: "claude or codex",
            },
            ParamSpec {
                name: "label",
                ty: "string",
                required: true,
                description: "Your name for the account, unique per provider",
            },
            ParamSpec {
                name: "token",
                ty: "string",
                required: false,
                description: "Claude only: the token `claude setup-token` prints, or an op://vault/item/field reference read once with the 1Password CLI; sealed before it is stored and never returned",
            },
            ParamSpec {
                name: "machine_login",
                ty: "boolean",
                required: false,
                description: "Instead of a login of its own, use the one the user Labby runs as already has. Only for owners in [agent_host] machine_login_owners; never made the default by itself",
            },
        ],
        returns: "{ account, login? }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.remove",
        description: "Remove an account, its sealed token and its Codex home. The machine's own login stays signed in",
        destructive: true,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "Account",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.set_default",
        description: "Make an account the default for sessions of its provider that name no account",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "Account",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.check",
        description: "Check whether a session can start under an account",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "AccountHealth",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.usage",
        description: "Show how much of its plan an account has used and when each limit resets. Codex is asked now; Claude reports only while a chat runs, so its limits are the last ones reported",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "AccountUsage",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.login",
        description: "Return the `codex login --device-auth` command that signs a Codex account in again",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "CodexLogin",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.peers.sign_in",
        description: "Start your own sign-in to a linked Labby and return the link to approve it on, in a browser signed in to this Labby as you. Its agent host then opens your sessions there",
        destructive: false,
        requires_admin: true,
        params: &[LINKED_LABBY],
        returns: "BeginAuthorization",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.peers.sign_out",
        description: "Forget your own sign-in to a linked Labby. Your sessions there stay",
        destructive: false,
        requires_admin: true,
        params: &[LINKED_LABBY],
        returns: "{ signed_out }",
        output_schema: None,
    },
];

/// What a bound surface supplies: the verified owner, the account store and
/// the linked Labbys the owner can reach, or why they cannot reach any.
#[derive(Clone)]
pub struct AgentHostDispatchContext {
    /// The verified principal acting.
    pub owner: OwnerId,
    /// The installation's accounts.
    pub accounts: Arc<Accounts>,
    /// The caller's way to linked Labbys.
    pub links: Result<peers::Links, ToolError>,
    /// This Labby's own agent host, for [`MOVE_SESSION`].
    pub host: Option<Connector>,
}

/// Dispatch an account action for a bound owner.
pub async fn dispatch(
    context: &AgentHostDispatchContext,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let accounts = &context.accounts;
    let owner = &context.owner;
    match action {
        "help" | "schema" => dispatch_unbound(action, params).await,
        "agent_host.accounts.list" => {
            let provider = optional_str(&params, "provider")?
                .map(provider)
                .transpose()?;
            to_json(accounts.list(owner, provider).await.map_err(tool_error)?)
        }
        "agent_host.accounts.sign_in" => {
            let wanted = sign_in_for(&params)?;
            to_json(accounts.sign_in(owner, wanted).await.map_err(tool_error)?)
        }
        "agent_host.accounts.sign_in_finish" => {
            let code = optional_str(&params, "code")?.map(SecretValue::new);
            let sign_in = require_str(&params, "sign_in_id")?;
            to_json(
                accounts
                    .finish_sign_in(owner, sign_in, code)
                    .await
                    .map_err(tool_error)?,
            )
        }
        "agent_host.accounts.sign_in_cancel" => {
            accounts.cancel_sign_in(owner, require_str(&params, "sign_in_id")?);
            Ok(json!({ "cancelled": true }))
        }
        "agent_host.accounts.add" => {
            let label = require_str(&params, "label")?;
            let token = optional_str(&params, "token")?;
            if machine_login(&params)? {
                if token.is_some() {
                    return Err(ToolError::InvalidParam {
                        message: "this machine's own login takes no token".into(),
                        param: "token".into(),
                    });
                }
                let provider = provider(require_str(&params, "provider")?)?;
                let account = accounts
                    .add_machine_login(owner, provider, label)
                    .await
                    .map_err(tool_error)?;
                return Ok(json!({ "account": account }));
            }
            match provider(require_str(&params, "provider")?)? {
                ProviderKind::Claude => {
                    let token = token.ok_or_else(|| ToolError::MissingParam {
                        message: "a Claude account needs the token `claude setup-token` prints"
                            .into(),
                        param: "token".into(),
                    })?;
                    let token = claude_token(token).await?;
                    let account = accounts
                        .add_claude(owner, label, token)
                        .await
                        .map_err(tool_error)?;
                    Ok(json!({ "account": account }))
                }
                ProviderKind::Codex => {
                    if token.is_some() {
                        return Err(ToolError::InvalidParam {
                            message: "Codex accounts take no token; sign in with the returned login command".into(),
                            param: "token".into(),
                        });
                    }
                    let (account, login) =
                        accounts.add_codex(owner, label).await.map_err(tool_error)?;
                    Ok(json!({ "account": account, "login": login }))
                }
                ProviderKind::Custom(_) => unreachable!("provider() takes only claude or codex"),
            }
        }
        "agent_host.accounts.remove" => to_json(
            accounts
                .remove(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.set_default" => to_json(
            accounts
                .set_default(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.check" => to_json(
            accounts
                .check(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.usage" => to_json(
            accounts
                .usage(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.login" => to_json(
            accounts
                .codex_login(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        MOVE_SESSION => moves::move_session(context, &params).await,
        "agent_host.peers.sign_in" => {
            let name = require_str(&params, "upstream")?;
            context.links.clone()?.sign_in(name).await
        }
        "agent_host.peers.sign_out" => {
            let name = require_str(&params, "upstream")?;
            context.links.clone()?.sign_out(name).await
        }
        unknown => Err(unknown_action(unknown)),
    }
}

fn machine_login(params: &Value) -> Result<bool, ToolError> {
    match params.get("machine_login") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(wanted)) => Ok(*wanted),
        Some(_) => Err(ToolError::InvalidParam {
            message: "machine_login must be true or false".into(),
            param: "machine_login".into(),
        }),
    }
}

/// Which account a sign-in is for: an existing one, or a new one's provider
/// and name.
fn sign_in_for(params: &Value) -> Result<SignInFor, ToolError> {
    if optional_str(params, "account_id")?.is_none() {
        return Ok(SignInFor::New {
            provider: provider(require_str(params, "provider")?)?,
            label: require_str(params, "label")?.to_owned(),
        });
    }
    if optional_str(params, "provider")?.is_some() || optional_str(params, "label")?.is_some() {
        return Err(ToolError::InvalidParam {
            message: "give account_id for an account you have, or provider and label for a new one"
                .into(),
            param: "account_id".into(),
        });
    }
    Ok(SignInFor::Existing(account_id(params)?))
}

/// Registry fallback with no bound owner: `help` and `schema` only.
pub async fn dispatch_unbound(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload(SERVICE, ACTIONS)),
        "schema" => action_schema(ACTIONS, require_str(&params, "action")?),
        known if ACTIONS.iter().any(|spec| spec.name == known) => Err(ToolError::Forbidden {
            message: "agent host actions need a verified owner".into(),
            required_scopes: Vec::new(),
        }),
        unknown => Err(unknown_action(unknown)),
    }
}

/// The installation's accounts, opened once under `<root>/agent-host/`, so a
/// change to who may use the machine's login needs a restart.
pub async fn installation_accounts(
    preferences: &AgentHostPreferences,
) -> Result<Arc<Accounts>, ToolError> {
    static ACCOUNTS: OnceCell<Arc<Accounts>> = OnceCell::const_new();
    ACCOUNTS
        .get_or_try_init(|| async {
            let owners = preferences.machine_login_owners.clone();
            tokio::task::spawn_blocking(move || {
                let paths =
                    crate::installation::InstallationPaths::resolve().map_err(open_failed)?;
                paths.prepare_root().map_err(open_failed)?;
                open_accounts(&paths.root().join("agent-host"), &owners)
            })
            .await
            .map_err(open_failed)?
        })
        .await
        .cloned()
}

/// Provider events the host has not read yet; adapters wait when it is full.
const PROVIDER_EVENT_BUFFER: usize = 256;

/// The installation's agent host, its agents' Labby MCP tokens, the runtime
/// that owns its adapters, and the handle that closes its terminals.
type InstallationHost = (
    Connector,
    Option<Arc<mcp_tokens::AgentMcpTokens>>,
    Arc<AcpProviderRuntime>,
    Dispatcher,
);
static HOST: OnceCell<InstallationHost> = OnceCell::const_new();

/// The installation's agent host, started on first use under
/// `<root>/agent-host/` with the adapters `preferences` names. Later calls
/// return the same host, so a configuration change needs a restart.
pub async fn installation_host(
    preferences: &AgentHostPreferences,
    oauth: Option<&Arc<labby_auth::state::AuthState>>,
) -> Result<(Connector, Option<Arc<mcp_tokens::AgentMcpTokens>>), ToolError> {
    HOST.get_or_try_init(|| async {
        let accounts = installation_accounts(preferences).await?;
        let sealer = installation_sealer().await?;
        let store = tokio::task::spawn_blocking(|| {
            let paths =
                crate::installation::InstallationPaths::resolve().map_err(|_| host_unavailable())?;
            let database = paths.root().join("agent-host").join("sessions.sqlite3");
            #[cfg(unix)]
            crate::dispatch::helpers::create_db_file_0600(&database);
            SqliteSessionStore::open_at(&database)
                .map(|store| store.with_sealer(sealer))
                .map_err(|error| {
                    tracing::warn!(service = SERVICE, kind = error.kind(), error = %error, "agent host session store failed");
                    host_unavailable()
                })
        })
        .await
        .map_err(|_| host_unavailable())??;
        let defaults = ProviderConfig::default();
        let mut agents = labby_agent_host::host::default_agents();
        let mut custom = std::collections::BTreeMap::new();
        for (provider, agent) in &preferences.agents {
            let name = provider.as_str();
            let label = agent.label.as_deref().unwrap_or(name);
            let description = agent.description.clone().unwrap_or_else(|| format!("{label} over ACP"));
            agents.extend(labby_agent_host::host::agent_info(*provider, label, &description));
            custom.insert(name.to_owned(), labby_agent_host::provider::LaunchSpec {
                command: agent.command.clone(),
                args: agent.args.clone(),
                env: agent.env.clone(),
            });
        }
        let config = ProviderConfig {
            claude: preferences.claude.clone().unwrap_or(defaults.claude.clone()),
            codex: preferences.codex.clone().unwrap_or(defaults.codex.clone()),
            custom,
            acp_v2: preferences.acp_v2,
            ..defaults
        };
        let (events, received) = tokio::sync::mpsc::channel(PROVIDER_EVENT_BUFFER);
        let runtime = Arc::new(AcpProviderRuntime::new(config, events.clone()));
        let host = Host::with_agents(
            Limits::default(),
            agents,
            store,
            Arc::clone(&runtime),
            accounts,
            AcpMapper::new(events),
        );
        // Agents get Labby's tools only where Labby signs its own tokens.
        let tokens = oauth.map(mcp_tokens::installation);
        if let Some(tokens) = &tokens {
            host.set_mcp_tokens(tokens.clone());
        }
        if let Ok(paths) = crate::installation::InstallationPaths::resolve() {
            host.set_session_workspaces(paths.root().join("agent-host").join("workspaces"));
            host.set_private_folder(paths.root().to_owned());
        }
        // Both tasks end when the host is dropped, which is never while Labby runs.
        drop(host.run_provider_events(received));
        drop(host.run_reaper());
        Ok((host.connector(), tokens, runtime, host.dispatcher()))
    })
    .await
    .map(|(connector, tokens, ..)| (connector.clone(), tokens.clone()))
}

/// Stop the installation host's adapters, its terminals and what either
/// started, if the host was started. Serve calls this on shutdown: each adapter runs in its
/// own process group, so the signal that stops Labby does not reach it. Each
/// adapter gets the runtime's shutdown grace to exit before it is killed.
pub async fn shutdown_installation_host() {
    if let Some((_, _, runtime, dispatcher)) = HOST.get() {
        tokio::join!(runtime.shutdown(), dispatcher.close_terminals());
    }
}

fn host_unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "the agent host could not start".into(),
    }
}

/// The installation's at-rest sealer for the agent host: the accounts' key,
/// which also seals what clients add to sessions (with its own AAD).
async fn installation_sealer() -> Result<Arc<InstallationSealer>, ToolError> {
    tokio::task::spawn_blocking(|| {
        let paths = crate::installation::InstallationPaths::resolve().map_err(open_failed)?;
        let directory = paths.root().join("agent-host");
        crate::installation::secure_file::create_private_dir(&directory).map_err(open_failed)?;
        open_key(&directory).map(|key| Arc::new(InstallationSealer(key)))
    })
    .await
    .map_err(open_failed)?
}

fn open_key(directory: &Path) -> Result<EncryptionKey, ToolError> {
    crate::dispatch::agent_events::load_or_create_key(&directory.join("account-encryption.key"))
        .map_err(open_failed)
}

fn open_accounts(
    directory: &Path,
    machine_login_owners: &[String],
) -> Result<Arc<Accounts>, ToolError> {
    crate::installation::secure_file::create_private_dir(directory).map_err(open_failed)?;
    let key = open_key(directory)?;
    let database = directory.join("accounts.sqlite3");
    #[cfg(unix)]
    crate::dispatch::helpers::create_db_file_0600(&database);
    let accounts = Accounts::open(
        &database,
        directory.join("codex"),
        Arc::new(InstallationSealer(key)),
    )
    .map_err(tool_error)?
    .with_machine_login_for(machine_login_owners.iter().map(OwnerId::new).collect());
    Ok(Arc::new(accounts))
}

/// [`SecretSealer`] over Labby's ChaCha20-Poly1305 at-rest encryption. The
/// stored value is the 12-byte nonce followed by the ciphertext.
struct InstallationSealer(EncryptionKey);

impl SecretSealer for InstallationSealer {
    fn seal(&self, aad: &[u8], secret: &[u8]) -> labby_agent_host::Result<Vec<u8>> {
        let (ciphertext, mut nonce) = seal_with_aad(&self.0, secret, aad)
            .map_err(|_| AgentHostError::Io(std::io::Error::other("account sealing failed")))?;
        nonce.extend(ciphertext);
        Ok(nonce)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> labby_agent_host::Result<SecretValue> {
        let unreadable = || AgentHostError::Forbidden;
        let (nonce, ciphertext) = sealed.split_at_checked(12).ok_or_else(unreadable)?;
        let plain = zeroize::Zeroizing::new(
            open_with_aad(&self.0, ciphertext, nonce, aad).map_err(|_| unreadable())?,
        );
        let text = std::str::from_utf8(&plain).map_err(|_| unreadable())?;
        Ok(SecretValue::new(text))
    }
}

fn provider(value: &str) -> Result<ProviderKind, ToolError> {
    match value {
        "claude" => Ok(ProviderKind::Claude),
        "codex" => Ok(ProviderKind::Codex),
        _ => Err(ToolError::InvalidParam {
            message: "provider must be `claude` or `codex`".into(),
            param: "provider".into(),
        }),
    }
}

fn account_id(params: &Value) -> Result<AccountId, ToolError> {
    Ok(AccountId::new(require_str(params, "account_id")?))
}

fn tool_error(error: AgentHostError) -> ToolError {
    match error {
        AgentHostError::Forbidden => ToolError::Forbidden {
            message: error.to_string(),
            required_scopes: Vec::new(),
        },
        AgentHostError::InvalidRequest(message) => ToolError::InvalidParam {
            message,
            param: "params".into(),
        },
        AgentHostError::Io(_) | AgentHostError::Store(_) => {
            tracing::warn!(
                service = SERVICE,
                kind = error.kind(),
                error = %error,
                "agent host account store failed"
            );
            unavailable()
        }
        other => ToolError::Sdk {
            sdk_kind: other.kind().into(),
            message: other.to_string(),
        },
    }
}

/// The pasted token, or the value of its 1Password reference.
async fn claude_token(token: &str) -> Result<SecretValue, ToolError> {
    if !crate::config::onepassword::is_reference(token) {
        return Ok(SecretValue::new(token));
    }
    let reference = token.to_owned();
    let read = tokio::task::spawn_blocking(move || crate::config::onepassword::read(&reference))
        .await
        .map_err(|_| unavailable())?;
    read.map(SecretValue::new).map_err(onepassword_error)
}

fn onepassword_error(error: crate::config::onepassword::OnePasswordError) -> ToolError {
    use crate::config::onepassword::OnePasswordError;
    match error {
        OnePasswordError::InvalidReference => ToolError::InvalidParam {
            message: error.to_string(),
            param: "token".into(),
        },
        OnePasswordError::Unavailable { .. } | OnePasswordError::TimedOut => ToolError::Sdk {
            sdk_kind: "source_unavailable".into(),
            message: error.to_string(),
        },
        OnePasswordError::Failed { .. } | OnePasswordError::InvalidValue => ToolError::Sdk {
            sdk_kind: "invalid_param".into(),
            message: error.to_string(),
        },
    }
}

fn unavailable() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "agent host accounts are unavailable".into(),
    }
}

/// [`unavailable`], logging why the account store could not open.
fn open_failed(error: impl std::fmt::Display) -> ToolError {
    tracing::warn!(
        service = SERVICE,
        error = %error,
        "agent host account store could not open"
    );
    unavailable()
}

fn unknown_action(action: &str) -> ToolError {
    ToolError::UnknownAction {
        message: format!("unknown action `{SERVICE}.{action}`"),
        valid: ACTIONS.iter().map(|spec| spec.name.to_owned()).collect(),
        hint: None,
    }
}

#[cfg(test)]
mod tests {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use labby_auth::upstream::encryption::load_key;

    use super::*;

    const NOT_A_REAL_TOKEN: &str = "sk-ant-oat01-made-up-for-tests";

    fn context(dir: &tempfile::TempDir) -> AgentHostDispatchContext {
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let accounts =
            Accounts::memory(dir.path().join("codex"), Arc::new(InstallationSealer(key)))
                .unwrap()
                .with_codex_program(dir.path().join("no-codex-here"));
        AgentHostDispatchContext {
            owner: OwnerId::new("user-test"),
            accounts: Arc::new(accounts),
            links: peers::Links::new(None, "user-test", None),
            host: None,
        }
    }

    #[tokio::test]
    async fn accounts_round_trip_without_ever_returning_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let mut outputs = Vec::new();

        let claude = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "claude", "label": "personal", "token": NOT_A_REAL_TOKEN }),
        )
        .await
        .unwrap();
        let claude_id = claude["account"]["id"].as_str().unwrap().to_owned();
        assert_eq!(claude["account"]["is_default"], true);
        outputs.push(claude);

        let codex = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap();
        assert_eq!(codex["login"]["args"], json!(["login", "--device-auth"]));
        let codex_id = codex["account"]["id"].as_str().unwrap().to_owned();
        outputs.push(codex);

        for (action, params) in [
            ("agent_host.accounts.list", json!({})),
            ("agent_host.accounts.list", json!({ "provider": "claude" })),
            (
                "agent_host.accounts.check",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.check",
                json!({ "account_id": codex_id }),
            ),
            (
                "agent_host.accounts.login",
                json!({ "account_id": codex_id }),
            ),
            (
                "agent_host.accounts.set_default",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.usage",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.usage",
                json!({ "account_id": codex_id }),
            ),
        ] {
            outputs.push(dispatch(&context, action, params).await.unwrap());
        }
        assert_eq!(outputs[2].as_array().unwrap().len(), 2);
        assert_eq!(outputs[3].as_array().unwrap().len(), 1);
        assert_eq!(outputs[4]["ready"], true);
        assert_eq!(outputs[5]["ready"], false);
        for usage in &outputs[8..10] {
            assert_eq!(usage["windows"], json!([]));
            assert!(usage["message"].is_string());
        }

        let removed = dispatch(
            &context,
            "agent_host.accounts.remove",
            json!({ "account_id": claude_id }),
        )
        .await
        .unwrap();
        outputs.push(removed);
        for output in &outputs {
            assert!(!output.to_string().contains(NOT_A_REAL_TOKEN));
        }
    }

    #[tokio::test]
    async fn bad_provider_and_token_combinations_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        for params in [
            json!({ "provider": "gemini", "label": "x" }),
            json!({ "provider": "claude", "label": "x" }),
            json!({ "provider": "codex", "label": "x", "token": NOT_A_REAL_TOKEN }),
            json!({ "provider": "claude", "label": "x", "token": "has a space" }),
            json!({ "provider": "claude", "label": "x", "token": "op://Vault/item" }),
        ] {
            let error = dispatch(&context, "agent_host.accounts.add", params)
                .await
                .unwrap_err();
            assert!(!format!("{error:?}").contains(NOT_A_REAL_TOKEN));
        }
        let error = dispatch(
            &context,
            "agent_host.accounts.check",
            json!({ "account_id": "missing" }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "not_found");
    }

    #[tokio::test]
    async fn a_sign_in_names_one_account_and_says_when_it_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        for (params, kind) in [
            (json!({}), "missing_param"),
            (json!({ "provider": "codex" }), "missing_param"),
            (
                json!({ "provider": "gemini", "label": "x" }),
                "invalid_param",
            ),
            (
                json!({ "provider": "codex", "label": "x", "account_id": "id-1" }),
                "invalid_param",
            ),
            (json!({ "account_id": "missing" }), "not_found"),
        ] {
            let error = dispatch(&context, "agent_host.accounts.sign_in", params.clone())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), kind, "{params}");
        }
        let error = dispatch(
            &context,
            "agent_host.accounts.sign_in",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:?}").contains("is not installed"));

        let error = dispatch(
            &context,
            "agent_host.accounts.sign_in_finish",
            json!({ "sign_in_id": "over", "code": NOT_A_REAL_TOKEN }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "not_found");
        assert!(!format!("{error:?}").contains(NOT_A_REAL_TOKEN));
        let cancelled = dispatch(
            &context,
            "agent_host.accounts.sign_in_cancel",
            json!({ "sign_in_id": "over" }),
        )
        .await
        .unwrap();
        assert_eq!(cancelled, json!({ "cancelled": true }));
    }

    #[tokio::test]
    async fn another_owner_is_forbidden() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let added = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap();
        let other = AgentHostDispatchContext {
            owner: OwnerId::new("user-other"),
            accounts: Arc::clone(&context.accounts),
            links: context.links.clone(),
            host: None,
        };
        let error = dispatch(
            &other,
            "agent_host.accounts.remove",
            json!({ "account_id": added["account"]["id"] }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
    }

    #[tokio::test]
    async fn unbound_dispatch_serves_only_the_catalog() {
        assert!(dispatch_unbound("help", json!({})).await.is_ok());
        assert!(
            dispatch_unbound("schema", json!({ "action": "agent_host.accounts.add" }))
                .await
                .is_ok()
        );
        let error = dispatch_unbound("agent_host.accounts.list", json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
        let error = dispatch_unbound("nope", json!({})).await.unwrap_err();
        assert_eq!(error.kind(), "unknown_action");
    }

    #[test]
    fn every_account_action_requires_admin() {
        for spec in ACTIONS {
            assert_eq!(
                spec.requires_admin,
                !matches!(spec.name, "help" | "schema"),
                "{}",
                spec.name
            );
        }
    }

    #[test]
    fn sealed_tokens_are_bound_to_their_account() {
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let sealer = InstallationSealer(key);
        let sealed = sealer.seal(b"account-a", b"secret").unwrap();
        assert_eq!(
            sealer.open(b"account-a", &sealed).unwrap().expose(),
            "secret"
        );
        assert!(sealer.open(b"account-b", &sealed).is_err());
        assert!(sealer.open(b"account-a", &sealed[..5]).is_err());
    }

    #[tokio::test]
    async fn the_installation_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("agent-host");
        let accounts = open_accounts(&directory, &[]).unwrap();
        accounts
            .add_claude(
                &OwnerId::new("user-test"),
                "personal",
                SecretValue::new(NOT_A_REAL_TOKEN),
            )
            .await
            .unwrap();
        let bytes = std::fs::read(directory.join("accounts.sqlite3")).unwrap();
        assert!(
            !bytes
                .windows(NOT_A_REAL_TOKEN.len())
                .any(|window| window == NOT_A_REAL_TOKEN.as_bytes())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in ["accounts.sqlite3", "account-encryption.key"] {
                let mode = std::fs::metadata(directory.join(path))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o077, 0, "{path}");
            }
        }
    }

    #[test]
    fn an_account_store_that_cannot_open_logs_why() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"").unwrap();

        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        let _subscriber = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();

        let opened = open_accounts(&file.join("agent-host"), &[]);
        assert!(
            matches!(&opened, Err(ToolError::Sdk { sdk_kind, .. }) if sdk_kind == "service_unavailable"),
            "{:?}",
            opened.err()
        );
        let output = crate::test_support::captured_logs(&logs);
        assert!(
            output.contains("agent host account store could not open"),
            "{output}"
        );
        assert!(output.contains("error="), "{output}");
    }

    #[tokio::test]
    async fn an_owner_the_configuration_names_adds_the_machines_login() {
        let dir = tempfile::tempdir().unwrap();
        let named = ["user-test".to_owned()];
        let context = AgentHostDispatchContext {
            owner: OwnerId::new("user-test"),
            accounts: open_accounts(&dir.path().join("agent-host"), &named).unwrap(),
            links: peers::Links::new(None, "user-test", None),
            host: None,
        };
        let params = json!({ "provider": "claude", "label": "here", "machine_login": true });
        let added = dispatch(&context, "agent_host.accounts.add", params).await;
        assert_eq!(added.unwrap()["account"]["machine_login"], true);
    }

    #[tokio::test]
    async fn the_machines_login_is_refused_to_an_admin_who_is_not_named() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let add = |extra: Value| {
            let mut params = json!({ "provider": "claude", "label": "here" });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            dispatch(&context, "agent_host.accounts.add", params)
        };
        let refused = add(json!({ "machine_login": true })).await.unwrap_err();
        assert!(refused.to_string().contains("user-test"), "{refused}");
        let with_token = json!({ "machine_login": true, "token": NOT_A_REAL_TOKEN });
        let refused = add(with_token).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        assert!(!refused.to_string().contains(NOT_A_REAL_TOKEN));
        let refused = add(json!({ "machine_login": "yes" })).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        let listed = context.accounts.list(&context.owner, None).await;
        assert_eq!(listed.unwrap(), Vec::new());
    }
}
