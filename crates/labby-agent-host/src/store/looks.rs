//! What agents said of the sessions they would start, so that a restarted host
//! shows it before it has asked again. It names what a person's plan offers, so
//! it is sealed like what a client added to a session.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::SqliteSessionStore;
use crate::{AccountId, KeptLook, Looked, OwnerId, ProviderKind, Result};

/// Binds a sealed row to its account, so one copied onto another fails to open.
const AAD: &str = "labby-agent-host/look/v1:";

#[derive(Serialize, Deserialize)]
struct Sealed {
    looked: Looked,
    at: jiff::Timestamp,
}

fn aad(owner: &str, provider: &str, account: &str) -> Vec<u8> {
    // As JSON, so that no two of them run together.
    format!("{AAD}{}", json!([owner, provider, account])).into_bytes()
}

impl SqliteSessionStore {
    pub(super) async fn write_look(&self, look: &KeptLook) -> Result<()> {
        let Some(sealer) = &self.sealer else {
            return Ok(());
        };
        let (owner, account) = (look.owner.to_string(), look.account.to_string());
        let provider = look.provider;
        let sealed = sealer.seal(
            &aad(&owner, provider.as_str(), &account),
            &serde_json::to_vec(&Sealed {
                looked: look.looked.clone(),
                at: look.at,
            })?,
        )?;
        self.run(move |db| {
            db.execute(
                "INSERT OR REPLACE INTO agent_looks (owner, provider, account, sealed) VALUES (?1, ?2, ?3, ?4)",
                params![owner, provider.as_str(), account, sealed],
            )?;
            Ok(())
        })
        .await
    }

    /// Without those that cannot be read, as when the key was replaced: the
    /// agent is asked again anyway.
    pub(super) async fn read_looks(&self) -> Result<Vec<KeptLook>> {
        let Some(sealer) = self.sealer.clone() else {
            return Ok(Vec::new());
        };
        self.run(move |db| {
            let mut query =
                db.prepare("SELECT owner, provider, account, sealed FROM agent_looks")?;
            let rows = query.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })?;
            let mut looks = Vec::new();
            let mut unread = 0;
            for row in rows {
                let (owner, provider, account, sealed) = row?;
                let opened = sealer.open(&aad(&owner, &provider, &account), &sealed);
                let kept = opened
                    .ok()
                    .and_then(|plain| serde_json::from_str::<Sealed>(plain.expose()).ok());
                let (Some(kept), Ok(provider)) = (kept, ProviderKind::from_name(&provider)) else {
                    unread += 1;
                    continue;
                };
                looks.push(KeptLook {
                    owner: OwnerId::new(owner),
                    provider,
                    account: AccountId::new(account),
                    looked: kept.looked,
                    at: kept.at,
                });
            }
            if unread > 0 {
                tracing::warn!(
                    surface = "agent_host",
                    unread,
                    "some of what agents offer could not be read back; they are asked again"
                );
            }
            Ok(looks)
        })
        .await
    }
}
