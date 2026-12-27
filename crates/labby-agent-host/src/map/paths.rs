//! The folder that a path in an agent's message starts in. ACP has agents send
//! absolute paths, and AHP clients get addresses, which can hold no other.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::AcpMapper;
use crate::SessionId;
use crate::host::Dispatcher;

/// A changed file's path, if it needs the agent's folder to be found.
fn relative(entry: &Value) -> Option<&str> {
    let path = entry.get("path").filter(|_| entry["type"] == "diff")?;
    path.as_str().filter(|path| {
        !path.is_empty() && !path.starts_with("file:") && !Path::new(path).is_absolute()
    })
}

/// `path` as seen from `folder`, without `.` and `..`.
fn whole(folder: &Path, path: &str) -> PathBuf {
    let mut whole = PathBuf::new();
    for part in folder.join(path).components() {
        match part {
            Component::CurDir => {}
            // Above the root is the root.
            Component::ParentDir => drop(whole.pop()),
            part => whole.push(part),
        }
    }
    whole
}

impl AcpMapper {
    /// Make the paths of the changed files in an update or a question absolute:
    /// they start in the folder of the agent, or of the subagent, that sent it.
    pub(super) fn show_whole_paths(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &mut Value,
    ) {
        let holder = |params: &Value| {
            let has = |key: &&str| {
                let content = params.get(*key).and_then(|it| it.get("content"));
                let entries = content.and_then(Value::as_array);
                entries.is_some_and(|entries| entries.iter().any(|it| relative(it).is_some()))
            };
            ["update", "toolCall"].into_iter().find(has)
        };
        let Some(holder) = holder(params) else {
            return;
        };
        // Read without the mapper's lock, which a starting session takes while
        // it holds the host's.
        let Some(mut folder) = dispatcher.agent_runs_in(session) else {
            return;
        };
        let own = self.with(session, |live| {
            let child = live.child_of(params)?;
            live.children.folder(&child).map(str::to_owned)
        });
        if let Some(own) = own {
            folder.push(own);
        }
        let entries = params[holder]["content"].as_array_mut();
        for entry in entries.into_iter().flatten() {
            if let Some(path) = relative(entry) {
                entry["path"] = json!(whole(&folder, path).to_string_lossy());
            }
        }
    }
}
