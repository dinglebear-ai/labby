//! Surface-neutral path-safety helpers for dispatch modules that operate on the
//! local filesystem.
//!
//! These helpers now live in `labby-runtime` so the standalone gateway crates can
//! share them. They are re-exported from `crate::dispatch::path_safety` (and the
//! lexical `reject_path_traversal` guard from `crate::dispatch::helpers`) so the
//! existing import paths keep working.
//!
//! # Contents
//!
//! - `reject_path_traversal` — lexical `..`/absolute-component guard. Previously
//!   lived in `dispatch/helpers.rs`; moved here because it is pure and is needed
//!   by this module's tests, which `labby-runtime` cannot reach across crates.
//! - `reject_symlink` — consolidated from `dispatch/marketplace/stash_meta.rs`
//!   where it was a private function.  Stash dispatch (and future modules that
//!   walk user-supplied paths) import from here instead of duplicating the
//!   logic.
//! - `canonicalize_and_reject_read_path` / `canonicalize_and_reject_write_path`
//!   — separate policy entry points for local filesystem reads and writes.
//! - `resolve_store_root` — policy for the directory Labby keeps its own state
//!   in, which the operator chooses.
//! - `reject_existing_symlink_ancestors` — rejects writes whose existing
//!   destination root/parents contain symlinks before the final file is opened.
//!
//! # Intentionally omitted
//!
//! - `ensure_target_within_write_root`: the only existing implementation lives
//!   in `node/install.rs` and is async + anyhow-based (not `ToolError`-based).
//!   Wave-3 `stash/store.rs` will add a synchronous version when it has
//!   concrete callers.

use std::path::{Component, Path, PathBuf};

use crate::error::ToolError;

// ── Lexical traversal guard ───────────────────────────────────────────────────

/// Reject any path input that contains a `Component::ParentDir` (`..`) segment.
///
/// This is a **lexical** check only. Callers that join the input against a
/// trusted root MUST additionally `canonicalize` + `starts_with(root)` after
/// writing to protect against symlinks escaping the jail (TOCTOU-weak, but
/// strictly better than skipping). Windows UNC / absolute paths are rejected
/// upstream by callers via `Path::is_absolute`.
///
/// Emits the canonical `path_traversal` kind (see `docs/dev/ERRORS.md`) so this
/// lexical guard and the canonicalizing guards in this module report the same
/// path-escape threat under one stable kind rather than splitting it across
/// `path_traversal` and `invalid_param`.
pub fn reject_path_traversal(rel_path: &str) -> Result<(), ToolError> {
    for component in Path::new(rel_path).components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(ToolError::Sdk {
                sdk_kind: "path_traversal".to_string(),
                message: format!(
                    "path traversal rejected: `{rel_path}` must be a relative path with only normal components"
                ),
            });
        }
    }
    Ok(())
}

// ── System-path denylist ──────────────────────────────────────────────────────

/// Sensitive paths that stash must never read from or write to, regardless of
/// operator configuration. Checked after canonicalization so that symlinks and
/// `..` traversals cannot bypass the list.
///
/// This intentionally does not include broad user/workspace roots like `/home`,
/// `/tmp`, or `/workspace`: stash is meant to import and export operator-owned
/// files from those locations. Symlink-aware destination checks protect write
/// containment separately.
pub const SENSITIVE_READ_PATH_DENYLIST: &[&str] = &[
    // Core FHS system directories
    "/etc",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/boot",
    "/dev",
    "/proc",
    "/sys",
    // Where the link `/etc` leads on macOS.
    "/private/etc",
    // Variable / runtime data — often writable, always sensitive
    "/var",
    "/run",  // Privileged user homes
    "/root", // Optional / mounted software and common privileged container mounts
    "/opt",
    "/srv",
    "/app",
    "/data",
    "/config",
    "/mnt",
    "/media",
    "/storage",
];

/// Sensitive paths that stash must never write to. Kept separate from the read
/// denylist so future read/write policy differences are explicit.
pub const SENSITIVE_WRITE_PATH_DENYLIST: &[&str] = SENSITIVE_READ_PATH_DENYLIST;

