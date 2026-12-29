//! `settings.check`: try a value before it is saved. Nothing is written.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use super::{Known, OPEN_MAIL, SettingsVerdict, Source, machine, source};
use crate::dispatch::error::ToolError;
use crate::dispatch::setup::backups;
use crate::dispatch::setup::settings::{
    ADMIN_EMAILS_KEY, SettingsBackend, SettingsControl, SettingsFieldSpec, SettingsUpdateEntry,
    SettingsWritePolicy, config_patch_for_field, env_value_for_field, settings_fields_by_key,
};

const ANSWER_WITHIN: Duration = Duration::from_secs(5);

pub(in crate::dispatch::setup) async fn check(
    known: &Known,
    key: &str,
    value: &Value,
) -> Result<SettingsVerdict, ToolError> {
    if key == backups::FOLDER_KEY {
        // Shown in the schema, and changed with an action of its own.
        let (ok, says) = backups::try_folder(value.as_str().unwrap_or_default());
        return Ok(SettingsVerdict {
            key: key.to_owned(),
            ok,
            says,
            value: value.clone(),
        });
    }
    let fields = settings_fields_by_key();
    let field = fields.get(key).ok_or_else(|| ToolError::InvalidParam {
        message: format!("no setting is named `{key}`; settings.schema lists them"),
        param: "key".into(),
    })?;
    if field.secret || field.write_policy != SettingsWritePolicy::Editable {
        return Err(ToolError::InvalidParam {
            message: format!("setting `{key}` is only shown here, so there is nothing to try"),
            param: "key".into(),
        });
    }
    let verdict = |ok, says: String, value| SettingsVerdict {
        key: key.to_owned(),
        ok,
        says,
        value,
    };
    let kept = match kept(field, value) {
        Ok(kept) => kept,
        Err(error) => {
            let says = error.user_message().replacen(key, "The value", 1);
            return Ok(verdict(false, format!("{says}."), value.clone()));
        }
    };
    if kept.is_null() {
        return Ok(verdict(true, "Labby uses its default.".to_owned(), kept));
    }
    let (ok, says) = tried(known, field, &kept).await;
    Ok(verdict(ok, says, kept))
}

/// `value` as saving would store it, through the same rules as saving.
fn kept(field: &SettingsFieldSpec, value: &Value) -> Result<Value, ToolError> {
    use crate::config::ConfigScalarValue as Kept;
    if value.is_null() {
        return if field.required {
            env_value_for_field(field, value).map(Value::String)
        } else {
            Ok(Value::Null)
        };
    }
    if field.backend == SettingsBackend::Env {
        env_value_for_field(field, value)?;
        return Ok(match (field.control, value) {
            (SettingsControl::StringList, Value::Array(items)) => json!(
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            ),
            (_, Value::String(text)) => json!(text.trim()),
            (_, value) => value.clone(),
        });
    }
    let entry = SettingsUpdateEntry {
        key: field.key.to_owned(),
        value: value.clone(),
        previous: Value::Null,
        unset: false,
        previous_present: false,
    };
    Ok(match config_patch_for_field(field, &entry)?.value {
        Kept::Decimal(value) => json!(value),
        Kept::Bool(value) => json!(value),
        Kept::I64(value) => json!(value),
        Kept::String(value) => json!(value),
        Kept::StringList(values) => json!(values),
        Kept::UnsetOptional => Value::Null,
    })
}

async fn tried(known: &Known, field: &SettingsFieldSpec, value: &Value) -> (bool, String) {
    let text = value.as_str().unwrap_or_default();
    match source(field.key) {
        Some(Source::Host) => listens(text).await,
        Some(Source::Port) => port(known, value).await,
        Some(Source::AppAddress) => app_answers(text).await,
        Some(Source::ClientAddress) => clients_answered(text).await,
        Some(Source::HostNames) => allowed_hosts(known, value),
        Some(Source::Folder) => folder(field.key, text),
        Some(Source::People) => admins(known, value),
        Some(Source::EmailDomains) => email_domains(value),
        _ => (true, "This works.".to_owned()),
    }
}

/// Letting in a mail service lets in everybody who uses it.
pub(super) fn email_domains(value: &Value) -> (bool, String) {
    let domains: Vec<String> = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|domain| domain.trim().trim_start_matches('@').to_ascii_lowercase())
        .collect();
    if let Some(open) = domains
        .iter()
        .find(|domain| OPEN_MAIL.contains(&domain.as_str()))
    {
        return (
            false,
            format!("Anybody can get an address at {open}, so anybody could sign in."),
        );
    }
    if domains.is_empty() {
        (true, "Only the people you name can sign in.".to_owned())
    } else {
        (
            true,
            format!(
                "Everyone with an address at {} can sign in.",
                domains.join(", ")
            ),
        )
    }
}

fn folder(key: &str, path: &str) -> (bool, String) {
    if key == "web.assets_dir" {
        return web_folder(path);
    }
    if Path::new(path).is_dir() {
        (true, "The folder is there.".to_owned())
    } else {
        (false, "There is no such folder.".to_owned())
    }
}

