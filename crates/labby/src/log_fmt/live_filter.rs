//! Live `[log].filter` updates for a running daemon.
//!
//! `init_tracing` installs its `EnvFilter` behind a reload layer and records
//! the handle here when the filter came from `config.toml`. The config watcher
//! calls [`apply_config_log_filter`] after a save; an explicit CLI override or
//! `LABBY_LOG` stays authoritative and is never replaced.

use std::sync::{Mutex, OnceLock};

use tracing_subscriber::{EnvFilter, Registry, reload};

/// Default directive when `[log].filter` is absent.
pub(crate) const DEFAULT_LOG_FILTER: &str = "labby=info,rmcp=warn";

struct LiveFilter {
    handle: reload::Handle<EnvFilter, Registry>,
    /// Directive currently applied, so an unchanged value is not reapplied.
    current: Mutex<String>,
}

static LIVE_FILTER: OnceLock<LiveFilter> = OnceLock::new();

/// Record the reload handle for a filter that came from `config.toml`.
pub(crate) fn install(handle: reload::Handle<EnvFilter, Registry>, directive: &str) {
    // Tracing is set up once per process; a second install keeps the first.
    drop(LIVE_FILTER.set(LiveFilter {
        handle,
        current: Mutex::new(directive.to_owned()),
    }));
}

/// What happened when the watcher offered a new `[log].filter`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FilterUpdate {
    /// The directive matches the one already in force.
    Unchanged,
    /// The new directive is now in force.
    Applied,
    /// The filter is owned by `--log`/`LABBY_LOG`, or tracing was not set up here.
    NotConfigOwned,
    /// The directive does not parse; the previous filter stays.
    Invalid(String),
}

/// Apply `[log].filter` (or the default when absent) if this process's filter
/// came from `config.toml`.
pub(crate) fn apply_config_log_filter(filter: Option<&str>) -> FilterUpdate {
    let Some(live) = LIVE_FILTER.get() else {
        return FilterUpdate::NotConfigOwned;
    };
    let directive = filter.unwrap_or(DEFAULT_LOG_FILTER);
    let mut current = live
        .current
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *current == directive {
        return FilterUpdate::Unchanged;
    }
    let parsed = match EnvFilter::try_new(directive) {
        Ok(parsed) => parsed,
        Err(error) => return FilterUpdate::Invalid(error.to_string()),
    };
    if let Err(error) = live.handle.reload(parsed) {
        return FilterUpdate::Invalid(error.to_string());
    }
    directive.clone_into(&mut current);
    FilterUpdate::Applied
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::prelude::*;

    use super::*;

    #[test]
    fn config_owned_filter_follows_new_directives() {
        let (layer, handle) = reload::Layer::new(EnvFilter::new("warn"));
        let subscriber = tracing_subscriber::registry().with(layer);
        install(handle, "warn");
        tracing::subscriber::with_default(subscriber, || {
            assert!(!tracing::enabled!(tracing::Level::INFO));
            assert_eq!(
                apply_config_log_filter(Some("warn")),
                FilterUpdate::Unchanged
            );
            assert_eq!(apply_config_log_filter(Some("info")), FilterUpdate::Applied);
            tracing::callsite::rebuild_interest_cache();
            assert!(tracing::enabled!(tracing::Level::INFO));
            assert!(matches!(
                apply_config_log_filter(Some("labby=notalevel")),
                FilterUpdate::Invalid(_)
            ));
            assert!(tracing::enabled!(tracing::Level::INFO));
        });
    }
}
