//! Skills as prompts: one general entry, and one for each pinned skill.

#[cfg(feature = "gateway")]
use labby_runtime::skills::parse_skill_uri;
use labby_runtime::skills::wire::SkillEntry;
use rmcp::model::{CompletionInfo, GetPromptResult, Prompt, PromptArgument};
#[cfg(feature = "gateway")]
use rmcp::model::{ReadResourceResult, ResourceContents};

use super::{
    Arguments, Reach, SUGGESTION_WAIT, USE_SKILL, argument, catalog, invalid, no_suggestions,
    short, suggestions, unknown, user_message,
};
use crate::dispatch::error::ToolError;
use crate::skills::facade::{
    SkillRegistryContext, VisibleSkillContent, VisibleSkillFile, first_party_skill_listing,
    read_visible_skill_file, skill_listing_within,
};

/// A longer `SKILL.md` is read by the agent instead of pasted into the chat.
const MAX_INLINE_BYTES: usize = 100 * 1024;
/// How many of a skill's other files the prompt names.
const MAX_FILES: usize = 50;

fn task_argument() -> PromptArgument {
    PromptArgument::new("task")
        .with_description("What to do with it")
        .with_required(false)
}

pub(super) fn prompt() -> Prompt {
    Prompt::new(
        USE_SKILL,
        Some("Have the agent follow one of your skills. Leave the skill out to choose from the list."),
        Some(vec![
            PromptArgument::new("skill")
                .with_description("Name of the skill. Leave it out to see them all")
                .with_required(false),
            task_argument(),
        ]),
    )
    .with_title("Use a skill")
}

