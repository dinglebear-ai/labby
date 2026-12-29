//! Upstream completion proxying for prompt and resource-template references.

use std::time::Instant;

use rmcp::model::{CompleteRequestParams, CompleteResult, Reference};

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::types::UpstreamCapability;
use super::CapabilityCallError;
use super::UpstreamPool;
use super::capability_call::timed_capability_call;
use super::entries::{prompt_exposed, resolve_request_prompt_exposure_policy};
use super::helpers::{bare_upstream_prompt_name, upstream_transport};
use super::logging::{UpstreamRequestLog, log_upstream_request_error, log_upstream_request_start};

fn rewrite_completion_reference(
    params: &mut CompleteRequestParams,
    upstream_name: &str,
) -> Option<(UpstreamCapability, String)> {
    match &mut params.r#ref {
        Reference::Prompt(prompt) => {
            prompt.name = bare_upstream_prompt_name(upstream_name, &prompt.name).to_string();
            Some((UpstreamCapability::Prompts, prompt.name.clone()))
        }
        Reference::Resource(resource) => {
            let prefix = format!("lab://upstream/{upstream_name}/");
            resource.uri = resource.uri.strip_prefix(&prefix)?.to_string();
            Some((UpstreamCapability::Resources, resource.uri.clone()))
        }
        _ => None,
    }
}

fn estimate_complete_result_size(result: &CompleteResult) -> usize {
    serde_json::to_vec(result).map_or(0, |bytes| bytes.len())
}

/// The exact catalog family authorized for a Project completion.
#[derive(Clone, Copy)]
pub enum CompletionCatalogGeneration {
    Prompt(super::PromptCatalogGeneration),
    ResourceTemplate(super::ResourceTemplateCatalogGeneration),
}

impl UpstreamPool {
    /// Whether a rewritten completion reference is exposed by the cached policy.
    ///
    /// Only prompt references are gated. A `Reference::Resource` completion
    /// carries a resource *template* URI (`file:///{path}`), and
    /// `expose_resources` lists concrete URIs — there is nothing well-defined to
    /// match, and gating on it would break template completion for every
    /// upstream that sets an allowlist. Templates are unfiltered for the same
    /// reason (see `docs/services/UPSTREAM.md`); reads of the concrete URIs a
    /// template expands to are still gated by `expose_resources`.
    async fn completion_reference_is_exposed(
        &self,
        upstream_name: &str,
        capability: UpstreamCapability,
        reference: &str,
    ) -> bool {
        match capability {
            UpstreamCapability::Prompts => self.prompt_is_exposed(upstream_name, reference).await,
            UpstreamCapability::Resources
            | UpstreamCapability::Tools
            // Completion has no skills reference space: SEP-2640 defines no
            // completion reference type for skills.
            | UpstreamCapability::Skills => true,
        }
    }

    /// Proxy a completion request to a connected upstream, rewriting only the
    /// gateway-owned prompt/resource namespace while preserving request metadata
    /// and completion context.
    pub async fn complete_reference(
        &self,
        upstream_name: &str,
        mut params: CompleteRequestParams,
    ) -> Option<Result<CompleteResult, CapabilityCallError>> {
        let start = Instant::now();
        let (capability, reference) = match rewrite_completion_reference(&mut params, upstream_name)
        {
            Some(rewritten) => rewritten,
            None => {
                return Some(Err(CapabilityCallError::Other {
                    message: format!(
                        "completion reference does not belong to upstream `{upstream_name}`"
                    ),
                }));
            }
        };
        // Completions are argument autocomplete *for* a prompt or resource
        // template. Answering for a reference the operator excluded would leak
        // the hidden item's shape, so gate on the same cached policy the list
        // and fetch paths use.
        if !self
            .completion_reference_is_exposed(upstream_name, capability, &reference)
            .await
        {
            return Some(Err(CapabilityCallError::NotExposed {
                message: format!(
                    "completion reference is not exposed by upstream `{upstream_name}`"
                ),
            }));
        }
        let peer = match self
            .acquire_request_peer(upstream_name, capability, "completion.complete")
            .await?
        {
            Ok(peer) => peer,
            Err(error) => return Some(Err(error)),
        };
        let event = UpstreamRequestLog::completion(upstream_name, &reference, false);
        log_upstream_request_start(event);
        let timeout_ms = self.request_timeout.as_millis();

        Some(
            timed_capability_call(
                self,
                upstream_name,
                capability,
                event,
                start,
                peer.complete(params),
                estimate_complete_result_size,
                None,
                |error| format!("upstream completion failed: {error}"),
                format!("upstream completion timed out after {timeout_ms}ms"),
            )
            .await,
        )
    }

