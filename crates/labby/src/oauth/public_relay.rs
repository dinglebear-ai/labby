//! Public OAuth callback relay domain.

pub mod forward;
pub mod manager;
pub mod policy;
pub mod probe;
pub mod store;
pub mod types;

pub use forward::{ForwardRequest, ForwardResponse, PublicRelayForwarder};
pub use manager::{
    PublicRelayForwardPermit, PublicRelayRegistryManager, current_public_relay_manager,
    install_public_relay_manager, set_public_relay_manager,
};
pub use policy::*;
pub use probe::{ProbeOutcome, probe_target};
pub(crate) use store::MAX_REGISTRY_BACKUPS;
pub use store::PublicRelayRegistryStore;
pub use types::*;