/// Operating-system directories that Labby must never keep its own state in.
///
/// Unlike the import/export lists above, this one covers a root the operator
/// chose for Labby itself (`LABBY_HOME`, or `~/.labby`). Persistent-state
/// locations such as `/root`, `/var/lib`, `/opt`, `/srv`, `/data`, `/config`,
/// and `/mnt` are ordinary homes for it, so only system roots are refused.
pub const SYSTEM_STORE_ROOT_DENYLIST: &[&str] = &[
    "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/boot", "/dev", "/proc", "/sys", "/run",
    // Usually a link to `/run`, but a real directory in some containers.
    "/var/run",
];

/// Directories the whole system shares, which must not be Labby's home itself:
/// Labby treats its home as private and can make it owner-only. A container's
/// `/data` or `/config` volume is not one of them.
const SHARED_HOME_DENYLIST: &[&str] = &[
    "/",
    "/home",
    // Fedora Atomic and bootc hosts keep the homes here, with a link at /home.
    "/var/home",
    "/var",
    "/var/cache",
    "/var/lib",
    "/var/log",
    "/var/spool",
    "/opt",
    "/srv",
    "/mnt",
    "/media",
];

/// Resolve the directory Labby will own as a private store and reject unsafe
/// ones.
///
/// `path` may not exist yet: its nearest existing ancestor is canonicalized, so
/// a link cannot redirect the store into a refused root. The filesystem root
/// and every directory named by [`SENSITIVE_WRITE_PATH_DENYLIST`] are refused
/// as the store itself, because opening a store makes it owner-only. So is a
/// store directly in a directory the whole system shares, such as `/var` or
/// `/mnt`, because Labby's home is the store's parent. A private directory below
/// those is accepted.
///
/// # Errors
///
/// `path_traversal`, naming the refused path and the reason.
pub fn resolve_store_root(path: &Path) -> Result<PathBuf, ToolError> {
    let refuse = |reason: String| ToolError::Sdk {
        sdk_kind: "path_traversal".into(),
        message: format!(
            "Labby cannot keep its state in `{}`: {reason}",
            path.display()
        ),
    };
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(refuse("the path must be absolute and without `..`".into()));
    }
    // Step up only over names that do not exist. A dangling link, a component
    // that is not a directory, and an unreadable parent do exist or cannot be
    // judged, so they are refused instead of being taken for a missing name.
    let mut existing = path;
    let mut resolved = loop {
        match std::fs::canonicalize(existing) {
            Ok(resolved) => break resolved,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(existing).is_err() =>
            {
                existing = existing
                    .parent()
                    .ok_or_else(|| refuse("no parent directory exists".into()))?;
            }
            Err(error) => {
                return Err(refuse(format!(
                    "`{}` cannot be resolved: {error}",
                    existing.display()
                )));
            }
        }
    };
    if let Ok(missing) = path.strip_prefix(existing)
        && !missing.as_os_str().is_empty()
    {
        resolved.push(missing);
    }
    // macOS keeps `/etc` and `/var` in `/private`, with links at their names.
    let named = match resolved.strip_prefix("/private") {
        Ok(rest) if cfg!(target_os = "macos") => Path::new("/").join(rest),
        _ => resolved.clone(),
    };
    if let Some(system) = SYSTEM_STORE_ROOT_DENYLIST
        .iter()
        .find(|system| named.starts_with(system))
    {
        return Err(refuse(format!(
            "it is inside the system directory `{system}`"
        )));
    }
    if named.parent().is_none()
        || SENSITIVE_WRITE_PATH_DENYLIST
            .iter()
            .any(|shared| named == Path::new(shared))
        || named.parent().is_some_and(|home| {
            SHARED_HOME_DENYLIST
                .iter()
                .any(|shared| home == Path::new(shared))
        })
    {
        return Err(refuse(
            "it is, or is directly in, a directory the whole system shares; set LABBY_HOME to a private directory below it"
                .into(),
        ));
    }
    Ok(resolved)
}

