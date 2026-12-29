//! Operator-provided skills loaded from `$LABBY_HOME/skills`.
//!
//! Embedded first-party skills ship with the binary; these are dropped in by an
//! operator. Both are served under the reserved `labby` origin, so from a
//! client's perspective there is one first-party namespace.
//!
//! # Snapshot per generation, not per request
//!
//! The tree is read once and its digests computed from the bytes read in that
//! same pass. A skill's manifest is what a user's approval binds to, so the
//! digest and the content a client later fetches must come from one read —
//! re-reading per request would let a file change between publishing a digest
//! and serving the file it describes, which is exactly the mismatch a
//! conforming client is required to refuse.
//!
//! A refresh builds another complete snapshot and atomically publishes it. A
//! request never rereads these paths after capturing its generation.
//!
//! # What is refused
//!
//! Symlinks anywhere in a skill (a link could point outside the root and be
//! served as first-party content), traversal in any relative path, files over
//! the per-file cap, skills over the manifest cap, and any skill whose
//! directory name does not match its frontmatter `name`. A rejected skill is
//! skipped with a logged reason; it never degrades the rest of the tree.
//!
//! The shared limits are spent in root order. A git skill source that breaks
//! one is refused whole and gives its room back, so a source never costs the
//! operator directory, or a source listed before it, anything. The extra
//! folders of a source are the exception: each is left out by itself. The
//! operator directory itself loads completely or not at all.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use labby_runtime::skills::wire::{SkillEntry, SkillResource};
use labby_runtime::skills::{
    SKILL_MD_FILE, first_party_skill_uri, limits, parse_skill_md_frontmatter,
};

use super::admission::{AdmissionLimits, AdmissionTotals};

/// Largest single operator-provided file that will be served.
const MAX_LOCAL_SKILL_FILE_BYTES: u64 = limits::MAX_SKILL_RESOURCE_BYTES as u64;

/// One operator-provided skill, read and digested in a single pass.
#[derive(Debug, Clone)]
pub(crate) struct LocalSkill {
    pub(crate) entry: SkillEntry,
    /// Exact bytes by URI. Only `SKILL.md` has to be text; a skill may carry
    /// fonts, pictures and other binary files.
    pub(crate) files: std::sync::Arc<BTreeMap<String, Vec<u8>>>,
    /// Found only through Code Mode; no client lists it.
    pub(crate) unlisted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalSkillRejection {
    pub(crate) skill: String,
    pub(crate) reason: String,
    /// The git skill source whose root held the rejected entry; `None` for the
    /// operator directory and for rejections not tied to one root.
    pub(crate) source: Option<String>,
    /// The folder of that source, when the rejection is about one folder.
    pub(crate) folder: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct LocalSkillLoad {
    pub(crate) skills: BTreeMap<String, LocalSkill>,
    pub(crate) rejections: Vec<LocalSkillRejection>,
    pub(crate) counters: LocalLoadCounters,
    /// The part of a git skill source each skill came from; operator skills
    /// are absent.
    pub(crate) skill_units: BTreeMap<String, SourceUnit>,
    /// Parts of git skill sources that broke a limit, none of whose skills are
    /// loaded.
    pub(crate) refused: BTreeMap<SourceUnit, LocalLoadLimit>,
}

/// What is admitted or refused as one piece of a git skill source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SourceUnit {
    pub(crate) source: String,
    /// One extra folder; `None` for the source's main folders, without which
    /// its extra folders are not served either.
    pub(crate) folder: Option<String>,
    /// The skills of that folder that the source does not expose.
    pub(crate) unlisted: bool,
}

impl SourceUnit {
    /// The main folders of `source`.
    pub(crate) fn main(source: &str) -> Self {
        Self {
            source: source.to_string(),
            folder: None,
            unlisted: false,
        }
    }

    /// Whether refusing this part leaves `root` out.
    pub(crate) fn covers(&self, root: &SkillRoot) -> bool {
        root.unit().is_some_and(|unit| {
            self.source == unit.source && (self.folder.is_none() || *self == unit)
        })
    }
}

/// The rejection key of a git skill source, or of one of its folders, as a
/// whole. Not a skill name.
pub(crate) fn source_rejection_key(source: &str) -> String {
    format!("<source:{source}>")
}

impl LocalSkillLoad {
    /// Record that a part of a git skill source was refused for breaking
    /// `limit`. Publication logs it, so a scan that is not published stays quiet.
    pub(crate) fn refuse(&mut self, unit: SourceUnit, limit: LocalLoadLimit) {
        let what = match (&unit.folder, unit.unlisted) {
            (_, true) => "folder's unlisted",
            (Some(_), false) => "folder's",
            (None, false) => "source's",
        };
        let reason = format!(
            "none of this {what} skills are served: together with the skills admitted before it, it breaks the {} limit ({} allowed, at least {} needed)",
            limit.kind, limit.limit, limit.actual
        );
        self.rejections.push(LocalSkillRejection {
            skill: source_rejection_key(&unit.source),
            reason,
            source: Some(unit.source.clone()),
            folder: unit.folder.clone(),
        });
        self.refused.insert(unit, limit);
    }

