//! What an app needs to offer choices for a setting instead of an empty box:
//! its default, unit, step, usual values, what a change does, and where to
//! change what is only shown here.

use serde_json::{Value, json};

use super::{SettingsFieldSpec, SettingsOption, SettingsPlace, SettingsPreset};
use crate::config::LabConfig;

const KIB: i64 = 1024;
const MIB: i64 = 1024 * KIB;

fn preset(value: impl Into<Value>, label: &'static str) -> SettingsPreset {
    SettingsPreset {
        value: value.into(),
        label,
        note: None,
    }
}

fn noted(value: impl Into<Value>, label: &'static str, note: &'static str) -> SettingsPreset {
    SettingsPreset {
        note: Some(note),
        ..preset(value, label)
    }
}

/// A setting whose choices depend on this machine; anything else that passes
/// the check may be typed too.
fn looked_up(field: &mut SettingsFieldSpec, effect: &'static str) {
    field.effect = Some(effect);
    field.custom = true;
}

fn number(
    field: &mut SettingsFieldSpec,
    unit: &'static str,
    step: i64,
    effect: &'static str,
    presets: Vec<SettingsPreset>,
) {
    field.unit = Some(unit);
    field.step = Some(step);
    field.effect = Some(effect);
    field.presets = presets;
    field.custom = true;
}

const fn elsewhere(
    says: &'static str,
    page: Option<&'static str>,
    action: Option<&'static str>,
) -> SettingsPlace {
    SettingsPlace { says, page, action }
}

const LISTEN_EFFECT: &str =
    "Decides who can reach Labby: only this computer, one network, or every network it is on.";
const LOG_EFFECT: &str = "More detail makes problems easier to find and the log files fill faster.";
const APP_ADDRESS_EFFECT: &str = "Sign-ins return to this address, so people signed in at another address have to sign in again here.";
const CLIENT_ADDRESS_EFFECT: &str =
    "Newly connected clients are given this address; those already connected keep theirs.";
const CONFIG_FILE: &str = "Set it in config.toml on the machine Labby runs on, then restart Labby.";

fn log_presets() -> Vec<SettingsPreset> {
    vec![
        noted(
            "labby=warn,rmcp=warn",
            "Quiet",
            "Only warnings and errors, so there is less to go on when something fails.",
        ),
        preset(crate::log_fmt::live_filter::DEFAULT_LOG_FILTER, "Normal"),
        noted(
            "labby=debug,rmcp=info",
            "Detailed",
            "For finding a problem. The log files fill much faster.",
        ),
    ]
}

fn seconds(ceiling: Option<i64>) -> Vec<SettingsPreset> {
    [
        (10_000, "10 seconds"),
        (30_000, "30 seconds"),
        (60_000, "1 minute"),
        (300_000, "5 minutes"),
        (900_000, "15 minutes"),
    ]
    .into_iter()
    .filter(|(value, _)| ceiling.is_none_or(|ceiling| *value <= ceiling))
    .map(|(value, label)| preset(value, label))
    .collect()
}

/// The value a fresh installation runs with.
fn default_value(key: &str) -> Value {
    match key {
        // Stored as unset, so the configuration itself has no answer.
        "mcp.host" | "LABBY_MCP_HTTP_HOST" => json!("127.0.0.1"),
        "mcp.port" | "LABBY_MCP_HTTP_PORT" => json!(8765),
        "mcp.transport" => json!("http"),
        "log.filter" | "LABBY_LOG" => json!(crate::log_fmt::live_filter::DEFAULT_LOG_FILTER),
        "log.format" | "LABBY_LOG_FORMAT" => json!("text"),
        "output.format" => json!("human"),
        "setup.install_android_sdk" => json!(false),
        "upstream_request_timeout_ms" => {
            json!(labby_runtime::gateway_config::DEFAULT_UPSTREAM_REQUEST_TIMEOUT_MS)
        }
        "upstream_relay_timeout_ms" => {
            json!(labby_runtime::gateway_config::DEFAULT_UPSTREAM_RELAY_TIMEOUT_MS)
        }
        _ => crate::config::config_json_value_for_path(&LabConfig::default(), key),
    }
}

