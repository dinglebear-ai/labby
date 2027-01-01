//! Which server the bearer token saved in an installation `.env` belongs to.
//!
//! One `.env` can hold a local server's settings and a client connection to a
//! gateway. Both use `LABBY_MCP_HTTP_TOKEN`: `labby serve` accepts it, and the
//! CLI sends it to `LABBY_SERVER_URL`. A writer that changes one half must
//! therefore check the other, or one server's credential reaches another.

use std::path::{Path, PathBuf};

use crate::dispatch::error::ToolError;

const DEFAULT_PORT: u16 = 8765;

/// Settings that only a server on this computer reads.
const SERVER_KEYS: [&str; 5] = [
    "LABBY_AUTH_MODE",
    "LABBY_MCP_TRANSPORT",
    "LABBY_MCP_HTTP_HOST",
    "LABBY_MCP_HTTP_PORT",
    "LABBY_PUBLIC_URL",
];

/// The addresses at which one local server answers.
#[derive(Debug, Clone, Default)]
pub struct ServerAddress {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub public_url: Option<String>,
}

impl ServerAddress {
    fn answers_at(&self, raw: &str) -> bool {
        if self
            .public_url
            .as_deref()
            .is_some_and(|public| same_server(public, raw))
        {
            return true;
        }
        let Ok(url) = url::Url::parse(raw.trim()) else {
            return false;
        };
        let (Some(port), Some(host)) = (self.port, url.host_str()) else {
            return false;
        };
        let bare = |host: &str| {
            host.trim_matches(|c| matches!(c, '[' | ']'))
                .to_ascii_lowercase()
        };
        let host = bare(host);
        url.scheme() == "http"
            && url.port_or_known_default() == Some(port)
            && (matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost")
                || self.host.as_deref().is_some_and(|own| bare(own) == host))
    }
}

/// The bearer token and the settings that say whose it is.
pub struct SavedToken {
    path: PathBuf,
    token: Option<String>,
    blank_token: bool,
    server_url: Option<String>,
    auth_mode: Option<String>,
    configures_server: bool,
    address: ServerAddress,
}

impl SavedToken {
    /// Read `env`; a missing file is an empty one.
    pub fn read(env: &Path) -> Result<Self, ToolError> {
        let unreadable = |_| ToolError::Sdk {
            sdk_kind: "invalid_config".into(),
            message: format!(
                "cannot safely read the saved settings in {}; repair the file first",
                env.display()
            ),
        };
        let raw = crate::config::host_write::read_config_snapshot(env)
            .map_err(|error| unreadable(error.to_string()))?;
        let mut entries = Vec::new();
        for entry in dotenvy::from_read_iter(raw.as_bytes()) {
            entries.push(entry.map_err(|error| unreadable(error.to_string()))?);
        }
        // Loading a dotenv file keeps the first assignment of each name.
        let assigned = |key: &str| {
            entries
                .iter()
                .find(|(name, _)| {
                    labby_runtime::helpers::environment_names_equal_with_case(
                        name,
                        key,
                        cfg!(windows),
                    )
                })
                .map(|(_, value)| value.clone())
        };
        let value = |key: &str| assigned(key).filter(|value| !value.trim().is_empty());
        let configures_server = SERVER_KEYS.iter().any(|key| value(key).is_some());
        Ok(Self {
            path: env.to_path_buf(),
            token: value("LABBY_MCP_HTTP_TOKEN"),
            blank_token: assigned("LABBY_MCP_HTTP_TOKEN")
                .is_some_and(|token| token.trim().is_empty()),
            server_url: value("LABBY_SERVER_URL"),
            auth_mode: value("LABBY_AUTH_MODE"),
            configures_server,
            address: ServerAddress {
                host: value("LABBY_MCP_HTTP_HOST"),
                port: configures_server.then(|| {
                    value("LABBY_MCP_HTTP_PORT")
                        .and_then(|port| port.trim().parse().ok())
                        .unwrap_or(DEFAULT_PORT)
                }),
                public_url: value("LABBY_PUBLIC_URL"),
            },
        })
    }

    #[must_use]
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// Whether the file assigns the token key without a value.
    #[must_use]
    pub const fn has_blank_token(&self) -> bool {
        self.blank_token
    }

    #[must_use]
    pub fn auth_mode(&self) -> Option<&str> {
        self.auth_mode.as_deref().map(str::trim)
    }

    /// The saved token, when it belongs to the server at `url`.
    #[must_use]
    pub fn token_for(&self, url: &str) -> Option<&str> {
        let bound = match self.server_url.as_deref() {
            Some(saved) if same_server(saved, url) => true,
            Some(saved) => self.address.answers_at(saved) && self.address.answers_at(url),
            None => self.address.answers_at(url),
        };
        self.token().filter(|_| bound)
    }

    /// Refuse a client connection whose credential would replace the one that
    /// a server configured in the same file accepts.
    pub fn ensure_client_token_replaceable(&self, new_token: &str) -> Result<(), ToolError> {
        let server_owned =
            self.configures_server || (self.token.is_some() && self.server_url.is_none());
        if !server_owned || self.token.as_deref().unwrap_or("") == new_token {
            return Ok(());
        }
        Err(ToolError::Sdk {
            sdk_kind: "conflict".into(),
            message: format!(
                "{} also configures a Labby server on this computer, and this connection would replace that server's LABBY_MCP_HTTP_TOKEN. Set LABBY_HOME to another directory for the client connection, or first remove the server settings and LABBY_MCP_HTTP_TOKEN from that file. Nothing was changed",
                self.path.display()
            ),
        })
    }

    /// The other server whose credential would change hands if the local server
    /// at `own` took over `LABBY_MCP_HTTP_TOKEN`, or `None` when it may.
    ///
    /// `needs_token` says whether the local server is to accept a static token.
    #[must_use]
    pub fn other_server(&self, own: &ServerAddress, needs_token: bool) -> Option<&str> {
        let url = self.server_url.as_deref()?;
        if self.address.answers_at(url) || own.answers_at(url) {
            return None;
        }
        let changes_hands = match self.token {
            // A connection's own credential, unless a server here already uses it.
            Some(_) => !self.configures_server,
            // A new token would be sent to the other server.
            None => needs_token,
        };
        changes_hands.then_some(url)
    }

    /// Whether the saved connection is to the server of this file at the listen
    /// address it had, and the server at `own` no longer answers there.
    #[must_use]
    pub fn connects_to_former_address(&self, own: &ServerAddress) -> bool {
        let former = ServerAddress {
            host: self.address.host.clone(),
            port: self.address.port,
            public_url: None,
        };
        self.server_url
            .as_deref()
            .is_some_and(|url| former.answers_at(url) && !own.answers_at(url))
    }

    /// Why a local server's token cannot be saved beside a connection to `url`.
    #[must_use]
    pub fn other_server_message(&self, url: &str) -> String {
        format!(
            "{} holds this computer's connection to another Labby server (LABBY_SERVER_URL={url}), and a token saved there is sent to that server. Set LABBY_HOME to another directory for the local server, or first remove LABBY_SERVER_URL and LABBY_MCP_HTTP_TOKEN from that file",
            self.path.display()
        )
    }
}

fn same_server(left: &str, right: &str) -> bool {
    let normalize = |raw: &str| crate::config::cli::normalize_server(raw).ok();
    normalize(left).is_some_and(|left| normalize(right) == Some(left))
}

#[cfg(test)]
mod tests;
