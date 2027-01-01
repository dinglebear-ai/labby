//! Progress that a server reports on a shared pooled connection.
//!
//! The relay path owns a whole connection per caller and forwards progress by
//! translating tokens. Code Mode calls share the pooled connection, so each
//! one registers the token its request went out with, and only that call
//! hears about it.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use labby_codemode::CallProgress;
use rmcp::model::{NumberOrString, ProgressNotificationParam, ProgressToken};

use super::connect::{OrderedRelayNotification, RelayNotificationInterceptor};

/// Reports kept for a request whose token is not registered yet: rmcp hands
/// out the token only once the request is on its way.
const MAX_EARLY: usize = 8;
/// An early report with a longer message is dropped, not kept.
const MAX_EARLY_MESSAGE_BYTES: usize = 4 * 1024;

#[derive(Default)]
struct Routes {
    calls: HashMap<ProgressToken, CallProgress>,
    early: VecDeque<ProgressNotificationParam>,
}

/// Progress routes of one pooled connection.
#[derive(Clone, Default)]
pub(crate) struct PooledProgress {
    routes: Arc<Mutex<Routes>>,
}

impl PooledProgress {
    fn lock(&self) -> MutexGuard<'_, Routes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes progress off the connection before rmcp's dispatcher, which runs
    /// each notification on its own task and could reorder them.
    pub(super) fn interceptor(&self) -> RelayNotificationInterceptor {
        let routes = self.clone();
        Arc::new(move |notification| {
            // A pooled connection asks for no tasks, so nobody waits for a
            // task status here.
            if let OrderedRelayNotification::Progress(params) = notification {
                routes.deliver(params);
            }
            Box::pin(std::future::ready(()))
        })
    }

    pub(super) fn deliver(&self, params: ProgressNotificationParam) {
        let mut routes = self.lock();
        if let Some(call) = routes.calls.get(&params.progress_token).cloned() {
            drop(routes);
            report(&call, &params);
            return;
        }
        // rmcp numbers its requests, so a text token can never find its call.
        if matches!(params.progress_token.0, NumberOrString::String(_))
            || params
                .message
                .as_ref()
                .is_some_and(|message| message.len() > MAX_EARLY_MESSAGE_BYTES)
        {
            return;
        }
        if routes.early.len() == MAX_EARLY {
            routes.early.pop_front();
        }
        routes.early.push_back(params);
    }

    fn register(&self, token: ProgressToken, call: &CallProgress) -> RouteGuard {
        let mut routes = self.lock();
        routes.calls.insert(token.clone(), call.clone());
        for params in &routes.early {
            if params.progress_token == token {
                report(call, params);
            }
        }
        routes.early.retain(|params| params.progress_token != token);
        RouteGuard {
            routes: self.clone(),
            token,
        }
    }
}

fn report(call: &CallProgress, params: &ProgressNotificationParam) {
    call.report(params.progress, params.total, params.message.as_deref());
}

/// Where one call's progress comes from and goes to.
pub(crate) struct ProgressRoute {
    pub(super) connection: PooledProgress,
    pub(super) call: CallProgress,
}

impl ProgressRoute {
    /// Listen for the request that went out with `token` until the guard drops.
    pub(super) fn listen(&self, token: ProgressToken) -> RouteGuard {
        self.connection.register(token, &self.call)
    }
}

pub(super) struct RouteGuard {
    routes: PooledProgress,
    token: ProgressToken,
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        self.routes.lock().calls.remove(&self.token);
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
#[path = "pooled_progress_tests.rs"]
mod tests;
