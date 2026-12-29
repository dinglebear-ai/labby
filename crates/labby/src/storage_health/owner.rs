//! Installation-owned lifetime of the storage watch (including held startup).
use super::*;
use crate::update_drain::owned_worker::OwnedBackgroundWorker;

pub(crate) struct StorageWatchOwner(OwnedBackgroundWorker);

impl StorageWatchOwner {
    pub(crate) fn new() -> Self {
        Self(OwnedBackgroundWorker::new())
    }

    pub(crate) fn launcher(
        &self,
        directories: Vec<PathBuf>,
        health: Arc<SubsystemHealth>,
        source: Option<Arc<dyn RuntimeDrainSource>>,
    ) -> impl FnOnce() + Send + 'static {
        self.0
            .launcher_with(move |cancel| watch_owned(directories, health, cancel, source))
    }

    pub(crate) async fn shutdown(&self, timeout: Duration) -> bool {
        self.0.shutdown(timeout).await
    }
}
