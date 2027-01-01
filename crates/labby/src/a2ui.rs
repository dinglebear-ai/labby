//! A2UI 1.0 in Labby: the catalogs it knows, and the check of a surface
//! against them.
//!
//! This is the one place for both, so an app on top of Labby needs no copy of
//! a catalog or a checker. The `a2ui` service is a thin layer over it, and other
//! Labby code can call [`check::check`] and put its own rules on top.

pub(crate) mod catalogs;
pub(crate) mod check;
