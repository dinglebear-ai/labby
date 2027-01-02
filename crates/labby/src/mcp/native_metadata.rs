//! Stable display metadata for Labby-owned descriptors only.

use std::sync::LazyLock;

use base64::Engine as _;
use labby_runtime::catalog_notify::SUBSCRIBABLE_META_KEY;
use rmcp::model::{Annotations, Icon, Prompt, Resource, ResourceTemplate, Role, Tool};

/// Labby's display title, shared by `serverInfo` and its Server Card.
pub(crate) const LABBY_TITLE: &str = "Labby";
/// Labby's description, shared by `serverInfo` and its Server Card.
pub(crate) const LABBY_DESCRIPTION: &str = "Discover and run MCP tools, use skills and share files from one gateway with Claude and Codex chats.";
/// Labby's source repository, shared by `serverInfo` and its Server Card.
pub(crate) const LABBY_REPOSITORY_URL: &str = "https://github.com/dinglebear-ai/labby";

/// Labby's own mark. The PNG comes first, since every client has to support PNG,
/// then the SVG, which stays sharp at any size.
pub(crate) fn server_icons() -> Vec<Icon> {
    static ICONS: LazyLock<Vec<Icon>> = LazyLock::new(|| {
        vec![
            tile(include_bytes!("assets/icons/labby.png")),
            Icon::new(data_url(
                "image/svg+xml",
                include_bytes!("assets/icons/labby.svg"),
            ))
            .with_mime_type("image/svg+xml")
            .with_sizes(vec!["any".to_owned()]),
        ]
    });
    ICONS.clone()
}

