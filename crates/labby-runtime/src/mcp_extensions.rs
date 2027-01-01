//! The one registry of optional MCP extensions Labby implements itself.
//!
//! Each extension has one [`ExtensionSpec`]: its setting under
//! `[mcp.extensions.<setting>]`, the revision of the specification it follows,
//! whether it is on by default, and the capability keys it uses. Code asks
//! [`enabled`] before it offers or honors anything of an extension, so a
//! disabled one changes nothing on the wire.
//!
//! To add an extension:
//!
//! 1. Add a variant to [`McpExtension`] and its [`ExtensionSpec`].
//! 2. Add its table to [`McpExtensionsPreferences`]. An extension with more
//!    options than `enabled` uses its own struct there.
//! 3. Fill in its arms in `labby/src/mcp/extensions.rs`, which announces it and
//!    routes its methods. An extension that works outside capabilities (DPoP)
//!    lists no keys and only reads [`enabled`].
//!
//! A process that only bridges `labby mcp` to a running Labby reads the
//! switches at its start. An extension that sends notifications to apps needs
//! its own case in `bridge.rs`, next to the one for Events.
//!
//! Extensions that existed before this registry (Tasks, Apps, Skills, Events,
//! Files) keep their own wiring.

use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

/// An optional extension with a setting of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpExtension {
    OpenAi,
    Interceptors,
    Filesystems,
    Labels,
    Dpop,
}

/// What is fixed about one extension.
#[derive(Debug, PartialEq, Eq)]
pub struct ExtensionSpec {
    /// Table name under `[mcp.extensions]`.
    pub setting: &'static str,
    /// The specification, without its revision.
    pub spec: &'static str,
    /// Tag or full commit of the specification Labby implements. Change it
    /// only together with the code that follows the new text.
    pub revision: &'static str,
    /// Whether it is on when the configuration does not say.
    pub on_by_default: bool,
    /// Keys Labby announces in its own server capabilities. While the
    /// extension is on, Labby owns these keys and their method namespaces, so
    /// a connected server's declaration of them is not passed on generically.
    pub server_keys: &'static [&'static str],
    /// Keys Labby reads from a client's capabilities. They keep passing
    /// through to connected servers.
    pub client_keys: &'static [&'static str],
}

impl McpExtension {
    pub const ALL: [Self; 5] = [
        Self::OpenAi,
        Self::Interceptors,
        Self::Filesystems,
        Self::Labels,
        Self::Dpop,
    ];

    #[must_use]
    pub const fn spec(self) -> &'static ExtensionSpec {
        match self {
            Self::OpenAi => &ExtensionSpec {
                setting: "openai",
                spec: "https://github.com/openai/mcp-extensions/blob/main/docs/spec.md",
                revision: "8ffe0f651cf6118f666f6c3e76904b1d98a86ae9", // v0.3.0
                on_by_default: false, // true once Labby implements it
                server_keys: &["openai/mentions"],
                client_keys: &["openai/elicitation"],
            },
            Self::Interceptors => &ExtensionSpec {
                setting: "interceptors",
                spec: "https://github.com/modelcontextprotocol/experimental-ext-interceptors",
                revision: "5ce90487d0b476b3a5da8c02812ba309bed5add1",
                on_by_default: false,
                server_keys: &["io.modelcontextprotocol/interceptors"],
                client_keys: &[],
            },
            Self::Filesystems => &ExtensionSpec {
                setting: "filesystems",
                spec: "https://github.com/modelcontextprotocol/experimental-ext-filesystems",
                revision: "386ba00c1dc25e6f94753a237e430b16381ac086",
                on_by_default: false,
                server_keys: &[
                    "io.modelcontextprotocol/resource-operations",
                    // The specification leaves search out, so Labby's own is
                    // a separate key.
                    "ai.dinglebear.labby/resource-search",
                ],
                client_keys: &[],
            },
            Self::Labels => &ExtensionSpec {
                setting: "labels",
                spec: "https://github.com/modelcontextprotocol/experimental-ext-tool-annotations",
                revision: "eb074fab4a0014e56cc3eaa091fe6626937e73ea",
                on_by_default: false,
                server_keys: &[
                    "io.modelcontextprotocol/data-labels",
                    "io.modelcontextprotocol/primitive-annotations",
                ],
                client_keys: &[
                    "io.modelcontextprotocol/data-labels",
                    "io.modelcontextprotocol/primitive-annotations",
                ],
            },
            Self::Dpop => &ExtensionSpec {
                setting: "dpop",
                spec: "https://github.com/modelcontextprotocol/ext-auth/blob/main/specification/experimental/dpop.mdx",
                revision: "251526c8ade05e9c33fc0d0d161fbe55039b0804",
                on_by_default: false,
                server_keys: &[],
                client_keys: &[],
            },
        }
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// `[mcp.extensions.<setting>]` for an extension whose only option is its
/// switch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionSwitch {
    /// Turn the extension on or off. Unset keeps its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `[mcp.extensions]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpExtensionsPreferences {
    pub openai: ExtensionSwitch,
    pub interceptors: ExtensionSwitch,
    pub filesystems: ExtensionSwitch,
    pub labels: ExtensionSwitch,
    pub dpop: ExtensionSwitch,
}

