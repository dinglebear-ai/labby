//! One listed interceptor with its policy resolved.

use std::time::Duration;

use labby_runtime::mcp_extensions::interceptors::{
    DEFAULT_INTERCEPTOR_TIMEOUT_MS, InterceptorHook, InterceptorMode, InterceptorPhase,
    InterceptorUse,
};

use super::wire::{InterceptorDescriptor, InterceptorKind, SUPPORTED_EVENTS};

const DEFAULT_RECORDER_TIMEOUT_MS: u64 = 30_000;

/// An interceptor ready to run.
#[derive(Debug, Clone)]
pub struct ActiveInterceptor {
    pub entry: InterceptorUse,
    pub kind: InterceptorKind,
    pub hooks: Vec<InterceptorHook>,
    pub mode: InterceptorMode,
    pub fail_open: bool,
    pub timeout: Duration,
    descriptor_priority: Option<labby_runtime::mcp_extensions::interceptors::InterceptorPriority>,
}

/// A listed interceptor: usable, or not and why.
#[derive(Debug, Clone)]
pub enum ListedInterceptor {
    Active(Box<ActiveInterceptor>),
    Unusable {
        entry: Box<InterceptorUse>,
        reason: String,
    },
}

impl ActiveInterceptor {
    /// Combine what the interceptor declares with what the operator set. The
    /// operator's value wins, but can only narrow the hooks.
    ///
    /// # Errors
    /// Why the combination cannot run.
    pub fn resolve(
        entry: &InterceptorUse,
        descriptor: &InterceptorDescriptor,
    ) -> Result<Self, String> {
        let mode = entry
            .mode
            .or(descriptor.mode)
            .unwrap_or(InterceptorMode::Active);
        if descriptor.kind == InterceptorKind::Sink && mode == InterceptorMode::Audit {
            return Err("a recorder (sink) has no audit mode".to_owned());
        }
        if let Some(hooks) = &entry.hooks {
            for hook in hooks {
                if let Some(event) = hook.events.iter().find(|event| {
                    !descriptor.hooks.iter().any(|own| {
                        own.phase == hook.phase
                            && own.events.iter().any(|own| own == "*" || own == *event)
                    })
                }) {
                    return Err(format!(
                        "hooks names `{event}`, which the interceptor does not declare for that phase"
                    ));
                }
            }
        }
        Ok(Self {
            entry: entry.clone(),
            kind: descriptor.kind,
            hooks: entry
                .hooks
                .clone()
                .unwrap_or_else(|| descriptor.hooks.clone()),
            mode,
            fail_open: entry.fail_open.or(descriptor.fail_open).unwrap_or(false),
            timeout: Duration::from_millis(entry.timeout_ms.unwrap_or(
                // Nobody waits for a recorder.
                if descriptor.kind == InterceptorKind::Sink {
                    DEFAULT_RECORDER_TIMEOUT_MS
                } else {
                    DEFAULT_INTERCEPTOR_TIMEOUT_MS
                },
            )),
            descriptor_priority: descriptor.priority_hint,
        })
    }

    #[must_use]
    pub fn covers(&self, event: &str, phase: InterceptorPhase) -> bool {
        self.hooks.iter().any(|hook| hook.covers(event, phase))
    }

    #[must_use]
    pub fn priority(&self, phase: InterceptorPhase) -> i32 {
        self.entry
            .priority
            .or(self.descriptor_priority)
            .map_or(0, |priority| priority.for_phase(phase))
    }

    /// Declared events that Labby never runs an interceptor for.
    #[must_use]
    pub fn unsupported_events(&self) -> Vec<String> {
        let mut events: Vec<String> = self
            .hooks
            .iter()
            .flat_map(|hook| &hook.events)
            .filter(|event| *event != "*" && !SUPPORTED_EVENTS.contains(&event.as_str()))
            .cloned()
            .collect();
        events.sort();
        events.dedup();
        events
    }
}

/// Whether ENTRY covers calls to TARGET. An unknown target is covered by all,
/// so a call Labby cannot place is never let past an interceptor.
#[must_use]
pub fn covers_target(entry: &InterceptorUse, target: Option<&str>) -> bool {
    match (&entry.only_servers, target) {
        (Some(only), Some(target)) => only.contains(target),
        _ => true,
    }
}

impl ListedInterceptor {
    #[must_use]
    pub fn entry(&self) -> &InterceptorUse {
        match self {
            Self::Active(active) => &active.entry,
            Self::Unusable { entry, .. } => entry,
        }
    }

    /// Whether this interceptor has to run, or is missing where it might have
    /// had to.
    #[must_use]
    pub fn applies(&self, event: &str, phase: InterceptorPhase) -> bool {
        match self {
            Self::Active(active) => active.covers(event, phase),
            Self::Unusable { entry, .. } => entry
                .hooks
                .as_ref()
                .is_none_or(|hooks| hooks.iter().any(|hook| hook.covers(event, phase))),
        }
    }
}
