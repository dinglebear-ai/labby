//! Separates selected startup background spawners from local initialization.
//! The owning listener, not a detached waiter, retains deferred callbacks.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::DrainGate;

pub(crate) struct StartupEffects {
    gate: Arc<DrainGate>,
    held: Vec<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl StartupEffects {
    pub(crate) fn new(gate: Arc<DrainGate>) -> Self {
        Self {
            gate,
            held: Vec::new(),
        }
    }

    /// Local initialization owners may choose a preparation-only path for a
    /// future quarantined application startup. This is not idle evidence.
    pub(crate) fn can_start_eagerly(&self) -> bool {
        self.held.is_empty() && self.gate.startup_admitted()
    }

    /// Ordinary startup keeps its existing synchronous launch order. A
    /// quarantined candidate retains the callback without invoking it.
    /// This is not an active-work settlement proof; each spawned runtime
    /// still needs its own lifecycle and admission accounting.
    pub(crate) fn start_or_hold(&mut self, launch: impl FnOnce() + Send + 'static) {
        // If admission opened while registrations were still being built,
        // preserve the order of callbacks already held.
        if self.can_start_eagerly() {
            launch();
        } else {
            self.held.push(Box::pin(async move { launch() }));
        }
    }

    /// Keep asynchronous activation owned by this listener instead of
    /// detaching a task before admission. Ordinary startup awaits it eagerly.
    pub(crate) async fn run_or_hold(&mut self, effect: impl Future<Output = ()> + Send + 'static) {
        if self.can_start_eagerly() {
            effect.await;
        } else {
            self.held.push(Box::pin(effect));
        }
    }

    /// The listener races this future with its own lifetime. Dropping it
    /// before release discards the held callbacks; it cannot start a detached
    /// worker later. Each callback is consumed once in initial launch order.
    pub(crate) async fn start_after_admission(self) {
        if self.held.is_empty() {
            return;
        }
        self.gate.wait_for_startup_admission().await;
        for effect in self.held {
            effect.await;
        }
    }
}

#[cfg(test)]
mod tests;
