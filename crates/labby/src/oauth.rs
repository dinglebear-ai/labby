//! OAuth for the command line and for local servers. The callback relay itself
//! lives in `labby_auth::callback_relay`.

pub use labby_auth::callback_relay::{error, header_filter, local_relay, public_relay, target};

pub mod upstream;
pub mod upstream_stdio;

pub(crate) mod cli_session;

/// The public relay's registry in this installation.
#[must_use]
pub fn public_relay_store() -> public_relay::PublicRelayRegistryStore {
    public_relay::PublicRelayRegistryStore::in_home(&crate::dispatch::helpers::lab_home())
}
