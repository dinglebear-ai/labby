//! What each setting is called and what it does, in plain words, for every app
//! that shows a settings page.
//!
//! `settings.rs` says how a setting is stored and checked. The words live here,
//! so that the apps do not each keep their own.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{SettingsFieldSpec, SettingsGroupSpec, SettingsOption, SettingsPreset};

/// The groups in the order a page shows them, each with one line about it.
const GROUPS: &[(&str, &str)] = &[
    ("Sign-in", "Who can come in, and how Labby knows it's them."),
    ("Reach", "Where Labby can be found, and by whom."),
    ("Servers", "The services that give your agents their tools."),
    ("Waiting times", "How patient Labby is before it gives up."),
    (
        "Code Mode",
        "Agents write small programs to do many steps in one go.",
    ),
    (
        "Code Mode limits",
        "How long, how big and how busy those programs can get.",
    ),
    (
        "Logs",
        "Labby's diary. Look here when something goes wrong.",
    ),
    ("Setup", "What Labby installs when it is set up."),
    ("Development", "For people who build Labby itself."),
    (
        "Dangerous",
        "These take away a protection. Leave them off unless you know why you need them.",
    ),
    (
        "Not used any more",
        "Left from older versions. Changing these does nothing.",
    ),
];

/// Variables that hold the same setting as a config.toml key. Each has the
/// words of that key, and says which file it is in.
const IN_ENV: &[(&str, &str)] = &[
    ("LABBY_MCP_HTTP_HOST", "mcp.host"),
    ("LABBY_MCP_HTTP_PORT", "mcp.port"),
    ("LABBY_LOG", "log.filter"),
    ("LABBY_LOG_FORMAT", "log.format"),
    ("LABBY_PUBLIC_URL", "public_urls.app"),
    ("LABBY_MCP_GATEWAY_URL", "public_urls.mcp_gateway"),
];

#[derive(Debug, Clone, Default)]
struct Explanation {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    group: &'static str,
    advanced: bool,
    default: Option<Value>,
    unit: Option<&'static str>,
    step: Option<i64>,
    presets: Vec<SettingsPreset>,
    /// Values to offer for a setting that takes any text.
    suggestions: Vec<SettingsOption>,
    for_example: Option<&'static str>,
    effect: Option<&'static str>,
    related: Option<&'static str>,
    old_keys: Vec<&'static str>,
}

