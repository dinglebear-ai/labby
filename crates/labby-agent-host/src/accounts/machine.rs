//! The login the machine already has: the `~/.claude` or `~/.codex` that the
//! agent programs use when somebody runs them here without Labby.
//!
//! It is an account like any other, added and picked by name, with two
//! differences. Only an owner the machine's configuration names can add or use
//! it, because it is not a login they brought. And Labby keeps nothing of it:
//! it never reads, copies, replaces or removes the login. The agent program
//! runs in that folder and refreshes its login there itself, the same as one
//! started in a terminal, so there is only ever one copy.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use super::{CODEX_HOME_ENV, codex, login};
use crate::{AccountId, AgentHostError, OwnerId, ProviderKind, Result, SecretValue};

pub(super) const CLAUDE_CONFIG_ENV: &str = "CLAUDE_CONFIG_DIR";

/// What picks another login, or another folder to look for one in. An agent on
/// the machine's login gets none of these from the adapter's configured
/// environment, which would win over it without a word.
pub(crate) const OTHER_LOGIN_ENV: &[&str] = &[
    "HOME",
    "USERPROFILE",
    CLAUDE_CONFIG_ENV,
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "CODEX_ACCESS_TOKEN",
];

/// Starts the id of such an account. Accounts with a login of their own have a
/// plain UUID, which is what names their Codex home, so an id with this never
/// leads to a folder of Labby's, not even in an older Labby.
const ID_PREFIX: &str = "machine-";

const NO_CODEX_HOME: &str = "the user Labby runs as has no Codex folder on this machine; run `codex login` there, as that user, first";
const NO_HOME: &str = "the user Labby runs as has no home folder on this machine";
/// Labby's static token is one owner, whoever holds it.
const SHARED_OWNER: &str = "static-bearer";

fn not_open_to(owner: &OwnerId) -> String {
    let mut message = format!(
        "this machine's own login is not open to you; its owner can add \"{owner}\" to machine_login_owners under [agent_host] in Labby's config.toml and restart Labby"
    );
    if owner.as_str() == SHARED_OWNER {
        message.push_str(
            ", but that opens it to everyone who uses Labby's static token, also through a linked Labby; sign in as yourself instead",
        );
    }
    message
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
        Self::found(owners, std::env::home_dir(), |name| std::env::var_os(name))
    }

    pub(super) fn found(
        owners: Vec<OwnerId>,
        home: Option<PathBuf>,
        var: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let set = |name| {
            var(name)
                .filter(|value| !value.is_empty())
                .and_then(|value| std::path::absolute(value).ok())
        };
        let home = home.filter(|home| home.is_absolute());
        Self {
            owners,
            claude_config: set(CLAUDE_CONFIG_ENV),
            codex_home: set(CODEX_HOME_ENV)
                .or_else(|| home.as_ref().map(|home| home.join(".codex"))),
            home,
        }
    }

    pub(super) fn allow(&self, owner: &OwnerId) -> Result<()> {
        if self.owners.contains(owner) {
            return Ok(());
        }
        Err(AgentHostError::InvalidRequest(not_open_to(owner)))
    }

    /// What an agent needs in its environment to run on the machine's login.
    pub(super) fn env(&self, provider: ProviderKind) -> Result<BTreeMap<String, SecretValue>> {
        let (name, folder) = match provider {
            ProviderKind::Codex => (CODEX_HOME_ENV, Some(self.codex_home()?)),
            _ => {
                self.claude_home()?;
                (CLAUDE_CONFIG_ENV, self.claude_config.as_ref())
            }
        };
        let folder = folder.map(|folder| SecretValue::new(folder.to_string_lossy()));
        Ok(folder
            .map(|folder| (name.to_owned(), folder))
            .into_iter()
            .collect())
    }

    /// Codex starts in its home and will not make it.
    fn codex_home(&self) -> Result<&PathBuf> {
        self.codex_home
            .as_ref()
            .filter(|home| home.is_dir())
            .ok_or_else(|| AgentHostError::InvalidRequest(NO_CODEX_HOME.into()))
    }

    fn claude_home(&self) -> Result<&PathBuf> {
        self.home
            .as_ref()
            .ok_or_else(|| AgentHostError::InvalidRequest(NO_HOME.into()))
    }

    /// Whether the agent program says it is signed in. It answers from what is
    /// stored and refreshes nothing.
    pub(super) async fn status(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        program: &std::path::Path,
    ) -> Result<(bool, String)> {
        self.allow(owner)?;
        let (folder, args) = match provider {
            ProviderKind::Codex => (self.codex_home()?, ["login", "status"]),
            _ => (self.claude_home()?, ["auth", "status"]),
        };
        let sign_in = login::on_the_machine(provider);
        let mut command = codex::program(program, folder);
        let env = self.env(provider)?;
        command
            .envs(env.iter().map(|(name, value)| (name, value.expose())))
            .args(args);
        let refused = format!(
            "not signed in on this machine; run `{sign_in}` there, as the user Labby runs as"
        );
        Ok(codex::signed_in(command, program, &refused).await)
    }
}
