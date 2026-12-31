//! Configuration knobs and kill switch for the Code Mode warm-runner pool.
//!
//! All knobs are read from the environment with conservative defaults so the
//! pool is safe by construction. The pool can be disabled entirely (kill
//! switch) to fall back to the historical spawn-per-execution path with
//! byte-identical behavior.

/// Pool size env var. `0` disables pooling (kill switch → spawn-per-execution).
pub(crate) const POOL_SIZE_ENV: &str = "LABBY_CODE_MODE_POOL_SIZE";
/// Recycle-after-K env var: kill+respawn a runner after K executions.
pub(crate) const RECYCLE_AFTER_ENV: &str = "LABBY_CODE_MODE_POOL_RECYCLE_AFTER";
/// Max concurrent ephemeral (overflow) runners spawned when the pool is saturated.
pub(crate) const MAX_OVERFLOW_ENV: &str = "LABBY_CODE_MODE_POOL_MAX_OVERFLOW";
/// Client names whose executions go before the others', by how the names start.
pub(crate) const PRIORITY_CLIENTS_ENV: &str = "LABBY_CODE_MODE_PRIORITY_CLIENTS";
/// Process-wide cap on live Microsandbox-backed runners. Unlike the ordinary
/// pool knobs, this is aggregate across every `RunnerPool` in the process.
pub(crate) const MICROSANDBOX_MAX_RUNNERS_ENV: &str = "LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS";

/// Conservative default pool size. Small enough to keep idle RSS bounded while
/// still absorbing typical search+execute bursts without serializing.
const DEFAULT_POOL_SIZE: usize = 2;
/// Hard ceiling on configured pool size so a typo cannot fork hundreds of
/// long-lived 80-MiB-capable processes.
const MAX_POOL_SIZE: usize = 16;
/// Default executions before a pooled runner is recycled (kill+respawn). Cheap
/// insurance against native-side fragmentation/leaks in the long-lived process.
const DEFAULT_RECYCLE_AFTER: u64 = 100;
/// Default cap on simultaneous overflow (ephemeral) runners. Bounds total
/// concurrent runner processes to `pool_size + max_overflow`. A run holds its
/// runner while it waits for upstream calls, so a handful of slow runs could
/// fill a lower cap and leave short reads, such as VML's issue pages, queued.
const DEFAULT_MAX_OVERFLOW: usize = 64;
/// Hard ceiling on overflow runners so a typo cannot permit unbounded process
/// fan-out. The disabled-pool path must still honor lower explicit values.
pub(crate) const MAX_OVERFLOW: usize = 64;
const DEFAULT_MICROSANDBOX_MAX_RUNNERS: usize = 4;
const MAX_MICROSANDBOX_RUNNERS: usize = 16;

/// Resolved, validated pool configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PoolConfig {
    /// Number of long-lived pooled runners. `0` means pooling is disabled.
    pub(crate) size: usize,
    /// Executions a pooled runner serves before being recycled.
    pub(crate) recycle_after: u64,
    /// Max simultaneous ephemeral runners spawned when the pool is saturated.
    pub(crate) max_overflow: usize,
}

pub(crate) fn microsandbox_max_runners() -> usize {
    parse_env(
        MICROSANDBOX_MAX_RUNNERS_ENV,
        DEFAULT_MICROSANDBOX_MAX_RUNNERS,
    )
    .clamp(1, MAX_MICROSANDBOX_RUNNERS)
}

impl PoolConfig {
    /// Read the pool configuration from the environment, clamping to safe bounds.
    pub(crate) fn from_env() -> Self {
        let size = parse_env(POOL_SIZE_ENV, DEFAULT_POOL_SIZE).min(MAX_POOL_SIZE);
        let recycle_after = parse_env_u64(RECYCLE_AFTER_ENV, DEFAULT_RECYCLE_AFTER).max(1);
        let max_overflow = parse_env(MAX_OVERFLOW_ENV, DEFAULT_MAX_OVERFLOW).min(MAX_OVERFLOW);
        Self {
            size,
            recycle_after,
            max_overflow,
        }
    }

    /// Executions that can run at the same time.
    pub(crate) fn capacity(&self) -> usize {
        self.size + self.max_overflow.max(1)
    }

    /// True when pooling is disabled (kill switch): every execution spawns a
    /// fresh one-shot runner exactly as before this feature landed.
    pub(crate) fn is_disabled(&self) -> bool {
        self.size == 0
    }
}

/// Whether executions of the client that calls itself NAME go before the
/// others'. The name is what the client says, so this orders work and grants
/// nothing. VML's by default: a person waits for its pages.
#[must_use]
pub fn client_goes_first(name: &str) -> bool {
    static FIRST: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        name_starts(&std::env::var(PRIORITY_CLIENTS_ENV).unwrap_or_else(|_| "vml".to_owned()))
    });
    starts_with_any(name, &FIRST)
}

fn name_starts(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|one| one.trim().to_lowercase())
        .filter(|one| !one.is_empty())
        .collect()
}

fn starts_with_any(name: &str, starts: &[String]) -> bool {
    let name = name.trim().to_lowercase();
    starts.iter().any(|start| name.starts_with(start))
}

fn parse_env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(default)
}

fn parse_env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_goes_first_by_how_its_name_starts() {
        let starts = name_starts(" VML, ,studio ");
        assert_eq!(starts, ["vml", "studio"]);
        for name in ["vml", "vml-next-dashboard", "VML dashboard", "Studio 2"] {
            assert!(starts_with_any(name, &starts), "{name}");
        }
        for name in ["", "claude-code", "not-vml"] {
            assert!(!starts_with_any(name, &starts), "{name}");
        }
        assert!(
            !starts_with_any("vml", &name_starts("")),
            "set empty, none does"
        );
    }

    #[test]
    fn default_pool_config_is_conservative() {
        // No env vars set in this test process for these names by default.
        let cfg = PoolConfig {
            size: DEFAULT_POOL_SIZE,
            recycle_after: DEFAULT_RECYCLE_AFTER,
            max_overflow: DEFAULT_MAX_OVERFLOW,
        };
        assert!(!cfg.is_disabled());
        assert_eq!(cfg.size, 2);
        assert_eq!(cfg.recycle_after, 100);
        assert_eq!(cfg.max_overflow, 64);
        assert_eq!(cfg.capacity(), 66);
    }

    #[test]
    fn zero_size_disables_pooling() {
        let cfg = PoolConfig {
            size: 0,
            recycle_after: 1,
            max_overflow: 0,
        };
        assert!(cfg.is_disabled());
    }

    #[test]
    fn size_is_clamped_to_max() {
        assert_eq!(DEFAULT_POOL_SIZE.min(MAX_POOL_SIZE), DEFAULT_POOL_SIZE);
        assert_eq!(1000usize.min(MAX_POOL_SIZE), MAX_POOL_SIZE);
    }

    #[test]
    fn overflow_is_clamped_to_max() {
        assert_eq!(DEFAULT_MAX_OVERFLOW.min(MAX_OVERFLOW), DEFAULT_MAX_OVERFLOW);
        assert_eq!(1000usize.min(MAX_OVERFLOW), MAX_OVERFLOW);
    }
}