    /// Whether `name` was loaded from an earlier folder of `source`.
    fn is_from(&self, name: &str, source: Option<&str>) -> bool {
        source.is_some()
            && self
                .skill_units
                .get(name)
                .is_some_and(|unit| Some(unit.source.as_str()) == source)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LocalLoadCounters {
    pub(crate) directories_scanned: usize,
    pub(crate) files_scanned: usize,
    pub(crate) files_read: usize,
    pub(crate) bytes_read: usize,
    pub(crate) scan_nanos: u64,
    pub(crate) read_nanos: u64,
    pub(crate) hash_nanos: u64,
    pub(crate) validate_nanos: u64,
    pub(crate) index_nanos: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LocalLoadLimits {
    pub(crate) active_skills: usize,
    pub(crate) aggregate_bytes: usize,
    pub(crate) per_skill_bytes: usize,
    pub(crate) total_resources: usize,
    pub(crate) live_candidate_bytes: usize,
    pub(crate) bundled_skills: usize,
    pub(crate) bundled_bytes: usize,
    pub(crate) bundled_resources: usize,
}

impl LocalLoadLimits {
    fn admission_limits(self) -> AdmissionLimits {
        AdmissionLimits {
            active_skills: self.active_skills,
            aggregate_bytes: self.aggregate_bytes,
            per_skill_bytes: self.per_skill_bytes,
            total_resources: self.total_resources,
            live_candidate_bytes: self.live_candidate_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalLoadLimit {
    pub(crate) kind: &'static str,
    pub(crate) limit: usize,
    pub(crate) actual: usize,
    pub(crate) counters: LocalLoadCounters,
}

/// Collect every readable file under `dir`, relative to it.
///
/// Refuses symlinks at any depth rather than resolving them: a link inside an
/// operator's skill directory could point anywhere on the host, and the content
/// would then be served as Labby's own first-party skill.
fn collect_files(
    dir: &Path,
    root: &Path,
    out: &mut Vec<(String, PathBuf, std::fs::Metadata)>,
    counters: &mut LocalLoadCounters,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
        let path = entry.path();
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("{} is a symlink", path.display()));
        }
        if metadata.is_dir() {
            collect_files(&path, root, out, counters)?;
            continue;
        }
        if !metadata.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        counters.files_scanned += 1;
        if metadata.len() > MAX_LOCAL_SKILL_FILE_BYTES {
            return Err(format!(
                "{} exceeds {MAX_LOCAL_SKILL_FILE_BYTES} bytes",
                path.display()
            ));
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("{} escaped the skill root", path.display()))?;
        let Some(relative) = relative.to_str() else {
            return Err(format!("{} is not valid UTF-8", path.display()));
        };
        // Reject traversal in the relative path before it becomes a URI segment.
        labby_runtime::path_safety::reject_path_traversal(relative)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        out.push((relative.replace('\\', "/"), path, metadata));
    }
    Ok(())
}

fn open_local_skill_file(
    _root: &Path,
    path: &Path,
    _expected: &std::fs::Metadata,
) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        let relative = path.strip_prefix(_root).map_err(std::io::Error::other)?;
        let file = labby_runtime::path_safety::open_beneath_no_follow(_root, relative)?;
        let actual = file.metadata()?;
        if !actual.is_file() || actual.dev() != _expected.dev() || actual.ino() != _expected.ino() {
            return Err(std::io::Error::other("skill file changed before read"));
        }
        return Ok(file);
    }

    #[cfg(windows)]
    {
        let _ancestors = labby_winjob::fs::AncestorGuard::for_file(path)?;
        let file = labby_winjob::fs::open_read(path, false)?;
        let actual = file.metadata()?;
        if !actual.is_file() || actual.file_type().is_symlink() {
            return Err(std::io::Error::other("skill file changed before read"));
        }
        return Ok(file);
    }

    #[cfg(not(any(unix, windows)))]
    {
        let file = std::fs::File::open(path)?;
        let actual = file.metadata()?;
        if !actual.is_file() {
            return Err(std::io::Error::other("skill file changed before read"));
        }
        Ok(file)
    }
}

/// A command has no skill directory. Supply missing skill metadata while
/// keeping its instructions and argument placeholders verbatim.
pub(super) fn command_skill(name: &str, text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    if let Ok(fields) = parse_skill_md_frontmatter(text) {
        let mut header = String::new();
        if !fields.contains_key("name") {
            header.push_str(&format!("name: {name}\n"));
        }
        if !fields.contains_key("description") {
            header.push_str(&format!("description: Run the {name} command\n"));
        }
        return format!(
            "---\n{header}{}",
            text.split_once('\n').map_or("", |(_, rest)| rest)
        );
    }
    format!("---\nname: {name}\ndescription: Run the {name} command\n---\n{text}")
}

/// Read one skill directory or Markdown command into an entry.
fn load_skill(
    name: &str,
    dir: &Path,
    command: Option<std::fs::Metadata>,
    counters: &mut LocalLoadCounters,
    admission: Option<(LocalLoadLimits, usize, usize, usize)>,
    after_stat: &impl Fn(&Path),
) -> Result<LocalSkill, SkillLoadError> {
    let mut found = Vec::new();
    let scan_started = Instant::now();
    let is_command = command.is_some();
    if let Some(meta) = command {
        found.push((SKILL_MD_FILE.to_owned(), dir.to_owned(), meta));
    } else {
        collect_files(dir, dir, &mut found, counters).map_err(SkillLoadError::Invalid)?;
    }
    counters.scan_nanos = counters
        .scan_nanos
        .saturating_add(scan_started.elapsed().as_nanos() as u64);
    if found.len() > limits::MAX_RESOURCES_PER_SKILL {
        return Err(SkillLoadError::Invalid(format!(
            "holds {} files, over the {} cap",
            found.len(),
            limits::MAX_RESOURCES_PER_SKILL
        )));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let skill_bytes = found
        .iter()
        .map(|(_, _, meta)| meta.len() as usize)
        .sum::<usize>();
    let resource_count = found.len();
    if let Some((limits, local_skills, local_bytes, local_resources)) = admission {
        if let Some(violation) = limits.admission_limits().first_violation(AdmissionTotals {
            skills: limits.bundled_skills + local_skills + 1,
            bytes: limits.bundled_bytes + local_bytes + skill_bytes,
            max_skill_bytes: skill_bytes,
            resources: limits.bundled_resources + local_resources + resource_count,
        }) {
            return Err(SkillLoadError::Limit(LocalLoadLimit {
                kind: violation.kind,
                limit: violation.limit,
                actual: violation.actual,
                counters: *counters,
            }));
        }
    }
    after_stat(dir);

    let skill_md_uri = first_party_skill_uri(name, SKILL_MD_FILE);
    let mut resources = Vec::with_capacity(found.len());
    let mut files = BTreeMap::new();
    let mut skill_md = None;
    let mut retained_bytes = 0usize;

    let root = dir
        .parent()
        .ok_or_else(|| SkillLoadError::Invalid("missing skill root".into()))?;
    for (relative, path, initial_metadata) in found {
        let allowed = admission.map_or(
            MAX_LOCAL_SKILL_FILE_BYTES as usize,
            |(limits, _, local_bytes, _)| {
                let aggregate_remaining = limits
                    .aggregate_bytes
                    .saturating_sub(limits.bundled_bytes + local_bytes + retained_bytes);
                let live_remaining = limits
                    .live_candidate_bytes
                    .saturating_sub(limits.bundled_bytes + local_bytes + retained_bytes);
                let skill_remaining = limits.per_skill_bytes.saturating_sub(retained_bytes);
                (MAX_LOCAL_SKILL_FILE_BYTES as usize)
                    .min(aggregate_remaining)
                    .min(live_remaining)
                    .min(skill_remaining)
            },
        );
        let mut bytes = Vec::with_capacity(allowed.min(64 * 1024));
        let read_started = Instant::now();
        open_local_skill_file(root, &path, &initial_metadata)
            .and_then(|file| {
                file.take(allowed.saturating_add(1) as u64)
                    .read_to_end(&mut bytes)
            })
            .map_err(|error| SkillLoadError::Invalid(format!("{}: {error}", path.display())))?;
        counters.files_read += 1;
        counters.bytes_read += bytes.len();
        counters.read_nanos = counters
            .read_nanos
            .saturating_add(read_started.elapsed().as_nanos() as u64);
        if is_command && bytes.len() <= allowed {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| SkillLoadError::Invalid("command is not valid UTF-8".into()))?;
            bytes = command_skill(name, text).into_bytes();
        }
        if bytes.len() > allowed {
            let Some((limits, _, local_bytes, _)) = admission else {
                return Err(SkillLoadError::Invalid(format!(
                    "{} grew past the {MAX_LOCAL_SKILL_FILE_BYTES}-byte file cap during read",
                    path.display()
                )));
            };
            let aggregate_limit = limits
                .aggregate_bytes
                .saturating_sub(limits.bundled_bytes + local_bytes);
            let live_limit = limits
                .live_candidate_bytes
                .saturating_sub(limits.bundled_bytes + local_bytes);
            let (kind, limit) = if limits.per_skill_bytes <= aggregate_limit.min(live_limit) {
                ("per_skill_bytes", limits.per_skill_bytes)
            } else if aggregate_limit <= live_limit {
                ("aggregate_bytes", limits.aggregate_bytes)
            } else {
                ("live_candidate_bytes", limits.live_candidate_bytes)
            };
            return Err(SkillLoadError::Limit(LocalLoadLimit {
                kind,
                limit,
                actual: limit.saturating_add(1),
                counters: *counters,
            }));
        }
        retained_bytes += bytes.len();
        let uri = first_party_skill_uri(name, &relative);
        // Digest computed from the same bytes that will be served.
        let hash_started = Instant::now();
        let resource = SkillResource::from_bytes(uri.clone(), &bytes);
        counters.hash_nanos = counters
            .hash_nanos
            .saturating_add(hash_started.elapsed().as_nanos() as u64);
        resources.push(resource);
        if relative == SKILL_MD_FILE {
            let text = String::from_utf8(bytes.clone()).map_err(|_| {
                SkillLoadError::Invalid(format!("{} is not valid UTF-8", path.display()))
            })?;
            skill_md = Some(text);
        }
        files.insert(uri, bytes);
    }

    let Some(skill_md) = skill_md else {
        return Err(SkillLoadError::Invalid("has no SKILL.md".to_string()));
    };
    let validate_started = Instant::now();
    let frontmatter = parse_skill_md_frontmatter(&skill_md)
        .map_err(|error| SkillLoadError::Invalid(format!("frontmatter: {error}")))?;

    let entry = SkillEntry {
        uri: skill_md_uri,
        frontmatter,
        resources: Some(resources),
        meta: None,
    };
    // Hold operator skills to exactly the bar an upstream's must clear, which
    // includes the directory-name-equals-frontmatter-name rule.
    labby_runtime::skills::validate_skill_entry(&entry)
        .map_err(|reason| SkillLoadError::Invalid(reason.as_str().to_string()))?;
    counters.validate_nanos = counters
        .validate_nanos
        .saturating_add(validate_started.elapsed().as_nanos() as u64);

    Ok(LocalSkill {
        entry,
        files: files.into(),
        unlisted: false,
    })
}

#[derive(Debug)]
enum SkillLoadError {
    Invalid(String),
    Limit(LocalLoadLimit),
}

#[cfg(test)]
pub(crate) fn load_local_skills_bounded(
    root: &Path,
    limits: Option<LocalLoadLimits>,
) -> Result<LocalSkillLoad, LocalLoadLimit> {
    load_local_skills_bounded_with_hook(root, limits, &|_| {})
}

/// One directory scanned for skills, in precedence order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillRoot {
    pub(crate) path: PathBuf,
    /// `None` for the operator directory `$LABBY_HOME/skills`; otherwise the
    /// name of the git skill source whose checkout this is.
    pub(crate) source: Option<String>,
    /// The folder of the checkout this is, `.` for its top level.
    pub(crate) folder: String,
    /// Direct Markdown files in a plugin's commands folder.
    pub(super) commands: bool,
    /// Load only these skill folders, when set.
    pub(crate) only: Option<BTreeSet<String>>,
    /// A folder found besides the source's main ones: left out by itself when
    /// it breaks a limit, instead of refusing the source.
    pub(crate) extra: bool,
    /// What the source does not expose: loaded for Code Mode, after every listed
    /// skill, and listed by no client.
    pub(crate) unlisted: bool,
}

impl SkillRoot {
    pub(crate) fn operator(path: PathBuf) -> Self {
        Self {
            path,
            source: None,
            folder: ".".to_string(),
            commands: false,
            only: None,
            extra: false,
            unlisted: false,
        }
    }

