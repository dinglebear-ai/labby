//! Names of the services that Labby itself provides.
//!
//! Settings name them in routes and loadouts, so reading the settings has to
//! know them without the code behind them. Labby's registry, which has that
//! code, is checked against this list by its tests.

/// One service of this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltInService {
    pub name: &'static str,
    /// It works only for a caller whose identity the host has established, so
    /// a protected route cannot name it.
    pub caller_bound: bool,
}

const fn open(name: &'static str) -> BuiltInService {
    BuiltInService {
        name,
        caller_bound: false,
    }
}

const fn caller_bound(name: &'static str) -> BuiltInService {
    BuiltInService {
        name,
        caller_bound: true,
    }
}

/// Every service compiled into this build, whatever the settings turn off.
pub const ALL: &[BuiltInService] = &[
    caller_bound("access"),
    open("browser"),
    #[cfg(feature = "gateway")]
    open("gateway"),
    open("doctor"),
    open("setup"),
    #[cfg(feature = "skills")]
    caller_bound("artifacts"),
    #[cfg(feature = "gateway")]
    open("snippets"),
    open("server_logs"),
    open("oauth_relay"),
    #[cfg(feature = "skills")]
    open("skill_sources"),
    #[cfg(feature = "gateway")]
    open("a2ui"),
    #[cfg(feature = "gateway")]
    open("discover"),
    caller_bound("memory"),
    #[cfg(feature = "lab-admin")]
    open("lab_admin"),
    caller_bound("stash"),
];

/// Whether this build has a service called NAME.
#[must_use]
pub fn exists(name: &str) -> bool {
    ALL.iter().any(|service| service.name == name)
}
