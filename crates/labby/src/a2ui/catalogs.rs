//! The component catalogs that Labby knows: the two official ones, and each
//! `*.json` in `a2ui/catalogs/` in Labby's home.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use labby_gateway::upstream::pool::a2ui::A2UI_VERSION;
use serde_json::Value;

use super::check::CatalogSchemas;

/// Largest catalog file. The largest in use, with 201 components, has 536 KB.
const MAX_CATALOG_BYTES: u64 = 4 * 1024 * 1024;
const TOO_LARGE: &str = "is larger than 4 MiB";
/// The folder of catalog files, as a caller sees it: where Labby's home is on
/// its computer is not theirs to know.
pub(crate) const FOLDER: &str = "$LABBY_HOME/a2ui/catalogs";
/// Most catalog files that are read.
const MAX_CATALOG_FILES: usize = 32;

/// One catalog.
pub(crate) struct Catalog {
    pub(crate) id: String,
    /// The file it came from; none for an official one.
    pub(crate) file: Option<String>,
    pub(crate) document: Value,
    schemas: OnceLock<Result<CatalogSchemas, String>>,
}

impl Catalog {
    /// Read a catalog, or say why it is none.
    pub(super) fn parse(text: &str, file: Option<String>) -> Result<Self, String> {
        let document: Value =
            serde_json::from_str(text).map_err(|error| format!("is not JSON: {error}"))?;
        let id = document
            .get("catalogId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or("has no `catalogId`")?
            .to_owned();
        let version = document.get("protocolVersion").and_then(Value::as_str);
        if version != Some(A2UI_VERSION) {
            return Err(format!(
                "is for A2UI {}, and Labby speaks {A2UI_VERSION}",
                version.unwrap_or("0.9")
            ));
        }
        if !document.get("components").is_some_and(Value::is_object) {
            return Err("has no `components`".to_owned());
        }
        Ok(Self {
            id,
            file,
            document,
            schemas: OnceLock::new(),
        })
    }

    fn official(text: &str) -> Arc<Self> {
        Arc::new(Self::parse(text, None).expect("an official catalog is valid"))
    }

    /// The text under `key` of the catalog itself, such as its title.
    pub(crate) fn text(&self, key: &str) -> Option<&str> {
        self.document.get(key).and_then(Value::as_str)
    }

    /// The definition of a component or function (`section`) by its name.
    pub(crate) fn definition(&self, section: &str, name: &str) -> Option<&Value> {
        self.document.get(section)?.as_object()?.get(name)
    }

    /// The names under `section`, in the order of the file.
    pub(crate) fn names(&self, section: &str) -> impl Iterator<Item = &str> {
        self.document
            .get(section)
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|entries| entries.keys().map(String::as_str))
    }

    pub(super) fn schemas(&self) -> Result<&CatalogSchemas, String> {
        self.schemas
            .get_or_init(|| CatalogSchemas::new(&self.document))
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// A catalog file that Labby could not use.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Unusable {
    pub(crate) file: String,
    pub(crate) why: String,
}

/// Every catalog, official ones first, then by file name.
#[derive(Default)]
pub(crate) struct Catalogs {
    pub(crate) list: Vec<Arc<Catalog>>,
    pub(crate) unusable: Vec<Unusable>,
}

static OFFICIAL: LazyLock<[Arc<Catalog>; 2]> = LazyLock::new(|| {
    [
        Catalog::official(include_str!("v1_0/basic_catalog.json")),
        Catalog::official(include_str!("v1_0/mcp_catalog.json")),
    ]
});

/// What tells one state of the folder from the next.
type Seen = Vec<(PathBuf, u64, Option<SystemTime>)>;
type Kept = (PathBuf, Result<Seen, String>, Arc<Catalogs>);
static LAST: Mutex<Option<Kept>> = Mutex::new(None);

impl Catalogs {
    /// Where catalogs of other apps go.
    pub(crate) fn folder() -> PathBuf {
        crate::dispatch::helpers::lab_home().join("a2ui/catalogs")
    }