/// Canonicalize a local read source and reject sensitive roots.
pub fn canonicalize_and_reject_read_path(path: &Path) -> Result<PathBuf, ToolError> {
    let canonical = canonicalize_verifiable_path(path)?;
    reject_path_against_denylist(&canonical, path, SENSITIVE_READ_PATH_DENYLIST)?;
    Ok(canonical)
}

/// Canonicalize a local write destination and reject sensitive roots.
pub fn canonicalize_and_reject_write_path(path: &Path) -> Result<PathBuf, ToolError> {
    let canonical = canonicalize_verifiable_path(path)?;
    reject_path_against_denylist(&canonical, path, SENSITIVE_WRITE_PATH_DENYLIST)?;
    Ok(canonical)
}

fn canonicalize_verifiable_path(path: &Path) -> Result<PathBuf, ToolError> {
    // Canonicalize the path if it exists; otherwise canonicalize the nearest
    // existing ancestor and rejoin the remaining components.
    if path.exists() {
        std::fs::canonicalize(path).map_err(|e| ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: format!(
                "cannot verify path `{}` is safe: canonicalize failed: {e}",
                path.display()
            ),
        })
    } else if let Some(parent) = path.parent() {
        if parent == Path::new("") || !parent.exists() {
            // Cannot canonicalize — fail closed.
            return Err(ToolError::Sdk {
                sdk_kind: "path_traversal".into(),
                message: format!(
                    "cannot verify path `{}` is safe: parent directory does not exist",
                    path.display()
                ),
            });
        }
        let canonical_parent = std::fs::canonicalize(parent).map_err(|e| ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: format!(
                "cannot verify path `{}` is safe: canonicalize parent failed: {e}",
                path.display()
            ),
        })?;
        let file_name = path.file_name().unwrap_or_default();
        Ok(canonical_parent.join(file_name))
    } else {
        Err(ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: format!(
                "cannot verify path `{}` is safe: no parent directory",
                path.display()
            ),
        })
    }
}

fn reject_path_against_denylist(
    canonical: &Path,
    original: &Path,
    denylist: &[&str],
) -> Result<(), ToolError> {
    let canonical_str = canonical.to_string_lossy();
    for &system in denylist {
        if canonical_str == system || canonical_str.starts_with(&format!("{system}/")) {
            return Err(ToolError::Sdk {
                sdk_kind: "path_traversal".into(),
                message: format!(
                    "path `{}` resolves to a sensitive system path (`{}`) and is not allowed",
                    original.display(),
                    system
                ),
            });
        }
    }
    Ok(())
}

/// Reject a path that exists on disk as a symlink or Windows reparse point.
///
/// This is a **lstat-based** check — it does not follow the link. Callers that
/// need a post-canonicalize within-root guarantee must perform that check
/// separately (the TOCTOU window between `reject_symlink` and the actual I/O
/// operation is narrow but non-zero; treat it as defence-in-depth, not as the
/// sole guard).
///
/// Returns `ToolError::Sdk { sdk_kind: "not_found" }` when the path does not
/// exist, and kind `symlink_rejected` for symlinks or Windows reparse points.
/// Returns `Ok(())` for regular files and directories.
pub fn reject_symlink(path: &Path) -> Result<(), ToolError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolError::Sdk {
                sdk_kind: "not_found".into(),
                message: "path is missing".into(),
            });
        }
        Err(error) => {
            return Err(ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: format!("lstat failed: {error}"),
            });
        }
    };
    if metadata_is_link(&metadata) {
        return Err(ToolError::Sdk {
            sdk_kind: "symlink_rejected".into(),
            message: format!("refusing to operate on symlinked path `{}`", path.display()),
        });
    }
    Ok(())
}

