//! Links that open a file for whoever has the address, as often as they like,
//! until their owner turns them off or one of their limits is reached.

use super::{
    FileStashStore, FileStashStoreError, LIVE, Reader, Result, map_constraint, unix_now, visible_to,
};
use hmac::{Hmac, KeyInit as _, Mac as _};
use rusqlite::{Connection, OptionalExtension as _, params};
use sha2::Sha256;

/// How many links one owner may have at once, so that a runaway agent cannot
/// make them without end.
pub(super) const MAX_PUBLIC_LINKS: i64 = 500;

/// Rows of links that have not run out, with the file each one opens.
const LINK_ROWS: &str = "public_links l JOIN (SELECT file_id,display_name,content_type,size_bytes,expires_at AS file_expires_at,agent_access FROM files WHERE ready=1 AND (expires_at IS NULL OR expires_at>unixepoch())) f ON f.file_id=l.file_id WHERE (l.expires_at IS NULL OR l.expires_at>unixepoch())";
const LINK_COLUMNS: &str = "l.link_id,l.slug,l.file_id,l.owner_principal_id,l.password_hash,l.email_domains,l.max_uses,l.uses,l.expires_at,l.created_at,l.show_name,f.display_name,f.content_type,f.size_bytes,f.file_expires_at";

#[derive(Clone, Debug)]
pub(crate) struct NewPublicLink {
    pub(crate) slug: String,
    pub(crate) password_hash: Option<String>,
    /// Lowercase domains, one of which a visitor must hold an address at.
    pub(crate) email_domains: Vec<String>,
    pub(crate) max_uses: Option<u32>,
    /// Name the file before a visitor gave the password or signed in.
    pub(crate) show_name: bool,
    pub(crate) valid_for_seconds: Option<u32>,
}

#[derive(Clone, Debug)]
pub(crate) struct PublicLink {
    pub(crate) link_id: String,
    pub(crate) slug: String,
    pub(crate) file_id: String,
    pub(crate) owner_principal_id: String,
    pub(crate) password_hash: Option<String>,
    pub(crate) email_domains: Vec<String>,
    pub(crate) max_uses: Option<u32>,
    pub(crate) uses: u32,
    pub(crate) expires_at: Option<i64>,
    pub(crate) created_at: i64,
    pub(crate) show_name: bool,
    /// The file it opens, as it is now.
    pub(crate) display_name: String,
    pub(crate) content_type: String,
    pub(crate) size_bytes: u64,
    /// When the file goes, and the link with it.
    pub(crate) file_expires_at: Option<i64>,
}

/// What a visitor's browser proves to have done for one link.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Visit {
    /// Gave the password.
    Password,
    /// Signed in with an address at an allowed domain.
    Domain,
    /// Used up one of the link's uses.
    Use,
    /// Came back from the sign-in with an allowed address; `Domain` follows.
    SignedIn,
}

impl Visit {
    const fn name(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Domain => "domain",
            Self::Use => "use",
            Self::SignedIn => "signed-in",
        }
    }
}

impl FileStashStore {
    /// The link at `slug`, unless it or its file has run out. One whose uses are
    /// used up is still found, since the last visitor may still be reading.
    pub(crate) async fn public_link(&self, slug: String) -> Result<PublicLink> {
        self.with_read_connection(move |connection| {
            connection
                .query_row(
                    &format!("SELECT {LINK_COLUMNS} FROM {LINK_ROWS} AND l.slug=?1"),
                    [slug],
                    from_row,
                )
                .optional()
                .map_err(FileStashStoreError::sqlite)?
                .ok_or(FileStashStoreError::NotFound)
        })
        .await
    }

    /// The owner's links, newest first, of one file or of all.
    pub(crate) async fn public_links(
        &self,
        owner: String,
        file_id: Option<String>,
        reader: Reader,
    ) -> Result<Vec<PublicLink>> {
        self.with_read_connection(move |connection| {
            let mut statement = connection
                .prepare(&format!("SELECT {LINK_COLUMNS} FROM {LINK_ROWS} AND l.owner_principal_id=?1 AND (?2 IS NULL OR l.file_id=?2) AND {visible_f} ORDER BY l.created_at DESC,l.link_id DESC",visible_f=visible_to("f.",3)))
                .map_err(FileStashStoreError::sqlite)?;
            let rows = statement
                .query_map(params![owner, file_id, reader.filter()], from_row)
                .map_err(FileStashStoreError::sqlite)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(FileStashStoreError::sqlite)
        })
        .await
    }

    /// Count one use. Of several visitors after the last one, one gets it.
    pub(crate) async fn use_public_link(&self, link_id: String) -> Result<()> {
        self.with_connection(move |connection| {
            let changed = connection
                .execute(
                    "UPDATE public_links SET uses=uses+1 WHERE link_id=?1 AND (max_uses IS NULL OR uses<max_uses) AND (expires_at IS NULL OR expires_at>unixepoch())",
                    [link_id],
                )
                .map_err(FileStashStoreError::sqlite)?;
            if changed == 1 {
                Ok(())
            } else {
                Err(FileStashStoreError::NotFound)
            }
        })
        .await
    }