    /// The catalogs as they are on disk now.
    pub(crate) async fn load() -> Arc<Self> {
        let folder = Self::folder();
        tokio::task::spawn_blocking(move || Self::load_from(folder))
            .await
            .unwrap_or_default()
    }

    fn load_from(folder: PathBuf) -> Arc<Self> {
        let seen = look(&folder);
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((known, before, catalogs)) = last.as_ref()
            && *known == folder
            && *before == seen
        {
            return Arc::clone(catalogs);
        }
        let (catalogs, unread) = Self::read(&seen);
        let catalogs = Arc::new(catalogs);
        // A file that could not be read may be readable at the next look, without
        // another size or date.
        *last = (!unread).then(|| (folder, seen, Arc::clone(&catalogs)));
        catalogs
    }

    /// The catalogs in `seen`, and whether a file could not be read.
    fn read(seen: &Result<Seen, String>) -> (Self, bool) {
        let mut unread = seen.is_err();
        let mut catalogs = Self {
            list: OFFICIAL.to_vec(),
            unusable: Vec::new(),
        };
        let files = match seen {
            Ok(files) => files.as_slice(),
            Err(why) => {
                catalogs.unusable.push(Unusable {
                    file: FOLDER.to_owned(),
                    why: why.clone(),
                });
                &[]
            }
        };
        for (index, (path, bytes, _)) in files.iter().enumerate() {
            let file = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let read = if index >= MAX_CATALOG_FILES {
                Err(format!("is past the first {MAX_CATALOG_FILES} files"))
            } else if *bytes > MAX_CATALOG_BYTES {
                Err(TOO_LARGE.to_owned())
            } else {
                read_file(path)
                    .inspect_err(|_| unread = true)
                    .and_then(|text| Catalog::parse(&text, Some(file.clone())))
                    .and_then(|catalog| match catalogs.get(&catalog.id) {
                        Some(_) => Err(format!("repeats the catalog `{}`", catalog.id)),
                        None => catalog.schemas().map(drop).map(|()| catalog),
                    })
            };
            match read {
                Ok(catalog) => catalogs.list.push(Arc::new(catalog)),
                Err(why) => {
                    tracing::warn!(
                        subsystem = "a2ui",
                        file = %file,
                        error = %why,
                        "A2UI catalog file left out"
                    );
                    catalogs.unusable.push(Unusable { file, why });
                }
            }
        }
        (catalogs, unread)
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Arc<Catalog>> {
        self.list.iter().find(|catalog| catalog.id == id)
    }

    pub(crate) fn ids(&self) -> Vec<String> {
        self.list.iter().map(|catalog| catalog.id.clone()).collect()
    }
}

/// The text of a catalog file. Only a regular file is opened, and no more than
/// the limit is read: a pipe would never end, and a file can grow.
fn read_file(path: &Path) -> Result<String, String> {
    let unread = |error: std::io::Error| format!("could not be read: {error}");
    if !std::fs::metadata(path).map_err(unread)?.is_file() {
        return Err("could not be read: it is no regular file".to_owned());
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_CATALOG_BYTES + 1).read_to_string(&mut text))
        .map_err(unread)?;
    if text.len() as u64 > MAX_CATALOG_BYTES {
        return Err(TOO_LARGE.to_owned());
    }
    Ok(text)
}

/// The JSON files in `folder`, by name. A folder that is not there has none.
fn look(folder: &Path) -> Result<Seen, String> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("could not be read: {error}")),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("could not be read: {error}"))?
            .path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        // One that cannot be opened still gets its turn, so its error shows.
        let (bytes, changed) = std::fs::metadata(&path)
            .map_or((0, None), |found| (found.len(), found.modified().ok()));
        files.push((path, bytes, changed));
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
#[path = "catalogs_tests.rs"]
mod tests;
