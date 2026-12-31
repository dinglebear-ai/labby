//! What the host does beside its requests and its agents: showing what chats
//! do, and looking at the folders of sessions for the list of them.

use std::time::Duration;

use super::*;
use crate::host::Chore;
use crate::host::project::project_of;
use crate::host::state::ACTIVITY_PACE;

/// Do this work until the host is gone. Only the first call has any.
pub(super) fn start<S, P, A, M>(inner: &Arc<Inner<S, P, A, M>>)
where
    S: SessionStore + 'static,
    P: ProviderRuntime + 'static,
    A: AccountResolver + 'static,
    M: Mapper<P>,
{
    let Some(mut chores) = inner.dispatcher.lock().take_chores() else {
        return;
    };
    let weak = Arc::downgrade(inner);
    tokio::spawn(async move {
        while let Some(chore) = chores.recv().await {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let dispatcher = inner.dispatcher.clone();
            match chore {
                Chore::Activity(chat) => {
                    tokio::spawn(async move {
                        tokio::time::sleep(ACTIVITY_PACE).await;
                        dispatcher.lock().activity_due(&chat);
                    });
                }
                Chore::Projects(owner, folders) => {
                    let private = inner.private.get().cloned();
                    // A disk that hangs holds up nothing else.
                    drop(tokio::task::spawn_blocking(move || {
                        for folder in folders {
                            find_project(&dispatcher, &owner, &folder, private.as_deref());
                        }
                    }));
                }
                #[cfg(unix)]
                Chore::Count(owner, folder) => {
                    let files = crate::host::resources::Files {
                        dispatcher,
                        workspaces: inner.workspaces.get().cloned(),
                        private: inner.private.get().cloned(),
                        writes: Arc::default(),
                        lists: Arc::clone(&inner.file_lists),
                    };
                    tokio::spawn(async move { count(&files, &owner, &folder).await });
                }
                #[cfg(not(unix))]
                Chore::Count(..) => {}
            }
        }
    });
}

fn find_project(dispatcher: &Dispatcher, owner: &OwnerId, folder: &str, private: Option<&Path>) {
    if let Some(path) = dispatchable::uri_path(folder) {
        let project = project_of(&path, private);
        dispatcher.lock().project_found(owner, folder, project);
    }
}

/// Count what is changed in one folder, and again while turns end there.
#[cfg(unix)]
async fn count(files: &crate::host::resources::Files, owner: &OwnerId, folder: &str) {
    use crate::host::resources::changesets;

    loop {
        let mut took = Duration::ZERO;
        let source = files.dispatcher.lock().source_of_folder(owner, folder);
        if let Some(source) = source {
            let changes;
            (changes, took) = changesets::count(files, &source).await;
            let mut core = files.dispatcher.lock();
            core.changes_counted(owner, folder, changes);
        }
        // The turn can have made it a repository.
        let (dispatcher, private) = (files.dispatcher.clone(), files.private.clone());
        let (of, named) = (owner.clone(), folder.to_owned());
        let project = tokio::task::spawn_blocking(move || {
            find_project(&dispatcher, &of, &named, private.as_deref());
        });
        drop(project.await);
        tokio::time::sleep(changesets::pause(took)).await;
        if !files.dispatcher.lock().count_again(owner, folder) {
            return;
        }
    }
}

/// How many folders are tried as [`default_directory`].
const RECENT: usize = 8;

/// The folder a client's browser of files can start in: that of the owner's
/// last used session whose folder is still there. The home folder is none, and
/// neither is any other that no session has: `resourceList` refuses those, and
/// a session started in a folder around Labby's own could change what Labby
/// runs, so a client must not be led to one.
///
/// An owner's look waits for the one before. When a disk hangs, that stays the
/// only thread it holds up, however often they connect.
pub(super) async fn default_directory<S, P, A, M>(
    inner: &Inner<S, P, A, M>,
    owner: &OwnerId,
) -> Option<String> {
    let recent = inner.dispatcher.lock().recent_folders(owner, RECENT);
    let private = inner.private.get().cloned();
    let turn = inner.start_look(owner);
    let look = move || {
        let private = private.map(|own| std::fs::canonicalize(&own).unwrap_or(own));
        recent.into_iter().find(|folder| {
            let real = dispatchable::uri_path(folder).and_then(|at| std::fs::canonicalize(at).ok());
            real.is_some_and(|real| {
                let apart = |own: &PathBuf| !own.starts_with(&real) && !real.starts_with(own);
                real.is_dir() && private.as_ref().is_none_or(apart)
            })
        })
    };
    let find = async {
        let turn = turn.lock_owned().await;
        let look = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            look()
        });
        look.await.ok().flatten()
    };
    // It is only a suggestion, and a disk can hang.
    let found = tokio::time::timeout(Duration::from_secs(1), find).await;
    found.ok().flatten()
}