    /// A value for the visitor's browser that says `visit` happened for the
    /// link, until `valid_for` seconds from now. `bound` ties it to something
    /// else that must come with it.
    pub(crate) fn sign_visit(
        &self,
        visit: Visit,
        link_id: &str,
        bound: &str,
        valid_for: i64,
    ) -> String {
        let until = unix_now().saturating_add(valid_for);
        let mac = self.visit_mac(visit, link_id, bound, until).finalize();
        format!("{until}.{}", hex::encode(mac.into_bytes()))
    }

    pub(crate) fn check_visit(
        &self,
        visit: Visit,
        link_id: &str,
        bound: &str,
        value: &str,
    ) -> bool {
        let Some((until, tag)) = value.split_once('.') else {
            return false;
        };
        let (Ok(until), Ok(tag)) = (until.parse::<i64>(), hex::decode(tag)) else {
            return false;
        };
        until > unix_now()
            && self
                .visit_mac(visit, link_id, bound, until)
                .verify_slice(&tag)
                .is_ok()
    }

    fn visit_mac(&self, visit: Visit, link_id: &str, bound: &str, until: i64) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.owner_refs.0.as_bytes())
            .expect("HMAC accepts keys of any length");
        // The first parts hold no NUL, so they cannot run into `bound`.
        mac.update(
            format!(
                "labby-file-stash-visit-v1\0{}\0{link_id}\0{until}\0{bound}",
                visit.name()
            )
            .as_bytes(),
        );
        mac
    }
}

pub(super) fn create(
    c: &Connection,
    owner: &str,
    file_id: &str,
    link: &NewPublicLink,
) -> Result<PublicLink> {
    // A link that ran out gives its address back at once.
    delete_expired(c)?;
    let (owns, links): (bool, i64) = c
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM files WHERE file_id=?2 AND owner_principal_id=?1 AND {LIVE}),(SELECT COUNT(*) FROM public_links WHERE owner_principal_id=?1)"),
            params![owner, file_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(FileStashStoreError::sqlite)?;
    if !owns {
        return Err(FileStashStoreError::NotFound);
    }
    if links >= MAX_PUBLIC_LINKS {
        return Err(FileStashStoreError::QuotaExceeded);
    }
    let link_id = ulid::Ulid::new().to_string();
    let now = unix_now();
    let domains =
        serde_json::to_string(&link.email_domains).map_err(|_| FileStashStoreError::Integrity)?;
    c.execute(
        "INSERT INTO public_links(link_id,slug,file_id,owner_principal_id,password_hash,email_domains,max_uses,show_name,expires_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            link_id,
            link.slug,
            file_id,
            owner,
            link.password_hash,
            domains,
            link.max_uses,
            link.show_name,
            link.valid_for_seconds.map(|seconds| now + i64::from(seconds)),
            now
        ],
    )
    .map_err(map_constraint)?;
    c.query_row(
        &format!("SELECT {LINK_COLUMNS} FROM {LINK_ROWS} AND l.link_id=?1"),
        [link_id],
        from_row,
    )
    .map_err(FileStashStoreError::sqlite)
}

pub(super) fn revoke(c: &Connection, owner: &str, file_id: &str, link_id: &str) -> Result<()> {
    let changed = c
        .execute(
            "DELETE FROM public_links WHERE link_id=?1 AND file_id=?2 AND owner_principal_id=?3",
            params![link_id, file_id, owner],
        )
        .map_err(FileStashStoreError::sqlite)?;
    if changed == 1 {
        Ok(())
    } else {
        Err(FileStashStoreError::NotFound)
    }
}

pub(super) fn delete_expired(c: &Connection) -> Result<()> {
    c.execute(
        "DELETE FROM public_links WHERE expires_at IS NOT NULL AND expires_at<=unixepoch()",
        [],
    )
    .map(|_| ())
    .map_err(FileStashStoreError::sqlite)
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PublicLink> {
    let domains: String = row.get(5)?;
    Ok(PublicLink {
        link_id: row.get(0)?,
        slug: row.get(1)?,
        file_id: row.get(2)?,
        owner_principal_id: row.get(3)?,
        password_hash: row.get(4)?,
        // A limit that cannot be read must not become no limit.
        email_domains: serde_json::from_str(&domains).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                5,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?,
        max_uses: row.get(6)?,
        uses: row.get(7)?,
        expires_at: row.get(8)?,
        created_at: row.get(9)?,
        show_name: row.get(10)?,
        display_name: row.get(11)?,
        content_type: row.get(12)?,
        size_bytes: row.get::<_, i64>(13)?.unsigned_abs(),
        file_expires_at: row.get(14)?,
    })
}
