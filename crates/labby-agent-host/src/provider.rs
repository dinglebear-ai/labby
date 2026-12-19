//! ACP provider runtime: spawns and supervises adapter processes, one per
//! account, and implements [`crate::ProviderRuntime`].
//!
//! Ported from the runtime retired in July 2026. Named `provider`, not the
//! retired service's name, so the retired-feature guard keeps that name free.