    /// Complete a native reference only on the observed peer for its exact published route.
    pub async fn complete_published_reference(
        &self,
        upstream: &str,
        generation: CompletionCatalogGeneration,
        params: CompleteRequestParams,
    ) -> Option<Result<CompleteResult, CapabilityCallError>> {
        use super::CapabilityCallError;
        let deadline = tokio::time::Instant::now() + self.request_timeout;
        let Ok(Ok(_permit)) =
            tokio::time::timeout_at(deadline, self.acquire_upstream_call_permit(upstream)).await
        else {
            return Some(Err(CapabilityCallError::QueueSaturated {
                message: "completion queue unavailable".into(),
            }));
        };
        let Some(observed) = self
            .observe_connection_catalog_entry(upstream)
            .await
            .filter(|observed| !self.closed_while_held(upstream, &observed.peer))
        else {
            return self.held_pool_error(upstream).map(Err);
        };
        let native_name = match (&params.r#ref, generation) {
            (Reference::Prompt(prompt), CompletionCatalogGeneration::Prompt(_)) => {
                prompt.name.as_str()
            }
            (Reference::Resource(resource), CompletionCatalogGeneration::ResourceTemplate(_)) => {
                resource.uri.as_str()
            }
            _ => return None,
        }
        .to_owned();
        let is_published = || async {
            match generation {
                CompletionCatalogGeneration::Prompt(expected) => self
                    .catalog
                    .read()
                    .await
                    .contains_prompt_route(expected, upstream, &native_name),
                CompletionCatalogGeneration::ResourceTemplate(expected) => self
                    .published_resource_template_catalog()
                    .await
                    .is_ok_and(|snapshot| {
                        snapshot.generation() == expected
                            && snapshot.routes().iter().any(|route| {
                                route.upstream_name.as_ref() == upstream
                                    && route.native_uri_template.as_ref() == native_name
                            })
                    }),
            }
        };
        if !is_published().await || !self.observed_entry_is_current(&observed).await {
            return None;
        }
        let hold_epoch = self.rate_limit_holds.epoch(upstream);
        let result = tokio::time::timeout_at(
            deadline,
            super::capability_call::observe_exact_rpc(self, observed.peer.complete(params)),
        )
        .await;
        if !self.observed_entry_is_current(&observed).await || !is_published().await {
            return None;
        }
        Some(match result {
            Ok(Ok(response))
                if estimate_complete_result_size(&response)
                    <= super::helpers::max_response_bytes() =>
            {
                Ok(response)
            }
            Ok(Ok(_)) => Err(CapabilityCallError::ResponseTooLarge {
                message: "completion exceeded the gateway cap".into(),
            }),
            Ok(Err(error)) => {
                let message = format!(
                    "upstream completion failed: {}",
                    super::capability_call::bounded_service_error_text(&error)
                );
                self.hold_after_service_error(upstream, None, &error, &message, hold_epoch);
                Err(super::capability_call::capability_error_with_passthrough(
                    super::capability_call::upstream_error_passthrough(&error),
                    super::capability_call::bound_upstream_service_error(error),
                    message,
                ))
            }
            Err(_) => Err(CapabilityCallError::Timeout {
                message: "upstream completion timed out".into(),
            }),
        })
    }

