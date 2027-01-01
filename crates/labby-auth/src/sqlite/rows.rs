//! Stable SQLite row-to-domain projections.

use crate::types::{
    AllowedUserRow, AuthorizationCodeRow, AuthorizationRequestRow, BrowserLoginStateRow,
    BrowserSessionRow, NativeAuthorizationResultRow, UpstreamOauthCredentialRow,
    UpstreamOauthStateRow,
};

pub(super) fn row_to_allowed_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<AllowedUserRow> {
    let role: String = row.get(3)?;
    Ok(AllowedUserRow {
        email: row.get(0)?,
        added_by: row.get(1)?,
        created_at: row.get(2)?,
        // The schema CHECK keeps this total; a value outside the vocabulary
        // is a store integrity failure, not a row to skip.
        role: crate::types::AllowedUserRole::parse(&role).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                format!("allowed_users.role `{role}` is outside the vocabulary").into(),
            )
        })?,
    })
}

pub(super) fn row_to_authorization_request(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<AuthorizationRequestRow> {
    Ok(AuthorizationRequestRow {
        state: row.get(0)?,
        client_id: row.get(1)?,
        redirect_uri: row.get(2)?,
        client_state: row.get(3)?,
        native_poll_token_hash: row.get(11)?,
        resource: row.get(10)?,
        scope: row.get(4)?,
        provider_code_verifier: row.get(5)?,
        code_challenge: row.get(6)?,
        code_challenge_method: row.get(7)?,
        created_at: row.get(8)?,
        expires_at: row.get(9)?,
    })
}

pub(super) fn row_to_authorization_code(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<AuthorizationCodeRow> {
    Ok(AuthorizationCodeRow {
        code: row.get(0)?,
        client_id: row.get(1)?,
        subject: row.get(2)?,
        redirect_uri: row.get(3)?,
        resource: row.get(10)?,
        scope: row.get(4)?,
        code_challenge: row.get(5)?,
        code_challenge_method: row.get(6)?,
        provider_refresh_token: row.get(7)?,
        created_at: row.get(8)?,
        expires_at: row.get(9)?,
    })
}

pub(super) fn row_to_browser_session(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<BrowserSessionRow> {
    let binding_json: Option<String> = row.get(6)?;
    let project_binding = binding_json
        .map(|json| {
            serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    6,
                    rusqlite::types::Type::Text,
                    Box::new(error),
                )
            })
        })
        .transpose()?;
    Ok(BrowserSessionRow {
        session_id: row.get(0)?,
        subject: row.get(1)?,
        email: row.get(2)?,
        csrf_token: row.get(3)?,
        created_at: row.get(4)?,
        expires_at: row.get(5)?,
        project_binding,
    })
}

pub(super) fn row_to_browser_login_state(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<BrowserLoginStateRow> {
    Ok(BrowserLoginStateRow {
        state: row.get(0)?,
        return_to: row.get(1)?,
        provider_code_verifier: row.get(2)?,
        created_at: row.get(3)?,
        expires_at: row.get(4)?,
    })
}

pub(super) fn row_to_native_authorization_result(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<NativeAuthorizationResultRow> {
    Ok(NativeAuthorizationResultRow {
        poll_token_hash: row.get(0)?,
        code: row.get(1)?,
        created_at: row.get(2)?,
        expires_at: row.get(3)?,
    })
}

pub(super) fn row_to_upstream_oauth_credentials(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<UpstreamOauthCredentialRow> {
    let refresh_token_present: i64 = row.get(8)?;
    Ok(UpstreamOauthCredentialRow {
        upstream_name: row.get(0)?,
        subject: row.get(1)?,
        client_id: row.get(2)?,
        granted_scopes_json: row.get(3)?,
        token_blob: row.get(4)?,
        token_blob_nonce: row.get(5)?,
        token_received_at: row.get(6)?,
        access_token_expires_at: row.get(7)?,
        refresh_token_present: refresh_token_present != 0,
    })
}

pub(super) fn row_to_upstream_oauth_state(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<UpstreamOauthStateRow> {
    let requested_scopes_json = row.get::<_, String>(6)?;
    let requested_scopes = serde_json::from_str(&requested_scopes_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(UpstreamOauthStateRow {
        upstream_name: row.get(0)?,
        subject: row.get(1)?,
        csrf_token: row.get(2)?,
        pkce_verifier: row.get(3)?,
        expected_issuer: row.get(4)?,
        require_issuer: row.get::<_, i64>(5)? != 0,
        requested_scopes,
        created_at: row.get(7)?,
        expires_at: row.get(8)?,
        token_endpoint: row.get(9)?,
        redirect_uri: row.get(10)?,
    })
}