fn presets(list: &[(i64, &'static str)]) -> Vec<SettingsPreset> {
    list.iter()
        .map(|&(value, label)| SettingsPreset { value, label })
        .collect()
}

fn options(list: &[(&'static str, &'static str)]) -> Vec<SettingsOption> {
    list.iter()
        .map(|&(value, label)| SettingsOption { value, label })
        .collect()
}

/// The groups that `fields` are in, in the order to show them.
pub(super) fn groups(fields: &[SettingsFieldSpec]) -> Vec<SettingsGroupSpec> {
    GROUPS
        .iter()
        .filter(|(name, _)| fields.iter().any(|field| field.group == Some(*name)))
        .map(|&(name, description)| SettingsGroupSpec { name, description })
        .collect()
}

/// Give `field` its words. One that has none keeps its key as its name, and the
/// tests fail.
pub(super) fn explain(field: &mut SettingsFieldSpec) {
    static BY_KEY: LazyLock<BTreeMap<&str, Explanation>> = LazyLock::new(|| {
        explanations()
            .into_iter()
            .map(|explanation| (explanation.key, explanation))
            .collect()
    });

    let in_env = IN_ENV.iter().find(|(name, _)| *name == field.key);
    let Some(explanation) = BY_KEY.get(in_env.map_or(field.key, |(_, key)| *key)) else {
        return;
    };
    let explanation = explanation.clone();
    field.label = explanation.label.into();
    field.description = explanation.description.into();
    field.group = Some(explanation.group);
    field.advanced = explanation.advanced;
    field.default = explanation.default;
    field.unit = explanation.unit;
    field.step = explanation.step;
    field.presets = explanation.presets;
    field.for_example = explanation.for_example;
    field.effect = explanation.effect;
    field.related = explanation.related;
    field.old_keys = explanation.old_keys;
    if field.options.is_empty() {
        field.options = explanation.suggestions;
    }
    if let Some((name, key)) = in_env {
        field.label = format!("{} (in .env)", explanation.label).into();
        field.description = format!(
            "This is {name}, which wins over the setting “{}”. {}",
            explanation.label, explanation.description
        )
        .into();
        field.advanced = true;
        field.related = Some(key);
        field.old_keys.clear();
        // Without the variable, the setting in config.toml holds.
        field.default = None;
    }
}

fn explanations() -> Vec<Explanation> {
    vec![
        Explanation {
            key: "LABBY_AUTH_ADMIN_EMAIL",
            label: "Administrators",
            description: "Administrators can change everything in Labby. Add the email address each of them signs in with. At least one is needed.",
            group: "Sign-in",
            for_example: Some(
                "Add sam@example.com and Sam can add servers and change these settings.",
            ),
            effect: Some("Everyone on this list can change everything here."),
            ..Explanation::default()
        },
        Explanation {
            key: "mcp.host",
            label: "Who can reach Labby",
            description: "Labby listens for apps and agents that want to connect. Choose who it listens to: only this computer, or any device that can reach this computer over a network. The address of one network of this computer works too.",
            group: "Reach",
            default: Some(json!("127.0.0.1")),
            suggestions: options(&[
                ("127.0.0.1", "This computer only"),
                ("0.0.0.0", "Every network"),
            ]),
            for_example: Some("To open Labby straight from your phone, choose Every network."),
            effect: Some(
                "Labby does not start with more than this computer unless it has a token or sign-in set up.",
            ),
            related: Some("public_urls.app"),
            ..Explanation::default()
        },
        Explanation {
            key: "mcp.port",
            label: "Port",
            description: "A port is like a door number on a computer. Apps knock on this one to find Labby. Pick another number only if a different program already uses this one.",
            group: "Reach",
            default: Some(json!(8765)),
            unit: Some("port"),
            step: Some(1),
            presets: presets(&[(8765, "8765"), (8766, "8766"), (8080, "8080")]),
            for_example: Some(
                "With port 8765, Labby on this computer is at http://127.0.0.1:8765.",
            ),
            effect: Some(
                "Apps have to use the new port. Saved addresses with the old one stop working.",
            ),
            related: Some("public_urls.app"),
            ..Explanation::default()
        },
        Explanation {
            key: "public_urls.app",
            label: "Labby's web address",
            description: "This is the address you type in a browser to open Labby. Labby uses it to build links and to bring you back after you sign in.",
            group: "Reach",
            for_example: Some("https://labby.example.com"),
            effect: Some(
                "Sign-in sends people back to this address. If it is wrong, signing in stops working.",
            ),
            related: Some("mcp.host"),
            old_keys: vec!["auth.public_url"],
            ..Explanation::default()
        },
        Explanation {
            key: "public_urls.mcp_gateway",
            label: "Web address for AI apps",
            description: "AI apps can reach Labby at a different address than people do. Enter that one here. Leave it empty when both use the same address, which is usual.",
            group: "Reach",
            advanced: true,
            for_example: Some("https://mcp.example.com"),
            related: Some("public_urls.app"),
            ..Explanation::default()
        },
        Explanation {
            key: "mcp.transport",
            label: "How apps connect",
            description: "This is how apps talk to Labby. Web server works over a network and is right for almost everybody. Terminal pipe is for one app that starts Labby itself.",
            group: "Reach",
            advanced: true,
            default: Some(json!("http")),
            effect: Some(
                "With Terminal pipe, nothing can reach Labby over the network, and the web app stops working.",
            ),
            related: Some("mcp.host"),
            ..Explanation::default()
        },
        Explanation {
            key: "mcp.allowed_hosts",
            label: "Other names Labby answers to",
            description: "Labby answers only to names it knows, so that a bad website can't trick your browser into talking to it. It knows its own web address. Add any other name that AI apps use to connect to it, without https://.",
            group: "Reach",
            advanced: true,
            default: Some(json!([])),
            for_example: Some(
                "Add labby.local if an AI app at home connects to Labby with that name.",
            ),
            related: Some("public_urls.app"),
            ..Explanation::default()
        },
        Explanation {
            key: "api.cors_origins",
            label: "Other web pages that may call Labby",
            description: "Your browser stops one website from using another behind your back. If you have a web page of your own that should talk to Labby, add its address here. Labby's own pages are already allowed. A page on another port counts as another page.",
            group: "Reach",
            advanced: true,
            default: Some(json!([])),
            for_example: Some("https://dashboard.example.com"),
            effect: Some("Scripts on these pages can talk to Labby. Add only pages you trust."),
            ..Explanation::default()
        },
        Explanation {
            key: "gateway.auto_reconnect",
            label: "Bring lost servers back",
            description: "Sometimes a server that Labby uses goes away, for example when its computer restarts. Turn on and Labby keeps trying and connects again by itself: after 30 seconds at first, then less often. It leaves out servers that you sign in to. Turn off and you reconnect it by hand.",
            group: "Servers",
            default: Some(json!(false)),
            effect: Some("Bringing a server back can start its program again."),
            related: Some("upstream_request_timeout_ms"),
            ..Explanation::default()
        },
        Explanation {
            key: "upstream_request_timeout_ms",
            label: "How long to wait for a server",
            description: "Labby waits for the server behind a tool to answer. After this long it gives up and says that it took too long. Choose more time for slow servers. Tools that an app calls directly, without Code Mode, usually get the longer limit under Waiting times.",
            group: "Servers",
            default: Some(json!(30_000)),
            unit: Some("ms"),
            step: Some(5000),
            presets: presets(&[
                (10_000, "10 seconds"),
                (30_000, "30 seconds"),
                (60_000, "1 minute"),
                (300_000, "5 minutes"),
            ]),
            for_example: Some(
                "With 30 seconds, a program in Code Mode can't wait for a report that takes a minute to make.",
            ),
            related: Some("upstream_relay_timeout_ms"),
            ..Explanation::default()
        },
        Explanation {
            key: "upstream_relay_timeout_ms",
            label: "Longest wait when a server may ask a person",
            description: "A server can ask you something in the middle of a job. Labby keeps such a call open for this long in all, with the time you take to answer.",
            group: "Waiting times",
            advanced: true,
            default: Some(json!(300_000)),
            unit: Some("ms"),
            step: Some(60_000),
            presets: presets(&[
                (60_000, "1 minute"),
                (300_000, "5 minutes"),
                (1_800_000, "30 minutes"),
            ]),
            for_example: Some("300000 ms is 5 minutes."),
            related: Some("upstream_request_timeout_ms"),
            ..Explanation::default()
        },
        Explanation {
            key: "gateway_import_mode",
            label: "Servers set up in your other apps",
            description: "You may have connected servers in other AI apps on this computer already. Labby can look for them when it starts. With off it does not look. With pending it asks you about each one. With auto it adds them all. Change it in config.toml.",
            group: "Servers",
            advanced: true,
            default: Some(json!("off")),
            effect: Some("Every server it adds this way is switched off until you switch it on."),
            ..Explanation::default()
        },
        Explanation {
            key: "gateway.extra_stdio_commands",
            label: "More programs Labby may start",
            description: "Some servers are programs that Labby starts itself. For safety it starts only well-known ones, such as npx, uvx, docker and python. Add the name of another that you trust. Change it in config.toml.",
            group: "Servers",
            advanced: true,
            default: Some(json!([])),
            for_example: Some("my-server"),
            effect: Some("Anyone who can add a server can then run this program as Labby."),
            related: Some("gateway.disable_spawn_guard"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.enabled",
            label: "Let agents run small programs (Code Mode)",
            description: "With Code Mode, an agent writes one small program that uses many tools at once, in place of asking for them one by one. Long jobs take fewer steps and leave more room in the chat.",
            group: "Code Mode",
            default: Some(json!(true)),
            for_example: Some(
                "An agent reads 20 tickets and sends back one short summary, in a single step.",
            ),
            effect: Some(
                "With this off, agents see every tool on its own, which fills up a chat faster.",
            ),
            related: Some("code_mode.trace_params"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.trace_params",
            label: "Keep what was asked in the run history",
            description: "Labby remembers what each Code Mode run did. Turn on to also keep what was sent to every tool, with secrets hidden. It helps you see why something went wrong. Turn off to keep only which tools were used.",
            group: "Code Mode",
            advanced: true,
            default: Some(json!(true)),
            related: Some("code_mode.enabled"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.timeout_ms",
            label: "Longest run",
            description: "This is how long one of an agent's small programs may run. After that, Labby stops it. Anything it had already changed stays changed.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(300_000)),
            unit: Some("ms"),
            step: Some(30_000),
            presets: presets(&[
                (30_000, "30 seconds"),
                (60_000, "1 minute"),
                (300_000, "5 minutes"),
            ]),
            for_example: Some("300000 ms is 5 minutes."),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_response_tokens",
            label: "Longest answer, in tokens",
            description: "A token is a small piece of text, about four letters. This is how much one program may send back to an agent. A longer answer is swapped for a short preview of it.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(6000)),
            unit: Some("tokens"),
            step: Some(1000),
            presets: presets(&[(6000, "6,000"), (16_000, "16,000"), (64_000, "64,000")]),
            for_example: Some("6000 tokens is about 4,500 words."),
            effect: Some("A bigger answer leaves less room in the chat for everything else."),
            related: Some("code_mode.max_response_bytes"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_response_bytes",
            label: "Longest answer, in bytes",
            description: "This is the same limit as the one in tokens, counted in bytes. One plain letter is one byte. Whichever limit is reached first counts.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(24_576)),
            unit: Some("bytes"),
            step: Some(8192),
            presets: presets(&[(24_576, "24 KB"), (65_536, "64 KB"), (262_144, "256 KB")]),
            related: Some("code_mode.max_response_tokens"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.token_estimate_divisor",
            label: "Bytes counted as one token",
            description: "Labby doesn't count tokens exactly. It takes the size of the text and divides it by this number. Four is close for English. A smaller number makes Labby shorten answers sooner.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(4)),
            unit: Some("bytes"),
            step: Some(1),
            presets: presets(&[(3, "3 bytes"), (4, "4 bytes")]),
            for_example: Some("With 4, a text of 400 bytes counts as 100 tokens."),
            related: Some("code_mode.max_response_tokens"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_programmatic_response_bytes",
            label: "Longest answer another program may ask for",
            description: "Another program, not an agent, can ask Code Mode for a longer answer than usual. This is the longest it can get. Use 0 to never allow it.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(1_048_576)),
            unit: Some("bytes"),
            step: Some(262_144),
            presets: presets(&[(0, "Off"), (1_048_576, "1 MB"), (4_194_304, "4 MB")]),
            related: Some("code_mode.max_response_bytes"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_source_bytes",
            label: "Largest program",
            description: "This is how long a program an agent writes may be. Most are far shorter. A longer one is refused before it starts.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(1_048_576)),
            unit: Some("bytes"),
            step: Some(65_536),
            presets: presets(&[(262_144, "256 KB"), (1_048_576, "1 MB")]),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_log_entries",
            label: "Log lines kept for one run",
            description: "A program can print notes for itself while it runs. This is how many lines of them Labby keeps for each run. The rest are dropped.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(1000)),
            unit: Some("lines"),
            step: Some(100),
            presets: presets(&[(100, "100"), (1000, "1,000"), (10_000, "10,000")]),
            related: Some("code_mode.max_log_bytes"),
            ..Explanation::default()
        },
        Explanation {
            key: "code_mode.max_log_bytes",
            label: "Log size kept for one run",
            description: "This is how big the notes that a program prints may get for one run. What goes past it is dropped.",
            group: "Code Mode limits",
            advanced: true,
            default: Some(json!(65_536)),
            unit: Some("bytes"),
            step: Some(65_536),
            presets: presets(&[(65_536, "64 KB"), (1_048_576, "1 MB")]),
            related: Some("code_mode.max_log_entries"),
            ..Explanation::default()
        },
        Explanation {
            key: "log.filter",
            label: "How much the logs hold",
            description: "Labby writes down what it does in a log, like a diary. Normal is right for most days. Choose Detailed while you look for a problem, then go back. Quiet keeps only warnings and errors.",
            group: "Logs",
            default: Some(json!("labby=info,rmcp=warn")),
            suggestions: options(&[
                ("labby=warn,rmcp=error", "Quiet"),
                ("labby=info,rmcp=warn", "Normal"),
                ("labby=debug,rmcp=warn", "Detailed"),
            ]),
            effect: Some("Detailed logs fill the log folder faster."),
            ..Explanation::default()
        },
        Explanation {
            key: "log.format",
            label: "Log lines as",
            description: "Labby writes a line for each thing it does. Text is easy to read. JSON is a strict format for programs that collect logs.",
            group: "Logs",
            advanced: true,
            default: Some(json!("text")),
            related: Some("log.filter"),
            ..Explanation::default()
        },
        Explanation {
            key: "output.format",
            label: "Command output",
            description: "This was for the labby command in a terminal. It changes nothing: a command gives readable text, and JSON when you add --json.",
            group: "Not used any more",
            advanced: true,
            default: Some(json!("human")),
            ..Explanation::default()
        },
        Explanation {
            key: "setup.install_android_sdk",
            label: "Install the Android tools during setup",
            description: "The Android tools let an agent control an Android phone. They are a big download, so Labby leaves them out. Turn on and the next labby setup --provision installs them.",
            group: "Setup",
            advanced: true,
            default: Some(json!(false)),
            ..Explanation::default()
        },
        Explanation {
            key: "web.assets_dir",
            label: "Folder with another web app build",
            description: "This is for people who build Labby's web app. Enter the folder with your own build and Labby shows that in place of the one it came with. A folder without an index.html is left out.",
            group: "Development",
            advanced: true,
            for_example: Some("/home/me/labby/apps/web/out"),
            ..Explanation::default()
        },
        Explanation {
            key: "admin.enabled",
            label: "Show the internal audit tool to agents",
            description: "Labby has a tool that checks whether the services built into it are complete. It is for people who build Labby. Turn on to let agents see and use it. Change it in config.toml.",
            group: "Development",
            advanced: true,
            default: Some(json!(false)),
            ..Explanation::default()
        },
        Explanation {
            key: "web.disable_auth",
            label: "Open the web app without signing in",
            description: "Turn on and the pages of Labby's web app open without asking who you are. It is for building Labby on a computer that nobody else can reach. Change it in config.toml.",
            group: "Dangerous",
            advanced: true,
            default: Some(json!(false)),
            effect: Some(
                "Anyone who can reach Labby can open its pages. What Labby keeps still needs a sign-in or a token.",
            ),
            ..Explanation::default()
        },
        Explanation {
            key: "gateway.disable_spawn_guard",
            label: "Let Labby start any program",
            description: "Labby starts only programs it knows, and the ones you added. Turn on to drop that check altogether. It is safer to add the one program you need to the list. Change it in config.toml.",
            group: "Dangerous",
            advanced: true,
            default: Some(json!(false)),
            effect: Some("Anyone who can add a server can run any program as Labby."),
            related: Some("gateway.extra_stdio_commands"),
            ..Explanation::default()
        },
        Explanation {
            key: "auth",
            label: "How people sign in",
            description: "These are the sign-in service, its addresses and its limits. They are only shown here, with secrets hidden. Change them with Labby's setup or in its files.",
            group: "Sign-in",
            advanced: true,
            ..Explanation::default()
        },
        Explanation {
            key: "oauth.machines",
            label: "Computers that finish a sign-in",
            description: "Some apps wait for a sign-in to end on the computer they run on. Labby passes the answer on to the computers in this list. Change them in Settings, under OAuth relay.",
            group: "Sign-in",
            advanced: true,
            ..Explanation::default()
        },
        Explanation {
            key: "protected_mcp_routes",
            label: "Addresses that need a sign-in",
            description: "Labby can give a server, or a few of them, a web address of their own that asks people to sign in first. Change them in Settings, under Surfaces.",
            group: "Reach",
            advanced: true,
            ..Explanation::default()
        },
        Explanation {
            key: "upstream",
            label: "Connected servers",
            description: "These are all the servers that Labby gets tools from, and how it reaches each one. Add and change them on the Gateway page.",
            group: "Servers",
            advanced: true,
            ..Explanation::default()
        },
        Explanation {
            key: "upstream_pending",
            label: "Servers waiting for your yes",
            description: "Labby found these servers in your other apps. It does not use one until you approve it and then switch it on.",
            group: "Servers",
            advanced: true,
            related: Some("gateway_import_mode"),
            ..Explanation::default()
        },
        Explanation {
            key: "upstream_import_tombstones",
            label: "Servers Labby will not add again",
            description: "You removed these servers after Labby had found them in your other apps. It remembers that, so they do not come back by themselves.",
            group: "Servers",
            advanced: true,
            related: Some("gateway_import_mode"),
            ..Explanation::default()
        },
        Explanation {
            key: "services.built_in_upstream_apis_enabled",
            label: "Built-in services",
            description: "This turned the services built into Labby on or off. They are servers of their own now, so this switch does nothing.",
            group: "Not used any more",
            advanced: true,
            default: Some(json!(true)),
            ..Explanation::default()
        },
        Explanation {
            key: "services.tailscale.tailnet",
            label: "Tailscale network",
            description: "This was the name of your Tailscale network, for a service that was built into Labby. Nothing in Labby reads it now.",
            group: "Not used any more",
            advanced: true,
            ..Explanation::default()
        },
        Explanation {
            key: "local_logs.retention_days",
            label: "Days to keep the old log store",
            description: "This was for a log store that Labby no longer has. It changes nothing. Labby keeps its logs in files now.",
            group: "Not used any more",
            advanced: true,
            unit: Some("days"),
            step: Some(1),
            related: Some("log.filter"),
            ..Explanation::default()
        },
        Explanation {
            key: "local_logs.max_bytes",
            label: "Size of the old log store",
            description: "This was for a log store that Labby no longer has. It changes nothing.",
            group: "Not used any more",
            advanced: true,
            unit: Some("bytes"),
            step: Some(1_048_576),
            ..Explanation::default()
        },
        Explanation {
            key: "local_logs.queue_capacity",
            label: "Log lines waiting to be saved",
            description: "This was for a log store that Labby no longer has. It changes nothing.",
            group: "Not used any more",
            advanced: true,
            unit: Some("lines"),
            step: Some(1),
            ..Explanation::default()
        },
        Explanation {
            key: "local_logs.subscriber_capacity",
            label: "Log lines kept for live viewers",
            description: "This was for a log store that Labby no longer has. It changes nothing.",
            group: "Not used any more",
            advanced: true,
            unit: Some("lines"),
            step: Some(1),
            ..Explanation::default()
        },
        Explanation {
            key: "deploy",
            label: "Deploy choices",
            description: "Older versions of Labby could install services on other computers. This one cannot, so nothing reads these choices.",
            group: "Not used any more",
            advanced: true,
            ..Explanation::default()
        },
    ]
}

#[cfg(test)]
mod tests;