fn name(entry: &SkillEntry) -> &str {
    entry
        .frontmatter
        .get("name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&entry.uri)
}

fn description(entry: &SkillEntry) -> &str {
    entry
        .frontmatter
        .get("description")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

pub(super) async fn registry(reach: &Reach<'_>) -> Result<SkillRegistryContext, ToolError> {
    if !reach.can_read_skills() {
        return Err(ToolError::Forbidden {
            message: "Reading skills is not allowed here".to_owned(),
            required_scopes: vec!["lab:read".to_owned()],
        });
    }
    #[allow(unused_mut, reason = "only a gateway answers linked Labbys")]
    let mut registry = reach.server.skill_registry_context(reach.context).await?;
    // A linked Labby that waits for this answer is not asked for its own.
    #[cfg(feature = "gateway")]
    {
        let via = labby_gateway::upstream::pool::linked_wire::marked_via(Some(&reach.context.meta));
        if !via.is_empty()
            && let Some(pool) = reach.server.current_upstream_pool().await
        {
            let (mut names, links) = pool.split_links(None, &via).await;
            names.extend(links);
            registry = registry.asking_only(&names);
        }
    }
    Ok(registry)
}

/// The skills the caller can list, without those the app has installed itself,
/// and whether the connected servers have all had their turn. When one is slow
/// this is what this Labby has itself, while the full list goes on loading.
async fn list(reach: &Reach<'_>) -> Result<(Vec<SkillEntry>, bool), ToolError> {
    let registry = registry(reach).await?;
    let (skills, complete) = match skill_listing_within(&registry, SUGGESTION_WAIT).await? {
        Some(listing) => (listing.skills, true),
        None => (first_party_skill_listing(&registry).skills, false),
    };
    Ok((without_installed(reach, skills), complete))
}

fn without_installed(reach: &Reach<'_>, mut skills: Vec<SkillEntry>) -> Vec<SkillEntry> {
    if reach.server.route_runtime.hide_bundled_skills {
        skills.retain(|skill| !crate::skills::is_bundled_skill_uri(&skill.uri));
    }
    skills
}

/// What to fill in for each skill: its name, or its address where two skills
/// share a name.
fn labels(skills: &[SkillEntry]) -> Vec<(String, String)> {
    skills
        .iter()
        .map(|skill| {
            let own = name(skill);
            let shared = skills.iter().filter(|other| name(other) == own).count() > 1;
            let value = if shared { &skill.uri } else { own };
            (own.to_owned(), value.to_owned())
        })
        .collect()
}

pub(super) async fn suggest(reach: &Reach<'_>, typed: &str) -> CompletionInfo {
    let Ok((skills, _)) = list(reach).await else {
        return no_suggestions();
    };
    let rows = labels(&skills);
    if typed.trim().starts_with("skill://") {
        return suggestions(
            skills
                .into_iter()
                .map(|skill| (skill.uri.clone(), skill.uri)),
            typed,
        );
    }
    suggestions(rows, typed)
}

pub(super) async fn get(
    reach: &Reach<'_>,
    arguments: &Arguments,
) -> Result<GetPromptResult, ToolError> {
    let task = argument(arguments, "task");
    let Some(wanted) = argument(arguments, "skill") else {
        return choices(reach, task).await;
    };
    if wanted.starts_with("skill://") {
        return render(reach, wanted, task).await;
    }
    let (skills, complete) = list(reach).await?;
    let mut found: Vec<&SkillEntry> = skills
        .iter()
        .filter(|skill| name(skill) == wanted)
        .collect();
    if found.is_empty() {
        found = skills
            .iter()
            .filter(|skill| name(skill).eq_ignore_ascii_case(wanted))
            .collect();
    }
    match found.as_slice() {
        [skill] => render(reach, &skill.uri, task).await,
        [] => {
            // A bundled skill that the app hides can still be asked for.
            let registry = registry(reach).await?;
            if let Some(skill) = first_party_skill_listing(&registry)
                .skills
                .iter()
                .find(|skill| name(skill) == wanted)
            {
                return render(reach, &skill.uri, task).await;
            }
            if !complete {
                return Err(ToolError::Sdk {
                    sdk_kind: "timeout".to_owned(),
                    message: format!(
                        "Labby itself has no skill named `{wanted}`, and not every connected server has answered yet. Try again in a moment."
                    ),
                });
            }
            Err(unknown("skill", "skill", wanted, skills.iter().map(name)))
        }
        several => Err(invalid(
            "skill",
            format!(
                "Several skills are named `{wanted}`. Use the address of the one you mean: {}.",
                several
                    .iter()
                    .map(|skill| format!("`{}`", skill.uri))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

async fn choices(reach: &Reach<'_>, task: Option<&str>) -> Result<GetPromptResult, ToolError> {
    let (skills, complete) = list(reach).await?;
    if skills.is_empty() && !complete {
        return Err(ToolError::Sdk {
            sdk_kind: "timeout".to_owned(),
            message: "The connected servers have not answered yet. Try again in a moment."
                .to_owned(),
        });
    }
    if skills.is_empty() {
        return Ok(user_message(
            "Use a skill".to_owned(),
            "I wanted to use a skill, but Labby has none that I can open here. Tell me so."
                .to_owned(),
        ));
    }
    let rows = skills.iter().map(|skill| {
        format!(
            "`{}` ({}): {}",
            name(skill),
            skill.uri,
            short(description(skill))
        )
    });
    let ask = match task {
        Some(task) => {
            format!("I want to do this with one of my skills:\n\n{task}\n\nPick the skill that fits it best, read it and follow it. If none fits, say so.")
        }
        None => "Help me pick one of my skills. If our chat already shows what I need, read the skill that fits and follow it. Otherwise suggest a few that could help and ask me."
            .to_owned(),
    };
    let missing = if complete {
        ""
    } else {
        "\nA connected server has not answered yet, so skills from there are missing. Tell me so.\n"
    };
    Ok(user_message(
        "Choose a skill".to_owned(),
        format!(
            "{ask}\n\nMy skills:\n{}{missing}\n{}",
            catalog(rows),
            how_to_read(reach, "the skill's address")
        ),
    ))
}

fn how_to_read(reach: &Reach<'_>, what: &str) -> String {
    match reach.code_mode_tool {
        Some(tool) => format!(
            "To read {what}, call Labby's `{tool}` tool with `async () => codemode.readSkill(\"skill://…\")`, or read it as an MCP resource."
        ),
        None => format!("To read {what}, use it as the address of an MCP resource of Labby."),
    }
}

/// Read the file as `resources/read` of its address would, so that what an
/// interceptor refuses or takes out there is not shown here either.
async fn read_file(
    reach: &Reach<'_>,
    registry: &SkillRegistryContext,
    uri: &str,
) -> Result<VisibleSkillFile, ToolError> {
    #[cfg(feature = "gateway")]
    {
        let refused = |error: rmcp::ErrorData| {
            crate::mcp::interceptors::native_refusal(&error)
                .unwrap_or_else(|| ToolError::internal_message(error.message.to_string()))
        };
        let request = rmcp::model::ReadResourceRequestParams::new(uri);
        let call = reach
            .server
            .intercept_resource(&request, reach.context)
            .await
            .map_err(refused)?;
        let mut file = read_visible_skill_file(registry, uri).await?;
        if let VisibleSkillContent::Text(text) = &mut file.content {
            let sent = ReadResourceResult::new(vec![ResourceContents::text(text.as_str(), uri)]);
            let shown =
                crate::mcp::interceptors::respond_result(call.as_ref(), sent, reach.context)
                    .await
                    .map_err(refused)?;
            *text = match shown.contents.into_iter().next() {
                Some(ResourceContents::TextResourceContents { text, .. }) => text,
                _ => String::new(),
            };
        }
        Ok(file)
    }
    #[cfg(not(feature = "gateway"))]
    {
        let _ = reach;
        read_visible_skill_file(registry, uri).await
    }
}

async fn render(
    reach: &Reach<'_>,
    uri: &str,
    task: Option<&str>,
) -> Result<GetPromptResult, ToolError> {
    let registry = registry(reach).await?;
    let file = read_file(reach, &registry, uri).await?;
    if file.uri != file.skill_uri {
        return Err(invalid(
            "skill",
            format!(
                "`{uri}` is a file of a skill. Use the skill itself: `{}`.",
                file.skill_uri
            ),
        ));
    }
    let entry = crate::skills::facade::visible_skill_entry(&registry, uri).await?;
    let name = entry.as_ref().map_or(uri, name);
    let ask = match task {
        Some(task) => format!("Use the skill `{name}` to do this:\n\n{task}"),
        None => format!(
            "Use the skill `{name}`. Apply it to what we are working on. If that isn't clear, ask me what to do with it."
        ),
    };
    let body = match &file.content {
        VisibleSkillContent::Text(text) if text.len() <= MAX_INLINE_BYTES => {
            format!("The skill ({uri}):\n\n<skill>\n{}\n</skill>", text.trim())
        }
        _ => format!("The skill is long, so read it first: {uri}"),
    };
    let files: Vec<&str> = entry
        .iter()
        .filter_map(|entry| entry.resources.as_ref())
        .flatten()
        .map(|resource| resource.uri.as_str())
        .filter(|file| *file != uri)
        .collect();
    let mut text = format!("{ask}\n\n{body}");
    if !files.is_empty() {
        text.push_str("\n\nIts other files, for when the skill asks for them:\n");
        text.push_str(&catalog(
            files.iter().take(MAX_FILES).map(|file| (*file).to_owned()),
        ));
        if files.len() > MAX_FILES {
            text.push_str(&format!("- …and {} more.\n", files.len() - MAX_FILES));
        }
    }
    text.push_str("\n\n");
    text.push_str(&how_to_read(reach, "a file of the skill"));
    Ok(user_message(format!("Use the skill {name}"), text))
}

/// The menu name of a pinned skill. It comes from the setting alone, so it does
/// not change with what the caller can see or which servers answer.
#[cfg(feature = "gateway")]
pub(super) fn pinned_name(item: labby_runtime::gateway_config::PromptMenuItem<'_>) -> String {
    use labby_runtime::gateway_config::PromptMenuItem;
    match item {
        PromptMenuItem::Skill(name) | PromptMenuItem::Snippet(name) => format!("skill-{name}"),
        PromptMenuItem::SkillUri(uri) => {
            let Ok(parsed) = parse_skill_uri(uri) else {
                return "skill-".to_owned();
            };
            let path = parsed.path();
            let path = path
                .strip_suffix("/SKILL.md")
                .unwrap_or(path)
                .replace('/', "-");
            if parsed.origin() == "labby" {
                format!("skill-{path}")
            } else {
                format!("skill-{}-{path}", parsed.origin())
            }
        }
    }
}

/// The pinned skill, if the caller can open it and its server answers in time.
#[cfg(feature = "gateway")]
pub(super) async fn pinned_entry(
    registry: &SkillRegistryContext,
    item: labby_runtime::gateway_config::PromptMenuItem<'_>,
    wait: std::time::Duration,
) -> Option<SkillEntry> {
    use labby_runtime::gateway_config::PromptMenuItem;
    let found = match item {
        PromptMenuItem::Snippet(_) => return None,
        PromptMenuItem::Skill(wanted) => {
            // The skill folder wins over a library skill of the same name.
            let own = format!("skill://labby/{wanted}/SKILL.md");
            if let Ok(Some(skill)) =
                crate::skills::facade::visible_skill_entry(registry, &own).await
            {
                return Some(skill);
            }
            return first_party_skill_listing(registry)
                .skills
                .into_iter()
                .find(|skill| name(skill) == wanted);
        }
        PromptMenuItem::SkillUri(uri) => {
            tokio::time::timeout(
                wait,
                crate::skills::facade::visible_skill_entry(registry, uri),
            )
            .await
        }
    };
    match found {
        Ok(Ok(entry)) => entry,
        Ok(Err(error)) => {
            tracing::debug!(
                kind = error.kind(),
                "pinned skill left out of the prompt menu"
            );
            None
        }
        Err(_) => {
            tracing::debug!(kind = "timeout", "pinned skill left out of the prompt menu");
            None
        }
    }
}

#[cfg(feature = "gateway")]
pub(super) fn pinned(
    item: labby_runtime::gateway_config::PromptMenuItem<'_>,
    skill: &SkillEntry,
) -> Prompt {
    Prompt::new(
        pinned_name(item),
        Some(short(description(skill))),
        Some(vec![task_argument()]),
    )
    .with_title(format!("Skill: {}", name(skill)))
}

#[cfg(feature = "gateway")]
pub(super) async fn get_pinned(
    reach: &Reach<'_>,
    item: labby_runtime::gateway_config::PromptMenuItem<'_>,
    arguments: &Arguments,
) -> Result<Option<GetPromptResult>, ToolError> {
    use labby_runtime::gateway_config::PromptMenuItem;
    let task = argument(arguments, "task");
    // The address is read directly, so that a server that is down gives its own
    // error in place of "no such prompt".
    let uri = match item {
        PromptMenuItem::SkillUri(uri) => uri.to_owned(),
        _ => {
            let registry = registry(reach).await?;
            match pinned_entry(&registry, item, SUGGESTION_WAIT).await {
                Some(skill) => skill.uri,
                None => return Ok(None),
            }
        }
    };
    render(reach, &uri, task).await.map(Some)
}