fn title(name: &str) -> String {
    name.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| match word {
            "api" => "API".to_owned(),
            "mcp" => "MCP".to_owned(),
            "ui" => "UI".to_owned(),
            "codemode" => "Code Mode".to_owned(),
            _ => {
                let mut characters = word.chars();
                characters.next().map_or_else(String::new, |first| {
                    first.to_uppercase().collect::<String>() + characters.as_str()
                })
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The icons of Labby's own tools, by tool name: Lucide glyphs (ISC) on
/// Labby's tile. PNG, because every client that shows icons must show PNG.
const TOOL_ICONS: &[(&str, &[u8])] = &[
    ("access", include_bytes!("assets/icons/access.png")),
    ("add_server", include_bytes!("assets/icons/add_server.png")),
    ("artifacts", include_bytes!("assets/icons/artifacts.png")),
    ("browser", include_bytes!("assets/icons/browser.png")),
    ("codemode", include_bytes!("assets/icons/codemode.png")),
    (
        "codemode_read",
        include_bytes!("assets/icons/codemode_read.png"),
    ),
    (
        "codemode_ui",
        include_bytes!("assets/icons/codemode_ui.png"),
    ),
    ("discover", include_bytes!("assets/icons/discover.png")),
    ("doctor", include_bytes!("assets/icons/doctor.png")),
    ("gateway", include_bytes!("assets/icons/gateway.png")),
    (
        "gateway_status",
        include_bytes!("assets/icons/gateway_status.png"),
    ),
    ("lab_admin", include_bytes!("assets/icons/lab_admin.png")),
    (
        "labby_mentions",
        include_bytes!("assets/icons/mentions.png"),
    ),
    (
        "labby_open_file",
        include_bytes!("assets/icons/open_file.png"),
    ),
    ("mcp_app", include_bytes!("assets/icons/mcp_app.png")),
    ("messages", include_bytes!("assets/icons/messages.png")),
    (
        "oauth_relay",
        include_bytes!("assets/icons/oauth_relay.png"),
    ),
    (
        "server_logs",
        include_bytes!("assets/icons/server_logs.png"),
    ),
    ("settings", include_bytes!("assets/icons/settings.png")),
    ("setup", include_bytes!("assets/icons/setup.png")),
    (
        "skill_sources",
        include_bytes!("assets/icons/skill_sources.png"),
    ),
    ("skills", include_bytes!("assets/icons/skills.png")),
    ("snippets", include_bytes!("assets/icons/snippets.png")),
    ("stash", include_bytes!("assets/icons/stash.png")),
];

/// The icon of one of Labby's own tools. An atomic tool, such as
/// `stash.list`, has its service's icon, and a tool without one has Labby's.
pub(crate) fn tool_icon(name: &str) -> Icon {
    static ICONS: LazyLock<std::collections::HashMap<&'static str, Icon>> = LazyLock::new(|| {
        TOOL_ICONS
            .iter()
            .map(|(name, png)| (*name, tile(png)))
            .collect()
    });
    static LABBY: LazyLock<Icon> = LazyLock::new(|| tile(include_bytes!("assets/icons/labby.png")));
    let service = name.split('.').next().unwrap_or(name);
    ICONS.get(service).unwrap_or(&LABBY).clone()
}

fn tile(png: &[u8]) -> Icon {
    Icon::new(data_url("image/png", png))
        .with_mime_type("image/png")
        .with_sizes(vec!["64x64".to_owned()])
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

/// Add native display metadata without replacing an authored title or icon.
pub(crate) fn native_tool(mut tool: Tool) -> Tool {
    tool.title.get_or_insert_with(|| title(&tool.name));
    tool.icons
        .get_or_insert_with(|| vec![tool_icon(&tool.name)]);
    tool
}

/// Add native display metadata to a locally authored prompt.
pub(crate) fn native_prompt(mut prompt: Prompt) -> Prompt {
    prompt.title.get_or_insert_with(|| title(&prompt.name));
    prompt
}

/// Add native display metadata to a locally authored resource: a title, for
/// whom it is, how much it matters, and whether an app can follow it. Whoever
/// knows more about a resource says it before or after.
pub(crate) fn native_resource(mut resource: Resource) -> Resource {
    resource.title.get_or_insert_with(|| title(&resource.name));
    if resource.annotations.is_none() {
        resource.annotations = Some(hints(&resource.uri));
    }
    let said = |meta: &rmcp::model::MetaObject| meta.0.contains_key(SUBSCRIBABLE_META_KEY);
    // The `_meta` of a skill is its author's.
    if !resource.uri.starts_with("skill://") && !resource.meta.as_ref().is_some_and(said) {
        mark_subscribable(&mut resource, false);
    }
    resource
}

/// Say in `resource` whether an app that subscribes to it is told of changes.
pub(crate) fn mark_subscribable(resource: &mut Resource, subscribable: bool) {
    resource
        .meta
        .get_or_insert_default()
        .0
        .insert(SUBSCRIBABLE_META_KEY.to_owned(), subscribable.into());
}

/// Hints for what is part of the program. Such a resource last changed when
/// this Labby started, as far as an app that read it before can tell: the file
/// of a newer version can be older than that read.
fn hints(uri: &str) -> Annotations {
    let (audience, priority, built_in) = match uri {
        "lab://catalog" => (Role::Assistant, 0.5, true),
        uri if uri.starts_with("lab://contracts/") => (Role::Assistant, 0.2, true),
        uri if uri.starts_with("lab://") && uri.ends_with("/actions") => {
            (Role::Assistant, 0.4, true)
        }
        // Pages that an app opens for the person.
        uri if uri.starts_with("ui://") => (Role::User, 0.1, true),
        // Skills can be edited while Labby runs, and do not say when they were.
        _ => (Role::Assistant, 0.5, false),
    };
    let mut hints = Annotations::default()
        .with_audience(vec![audience])
        .with_priority(priority);
    hints.last_modified = built_in.then(|| started().to_string());
    hints
}

fn started() -> jiff::Timestamp {
    static STARTED: LazyLock<jiff::Timestamp> = LazyLock::new(|| {
        // Whole seconds: nobody compares these more closely.
        let now = jiff::Timestamp::now().as_second();
        jiff::Timestamp::from_second(now).unwrap_or_default()
    });
    *STARTED
}

/// Add native display metadata to a locally authored resource template.
pub(crate) fn native_resource_template(mut template: ResourceTemplate) -> ResourceTemplate {
    template.title.get_or_insert_with(|| title(&template.name));
    template
}
