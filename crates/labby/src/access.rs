//! Who may do what in this installation.
//!
//! The accounts, the store and its rules are in `labby-access`, and the rest of
//! this crate reaches them through here. What stays beside this file also needs
//! the gateway or the installation's lifecycle lock.

#[cfg(feature = "gateway")]
mod gateway_authority;
#[cfg(feature = "gateway")]
mod gateway_loadout;
pub(crate) mod offline_migration;

pub(crate) use labby_access::*;

#[cfg(feature = "gateway")]
pub(crate) use gateway_authority::{
    GatewayActionAuthorization, authorize_gateway_action, filter_team_gateway_projection,
    gateway_denial_message, gateway_runtime_subject, gateway_transport_requires_admin,
    prepare_gateway_action_params,
};
#[cfg(feature = "gateway")]
pub(crate) use gateway_loadout::{
    ProjectRuntimeMcpCatalogContext, ProjectRuntimeMcpCatalogError,
    project_runtime_mcp_catalog_context,
};
