//! The login the machine already has: the `~/.claude` or `~/.codex` that the
//! agent programs use when somebody runs them here without Labby.
//!
//! It is an account like any other, added and picked by name, with two
//! differences. Only an owner the machine's configuration names can add or use
//! it, because it is not a login they brought. And Labby keeps nothing of it:
//! it never reads, copies, replaces or removes the login or its folder. The
//! agent program runs in that folder and refreshes its login there itself, the
//! same as one started in a terminal, so there is only ever one copy.

use std::collections::BTreeMap;
use std::path::PathBuf;

use super::{CLAUDE_TOKEN_ENV, CODEX_HOME_ENV, codex};
use crate::{AccountId, AgentHostError, OwnerId, ProviderKind, Result, SecretValue};

const CLAUDE_CONFIG_ENV: &str = "CLAUDE_CONFIG_DIR";
/// The other login Claude Code takes from its environment.
const CLAUDE_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// Starts the id of such an account. Accounts with a login of their own have a
/// plain UUID, which is what names their Codex home, so an id with this never
/// leads to a folder of Labby's, not even in an older Labby.
const ID_PREFIX: &str = "machine-";

const NO_CODEX_HOME: &str = "the user Labby runs as has no Codex folder on this machine; run `codex login` there, as that user, first";

fn not_open_to(owner: &OwnerId) -> String {
    format!(
        "this machine's own login is not open to you; its owner can add \"{owner}\" to machine_login_owners under [agent_host] in Labby's config.toml and restart Labby"
    )
}

pub(super) fn new_id() -> AccountId {
    AccountId::new(format!("{ID_PREFIX}{}", uuid::Uuid::new_v4()))
}

pub(crate) fn is(id: &AccountId) -> bool {
    id.as_str().starts_with(ID_PREFIX)
}

/// Who may use the machine's logins, and where they are.
#[derive(Clone, Default)]
pub(super) struct Machine {
    pub(super) owners: Vec<OwnerId>,
    pub(super) home: Option<PathBuf>,
    /// Set only where Labby's own environment sets it: Claude Code looks for
    /// its login elsewhere once this is set, even to the usual folder.
    pub(super) claude_config: Option<PathBuf>,
    pub(super) codex_home: Option<PathBuf>,
}

impl Machine {
    /// The folders the agent programs use for the user Labby runs as.
    pub(super) fn of_this_user(owners: Vec<OwnerId>) -> Self {
        let set = |name| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .and_then(|value| std::path::absolute(value).ok())
        };
        let home = set("HOME").or_else(|| set("USERPROFILE"));
        Self {
            owners,
            claude_config: set(CLAUDE_CONFIG_ENV),
            codex_home: set(CODEX_HOME_ENV)
                .or_else(|| home.as_ref().map(|home| home.join(".codex"))),
            home,
        }
    }

    pub(super) fn allows(&self, owner: &OwnerId) -> bool {
        self.owners.contains(owner)
    }

    pub(super) fn allow(&self, owner: &OwnerId) -> Result<()> {
        if self.allows(owner) {
            return Ok(());
        }
        Err(AgentHostError::InvalidRequest(not_open_to(owner)))
    }

    /// What an agent needs in its environment to run on the machine's login.
    pub(super) fn env(&self, provider: ProviderKind) -> Result<BTreeMap<String, SecretValue>> {
        let mut env = BTreeMap::new();
        match provider {
            ProviderKind::Claude => {
                // Empty counts as unset for Claude Code. A login in the
                // adapter's configured environment would win without a word.
                for name in [CLAUDE_TOKEN_ENV, CLAUDE_KEY_ENV] {
                    env.insert(name.to_owned(), SecretValue::new(""));
                }
                if let Some(config) = &self.claude_config {
                    let config = SecretValue::new(config.to_string_lossy());
                    env.insert(CLAUDE_CONFIG_ENV.to_owned(), config);
                }
            }
            ProviderKind::Codex => {
                let home = SecretValue::new(self.codex_home()?.to_string_lossy());
                env.insert(CODEX_HOME_ENV.to_owned(), home);
            }
            ProviderKind::Custom(_) => {}
        }
        Ok(env)
    }

    /// Codex starts in its home and will not make it.
    fn codex_home(&self) -> Result<&PathBuf> {
        self.codex_home
            .as_ref()
            .filter(|home| home.is_dir())
            .ok_or_else(|| AgentHostError::InvalidRequest(NO_CODEX_HOME.into()))
    }

    /// Whether the agent program says it is signed in. It answers from what is
    /// stored and refreshes nothing.
    pub(super) async fn status(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        program: &std::path::Path,
    ) -> (bool, String) {
        if !self.allows(owner) {
            return (false, not_open_to(owner));
        }
        let (mut command, args, sign_in) = match provider {
            ProviderKind::Codex => match self.codex_home() {
                Ok(home) => (
                    codex::command(program, home),
                    ["login", "status"],
                    "codex login",
                ),
                Err(_) => return (false, NO_CODEX_HOME.into()),
            },
            _ => {
                let mut command = tokio::process::Command::new(program);
                command
                    .env_clear()
                    .envs(crate::provider::inherited_env(std::env::vars()))
                    .envs(super::network_env())
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                if let Some(home) = &self.home {
                    command.current_dir(home);
                }
                if let Some(config) = &self.claude_config {
                    command.env(CLAUDE_CONFIG_ENV, config);
                }
                (command, ["auth", "status"], "claude auth login")
            }
        };
        command.args(args);
        codex::signed_in(
            command,
            program,
            &format!(
                "not signed in on this machine; run `{sign_in}` there, as the user Labby runs as"
            ),
        )
        .await
    }
}
