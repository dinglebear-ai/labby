#[cfg(feature = "gateway")]
use labby_gateway::upstream::pool::openai_forms;
use rmcp::model::{
    CallToolRequestParams, ElicitRequest, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationSchema, InputRequest, InputRequests, InputRequiredResult, PrimitiveSchemaDefinition,
    RequestStateCodec, SealOptions,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) const DESTRUCTIVE_CONFIRMATION_INPUT: &str = "destructive_confirmation";
/// The answer of a form with a button, and its one value.
const BUTTON_PROPERTY: &str = "decision";
const BUTTON_YES: &str = "yes";
/// Claude may take almost four minutes to bring an answer back, and asks servers
/// to accept one for at least that long after the question.
const CONFIRMATION_TTL: Duration = Duration::from_mins(5);
const MAX_CONFIRMATIONS: usize =
    MAX_CONFIRMATIONS_PER_OWNER * labby_runtime::client_registry::MAX_CLIENTS;
const MAX_CONFIRMATIONS_PER_OWNER: usize = 8;

struct PendingConfirmation {
    binding: String,
    owner: String,
    expires: Instant,
    /// It was asked with a button. The setting can change before the answer.
    button: bool,
}

fn pending_confirmations() -> &'static Mutex<HashMap<String, PendingConfirmation>> {
    static PENDING: OnceLock<Mutex<HashMap<String, PendingConfirmation>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn confirmation_codec() -> Option<&'static RequestStateCodec> {
    static CODEC: OnceLock<Option<RequestStateCodec>> = OnceLock::new();
    CODEC
        .get_or_init(|| {
            let mut key = [0_u8; 32];
            getrandom::fill(&mut key).ok()?;
            RequestStateCodec::new_with_keyring("process", [("process", key)]).ok()
        })
        .as_ref()
}

/// The question for an action that says nothing more about itself. Most action
/// names already start with their service.
pub(crate) fn default_question(service: &str, action: &str) -> String {
    let name = if action.starts_with(&format!("{service}.")) {
        action.to_owned()
    } else {
        format!("{service}.{action}")
    };
    format!("Action `{name}` is destructive and cannot be undone.")
}

pub(crate) enum DestructiveConfirmation {
    Proceed,
    InputRequired(InputRequiredResult),
    Refused,
    /// The person never answered: the client cannot ask, or closed the question.
    NotAsked,
    AtCapacity,
}

/// Apply the 2026-07-28 MRTR elicitation pattern to one destructive tool call.
///
/// The server issues opaque, expiring `requestState` bound to the complete
/// authorization and request context supplied by the caller. A retry consumes
/// that state before validating the response, so mismatches and replays fail
/// closed and cannot execute the destructive operation. `question` is what the
/// person reads.
pub(crate) fn destructive_confirmation(
    request: &CallToolRequestParams,
    question: &str,
    binding: &str,
    owner: &str,
) -> DestructiveConfirmation {
    if shows_buttons(request) {
        let button = button_label(request);
        return ask(request, question.to_owned(), Some(&button), binding, owner);
    }
    let message = format!("{question} Set `confirm` to true to proceed.");
    ask(request, message, None, binding, owner)
}

/// Whether the app shows OpenAI's extended forms, where the answer is a button
/// named after the action instead of a box to tick.
#[cfg(feature = "gateway")]
fn shows_buttons(request: &CallToolRequestParams) -> bool {
    use labby_runtime::mcp_extensions::{McpExtension, enabled};
    enabled(McpExtension::OpenAi)
        && request
            .meta
            .as_ref()
            .and_then(|meta| meta.client_capabilities())
            .is_some_and(|capabilities| openai_forms::supported(&capabilities))
}
#[cfg(not(feature = "gateway"))]
fn shows_buttons(_: &CallToolRequestParams) -> bool {
    false
}

/// What the button that says yes reads: the action's own verb.
fn button_label(request: &CallToolRequestParams) -> String {
    let action = request
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("action"))
        .and_then(Value::as_str)
        // An atomic tool is named after its action.
        .unwrap_or(&request.name);
    if action == "stash.grants.create" {
        return "Share".to_owned();
    }
    let verb = action.rsplit('.').next().unwrap_or(action);
    let mut letters = verb.chars();
    letters.next().map_or_else(
        || "Continue".to_owned(),
        |first| {
            first
                .to_uppercase()
                .chain(letters.map(|letter| if letter == '_' { ' ' } else { letter }))
                .collect()
        },
    )
}

/// The question as a core form with a box to tick.
fn checkbox_form(message: String) -> Option<ElicitRequest> {
    let requested_schema = ElicitationSchema::builder()
        // Not required: a client may leave out a box that nobody ticked, and a
        // missing answer counts as no.
        .property(
            "confirm",
            PrimitiveSchemaDefinition::Boolean(rmcp::model::BooleanSchema::default()),
        )
        .build()
        .ok()?;
    Some(ElicitRequest::new(
        ElicitRequestParams::FormElicitationParams {
            meta: None,
            message,
            requested_schema,
        },
    ))
}