impl McpExtensionsPreferences {
    /// Whether the configuration turns `extension` on.
    #[must_use]
    pub fn enabled(&self, extension: McpExtension) -> bool {
        let configured = match extension {
            McpExtension::OpenAi => self.openai.enabled,
            McpExtension::Interceptors => self.interceptors.enabled,
            McpExtension::Filesystems => self.filesystems.enabled,
            McpExtension::Labels => self.labels.enabled,
            McpExtension::Dpop => self.dpop.enabled,
        };
        configured.unwrap_or(extension.spec().on_by_default)
    }
}

const fn default_bits() -> u32 {
    let mut bits = 0;
    let mut index = 0;
    while index < McpExtension::ALL.len() {
        let extension = McpExtension::ALL[index];
        if extension.spec().on_by_default {
            bits |= extension.bit();
        }
        index += 1;
    }
    bits
}

static ENABLED: AtomicU32 = AtomicU32::new(default_bits());

/// The switches as they were before [`install`], to put back with [`restore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct PreviousSwitches(u32);

/// Apply the configuration to this process: at startup, and again whenever
/// `config.toml` is saved. Read [`enabled`] at each use instead of keeping its
/// answer.
pub fn install(preferences: &McpExtensionsPreferences) -> PreviousSwitches {
    let bits = McpExtension::ALL
        .into_iter()
        .filter(|extension| preferences.enabled(*extension))
        .fold(0, |bits, extension| bits | extension.bit());
    PreviousSwitches(ENABLED.swap(bits, Ordering::AcqRel))
}

/// Undo an [`install`] whose configuration did not apply after all.
pub fn restore(previous: PreviousSwitches) {
    ENABLED.store(previous.0, Ordering::Release);
}

/// Whether `extension` is on in this process.
#[must_use]
pub fn enabled(extension: McpExtension) -> bool {
    ENABLED.load(Ordering::Acquire) & extension.bit() != 0
}

/// Whether Labby answers for the server capability `key` now: an enabled
/// extension lists it in `server_keys`.
#[must_use]
pub fn owns_server_key(key: &str) -> bool {
    McpExtension::ALL
        .into_iter()
        .any(|extension| extension.spec().server_keys.contains(&key) && enabled(extension))
}

/// Whether some optional extension lists `key` in `server_keys`, on or off.
#[must_use]
pub fn is_server_key(key: &str) -> bool {
    McpExtension::ALL
        .into_iter()
        .any(|extension| extension.spec().server_keys.contains(&key))
}

/// Whether a client's declaration of `key` stops at Labby. A key listed in
/// `client_keys` too goes on to connected servers, as they need it to answer.
#[must_use]
pub fn withholds_client_key(key: &str) -> bool {
    McpExtension::ALL.into_iter().any(|extension| {
        let spec = extension.spec();
        spec.server_keys.contains(&key) && !spec.client_keys.contains(&key) && enabled(extension)
    })
}

/// Tests that change or read the process-wide switches hold this.
#[doc(hidden)]
pub static SWITCHES_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests;
