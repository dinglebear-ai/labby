//! Pure token normalization used by the AHP turn projection.
//! The live protocol must not depend on persistent analytics.
mod counts;
pub(crate) use counts::{all_zero, of_prompt};
