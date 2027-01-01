//! Kept Code Mode runs, and the server tasks that ended processes left.

use std::sync::Arc;
use std::time::Duration;

use labby_codemode::CodeModeCaller;
use labby_codemode::recorder::CallEnd;
use labby_runtime::gateway_config::UpstreamConfig;

use super::GatewayManager;
use crate::codemode_runs::RunStore;
use crate::gateway::code_mode::code_mode_host::oauth_subject;
use crate::upstream::pool::{LeftTask, UpstreamPool};
use crate::upstream::types::UpstreamRuntimeOwner;

/// Longest one look at a left task may take, connecting included.
const LEFT_TASK_WAIT: Duration = Duration::from_secs(10);

impl GatewayManager {
    /// Keep runs whose caller holds a handle in `store`. Without one they end
    /// with the process.
    #[must_use]
    pub fn with_code_mode_runs(mut self, store: Arc<RunStore>) -> Self {
        self.code_mode_runs = Some(store);
        self
    }

    /// The store of kept runs.
    #[must_use]
    pub fn code_mode_runs(&self) -> Option<&Arc<RunStore>> {
        self.code_mode_runs.as_ref()
    }

    /// Ask `upstream`, as `caller`, about a task that a run of an ended
    /// process left with it. `None` when it cannot say.
    pub async fn left_code_mode_task(
        &self,
        upstream: &str,
        task_id: &str,
        owner: &UpstreamRuntimeOwner,
        caller: &CodeModeCaller,
    ) -> Option<LeftTask> {
        let mut left = self
            .at_left_task(upstream, owner, caller, async |pool, config, subject| {
                pool.left_task(config, subject, task_id).await
            })
            .await?;
        // The call's own interceptors ended with its run, so nothing checks the
        // answer any more. That the call worked is all that is passed on then.
        if let LeftTask::Ended(CallEnd::Ok { result, .. }) = &mut left
            && self.interceptors_active().await
        {
            *result = None;
        }
        Some(left)
    }

    /// Tell `upstream`, as `caller`, to stop such a task, and say whether the
    /// server took that. It need not obey.
    pub async fn cancel_left_code_mode_task(
        &self,
        upstream: &str,
        task_id: &str,
        owner: &UpstreamRuntimeOwner,
        caller: &CodeModeCaller,
    ) -> bool {
        self.at_left_task(upstream, owner, caller, async |pool, config, subject| {
            pool.cancel_left_task(config, subject, task_id).await
        })
        .await
        .is_some()
    }

    async fn at_left_task<T>(
        &self,
        upstream: &str,
        owner: &UpstreamRuntimeOwner,
        caller: &CodeModeCaller,
        act: impl AsyncFnOnce(&UpstreamPool, &UpstreamConfig, Option<&str>) -> Result<T, String>,
    ) -> Option<T> {
        let look = async {
            let (enabled, config, _) = self.published_code_mode_upstream(upstream).await;
            let config = config.filter(|_| enabled).ok_or("not configured")?;
            let subject = oauth_subject(caller).filter(|_| config.oauth.is_some());
            self.ensure_upstream_call_ready(upstream, Some(owner), subject)
                .await
                .map_err(|error| error.to_string())?;
            let (_, _, pool) = self.published_code_mode_upstream(upstream).await;
            act(&*pool.ok_or("no upstream pool")?, &config, subject).await
        };
        let error = match tokio::time::timeout(LEFT_TASK_WAIT, look).await {
            Ok(Ok(done)) => return Some(done),
            Ok(Err(error)) => error,
            Err(_) => "no answer in time".to_owned(),
        };
        tracing::warn!(
            surface = "dispatch",
            service = "code_mode",
            action = "codemode.task.left",
            kind = "upstream_error",
            upstream,
            error = %error,
            "an upstream gave no answer about a task that a stopped run left"
        );
        None
    }
}