async fn listens(host: &str) -> (bool, String) {
    let Ok(address) = host.trim_matches(['[', ']']).parse::<IpAddr>() else {
        return match tokio::time::timeout(ANSWER_WITHIN, tokio::net::lookup_host((host, 0))).await {
            Ok(Ok(mut found)) => match found.next() {
                Some(found) => own_address(found.ip(), host),
                None => (false, format!("{host} has no address.")),
            },
            _ => (false, format!("{host} could not be found.")),
        };
    };
    own_address(address, host)
}

fn own_address(address: IpAddr, host: &str) -> (bool, String) {
    if address.is_unspecified() {
        return (
            true,
            "Labby listens on every network this machine is on.".to_owned(),
        );
    }
    if address.is_loopback() {
        return (true, "Only this computer can connect.".to_owned());
    }
    match machine::interfaces() {
        Ok(found) => match found.iter().find(|(_, own)| *own == address) {
            Some((name, _)) => (true, format!("Labby listens on {name} only.")),
            None => (
                false,
                format!("This machine does not have the address {host}, so Labby could not start."),
            ),
        },
        Err(_) => (true, "The address looks right.".to_owned()),
    }
}

async fn port(known: &Known, value: &Value) -> (bool, String) {
    let Some(port) = value.as_u64().and_then(|port| u16::try_from(port).ok()) else {
        return (false, "The value is not a port.".to_owned());
    };
    if port == known.port() {
        return (true, format!("Labby is set to use port {port} already."));
    }
    let host = known
        .env("LABBY_MCP_HTTP_HOST")
        .or_else(|| known.config.mcp.host.clone())
        .and_then(|host| host.parse().ok())
        .unwrap_or(std::net::Ipv4Addr::LOCALHOST.into());
    if machine::is_free(host, port).await {
        (true, format!("Port {port} is free."))
    } else {
        (
            false,
            format!(
                "Labby cannot use port {port}: another program has it, or it needs more rights."
            ),
        )
    }
}

/// Ask `address` for `path` without following it anywhere else.
async fn answer(address: &str, path: &str) -> Result<reqwest::Response, String> {
    let url = Url::parse(address)
        .map(|base| labby_auth::config::provider_return_address(&base, path))
        .map_err(|_| "The address is not complete.".to_owned())?;
    let client = reqwest::Client::builder()
        .timeout(ANSWER_WITHIN)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Labby could not try the address.".to_owned())?;
    let host = url.host_str().unwrap_or(address).to_owned();
    client.get(url).send().await.map_err(|error| {
        if error.is_timeout() {
            format!(
                "{host} did not answer within {} seconds.",
                ANSWER_WITHIN.as_secs()
            )
        } else {
            format!("Labby could not connect to {host}.")
        }
    })
}

async fn app_answers(address: &str) -> (bool, String) {
    let response = match answer(address, "/health").await {
        Ok(response) => response,
        Err(says) => return (false, says),
    };
    let status = response.status();
    let health: Option<Value> = response.json().await.ok();
    let pid = health.as_ref().and_then(|health| health["pid"].as_u64());
    match pid {
        Some(pid) if pid == u64::from(std::process::id()) => {
            (true, "This Labby answers there.".to_owned())
        }
        Some(_) => (false, "A Labby answers there, but not this one.".to_owned()),
        None => (
            false,
            format!(
                "Something answers there, but it is not Labby (status {}).",
                status.as_u16()
            ),
        ),
    }
}

async fn clients_answered(address: &str) -> (bool, String) {
    match answer(address, "/mcp").await {
        // Without a sign-in, Labby refuses the request in words of its own.
        Ok(response) if matches!(response.status().as_u16(), 200 | 400 | 401 | 405 | 406) => {
            (true, "Clients get an answer there.".to_owned())
        }
        Ok(response) => (
            false,
            format!(
                "Something answers there, but not for clients (status {}).",
                response.status().as_u16()
            ),
        ),
        Err(says) => (false, says),
    }
}

fn allowed_hosts(known: &Known, value: &Value) -> (bool, String) {
    let count = value.as_array().map_or(0, Vec::len);
    let says = match known.app_address().as_ref().and_then(Url::host_str) {
        // The public address is let in without being listed.
        Some(host) => format!("Labby answers to {count} listed, to {host} and to this computer."),
        None => format!("Labby answers to {count} listed and to this computer."),
    };
    (true, says)
}

fn web_folder(path: &str) -> (bool, String) {
    let folder = Path::new(path);
    if !folder.is_dir() {
        (false, "There is no such folder.".to_owned())
    } else if folder.join("index.html").is_file() {
        (true, "The folder holds a web console.".to_owned())
    } else {
        (
            false,
            "The folder has no index.html, so Labby would keep showing the built-in console."
                .to_owned(),
        )
    }
}

fn admins(known: &Known, value: &Value) -> (bool, String) {
    let next = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(",");
    let next = labby_auth::config::parse_admin_emails(&next);
    let removed: Vec<String> = known
        .env(ADMIN_EMAILS_KEY)
        .map(|raw| labby_auth::config::parse_admin_emails(&raw))
        .unwrap_or_default()
        .into_iter()
        .filter(|email| !next.contains(email))
        .collect();
    if removed.is_empty() {
        (
            true,
            format!("{} can change everything here.", next.join(", ")),
        )
    } else {
        (
            true,
            format!("{} can no longer change things here.", removed.join(", ")),
        )
    }
}
