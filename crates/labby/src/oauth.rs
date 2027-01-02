//! OAuth for the command line and for local servers. Signing in lives in
//! `labby_sign_in`, the callback relay in `labby_auth::callback_relay`.

pub use labby_auth::callback_relay::{error, header_filter, local_relay, public_relay, target};
pub use labby_sign_in::{cli_session, upstream_stdio};

pub mod upstream;

/// The public relay's registry in this installation.
#[must_use]
pub fn public_relay_store() -> public_relay::PublicRelayRegistryStore {
    public_relay::PublicRelayRegistryStore::in_home(&crate::dispatch::helpers::lab_home())
}