    /// `folder` of the checkout of a git skill source, at `path`.
    pub(crate) fn checkout(path: PathBuf, source: &str, folder: &str) -> Self {
        Self {
            path,
            source: Some(source.to_string()),
            folder: folder.to_string(),
            commands: false,
            only: None,
            extra: false,
            unlisted: false,
        }
    }

    pub(super) fn entry_name<'a>(
        &self,
        path: &'a Path,
        meta: &std::fs::Metadata,
    ) -> Option<&'a str> {
        let name = path.file_name()?.to_str()?;
        if self.commands {
            let name = name.strip_suffix(".md")?;
            return (meta.is_file() && labby_runtime::skills::is_valid_skill_name(name))
                .then_some(name);
        }
        (meta.is_dir() && (self.source.is_none() || is_checkout_skill(name, path))).then_some(name)
    }

    #[cfg(feature = "skills")]
    pub(super) fn skill_path(&self, name: &str) -> PathBuf {
        if self.commands {
            self.path.join(format!("{name}.md"))
        } else {
            self.path.join(name)
        }
    }

    /// Whether the skill folder `name` directly under this root is offered.
    pub(crate) fn offers(&self, name: &str) -> bool {
        self.only.as_ref().is_none_or(|only| only.contains(name))
    }

    /// The part of its source this root belongs to; `None` for the operator
    /// directory.
    pub(crate) fn unit(&self) -> Option<SourceUnit> {
        self.source.as_ref().map(|source| SourceUnit {
            source: source.clone(),
            folder: (self.extra || self.unlisted).then(|| self.folder.clone()),
            unlisted: self.unlisted,
        })
    }
}