/// Reject a write target when the destination root, any existing parent between
/// `write_root` and `target`, or the existing target itself is a symlink.
///
/// Call this immediately before creating directories or writing files. It
/// closes the gap where a lexical containment check passes but an existing
/// symlinked parent redirects the actual write outside the intended root.
pub fn reject_existing_symlink_ancestors(
    write_root: &Path,
    target: &Path,
) -> Result<(), ToolError> {
    let root = normalize_lexical(write_root);
    let target = normalize_lexical(target);
    if !target.starts_with(&root) {
        return Err(ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: format!(
                "target path `{}` escapes write root `{}`",
                target.display(),
                root.display()
            ),
        });
    }

    let mut current = root.clone();
    reject_existing_symlink(&current)?;

    let Ok(relative) = target.strip_prefix(&root) else {
        return Err(ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: format!(
                "target path `{}` escapes write root `{}`",
                target.display(),
                root.display()
            ),
        });
    };

    for component in relative.components() {
        current.push(component.as_os_str());
        reject_existing_symlink(&current)?;
    }

    Ok(())
}

/// Reject a path if any existing component in the path is a symlink.
///
/// Use this before `create_dir_all(path)` when the path itself may not exist
/// yet; checking the target against itself would otherwise miss a symlinked
/// existing parent.
pub fn reject_existing_symlinks_in_path(path: &Path) -> Result<(), ToolError> {
    let path = normalize_lexical(path);
    if matches!(path.components().next(), Some(Component::Prefix(_))) && !path.has_root() {
        return Err(ToolError::Sdk {
            sdk_kind: "path_traversal".into(),
            message: "drive-relative paths cannot be verified safely".into(),
        });
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        // On rooted Windows paths, `C:` or `\\?\C:` is only a prefix, not
        // the root directory. Wait for RootDir to form the real filesystem
        // root, which is still inspected before every descendant.
        if matches!(component, Component::Prefix(_)) && path.has_root() {
            continue;
        }
        reject_existing_symlink(&current)?;
    }
    Ok(())
}

fn reject_existing_symlink(path: &Path) -> Result<(), ToolError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata_is_link(&metadata) => Err(ToolError::Sdk {
            sdk_kind: "symlink_rejected".into(),
            message: format!(
                "refusing to write through symlinked path `{}`",
                path.display()
            ),
        }),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!("lstat `{}` failed: {error}", path.display()),
        }),
    }
}

fn metadata_is_link(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        // Reject all reparse tags, including junctions, rather than relying on
        // FileType's symbolic-link classification to cover every redirect.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

/// Open the file at `relative` below `root` without following
/// a symlink in `root` itself or in any component below it.
///
/// Each component is opened relative to the directory handle before it, so a
/// component swapped for a link after an earlier check is refused rather than
/// followed. `O_NONBLOCK` keeps a FIFO from blocking the open; callers check the
/// handle's metadata before they read.
///
/// # Errors
///
/// The I/O error of the first component that cannot be opened, or
/// `InvalidInput` when `relative` is empty or holds anything but plain names.
#[cfg(unix)]
pub fn open_beneath_no_follow(root: &Path, relative: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{CWD, Mode, OFlags, openat};

    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut directory = openat(CWD, root, directory_flags, Mode::empty())?;
    let mut components = relative.components().peekable();
    while let Some(Component::Normal(name)) = components.next() {
        if components.peek().is_none() {
            return Ok(openat(&directory, name, file_flags, Mode::empty())?.into());
        }
        directory = openat(&directory, name, directory_flags, Mode::empty())?;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "path below the root must hold only plain names",
    ))
}

/// Render a relative path with `/` separators on every platform so the logical
/// artifact keys stashes and updates emit are stable across Unix and Windows.
///
/// `Path::to_string_lossy()` uses the platform separator (`\` on Windows), which
/// would make the same artifact key differ by OS and break equality with the
/// forward-slash keys callers and snapshots expect. Iterating `components()`
/// only rewrites the real `MAIN_SEPARATOR`; a literal backslash inside a Unix
/// filename stays intact because it is part of a single `Normal` component.
pub fn rel_to_unix_string(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests;