/// Fill in everything beyond the name, kind and bounds of `field`.
#[allow(clippy::too_many_lines)]
pub(super) fn describe(field: &mut SettingsFieldSpec) {
    field.default = default_value(field.key);
    field.picks = super::suggest::picks(field.key);
    field.suggests = field.picks.is_some();
    field.checks = super::suggest::is_tried(field.key);
    match field.key {
        "LABBY_AUTH_ADMIN_EMAIL" => looked_up(
            field,
            "Everyone listed can change everything here, including who else is listed.",
        ),
        "LABBY_MCP_HTTP_HOST" | "mcp.host" => {
            looked_up(field, LISTEN_EFFECT);
            field.presets = vec![
                preset("127.0.0.1", "This computer only"),
                noted(
                    "0.0.0.0",
                    "Every network",
                    "Anyone on a network this machine is on can try to connect.",
                ),
            ];
        }
        "LABBY_MCP_HTTP_PORT" | "mcp.port" => {
            looked_up(
                field,
                "Clients, bookmarks and proxies that name the old port stop working until they are changed.",
            );
            field.step = Some(1);
            field.presets = vec![preset(8765, "8765, the usual one")];
        }
        "LABBY_LOG" | "log.filter" => {
            looked_up(field, LOG_EFFECT);
            field.presets = log_presets();
        }
        "LABBY_LOG_FORMAT" | "log.format" => {
            field.effect = Some("Log collectors read JSON; people read text more easily.");
        }
        "output.format" => {
            field.effect = Some("Scripts that read the text output break when it turns into JSON.");
        }
        "mcp.transport" => {
            field.effect =
                Some("With stdio, nothing on the network can reach Labby, this console included.");
        }
        "LABBY_PUBLIC_URL" | "public_urls.app" => looked_up(field, APP_ADDRESS_EFFECT),
        "LABBY_MCP_GATEWAY_URL" | "public_urls.mcp_gateway" => {
            looked_up(field, CLIENT_ADDRESS_EFFECT);
        }
        "mcp.allowed_hosts" => looked_up(
            field,
            "Labby refuses requests made to a name that is not listed.",
        ),
        "api.cors_origins" => looked_up(
            field,
            "Web pages on a listed address can call Labby from a visitor's browser.",
        ),
        "web.assets_dir" => looked_up(
            field,
            "Labby shows the web console from this folder instead of the one built in.",
        ),
        "services.built_in_upstream_apis_enabled" => {
            field.effect = Some("Agents lose the bundled integrations while this is off.");
        }
        "code_mode.trace_params" => {
            field.effect = Some("Traces keep more of what tools were asked, with secrets masked.");
        }
        "gateway.auto_reconnect" => {
            field.effect =
                Some("Labby keeps trying servers that went away, so they return by themselves.");
        }
        "setup.install_android_sdk" => {
            field.effect = Some("The next provisioning downloads the Android SDK, which is large.");
        }
        "upstream_request_timeout_ms" => number(
            field,
            "ms",
            5_000,
            "Slow servers get more time, and a stuck one holds up its caller for longer.",
            seconds(field.max),
        ),
        "upstream_relay_timeout_ms" => number(
            field,
            "ms",
            30_000,
            "People get this long to answer a question a server asks them.",
            seconds(field.max),
        ),
        "code_mode.timeout_ms" => number(
            field,
            "ms",
            5_000,
            "Longer runs can finish, and a stuck one takes longer to stop.",
            seconds(field.max),
        ),
        "code_mode.max_source_bytes" => number(
            field,
            "bytes",
            64 * KIB,
            "Agents can send longer programs.",
            vec![
                preset(64 * KIB, "64 KB"),
                preset(256 * KIB, "256 KB"),
                preset(MIB, "1 MB"),
            ],
        ),
        "code_mode.max_response_bytes" => number(
            field,
            "bytes",
            8 * KIB,
            "Agents get longer answers from one run, which fill their context sooner.",
            vec![
                preset(24 * KIB, "24 KB"),
                preset(64 * KIB, "64 KB"),
                noted(
                    256 * KIB,
                    "256 KB",
                    "One answer can fill most of an agent's context.",
                ),
            ],
        ),
        "code_mode.max_response_tokens" => number(
            field,
            "tokens",
            1_000,
            "Agents get longer answers from one run, which fill their context sooner.",
            vec![
                preset(6_000, "6,000"),
                preset(16_000, "16,000"),
                noted(
                    64_000,
                    "64,000",
                    "One answer can fill most of an agent's context.",
                ),
            ],
        ),
        "code_mode.max_programmatic_response_bytes" => number(
            field,
            "bytes",
            256 * KIB,
            "Programs, not agents, may ask for answers up to this size.",
            vec![
                noted(0, "Off", "Programs get the same short answers as agents."),
                preset(MIB, "1 MB"),
                preset(4 * MIB, "4 MB"),
            ],
        ),
        "code_mode.token_estimate_divisor" => number(
            field,
            "bytes per token",
            1,
            "A lower number counts more tokens, so answers are cut sooner.",
            vec![
                noted(3, "3", "For code and languages other than English."),
                preset(4, "4, about right for English"),
            ],
        ),
        "code_mode.max_log_entries" => number(
            field,
            "entries",
            100,
            "Longer runs keep more of what they printed.",
            vec![
                preset(100, "100"),
                preset(1_000, "1,000"),
                preset(10_000, "10,000"),
            ],
        ),
        "code_mode.max_log_bytes" => number(
            field,
            "bytes",
            64 * KIB,
            "Longer runs keep more of what they printed.",
            vec![
                preset(64 * KIB, "64 KB"),
                preset(MIB, "1 MB"),
                preset(10 * MIB, "10 MB"),
            ],
        ),
        key => field.changed_at = place(key),
    }
    match field.key {
        "gateway_import_mode" => field.options = IMPORT_MODES.to_vec(),
        crate::dispatch::setup::backups::FOLDER_KEY => {
            looked_up(
                field,
                "Backups made from then on go there; earlier ones stay where they are.",
            );
        }
        _ => {}
    }
}

