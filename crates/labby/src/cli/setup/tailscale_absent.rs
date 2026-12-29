//! A build without the gateway has nothing to publish on a tailnet.

use std::path::Path;

use anyhow::Result;
use dialoguer::theme::ColorfulTheme;
use serde::{Deserialize, Serialize};

use super::SetupArgs;

/// Never made in this build.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Offer {}

impl Offer {
    pub(super) fn url(&self) -> Result<String> {
        match *self {}
    }

    pub(super) fn accepted(&self, _theme: &ColorfulTheme) -> Result<bool> {
        match *self {}
    }
}

pub(super) enum Published {}

impl Published {
    pub(super) async fn undo(self, _error: anyhow::Error) -> anyhow::Error {
        match self {}
    }
}

pub(super) async fn offer(_args: &SetupArgs, _interactive: bool) -> Option<Offer> {
    None
}

pub(super) async fn publish_offer(
    _root: &Path,
    offer: &Offer,
    _host: &str,
    _port: u16,
) -> Result<Published> {
    match *offer {}
}

pub(super) const fn reaches(_host: &str) -> bool {
    false
}
