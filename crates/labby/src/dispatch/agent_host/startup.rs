//! Own non-cancellation-safe installation initialization until it settles.
use std::{
    future::Future,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::{sync::Mutex, task::JoinHandle};

use crate::dispatch::error::ToolError;

/// An installation process owns its initializer, not the requesting client.
/// Retain the actual task handle even if the client stops awaiting it midway
/// through a migration, account cleanup or scheduler registration.
pub(super) struct StartupOwner {
    closing: AtomicBool,
    uncertain: AtomicBool,
    task: Mutex<Option<JoinHandle<Result<(), ToolError>>>>,
}

impl StartupOwner {
    pub(super) const fn new() -> Self {
        Self {
            closing: AtomicBool::new(false),
            uncertain: AtomicBool::new(false),
            task: Mutex::const_new(None),
        }
    }

    pub(super) async fn ensure<F>(
        &self,
        ready: impl FnOnce() -> bool,
        initialize: impl FnOnce() -> Result<F, ToolError>,
    ) -> Result<(), ToolError>
    where
        F: Future<Output = Result<(), ToolError>> + Send + 'static,
    {
        let mut task = self.task.lock().await;
        if self.closing.load(Ordering::Acquire) {
            return Err(closed());
        }
        if task.is_none() {
            if ready() {
                return Ok(());
            }
            // Admission/initialization ownership is installed before any work
            // starts. The caller can disappear but the stored handle remains.
            *task = Some(tokio::spawn(initialize()?));
        }
        self.join(&mut task).await
    }

    /// Close admission and wait for an admitted initializer before shutdown
    /// examines published state. Do not abort a possibly active migration.
    pub(super) async fn close_and_join(&self) -> Result<(), ToolError> {
        self.closing.store(true, Ordering::Release);
        let mut task = self.task.lock().await;
        self.join(&mut task).await
    }

    async fn join(
        &self,
        task: &mut Option<JoinHandle<Result<(), ToolError>>>,
    ) -> Result<(), ToolError> {
        let Some(handle) = task.as_mut() else {
            return if self.uncertain.load(Ordering::Acquire) {
                Err(unsettled())
            } else {
                Ok(())
            };
        };
        // Poll by reference: cancellation of this wait never drops the handle.
        let result = handle.await;
        drop(task.take());
        match result {
            Ok(result) => result,
            Err(_) => {
                // A panic cannot prove what survived. Do not replay ambiguous
                // initialization, or advertise this as an authoritative exit.
                self.uncertain.store(true, Ordering::Release);
                self.closing.store(true, Ordering::Release);
                Err(unsettled())
            }
        }
    }
}

fn unsettled() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "agent host initialization did not settle".into(),
    }
}

fn closed() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: "agent host startup admission is closed".into(),
    }
}

#[cfg(test)]
mod tests;
