//! The prompt that runs one action of one of Labby's own services.

use labby_primitives::action::ActionSpec;
use rmcp::model::{CompletionInfo, GetPromptResult, Prompt, PromptArgument};
use serde_json::Map;

use super::{
    Arguments, RUN_ACTION, Reach, argument, catalog, invalid, object_argument, short, suggestions,
    unknown, user_message,
};
use crate::dispatch::error::ToolError;
use crate::mcp::context::{
    auth_context_from_extensions, propagated_caller_auth, resolve_caller_authorization,
    tool_execute_builtin_action_allowed, tool_execute_scope_allowed,
};
use crate::registry::RegisteredService;

pub(super) fn prompt() -> Prompt {
    Prompt::new(
        RUN_ACTION,
        Some("Run an action of Labby itself, such as checking its servers or saving a file. Leave the action out to see what a service can do."),
        Some(vec![
            PromptArgument::new("service")
                .with_description("Part of Labby, such as gateway or stash")
                .with_required(true),
            PromptArgument::new("action")
                .with_description("What to do. Leave it out to see the choices")
                .with_required(false),
            PromptArgument::new("params")
                .with_description("Details for the action, as a JSON object")
                .with_required(false),
        ]),
    )
    .with_title("Run a Labby action")
}

impl<'a> Reach<'a> {
    /// The services the caller can reach, each with at least one action they
    /// may use.
    pub(super) fn services(&self) -> Vec<&'a RegisteredService> {
        self.server
            .registry
            .services()
            .iter()
            .filter(|service| {
                self.doors.contains_key(service.name) && !self.actions(service).is_empty()
            })
            .collect()
    }

    /// The gates that single services have beside the admin one.
    fn may_use(&self, service: &str, action: &str) -> bool {
        let execute =
            tool_execute_scope_allowed(auth_context_from_extensions(&self.context.extensions));
        match service {
            "stash" => {
                use labby_primitives::access::Capability;
                let reads = crate::dispatch::file_stash::required_capability(action)
                    .is_none_or(|needed| needed == Capability::ScopeRead);
                (execute || reads)
                    && self
                        .server
                        .file_stash_service()
                        .check_loadout(action)
                        .is_ok()
            }
            // A loadout that lists its snippets takes no new ones.
            "snippets"
                if self.server.route_scope.only_snippets().is_some()
                    && matches!(action, "snippets.create" | "snippets.promote") =>
            {
                false
            }
            "snippets" => {
                execute
                    || !matches!(
                        action,
                        "snippets.exec" | "snippets.test" | "snippets.create"
                    )
            }
            #[cfg(feature = "skills")]
            "artifacts" => {
                !action.starts_with("artifacts.")
                    || self
                        .server
                        .skill_library_http_action_allowed(self.context, action)
            }
            _ => true,
        }
    }

    fn actions(&self, service: &'a RegisteredService) -> Vec<&'a ActionSpec> {
        let caller = resolve_caller_authorization(
            auth_context_from_extensions(&self.context.extensions),
            self.server.absent_auth_trust(),
            propagated_caller_auth(Some(&self.context.meta)),
        );
        service
            .actions
            .iter()
            .filter(|action| {
                tool_execute_builtin_action_allowed(service, action.name, &caller)
                    && self.may_use(service.name, action.name)
            })
            .collect()
    }
}

pub(super) fn get(reach: &Reach<'_>, arguments: &Arguments) -> Result<GetPromptResult, ToolError> {
    if !arguments.contains_key("service") {
        return Err(ToolError::MissingParam {
            message: format!("Prompt `{RUN_ACTION}` requires argument `service`."),
            param: "service".to_owned(),
        });
    }
    let name = argument(arguments, "service")
        .ok_or_else(|| invalid("service", "`service` must not be empty.".to_owned()))?;
    let services = reach.services();
    let Some(service) = services.iter().find(|service| service.name == name) else {
        let names: Vec<String> = services
            .iter()
            .map(|service| format!("`{}`", service.name))
            .collect();
        return Err(invalid(
            "service",
            format!(
                "Labby has no service `{name}` that you can use here. You can use {}.",
                names.join(", ")
            ),
        ));
    };
    let actions = reach.actions(service);
    let Some(typed) = argument(arguments, "action") else {
        return Ok(choices(reach, service, &actions));
    };
    let params = object_argument(arguments, "params")?;
    let bare = typed
        .strip_prefix(service.name)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(typed);
    let Some(action) = actions
        .iter()
        .find(|action| action.name == typed)
        .or_else(|| actions.iter().find(|action| action.name == bare))
    else {
        return Err(unknown(
            "action",
            &format!("`{}` action", service.name),
            typed,
            actions.iter().map(|action| action.name),
        ));
    };

    let mut text = format!(
        "Run `{}` of Labby's `{}` service.\n\n{}\n",
        action.name, service.name, action.description
    );
    if action.destructive {
        text.push_str("It is marked as destructive.\n");
    }
    if !action.params.is_empty() {
        text.push_str("\nParameters:\n");
        text.push_str(&catalog(action.params.iter().map(|param| {
            format!(
                "`{}` ({}, {}): {}",
                param.name,
                param.ty,
                if param.required {
                    "required"
                } else {
                    "optional"
                },
                param.description
            )
        })));
    }
    let missing: Vec<String> = action
        .params
        .iter()
        .filter(|param| param.required && !params.contains_key(param.name))
        .map(|param| format!("`{}`", param.name))
        .collect();
    if !missing.is_empty() {
        text.push_str(&format!(
            "\nStill needed: {}. Take them from our chat, or ask me.\n",
            missing.join(", ")
        ));
    }
    text.push('\n');
    text.push_str(&reach.call_text(service.name, action.name, &params));
    Ok(user_message(
        format!("Run {} {}", service.name, action.name),
        text,
    ))
}

fn choices(
    reach: &Reach<'_>,
    service: &RegisteredService,
    actions: &[&ActionSpec],
) -> GetPromptResult {
    let rows = actions.iter().map(|action| {
        format!(
            "`{}`{}: {}",
            action.name,
            if action.destructive {
                " (destructive)"
            } else {
                ""
            },
            short(action.description)
        )
    });
    let mut example = Map::new();
    example.insert("action".to_owned(), "<name of the action>".into());
    let text = format!(
        "Help me use Labby's `{}` service: {}\n\nIt can do this:\n{}\nIf our chat already says what I want, pick the action that does it. Otherwise tell me briefly what is possible and ask.\n\nRead an action's parameters before you use it. {}",
        service.name,
        service.description,
        catalog(rows),
        reach.call_text(service.name, "schema", &example)
    );
    user_message(format!("What {} can do", service.name), text)
}

pub(super) fn suggest_services(reach: &Reach<'_>, typed: &str) -> CompletionInfo {
    suggestions(
        reach
            .services()
            .into_iter()
            .map(|service| (service.name.to_owned(), service.name.to_owned())),
        typed,
    )
}

/// Actions of the chosen service only. An app that does not say which service
/// was chosen gets every action, since leaving them out would look like there
/// are none.
pub(super) fn suggest_actions(
    reach: &Reach<'_>,
    typed: &str,
    service: Option<&String>,
) -> CompletionInfo {
    let chosen = service
        .map(|service| service.trim())
        .filter(|service| !service.is_empty());
    suggestions(
        reach
            .services()
            .into_iter()
            .filter(|service| chosen.is_none_or(|chosen| service.name == chosen))
            .flat_map(|service| reach.actions(service))
            .map(|action| (action.name.to_owned(), action.name.to_owned())),
        typed,
    )
}
