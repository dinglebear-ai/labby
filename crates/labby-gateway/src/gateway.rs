//! Gateway runtime: `GatewayManager`, catalog/dispatch, OAuth lifecycle,
//! protected-route projection, and the Code Mode
//! host binding.
//!
//! This tree was extracted from Labby's `crate::dispatch::gateway`. It is
//! surface-neutral: it depends on the `labby-runtime` config/error contracts, the
//! `labby-codemode` execution kernel, the `labby-auth` upstream OAuth runtime, and
//! this crate's `upstream` pool. The host (`lab`) injects the small seams it
//! cannot own — config persistence ([`config_store::GatewayConfigStore`]) and
//! the service registry ([`service_registry::GatewayServiceRegistry`]).

pub mod agent_execution;
mod catalog;
mod client;
pub mod code_mode;
pub mod config;
mod config_mutation;
pub mod config_render;
pub mod config_store;
pub mod discovery;
mod dispatch;
mod enrichment;
pub mod execution_loadout;
mod linked_names;
pub mod manager;
pub mod oauth;
mod oauth_lifecycle;
pub mod operator_resources;
pub mod palette;
mod params;
pub(crate) mod projection;
pub mod protected_routes;
mod runtime;
mod service_catalog;
pub mod service_registry;
pub mod shared;
pub mod sign_in;
pub mod types;
pub mod view_models;

pub use catalog::{ACTIONS, AUTHORITATIVE_RESULT_ACTIONS, requires_authoritative_result};
pub use client::{current_gateway_manager, install_gateway_manager, require_gateway_manager};
pub use config_store::GatewayConfigStore;
pub use dispatch::{dispatch, dispatch_with_manager, dispatch_with_manager_scoped, ssh_hosts};
pub use execution_loadout::{
    CapabilityCatalogSnapshot, CapabilityFamily, CapabilityRef, ExecutionCapabilityCatalogProvider,
    ExecutionLoadoutActivation, ExecutionLoadoutContext, ExecutionLoadoutCreate,
    ExecutionLoadoutDraft, ExecutionLoadoutError, ExecutionLoadoutPatch, ExecutionLoadoutPreview,
    ExecutionLoadoutRevision, ExecutionLoadoutSummary, ExecutionPrincipal, ExecutionTenant,
    ResolutionStatus,
};
pub use manager::{
    CodeModeExampleTool, LoadoutMcpCatalogPublicationError, LoadoutServiceCatalogPublicationError,
    ProjectRoutePublicationError, PublishedLoadoutMcpCatalogSnapshot, PublishedLoadoutService,
    PublishedLoadoutServiceCatalogSnapshot, PublishedProjectRouteSnapshot,
};
pub use params::GatewayEnrichmentScope;
pub use service_registry::{
    GatewayServiceRegistry, PublishedService, PublishedServiceAction,
    PublishedServiceRegistrySnapshot, ServiceActionInfo, ServiceRegistryPublicationError,
    ServiceRegistryPublicationGeneration,
};
pub use shared::SHARED_GATEWAY_OAUTH_SUBJECT;

mod host_metrics;
