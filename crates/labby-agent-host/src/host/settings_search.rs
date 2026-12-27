//! AHP `sessionConfigCompletions`: search the values of one property that
//! `resolveSessionConfig` offers for a new session.

use ahp_types::commands::{
    SessionConfigCompletionsParams, SessionConfigCompletionsResult, SessionConfigValueItem,
};
use ahp_types::errors::json_rpc_error_codes as rpc_codes;
use ahp_types::state::SessionConfigPropertySchema;
use serde_json::Value;

use super::state::{RpcError, rpc_error};
use crate::map::config::MAX_CHOICES;

/// The values of `property` that match the query, best effort in the agent's
/// own order. `None` for the property is one no new session has.
pub(super) fn search(
    p: &SessionConfigCompletionsParams,
    property: Option<&SessionConfigPropertySchema>,
) -> Result<Value, RpcError> {
    let property = property.ok_or_else(|| {
        rpc_error(
            rpc_codes::INVALID_PARAMS,
            format!("unknown session config property {:?}", p.property),
        )
    })?;
    let query = p.query.as_deref().unwrap_or_default().trim().to_lowercase();
    let labels = property.enum_labels.as_deref().unwrap_or_default();
    let abouts = property.enum_descriptions.as_deref().unwrap_or_default();
    let values = property.r#enum.as_deref().unwrap_or_default();
    let items = values
        .iter()
        .enumerate()
        .filter_map(|(at, value)| {
            let value = value.as_str()?;
            let about = abouts.get(at).filter(|about| !about.is_empty());
            Some(SessionConfigValueItem {
                value: value.to_owned(),
                label: labels.get(at).map_or(value, String::as_str).to_owned(),
                description: about.cloned(),
            })
        })
        .filter(|item| {
            [&item.value, &item.label]
                .into_iter()
                .chain(&item.description)
                .any(|text| text.to_lowercase().contains(&query))
        })
        .take(MAX_CHOICES)
        .collect();
    serde_json::to_value(SessionConfigCompletionsResult { items })
        .map_err(|error| rpc_error(rpc_codes::INTERNAL_ERROR, error.to_string()))
}
