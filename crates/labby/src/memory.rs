//! What Labby remembers for a person: short facts that they, or an agent that
//! works for them, chose to keep.
//!
//! Facts are found by their words and by their meaning, and a few that fit a
//! message can go into a chat. Each fact belongs to one person and nobody else
//! can read it; see [`store`]. Passwords, tokens and keys are refused; see
//! [`secrets`]. The model that finds facts by meaning runs in this process;
//! see [`model`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde::Serialize;

pub(crate) mod model;
pub(crate) mod recall;
pub(crate) mod secrets;
pub(crate) mod store;
pub(crate) mod tokens;
pub(crate) mod words;

pub(crate) use recall::{Limits, Recalled};
pub(crate) use store::{Fact, Page};

use model::{Model, Source};
use store::Store;

/// How many facts one person can keep.
pub(crate) const MAX_FACTS: u32 = 2000;
/// How long a fact can be, in characters.
pub(crate) const MAX_TEXT: usize = 1000;
/// How many facts a page lists.
pub(crate) const PAGE: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MemoryError {
    #[error("A fact has 1 to 1000 characters")]
    Length,
    #[error("That looks like a password, token or key, and memory never keeps those")]
    Secret,
    #[error("Memory is off; turn it on to save or search")]
    Off,
    #[error("Memory holds 2000 facts at most; forget some first")]
    Full,
    #[error("That fact was forgotten")]
    Gone,
    #[error("That fact changed since you read it; read it again")]
    Changed,
    #[error("That fact is kept already")]
    Duplicate,
    /// Says why without naming a path.
    #[error("Memory could not be opened: {0}")]
    Store(String),
}

impl From<rusqlite::Error> for MemoryError {
    fn from(error: rusqlite::Error) -> Self {
        // SQLite's own text can quote what was written.
        tracing::warn!(
            subsystem = "memory",
            code = ?error.sqlite_error_code(),
            "the memory database failed"
        );
        Self::Store(match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                "another program is using it".to_owned()
            }
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => {
                "its file is damaged".to_owned()
            }
            Some(rusqlite::ErrorCode::DiskFull) => "the disk is full".to_owned(),
            _ => "its database failed".to_owned(),
        })
    }
}

/// Whether memory is on for a person, and how full it is.
#[derive(Debug, Serialize)]
pub(crate) struct Settings {
    pub(crate) on: bool,
    pub(crate) facts: u32,
    pub(crate) max_facts: u32,
    /// Why facts are found by their words alone, when they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) problem: Option<String>,
}

/// The memory of everyone who uses this Labby.
#[derive(Clone)]
pub(crate) struct Memory {
    root: Arc<Path>,
    model: Arc<Model>,
    /// Owners whose vectors are being made.
    filling: Arc<Mutex<HashSet<String>>>,
}

static OPEN: LazyLock<Mutex<HashMap<PathBuf, Memory>>> = LazyLock::new(Mutex::default);

impl Memory {
    /// The memory in this Labby's folder. Every surface shares it, and with it
    /// one loaded model.
    pub(crate) fn of_installation() -> Result<Self, MemoryError> {
        let paths = crate::installation::InstallationPaths::resolve()
            .map_err(|_| MemoryError::Store("Labby's folder cannot be used".to_owned()))?;
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(open
            .entry(paths.root().to_owned())
            .or_insert_with(|| {
                // A unit test never reaches the web.
                let source = if cfg!(test) {
                    Source::Nowhere
                } else {
                    Source::from_env()
                };
                Self::new(paths.root(), Model::new(paths.root(), source))
            })
            .clone())
    }

    fn new(root: &Path, model: Model) -> Self {
        Self {
            root: Arc::from(root),
            model: Arc::new(model),
            filling: Arc::default(),
        }
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> Result<T, MemoryError> + Send + 'static,
    ) -> Result<T, MemoryError> {
        let root = Arc::clone(&self.root);
        tokio::task::spawn_blocking(move || work(&root))
            .await
            .map_err(|_| MemoryError::Store("its work stopped early".to_owned()))?
    }

    /// Keep one fact as it was said. Says whether it is new.
    pub(crate) async fn save(
        &self,
        owner: &str,
        text: String,
    ) -> Result<(Fact, bool), MemoryError> {
        self.save_all(owner, vec![(text, None)])
            .await?
            .pop()
            .unwrap_or(Err(MemoryError::Length))
    }

    /// Keep many facts, each with the time it was first kept.
    pub(crate) async fn save_all(
        &self,
        owner: &str,
        facts: Vec<(String, Option<jiff::Timestamp>)>,
    ) -> Result<Vec<Result<(Fact, bool), MemoryError>>, MemoryError> {
        let of = owner.to_owned();
        let kept = self
            .run(move |root| {
                let facts: Vec<(&str, Option<String>)> = facts
                    .iter()
                    .map(|(text, at)| (text.as_str(), at.map(store::written)))
                    .collect();
                // A refused fact makes no file.
                if Store::open(root, &of)?.is_none()
                    && facts.iter().all(|(text, _)| store::checked(text).is_err())
                {
                    return Ok(facts
                        .iter()
                        .map(|(text, _)| {
                            Err(store::checked(text).err().unwrap_or(MemoryError::Length))
                        })
                        .collect());
                }
                Store::open_or_create(root, &of)?.save(&facts)
            })
            .await?;
        if kept.iter().any(|one| matches!(one, Ok((_, true)))) {
            self.fill(owner);
        }
        Ok(kept)
    }

