//! Tenant-qualified Gateway runtime identity and redacted credential custody.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamCredentialStatus {
    Active,
    Revoked,
}

/// Metadata only: secret bytes remain in the host credential store.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TeamCredentialBinding {
    pub binding_id: String,
    pub team_id: String,
    pub upstream_name: String,
    pub custodian_principal_id: String,
    pub generation: u64,
    pub rotated_at_millis: u64,
    pub status: TeamCredentialStatus,
}

impl TeamCredentialBinding {
    #[must_use]
    pub const fn usable(&self, expected_generation: u64) -> bool {
        matches!(self.status, TeamCredentialStatus::Active)
            && self.generation == expected_generation
    }

    /// Reject malformed metadata before it can become a cache or policy key.
    /// Secret material is intentionally absent from this projection.
    pub fn validate(&self) -> bool {
        self.generation > 0
            && self.rotated_at_millis > 0
            && [
                self.binding_id.as_str(),
                self.team_id.as_str(),
                self.upstream_name.as_str(),
                self.custodian_principal_id.as_str(),
            ]
            .into_iter()
            .all(|value| {
                !value.is_empty()
                    && value.trim() == value
                    && value.len() <= 256
                    && !value.chars().any(char::is_control)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_projection_contains_no_secret_material() {
        let binding = TeamCredentialBinding {
            binding_id: "b".into(),
            team_id: "a".into(),
            upstream_name: "u".into(),
            custodian_principal_id: "p".into(),
            generation: 3,
            rotated_at_millis: 4,
            status: TeamCredentialStatus::Active,
        };
        let json = serde_json::to_string(&binding).unwrap();
        assert!(!json.contains("token"));
        assert!(binding.usable(3));
        assert!(!binding.usable(2));
        assert!(binding.validate());
        assert!(serde_json::from_str::<TeamCredentialBinding>(
            r#"{"binding_id":"b","team_id":"a","upstream_name":"u","custodian_principal_id":"p","generation":3,"rotated_at_millis":4,"status":"active","token":"secret"}"#
        )
        .is_err());
    }
}