/// Load skills from several roots. Earlier roots win a name collision: the
/// operator directory comes first, then git sources in configured order. A
/// name that two folders of one source share is expected, because repositories
/// ship one skill for several tools; the copy left out is not a rejection.
///
/// Git checkouts are scanned more quietly than the operator directory: a
/// repository holds more than skills, so hidden directories and directories
/// without a `SKILL.md` are skipped without a rejection.
///
/// A git source whose main folders break a limit is refused whole, and an extra
/// folder that breaks one is refused by itself. Both are reported in `refused`;
/// `Err` means the operator directory itself broke one.
pub(crate) fn load_skill_roots_bounded(
    roots: &[SkillRoot],
    limits: Option<LocalLoadLimits>,
) -> Result<LocalSkillLoad, LocalLoadLimit> {
    load_skill_roots_with_hook(roots, limits, &|_| {})
}

#[cfg(test)]
fn load_local_skills_bounded_with_hook(
    root: &Path,
    limits: Option<LocalLoadLimits>,
    after_stat: &impl Fn(&Path),
) -> Result<LocalSkillLoad, LocalLoadLimit> {
    load_skill_roots_with_hook(
        &[SkillRoot::operator(root.to_path_buf())],
        limits,
        after_stat,
    )
}

/// Whether the folder `name` at `dir` in a git checkout is a skill: not hidden,
/// and holding a real `SKILL.md`. The caller checks that `dir` is a real folder.
pub(super) fn is_checkout_skill(name: &str, dir: &Path) -> bool {
    !name.starts_with('.')
        && std::fs::symlink_metadata(dir.join(SKILL_MD_FILE)).is_ok_and(|meta| meta.is_file())
}