    pub(crate) async fn list(&self, owner: &str, before: Option<i64>) -> Result<Page, MemoryError> {
        let owner = owner.to_owned();
        self.run(move |root| {
            Store::open(root, &owner)?.map_or_else(
                || {
                    Ok(Page {
                        facts: Vec::new(),
                        next_before: None,
                    })
                },
                |store| store.list(before),
            )
        })
        .await
    }

    pub(crate) async fn edit(
        &self,
        owner: &str,
        id: i64,
        previous: String,
        text: String,
    ) -> Result<Fact, MemoryError> {
        let of = owner.to_owned();
        let fact = self
            .run(move |root| {
                let Some(mut store) = Store::open(root, &of)? else {
                    return Err(MemoryError::Gone);
                };
                if !store.is_on()? {
                    return Err(MemoryError::Off);
                }
                store.edit(id, &previous, &text)
            })
            .await?;
        self.fill(owner);
        Ok(fact)
    }

    /// Works while memory is off, so that a person can always clear it.
    pub(crate) async fn forget(
        &self,
        owner: &str,
        id: i64,
        previous: String,
    ) -> Result<bool, MemoryError> {
        let owner = owner.to_owned();
        self.run(move |root| {
            Store::open(root, &owner)?.map_or(Ok(false), |mut store| store.forget(id, &previous))
        })
        .await
    }

    pub(crate) async fn search(
        &self,
        owner: &str,
        query: String,
        limit: usize,
    ) -> Result<Vec<Fact>, MemoryError> {
        let (of, memory) = (owner.to_owned(), self.clone());
        self.run(move |root| {
            let Some(store) = Store::open(root, &of)? else {
                return Ok(Vec::new());
            };
            if !store.is_on()? {
                return Err(MemoryError::Off);
            }
            let model = memory.model_for(&store, &of)?;
            recall::search(&store, model.as_deref(), &query, limit)
        })
        .await
    }

    /// The few facts that fit a message, to go into a chat.
    pub(crate) async fn recall(
        &self,
        owner: &str,
        message: String,
        about: Option<String>,
        limits: Limits,
    ) -> Result<Recalled, MemoryError> {
        let (of, memory) = (owner.to_owned(), self.clone());
        self.run(move |root| {
            let Some(store) = Store::open(root, &of)? else {
                return Ok(Recalled {
                    on: true,
                    ..Recalled::default()
                });
            };
            if !store.is_on()? {
                return Ok(Recalled::default());
            }
            let model = memory.model_for(&store, &of)?;
            let facts =
                recall::recall(&store, model.as_deref(), &message, about.as_deref(), limits)?;
            Ok(Recalled {
                on: true,
                text: recall::quote(&facts),
                facts,
            })
        })
        .await
    }

    pub(crate) async fn settings(
        &self,
        owner: &str,
        turn: Option<bool>,
    ) -> Result<Settings, MemoryError> {
        let owner = owner.to_owned();
        let problem = self.model.problem();
        self.run(move |root| {
            let store = match turn {
                Some(on) => {
                    let store = Store::open_or_create(root, &owner)?;
                    store.turn(on)?;
                    Some(store)
                }
                None => Store::open(root, &owner)?,
            };
            let (on, facts) = match store {
                Some(store) => (store.is_on()?, store.count()?),
                None => (true, 0),
            };
            Ok(Settings {
                on,
                facts,
                max_facts: MAX_FACTS,
                problem: problem.filter(|_| on),
            })
        })
        .await
    }

    /// The model once it is loaded, for an owner who has facts. Without facts
    /// nothing is fetched.
    fn model_for(
        &self,
        store: &Store,
        owner: &str,
    ) -> Result<Option<Arc<dyn model::Embed>>, MemoryError> {
        if store.count()? == 0 {
            return Ok(None);
        }
        self.fill(owner);
        Ok(self.model.get())
    }

    /// Make the vectors that are missing, in the background and one by one,
    /// once the model is there. A fact without one is found by its words.
    fn fill(&self, owner: &str) {
        let first = self.filling().insert(owner.to_owned());
        if !first {
            return;
        }
        let (memory, owner) = (self.clone(), owner.to_owned());
        tokio::spawn(async move {
            let filled = match memory.model.loaded().await {
                Some(model) => {
                    let of = owner.clone();
                    memory
                        .run(move |root| fill_vectors(root, &of, model.as_ref()))
                        .await
                }
                None => Ok(()),
            };
            memory.filling().remove(&owner);
            if let Err(error) = filled {
                tracing::warn!(
                    subsystem = "memory",
                    %error,
                    "facts could not be made ready to find by meaning"
                );
            }
        });
    }

    fn filling(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.filling.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn fill_vectors(root: &Path, owner: &str, model: &dyn model::Embed) -> Result<(), MemoryError> {
    let Some(store) = Store::open(root, owner)? else {
        return Ok(());
    };
    let mut after = 0;
    loop {
        let facts = store.without_vector(model::MAKER, after)?;
        let Some(last) = facts.last() else {
            return Ok(());
        };
        after = last.id;
        for fact in &facts {
            match model.embed(&fact.text) {
                Ok(vector) => store.keep_vector(fact, model::MAKER, &vector)?,
                Err(error) => tracing::warn!(
                    subsystem = "memory",
                    fact = fact.id,
                    error,
                    "the memory model failed on a fact; its words still find it"
                ),
            }
        }
    }
}

#[cfg(test)]
#[path = "memory/memory_tests.rs"]
mod tests;