/// The question as an extended form with one button. Its property is required,
/// so the button takes the place of the app's own Accept.
#[cfg(feature = "gateway")]
fn button_form(message: String, button: &str) -> Option<ElicitRequest> {
    openai_forms::extended_form(
        message,
        serde_json::json!({
            "type": "object",
            "properties": {
                (BUTTON_PROPERTY): {
                    "type": "string",
                    "oneOf": [{ "const": BUTTON_YES, "title": button }]
                }
            },
            "required": [BUTTON_PROPERTY],
            "x-openai-accept-options-property": BUTTON_PROPERTY
        }),
    )
}
#[cfg(not(feature = "gateway"))]
fn button_form(_: String, _: &str) -> Option<ElicitRequest> {
    None
}

/// Whether the client shows forms of the core protocol.
pub(crate) fn supports_confirmation(request: &CallToolRequestParams) -> bool {
    request
        .meta
        .as_ref()
        .and_then(|meta| meta.client_capabilities())
        .and_then(|capabilities| capabilities.elicitation)
        .is_some_and(|elicitation| elicitation.supports_form())
}

/// [`destructive_confirmation`] with a MESSAGE of its own. Only the Linux-only
/// `labby cli serve` asks this way.
#[cfg(target_os = "linux")]
pub(crate) fn confirmation(
    request: &CallToolRequestParams,
    message: String,
    binding: &str,
    owner: &str,
) -> DestructiveConfirmation {
    ask(request, message, None, binding, owner)
}

fn ask(
    request: &CallToolRequestParams,
    message: String,
    button: Option<&str>,
    binding: &str,
    owner: &str,
) -> DestructiveConfirmation {
    let asks_with_button = button.is_some();
    // An older client declares only the extension when it shows its forms.
    let older = || {
        request
            .meta
            .as_ref()
            .and_then(|meta| meta.protocol_version())
            .is_none_or(|version| version < rmcp::model::ProtocolVersion::V_2026_07_28)
    };
    if !supports_confirmation(request) && !(asks_with_button && older()) {
        return DestructiveConfirmation::NotAsked;
    }

    let Some(codec) = confirmation_codec() else {
        return DestructiveConfirmation::Refused;
    };
    // Tuple encoding separates both fields without ambiguous delimiters.
    let Ok(associated_data) = serde_json::to_vec(&(owner, binding)) else {
        return DestructiveConfirmation::Refused;
    };

    if let Some(responses) = request.input_responses.as_ref() {
        let Some(state) = request.request_state.as_deref() else {
            return DestructiveConfirmation::Refused;
        };
        let pending = pending_confirmations()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(state);
        let Some(pending) = pending else {
            return DestructiveConfirmation::Refused;
        };
        if pending.expires <= Instant::now()
            || pending.binding != binding
            || pending.owner != owner
            || !codec
                .open_with(state, &associated_data)
                .is_ok_and(|nonce| nonce.len() == 32)
        {
            return DestructiveConfirmation::Refused;
        }
        let answer = responses
            .get(DESTRUCTIVE_CONFIRMATION_INPUT)
            .and_then(|value| serde_json::from_value::<ElicitResult>(value.clone()).ok());
        if answer
            .as_ref()
            .is_some_and(|result| result.action == ElicitationAction::Cancel)
        {
            return DestructiveConfirmation::NotAsked;
        }
        let accepted = answer.is_some_and(|result| {
            result.action == ElicitationAction::Accept
                && result.content.as_ref().is_some_and(|content| {
                    if pending.button {
                        content.get(BUTTON_PROPERTY).and_then(Value::as_str) == Some(BUTTON_YES)
                    } else {
                        content.get("confirm").and_then(Value::as_bool) == Some(true)
                    }
                })
        });
        return if accepted {
            DestructiveConfirmation::Proceed
        } else {
            DestructiveConfirmation::Refused
        };
    }

    let Some(form) = (match button {
        Some(button) => button_form(message, button),
        None => checkbox_form(message),
    }) else {
        return DestructiveConfirmation::Refused;
    };
    let requests = InputRequests::from([(
        DESTRUCTIVE_CONFIRMATION_INPUT.to_string(),
        InputRequest::Elicitation(form),
    )]);
    let mut nonce = [0_u8; 32];
    if getrandom::fill(&mut nonce).is_err() {
        return DestructiveConfirmation::Refused;
    }
    let state = codec.seal_with(
        &nonce,
        &SealOptions::new()
            .associated_data(&associated_data)
            .ttl(CONFIRMATION_TTL),
    );
    let now = Instant::now();
    let mut pending = pending_confirmations()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pending.retain(|_, value| value.expires > now);
    let owner_count = pending
        .values()
        .filter(|value| value.owner == owner)
        .count();
    if pending.len() >= MAX_CONFIRMATIONS || owner_count >= MAX_CONFIRMATIONS_PER_OWNER {
        return DestructiveConfirmation::AtCapacity;
    }
    pending.insert(
        state.clone(),
        PendingConfirmation {
            binding: binding.to_owned(),
            owner: owner.to_owned(),
            expires: now + CONFIRMATION_TTL,
            button: asks_with_button,
        },
    );
    let mut result = InputRequiredResult::from_input_requests(requests);
    result.request_state = Some(state);
    DestructiveConfirmation::InputRequired(result)
}

#[cfg(test)]
mod tests;