fn load_skill_roots_with_hook(
    roots: &[SkillRoot],
    limits: Option<LocalLoadLimits>,
    after_stat: &impl Fn(&Path),
) -> Result<LocalSkillLoad, LocalLoadLimit> {
    let mut loaded = LocalSkillLoad::default();
    let mut local_bytes = 0;
    let mut local_resources = 0;
    // The unit being loaded, with the totals from before its first root.
    let mut current = None;
    let mut bytes_before = 0;
    let mut resources_before = 0;
    let mut rejections_before = 0;
    'roots: for skill_root in roots {
        let root = skill_root.path.as_path();
        let source = skill_root.source.as_deref();
        let folder = || source.map(|_| skill_root.folder.clone());
        let unit = skill_root.unit();
        if loaded
            .refused
            .keys()
            .any(|refused| refused.covers(skill_root))
        {
            continue;
        }
        if unit != current {
            current = unit.clone();
            bytes_before = local_bytes;
            resources_before = local_resources;
            rejections_before = loaded.rejections.len();
        }
        let before = loaded.skills.len();
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let reason = format!("cannot scan operator skill root: {error}");
                tracing::warn!(
                    root = %root.display(),
                    reason = %reason,
                    "operator skill root is unavailable"
                );
                loaded.rejections.push(LocalSkillRejection {
                    skill: source.map_or_else(|| "<root>".to_string(), source_rejection_key),
                    reason,
                    source: source.map(str::to_string),
                    folder: folder(),
                });
                continue;
            }
        };

        let mut paths = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => paths.push(entry.path()),
                Err(error) => loaded.rejections.push(LocalSkillRejection {
                    skill: "<directory-entry>".to_string(),
                    reason: format!("cannot inspect operator skill entry: {error}"),
                    source: source.map(str::to_string),
                    folder: folder(),
                }),
            }
        }
        paths.sort();
        for path in paths {
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    loaded.rejections.push(LocalSkillRejection {
                        skill: path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("<invalid-name>")
                            .to_string(),
                        reason: format!("cannot inspect operator skill path: {error}"),
                        source: source.map(str::to_string),
                        folder: folder(),
                    });
                    continue;
                }
            };
            let Some(name) = skill_root.entry_name(&path, &metadata) else {
                continue;
            };
            if !skill_root.offers(name) {
                continue;
            }
            if loaded.is_from(name, source) {
                tracing::debug!(
                    skill = %name,
                    source = source.unwrap_or("operator"),
                    folder = %skill_root.folder,
                    "keeping the copy from an earlier folder of the same source"
                );
                continue;
            }
            if skill_root.unlisted && loaded.skills.contains_key(name) {
                // Nobody asked for this one, so it gives way without a word.
                continue;
            }
            if loaded.skills.contains_key(name) {
                let reason = format!(
                    "a skill named {name} is already provided by an earlier skill root; keeping that one"
                );
                tracing::warn!(
                    skill = %name,
                    source = source.unwrap_or("operator"),
                    "{reason}"
                );
                loaded.rejections.push(LocalSkillRejection {
                    skill: name.to_string(),
                    reason,
                    source: source.map(str::to_string),
                    folder: folder(),
                });
                continue;
            }
            loaded.counters.directories_scanned += 1;
            let admission =
                limits.map(|limits| (limits, loaded.skills.len(), local_bytes, local_resources));
            match load_skill(
                name,
                &path,
                skill_root.commands.then_some(metadata),
                &mut loaded.counters,
                admission,
                after_stat,
            ) {
                Ok(mut skill) => {
                    skill.unlisted = skill_root.unlisted;
                    local_bytes += skill.byte_len();
                    local_resources += skill.resource_len();
                    loaded.skills.insert(name.to_string(), skill);
                    if let Some(unit) = &unit {
                        loaded.skill_units.insert(name.to_string(), unit.clone());
                    }
                }
                Err(SkillLoadError::Limit(mut limit)) => {
                    limit.counters = loaded.counters;
                    let Some(unit) = unit else {
                        return Err(limit);
                    };
                    // Undo everything this unit added, so later ones can use
                    // its names and its share of the limits.
                    let owners = &mut loaded.skill_units;
                    loaded
                        .skills
                        .retain(|name, _| owners.get(name).is_none_or(|owner| *owner != unit));
                    owners.retain(|_, owner| *owner != unit);
                    local_bytes = bytes_before;
                    local_resources = resources_before;
                    loaded.rejections.truncate(rejections_before);
                    loaded.refuse(unit, limit);
                    continue 'roots;
                }
                Err(SkillLoadError::Invalid(reason)) => {
                    tracing::warn!(
                        skill = %name,
                        source = source.unwrap_or("operator"),
                        reason = %reason,
                        "skipping a skill that could not be loaded"
                    );
                    loaded.rejections.push(LocalSkillRejection {
                        skill: name.to_string(),
                        reason,
                        source: source.map(str::to_string),
                        folder: folder(),
                    });
                }
            }
        }
        let added = loaded.skills.len() - before;
        if added > 0 {
            tracing::info!(
                count = added,
                root = %root.display(),
                source = source.unwrap_or("operator"),
                "loaded operator-provided skills"
            );
        }
    }
    Ok(loaded)
}

impl LocalSkill {
    pub(super) fn byte_len(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    fn resource_len(&self) -> usize {
        self.files.len()
    }
}

#[cfg(test)]
mod tests;
