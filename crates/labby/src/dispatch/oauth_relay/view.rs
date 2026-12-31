//! What callers see of a relay machine.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::LabConfig;
use crate::oauth::public_relay::{PublicRelayEntry, PublicRelayMachineView};
use crate::oauth::target::resolve_machine_target;

/// Where a relay machine is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RelaySource {
    /// The public relay registry.
    Registry,
    /// `[oauth.machines]` in `config.toml`.
    Config,
}

/// One relay machine. The first four fields are the ones the registry's
/// REST routes report too.
#[derive(Debug, Serialize)]
pub(super) struct RelayView {
    #[serde(flatten)]
    pub(super) machine: PublicRelayMachineView,
    pub(super) source: RelaySource,
    /// Where the callback goes, without credentials, query or fragment. Absent
    /// when the stored target cannot be used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target_url: Option<String>,
    /// What a client gives as its redirect address. Absent for a machine from
    /// `config.toml`, whose callback arrives on the browser's own machine, and
    /// when this Labby does not know its public address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) callback_url: Option<String>,
}

impl RelayView {
    pub(super) fn registered(entry: &PublicRelayEntry, public_url: Option<&Url>) -> Self {
        // Below the path that a proxy serves Labby at, as an upstream's callback.
        let callback_url = public_url.map(|url| {
            let mut url = url.clone();
            let base = url.path().trim_end_matches('/');
            let path = format!("{base}/callback/{}", entry.machine_id);
            url.set_path(&path);
            url.set_query(None);
            url.set_fragment(None);
            url.into()
        });
        Self {
            machine: PublicRelayMachineView::from_entry(entry),
            source: RelaySource::Registry,
            target_url: entry
                .target()
                .ok()
                .map(|target| target.url().as_str().to_string()),
            callback_url,
        }
    }
}

/// The part of `config.toml` this service reads.
#[derive(Debug, Default)]
pub(super) struct Configured {
    pub(super) machines: Vec<RelayView>,
    pub(super) public_url: Option<Url>,
    /// `config.toml` could not be read. Its error can quote the file, so it is
    /// logged and not returned.
    pub(super) unreadable: bool,
}

impl Configured {
    pub(super) async fn load() -> Self {
        let candidates = crate::config::toml_candidates();
        let loaded = tokio::task::spawn_blocking(move || {
            candidates.and_then(|candidates| crate::config::load_toml(&candidates))
        })
        .await;
        match loaded {
            Ok(Ok(config)) => Self::of(&config),
            Ok(Err(_)) | Err(_) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "oauth_relay",
                    kind = "config_unreadable",
                    "config.toml could not be read; relay machines set there are not listed"
                );
                Self {
                    unreadable: true,
                    ..Self::default()
                }
            }
        }
    }

    pub(super) fn of(config: &LabConfig) -> Self {
        let machines = config
            .oauth
            .machines
            .iter()
            .map(|(id, machine)| {
                let target =
                    resolve_machine_target(&config.oauth.machines, id)
                        .ok()
                        .map(|resolved| {
                            let mut url = resolved.target_url;
                            url.set_query(None);
                            url.set_fragment(None);
                            url
                        });
                RelayView {
                    machine: PublicRelayMachineView {
                        machine_id: id.clone(),
                        target: format!(
                            "{id}@{}",
                            target.as_ref().and_then(Url::host_str).unwrap_or("invalid")
                        ),
                        disabled: false,
                        description: machine.description.clone(),
                    },
                    source: RelaySource::Config,
                    target_url: target.map(String::from),
                    callback_url: None,
                }
            })
            .collect();
        Self {
            machines,
            public_url: config
                .public_urls()
                .app
                .and_then(|url| Url::parse(&url).ok()),
            unreadable: false,
        }
    }
}

/// Every list-shaped result.
#[derive(Debug, Serialize)]
pub(super) struct RelayList {
    pub(super) machines: Vec<RelayView>,
    /// Set when `config.toml` could not be read, so its machines are missing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) config_unreadable: bool,
    /// Reported by a change. True when the change was only written to the
    /// registry file, and a running server has to be restarted to use it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) restart_required: Option<bool>,
}

/// What a check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckStatus {
    /// Something accepted the connection.
    Answering,
    /// The machine is up and nothing listens on the callback port.
    NotListening,
    /// The machine could not be reached.
    Unreachable,
}

#[derive(Debug, Serialize)]
pub(super) struct RelayCheck {
    pub(super) machine_id: String,
    pub(super) source: RelaySource,
    pub(super) status: CheckStatus,
    /// The result in a sentence or two.
    pub(super) message: String,
}