    /// Proxy completion over the cached OAuth subject connection.
    pub async fn subject_scoped_complete_reference(
        &self,
        config: &UpstreamConfig,
        subject: &str,
        mut params: CompleteRequestParams,
    ) -> Result<CompleteResult, CapabilityCallError> {
        let start = Instant::now();
        let (capability, reference) = rewrite_completion_reference(&mut params, &config.name)
            .ok_or_else(|| CapabilityCallError::Other {
                message: format!(
                    "completion reference does not belong to upstream `{}`",
                    config.name
                ),
            })?;
        // Prompt references only — see `completion_reference_is_exposed`.
        let exposed = match capability {
            UpstreamCapability::Prompts => prompt_exposed(
                &resolve_request_prompt_exposure_policy(
                    &config.name,
                    config.expose_prompts.clone(),
                ),
                &config.name,
                &reference,
            ),
            UpstreamCapability::Resources
            | UpstreamCapability::Tools
            | UpstreamCapability::Skills => true,
        };
        if !exposed {
            return Err(CapabilityCallError::NotExposed {
                message: format!(
                    "completion reference is not exposed by upstream `{}`",
                    config.name
                ),
            });
        }
        let event = UpstreamRequestLog::completion(&config.name, &reference, true)
            .with_transport(upstream_transport(config));
        log_upstream_request_start(event);
        let peer = match self.acquire_subject_peer(config, subject).await {
            Ok(peer) => peer,
            Err(error) => {
                log_upstream_request_error(
                    event,
                    start.elapsed().as_millis(),
                    "upstream_connect_error",
                    Some(&error),
                    None,
                    None,
                );
                let message = error.to_string();
                return Err(self
                    .rate_limited_connect_error(config, subject, &message)
                    .unwrap_or(CapabilityCallError::Transport { message }));
            }
        };
        let timeout_ms = self.request_timeout.as_millis();
        timed_capability_call(
            self,
            &config.name,
            capability,
            event,
            start,
            peer.complete(params),
            estimate_complete_result_size,
            Some(subject),
            |error| format!("upstream completion failed: {error}"),
            format!("upstream completion timed out after {timeout_ms}ms"),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rmcp::model::{
        ArgumentInfo, ClientCapabilities, CompleteRequestParams, CompletionContext, Implementation,
        ProtocolVersion, Reference, RequestMetaObject,
    };

    use super::rewrite_completion_reference;
    use crate::upstream::types::UpstreamCapability;

    fn completion_request(reference: Reference) -> CompleteRequestParams {
        let mut request = CompleteRequestParams::new(reference, ArgumentInfo::new("value", "par"))
            .with_context(CompletionContext::with_arguments(HashMap::from([(
                "scope".to_string(),
                "system".to_string(),
            )])));
        let mut meta = RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            Implementation::new("completion-client", "1.0.0"),
            ClientCapabilities::default(),
        );
        meta.set_traceparent("00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01");
        request.meta = Some(meta);
        request
    }

    #[test]
    fn prompt_completion_rewrites_only_gateway_namespace() {
        let mut request = completion_request(Reference::for_prompt("alpha/command"));
        let original_meta = request.meta.clone();
        let original_context = request.context.clone();

        let (capability, reference) =
            rewrite_completion_reference(&mut request, "alpha").expect("prompt owner");

        assert_eq!(capability, UpstreamCapability::Prompts);
        assert_eq!(reference, "command");
        assert_eq!(request.r#ref.as_prompt_name(), Some("command"));
        assert_eq!(request.meta, original_meta);
        assert_eq!(request.context, original_context);
        assert_eq!(request.argument.value, "par");
    }

    #[test]
    fn resource_completion_preserves_metadata_and_context() {
        let mut request = completion_request(Reference::for_resource(
            "lab://upstream/alpha/file:///{path}",
        ));
        let original_meta = request.meta.clone();
        let original_context = request.context.clone();

        let (capability, reference) =
            rewrite_completion_reference(&mut request, "alpha").expect("resource owner");

        assert_eq!(capability, UpstreamCapability::Resources);
        assert_eq!(reference, "file:///{path}");
        assert_eq!(request.r#ref.as_resource_uri(), Some("file:///{path}"));
        assert_eq!(request.meta, original_meta);
        assert_eq!(request.context, original_context);
    }
    #[tokio::test]
    async fn subject_prompt_completion_rejects_hidden_reference_before_connecting() {
        let pool = super::UpstreamPool::new();
        let mut config = super::super::testsupport::named_test_upstream_config("alpha");
        config.expose_prompts = Some(vec!["allowed".to_string()]);
        let error = pool
            .subject_scoped_complete_reference(
                &config,
                "alice",
                completion_request(Reference::for_prompt("alpha/hidden")),
            )
            .await
            .expect_err("hidden prompt must fail before any connection is acquired");
        assert!(
            matches!(error, super::CapabilityCallError::NotExposed { .. }),
            "{error:?}"
        );
        assert!(error.to_string().contains("not exposed"), "{error}");
    }
}
