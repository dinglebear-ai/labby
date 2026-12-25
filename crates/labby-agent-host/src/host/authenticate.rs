//! AHP `authenticate`: a client hands the host a token for a resource that the
//! host asked it to sign in to.
//!
//! This host asks for none. Agents run under the owner's Labby accounts or
//! their own login, so no agent lists a protected resource, no MCP server's
//! sign-in goes through a client, and `auth/required` is never sent. A token is
//! refused with that reason, and neither kept nor repeated in an answer.

use ahp_types::commands::{AuthenticateParams, AuthenticateTarget};
use ahp_types::errors::json_rpc_error_codes as rpc_codes;
use serde_json::Value;

use super::state::{RpcError, rpc_error};

/// Why a sign-in is refused. The text never holds anything the client sent: a
/// token can be in the wrong field.
pub(super) fn refusal(raw: &Value) -> RpcError {
    let why = match serde_json::from_value::<AuthenticateParams>(raw.clone()) {
        // Not serde's own words, which can quote the token.
        Err(_) => {
            "invalid params: authenticate takes {channel, resource, token} as strings, with optional expiresIn, scopes, target and accountId"
        }
        Ok(p) if p.channel != ahp_types::common::ROOT_RESOURCE_URI => {
            "authenticate goes to the ahp-root:// channel"
        }
        Ok(p) if p.resource.is_empty() => "resource is required",
        Ok(p) if p.expires_in.is_some_and(|seconds| seconds < 1) => {
            "expiresIn must be a positive number of seconds"
        }
        Ok(p) if p.account_id.as_deref() == Some("") => "accountId must not be empty",
        Ok(p) => match p.target {
            None => {
                "this host asks for no sign-in: agents run under a Labby account or their own login, so add or renew the account in Labby"
            }
            Some(AuthenticateTarget::McpServer(_)) => {
                "no MCP server of this session asks a client to sign in"
            }
            Some(AuthenticateTarget::Unknown(_)) => "unknown kind of sign-in target",
        },
    };
    rpc_error(rpc_codes::INVALID_PARAMS, why)
}
