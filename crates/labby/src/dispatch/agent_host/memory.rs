//! Finds what the owner of a chat had Labby remember, for its agent.
//!
//! The facts are read as the owner themselves, as if they asked for them.

use std::pin::Pin;
use std::sync::Arc;

use labby_agent_host::{OwnerId, Recaller};

use super::automations::AdministratorGate;
use crate::access::{AccessRuntime, AuthorityCeiling};
use crate::dispatch::error::ToolError;
use crate::memory::{Limits, Memory};

pub(super) struct MemoryRecaller {
    gate: AdministratorGate,
    access: Arc<AccessRuntime>,
}

impl MemoryRecaller {
    pub(super) const fn new(gate: AdministratorGate, access: Arc<AccessRuntime>) -> Self {
        Self { gate, access }
    }

    async fn facts(&self, owner: &OwnerId, message: &str) -> Result<Vec<String>, ToolError> {
        let unavailable = |why: &str| ToolError::Sdk {
            sdk_kind: "service_unavailable".to_owned(),
            message: why.to_owned(),
        };
        // An owner whom nothing can name here has no memory.
        let Some(identity) = self.gate.identity(owner).await.map_err(unavailable)? else {
            return Ok(Vec::new());
        };
        let person = crate::dispatch::memory::authorize(
            &self.access,
            identity,
            AuthorityCeiling::durable_execution(),
            "memory.recall",
            &serde_json::Value::Null,
        )
        .await?;
        let recalled = Memory::of_installation()?
            .recall(person.as_str(), message.to_owned(), None, Limits::default())
            .await?;
        Ok(recalled.facts.into_iter().map(|fact| fact.text).collect())
    }
}

impl Recaller for MemoryRecaller {
    fn recall<'a>(
        &'a self,
        owner: &'a OwnerId,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
        Box::pin(async move {
            match self.facts(owner, message).await {
                Ok(facts) => {
                    if !facts.is_empty() {
                        tracing::info!(
                            surface = "agent_host",
                            service = "memory",
                            action = "memory.recall",
                            facts = facts.len(),
                            "facts go along with a message"
                        );
                    }
                    facts
                }
                Err(error) => {
                    tracing::warn!(
                        surface = "agent_host",
                        service = "memory",
                        action = "memory.recall",
                        kind = error.kind(),
                        "memory could not be read, so the message goes without it"
                    );
                    Vec::new()
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
