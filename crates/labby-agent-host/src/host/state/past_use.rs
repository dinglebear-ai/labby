//! Provider-specific interpretation of live ACP input counts.

use super::Core;
use crate::ProviderKind;

impl Core {
    /// Whether the agent of `chat` counts cached input as input too.
    pub(in crate::host) fn counts_cached_as_input(&self, chat: &str) -> bool {
        self.session_of(chat)
            .and_then(|uri| self.provider_of(&uri))
            .is_some_and(counts_cached)
    }
}

/// Whether an agent counts cached input as input too.
fn counts_cached(provider: ProviderKind) -> bool {
    provider == ProviderKind::Codex
}
