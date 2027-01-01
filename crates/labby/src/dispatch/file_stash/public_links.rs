//! Public links: an address that opens one file for whoever has it, until its
//! owner turns it off or a limit they set is reached.

use super::*;
use crate::file_stash::{NewPublicLink, PublicLink};

/// Where public links are served, below Labby's public address.
const PUBLIC_PATH: &str = "/s";
const SLUG_BYTES: std::ops::RangeInclusive<usize> = 3..=64;
const PASSWORD_BYTES: std::ops::RangeInclusive<usize> = 6..=256;
const MAX_DOMAINS: usize = 20;
const MAX_USES: u64 = 1_000_000;

pub(super) const CREATE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Your own file to open to the public",
    },
    ParamSpec {
        name: "slug",
        ty: "string",
        required: false,
        description: "Last part of the address, 3 to 64 lowercase letters, digits, and hyphens; a random one unless given",
    },
    ParamSpec {
        name: "expires_in_seconds",
        ty: "integer",
        required: false,
        description: "Turn the link off after this long, from 60 seconds to 365 days; it stays on unless given",
    },
    ParamSpec {
        name: "password",
        ty: "string",
        required: false,
        description: "Password a visitor must give, 6 to 256 bytes",
    },
    ParamSpec {
        name: "email_domains",
        ty: "string[]",
        required: false,
        description: "Only for visitors who sign in with an address at one of these domains, such as example.com",
    },
    ParamSpec {
        name: "max_uses",
        ty: "integer",
        required: false,
        description: "How many times the link can be opened, from 1 to 1000000",
    },
    ParamSpec {
        name: "show_name",
        ty: "boolean",
        required: false,
        description: "Name the file on the page that asks for the password or sign-in; without it that page says only what kind of file it is, its size, and when the link ends",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
pub(super) const LIST_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: false,
        description: "Only the links of this file",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];
pub(super) const REVOKE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_id",
        ty: "string",
        required: true,
        description: "Opaque immutable file ID",
    },
    ParamSpec {
        name: "link_id",
        ty: "string",
        required: true,
        description: "Opaque link ID",
    },
    OWNER_KIND_PARAM,
    OWNER_ID_PARAM,
];

/// A link as its owner sees it. The password itself is never shown again.
#[derive(Debug, Serialize)]
pub(crate) struct PublicLinkView {
    pub link_id: String,
    pub url: String,
    pub file_id: String,
    pub display_name: String,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub has_password: bool,
    pub email_domains: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// Counted only for a link with `max_uses`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uses: Option<u32>,
    /// The page before the password or sign-in names the file.
    pub show_name: bool,
}

/// What a caller asked for, checked but not yet stored.
pub(super) struct Wanted {
    link: NewPublicLink,
    password: Option<String>,
}

fn given<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

fn text<'a>(params: &'a Value, name: &str) -> Result<Option<&'a str>, ToolError> {
    given(params, name)
        .map(|value| value.as_str().ok_or_else(|| invalid(name)))
        .transpose()
}

fn number(params: &Value, name: &str) -> Result<Option<u64>, ToolError> {
    given(params, name)
        .map(|value| value.as_u64().ok_or_else(|| invalid(name)))
        .transpose()
}

/// A slug as it is stored: lowercase, and nothing that needs escaping in an
/// address or could be read as another path.
fn normalize_slug(slug: &str) -> Result<String, ToolError> {
    let slug = slug.trim().to_ascii_lowercase();
    let plain = slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if plain && SLUG_BYTES.contains(&slug.len()) && !slug.starts_with('-') && !slug.ends_with('-') {
        Ok(slug)
    } else {
        Err(invalid_because(
            "slug",
            "must be 3 to 64 letters, digits, or hyphens, and not start or end with a hyphen",
        ))
    }
}

fn random_slug() -> Result<String, ToolError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| map_error(FileStashStoreError::Unavailable))?;
    Ok(hex::encode(bytes))
}

