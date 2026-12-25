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
mod tests {
    use super::*;

    const A: &str = "https://a.example";
    const B: &str = "https://b.example";

    fn saved(body: &str) -> SavedToken {
        let directory = tempfile::tempdir().unwrap();
        let env = directory.path().join(".env");
        std::fs::write(&env, body).unwrap();
        SavedToken::read(&env).unwrap()
    }

    #[test]
    fn a_connection_token_is_bound_to_its_saved_server() {
        let client = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
        for same in [A, "https://A.example/", "https://a.example:443/mcp"] {
            assert_eq!(client.token_for(same), Some("t"), "{same}");
        }
        for other in [
            B,
            "https://a.example:8443",
            "https://a.example.b.example",
            "http://127.0.0.1:8765",
            "not a url",
        ] {
            assert_eq!(client.token_for(other), None, "{other}");
        }
    }

    #[test]
    fn a_servers_token_is_bound_to_that_servers_addresses() {
        let server = saved(
            "LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_PORT=9000\nLABBY_PUBLIC_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n",
        );
        assert_eq!(server.token_for(A), Some("t"));
        assert_eq!(server.token_for("http://localhost:9000"), Some("t"));
        assert_eq!(server.token_for("http://[::1]:9000"), Some("t"));
        assert_eq!(server.token_for("http://127.0.0.1:8765"), None);
        assert_eq!(server.token_for(B), None);
        // A token with nothing to say whose it is belongs to no destination.
        let unbound = saved("LABBY_MCP_HTTP_TOKEN=t\n");
        assert_eq!(unbound.token_for(A), None);
        assert_eq!(unbound.token_for("http://127.0.0.1:8765"), None);
    }

    #[test]
    fn the_first_assignment_and_blank_values_follow_dotenv_loading() {
        let twice = saved(
            "LABBY_SERVER_URL=https://a.example\nLABBY_SERVER_URL=https://b.example\nexport LABBY_MCP_HTTP_TOKEN='t'\n",
        );
        assert_eq!(twice.token_for(A), Some("t"));
        assert_eq!(twice.token_for(B), None);
        assert_eq!(saved("LABBY_MCP_HTTP_TOKEN=\"  \"\n").token(), None);
        assert_eq!(saved("").token(), None);
    }

    #[test]
    fn unreadable_settings_are_an_error_and_a_missing_file_is_empty() {
        let directory = tempfile::tempdir().unwrap();
        let env = directory.path().join(".env");
        assert!(SavedToken::read(&env).unwrap().token().is_none());
        std::fs::write(&env, "LABBY_MCP_HTTP_TOKEN='secret-value").unwrap();
        let Err(error) = SavedToken::read(&env) else {
            unreachable!("an invalid file must not read as empty")
        };
        assert!(!error.to_string().contains("secret-value"));
    }

    #[test]
    fn a_client_connection_replaces_only_its_own_credential() {
        let client = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
        assert!(client.ensure_client_token_replaceable("").is_ok());
        assert!(client.ensure_client_token_replaceable("new").is_ok());
        for server in [
            "LABBY_AUTH_MODE=bearer\nLABBY_MCP_HTTP_TOKEN=t\n",
            "LABBY_MCP_HTTP_TOKEN=t\n",
        ] {
            let server = saved(server);
            assert!(server.ensure_client_token_replaceable("").is_err());
            assert!(server.ensure_client_token_replaceable("new").is_err());
            assert!(server.ensure_client_token_replaceable("t").is_ok());
        }
        // An OAuth server without a static token must not gain a gateway's one.
        let oauth = saved("LABBY_AUTH_MODE=oauth\nLABBY_MCP_HTTP_TOKEN=\n");
        assert!(oauth.ensure_client_token_replaceable("").is_ok());
        assert!(oauth.ensure_client_token_replaceable("new").is_err());
    }

    #[test]
    fn a_local_server_never_takes_over_a_foreign_connection() {
        let own = ServerAddress {
            host: Some("127.0.0.1".into()),
            port: Some(8765),
            public_url: None,
        };
        let bearer = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\n");
        assert_eq!(bearer.other_server(&own, true), Some(A));
        assert_eq!(bearer.other_server(&own, false), Some(A));
        let oauth = saved("LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=\n");
        assert_eq!(oauth.other_server(&own, true), Some(A));
        assert_eq!(oauth.other_server(&own, false), None);

        // The local server's own address, by listener or by public URL.
        let local = saved("LABBY_SERVER_URL=http://127.0.0.1:8765\n");
        assert_eq!(local.other_server(&own, true), None);
        let public = ServerAddress {
            public_url: Some("https://a.example/".into()),
            ..own.clone()
        };
        assert_eq!(oauth.other_server(&public, true), None);

        // A server that already uses the saved token keeps it.
        let both = saved(
            "LABBY_SERVER_URL=https://a.example\nLABBY_MCP_HTTP_TOKEN=t\nLABBY_AUTH_MODE=bearer\n",
        );
        assert_eq!(both.other_server(&own, true), None);
    }
}
