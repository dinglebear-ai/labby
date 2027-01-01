//! A note outside the access store that accounts were once set up.
//!
//! It is the evidence directory of the first-use checks, which `labby` keeps
//! its files in.

use std::path::Path;

/// Holds one evidence file per account. Nothing creates it before the
/// installation has accounts.
pub const EVIDENCE_DIR: &str = "first-use";

/// Keep the evidence directory from the moment accounts exist, so that it also
/// answers [`had_accounts`] where nobody opened the setup page.
pub(crate) fn note_accounts(root: &Path) -> std::io::Result<()> {
    crate::secure_file::create_private_dir(&root.join(EVIDENCE_DIR))
}

/// Whether accounts were ever set up in the installation at `root`. This does
/// not need the access store.
pub(crate) fn had_accounts(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(EVIDENCE_DIR)).is_ok_and(|found| found.is_dir())
}