fn domains(params: &Value) -> Result<Vec<String>, ToolError> {
    let Some(listed) = given(params, "email_domains") else {
        return Ok(Vec::new());
    };
    let listed = listed
        .as_array()
        .filter(|listed| (1..=MAX_DOMAINS).contains(&listed.len()))
        .ok_or_else(|| {
            invalid_because(
                "email_domains",
                format!("must be a list of 1 to {MAX_DOMAINS} domains"),
            )
        })?;
    let mut domains = Vec::with_capacity(listed.len());
    for domain in listed {
        let domain = domain
            .as_str()
            .map(|domain| domain.trim().trim_start_matches('@').to_ascii_lowercase())
            .filter(|domain| labby_auth::visitor::is_email_domain(domain))
            .ok_or_else(|| {
                invalid_because(
                    "email_domains",
                    "each must be one exact domain, such as example.com",
                )
            })?;
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    Ok(domains)
}

impl FileStashService {
    fn public_origin(&self) -> Result<&str, ToolError> {
        self.runtime.public_url().ok_or_else(|| {
            service_error(
                "service_unavailable",
                "public links need Labby's public address; set LABBY_PUBLIC_URL",
            )
        })
    }

    pub(crate) fn public_link_url(&self, slug: &str) -> Result<String, ToolError> {
        Ok(format!("{}{PUBLIC_PATH}/{slug}", self.public_origin()?))
    }

    /// Check everything about a new link that needs no write.
    pub(super) async fn wanted_link(
        &self,
        owner: &PrincipalId,
        params: &Value,
    ) -> Result<Wanted, ToolError> {
        self.public_origin()?;
        // Opening a link checks its owner again, and only a person can be
        // checked without someone signed in.
        self.access_runtime
            .resolve_active_file_stash_recipient(owner.as_str().to_owned())
            .await
            .map_err(|_| {
                invalid_because("owner_kind", "public links work only in a personal stash")
            })?;
        let email_domains = domains(params)?;
        if !email_domains.is_empty() && !self.runtime.visits().can_sign_in() {
            return Err(invalid_because(
                "email_domains",
                "this Labby has no sign-in that can check a visitor's email domain; set up Google, Authelia, or OpenID Connect sign-in first",
            ));
        }
        let password = text(params, "password")?;
        if password.is_some_and(|password| !PASSWORD_BYTES.contains(&password.len())) {
            return Err(invalid_because("password", "must be 6 to 256 bytes"));
        }
        let max_uses = number(params, "max_uses")?
            .map(|uses| {
                u32::try_from(uses)
                    .ok()
                    .filter(|_| (1..=MAX_USES).contains(&uses))
                    .ok_or_else(|| {
                        invalid_because("max_uses", format!("must be from 1 to {MAX_USES}"))
                    })
            })
            .transpose()?;
        let show_name = given(params, "show_name")
            .map(|value| value.as_bool().ok_or_else(|| invalid("show_name")))
            .transpose()?
            .unwrap_or_default();
        Ok(Wanted {
            link: NewPublicLink {
                show_name,
                slug: match text(params, "slug")? {
                    Some(slug) => normalize_slug(slug)?,
                    None => random_slug()?,
                },
                password_hash: None,
                email_domains,
                max_uses,
                valid_for_seconds: lifetime(
                    number(params, "expires_in_seconds")?,
                    "expires_in_seconds",
                )?,
            },
            password: password.map(str::to_owned),
        })
    }

    /// The link to store, its password hashed.
    pub(super) async fn new_public_link(
        &self,
        owner: &PrincipalId,
        params: &Value,
    ) -> Result<NewPublicLink, ToolError> {
        let Wanted { mut link, password } = self.wanted_link(owner, params).await?;
        if let Some(password) = password {
            link.password_hash = Some(passwords::hash(password).await?);
        }
        Ok(link)
    }

    pub(super) fn public_link_view(&self, link: PublicLink) -> Result<PublicLinkView, ToolError> {
        Ok(PublicLinkView {
            url: self.public_link_url(&link.slug)?,
            link_id: link.link_id,
            file_id: link.file_id,
            display_name: link.display_name,
            created_at: link.created_at,
            expires_at: link.expires_at,
            has_password: link.password_hash.is_some(),
            email_domains: link.email_domains,
            uses: link.max_uses.map(|_| link.uses),
            max_uses: link.max_uses,
            show_name: link.show_name,
        })
    }

    pub(super) async fn public_links(
        &self,
        owner: &PrincipalId,
        file_id: Option<&str>,
    ) -> Result<Vec<PublicLinkView>, ToolError> {
        if let Some(file_id) = file_id {
            validate_id(file_id, "file_id")?;
        }
        let (store, _) = self.stores().await?;
        store
            .public_links(
                owner.as_str().to_owned(),
                file_id.map(str::to_owned),
                self.reader.clone(),
            )
            .await
            .map_err(map_error)?
            .into_iter()
            .map(|link| self.public_link_view(link))
            .collect()
    }

    /// Who could open the link and for how long, for the question before it.
    pub(super) fn describe_link(&self, wanted: &Wanted, named: bool) -> Result<String, ToolError> {
        let link = &wanted.link;
        let mut who = "Anyone who has the link".to_owned();
        if !link.email_domains.is_empty() {
            who.push_str(", signs in with an address at ");
            who.push_str(&link.email_domains.join(" or "));
        }
        if wanted.password.is_some() {
            who.push_str(if link.email_domains.is_empty() {
                " and its password"
            } else {
                ", and knows its password"
            });
        }
        let mut limits = String::new();
        if let Some(uses) = link.max_uses {
            limits.push_str(&match uses {
                1 => " once".to_owned(),
                uses => format!(" {uses} times in all"),
            });
        }
        limits.push_str(&match link.valid_for_seconds {
            Some(seconds) => format!(
                " during the next {}, unless you turn it off",
                duration_label(seconds)
            ),
            None => " until you turn it off".to_owned(),
        });
        let locked = wanted.password.is_some() || !link.email_domains.is_empty();
        let named_first = if link.show_name && locked {
            " Anyone who has the link can see the file's name."
        } else {
            ""
        };
        let address = if named {
            format!(" at {}", self.public_link_url(&link.slug)?)
        } else {
            String::new()
        };
        Ok(format!(
            "{address}? {who} can open it{limits}.{named_first}"
        ))
    }
}

pub(super) fn duration_label(seconds: u32) -> String {
    let (count, unit) = match seconds {
        86_400.. => (seconds / 86_400, "day"),
        3_600.. => (seconds / 3_600, "hour"),
        _ => (seconds / 60, "minute"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// Password hashes, made and checked off the async threads and few at a time,
/// since each takes about 20 MB of memory and strangers can ask for them.
pub(super) mod passwords {
    use super::*;
    use argon2::Argon2;
    use subtle::ConstantTimeEq as _;

    static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

    fn derive(password: &str, salt: &[u8]) -> Result<[u8; 32], ToolError> {
        let mut key = [0; 32];
        Argon2::default()
            .hash_password_into(password.as_bytes(), salt, &mut key)
            .map_err(|_| map_error(FileStashStoreError::Unavailable))?;
        Ok(key)
    }

    async fn run<T: Send + 'static>(
        work: impl FnOnce() -> Result<T, ToolError> + Send + 'static,
    ) -> Result<T, ToolError> {
        let permit = tokio::time::timeout(std::time::Duration::from_secs(5), AT_ONCE.acquire())
            .await
            .map_err(|_| map_error(FileStashStoreError::Busy))?
            .map_err(|_| map_error(FileStashStoreError::Unavailable))?;
        // The permit goes with the work, which outlives a caller that left.
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        })
        .await
        .map_err(|_| map_error(FileStashStoreError::Unavailable))?
    }

    pub(crate) async fn hash(password: String) -> Result<String, ToolError> {
        run(move || {
            let mut salt = [0; 16];
            getrandom::fill(&mut salt).map_err(|_| map_error(FileStashStoreError::Unavailable))?;
            let key = derive(&password, &salt)?;
            Ok(format!(
                "argon2id${}${}",
                hex::encode(salt),
                hex::encode(key)
            ))
        })
        .await
    }

    pub(crate) async fn matches(password: String, stored: String) -> Result<bool, ToolError> {
        run(move || {
            let corrupt = || map_error(FileStashStoreError::Corrupt);
            let mut parts = stored.split('$');
            let (Some("argon2id"), Some(salt), Some(key), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(corrupt());
            };
            let salt = hex::decode(salt).map_err(|_| corrupt())?;
            let key = hex::decode(key).map_err(|_| corrupt())?;
            Ok(bool::from(derive(&password, &salt)?.ct_eq(&key[..])))
        })
        .await
    }
}

#[cfg(test)]
mod tests;