const IMPORT_MODES: &[SettingsOption] = &[
    SettingsOption {
        value: "off",
        label: "Do not look",
    },
    SettingsOption {
        value: "pending",
        label: "Look, and ask before adding",
    },
    SettingsOption {
        value: "auto",
        label: "Add everything found",
    },
];

fn place(key: &str) -> Option<SettingsPlace> {
    Some(match key {
        "web.disable_auth"
        | "admin.enabled"
        | "gateway_import_mode"
        | "gateway.extra_stdio_commands"
        | "gateway.disable_spawn_guard"
        | "deploy" => elsewhere(CONFIG_FILE, None, None),
        "auth" => elsewhere(
            "Sign-in providers shows what is set and what is missing.",
            Some("sign-in"),
            Some("setup.sign_in.providers"),
        ),
        crate::dispatch::setup::backups::FOLDER_KEY => elsewhere(
            "Choose the folder on the Backup and restore page.",
            Some("backup"),
            Some("setup.backups.prepare"),
        ),
        "code_mode.enabled" => elsewhere(
            "Turn Code Mode on or off with the gateway tool.",
            None,
            Some("gateway.code_mode.set"),
        ),
        "oauth.machines" => elsewhere(
            "Add, change and check these machines on the OAuth relay page.",
            Some("relay"),
            Some("oauth_relay.list"),
        ),
        "upstream" => elsewhere(
            "Add, change and remove servers under MCP servers.",
            Some("services"),
            Some("gateway.update"),
        ),
        "upstream_pending" => elsewhere(
            "Accept or refuse them with the gateway tool.",
            None,
            Some("gateway.import_pending.approve"),
        ),
        "upstream_import_tombstones" => elsewhere(
            "Clear or restore them with the gateway tool.",
            None,
            Some("gateway.import_tombstones.clear"),
        ),
        "protected_mcp_routes" => elsewhere(
            "Change them with the gateway tool.",
            None,
            Some("gateway.protected_route.update"),
        ),
        _ => return None,
    })
}
