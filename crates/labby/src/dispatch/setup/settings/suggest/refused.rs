//! Host names Labby turned requests for away lately, from its own log.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// How much of the end of the newest log is read.
const LOOK_BACK_BYTES: u64 = 2 * 1024 * 1024;
const MARKER: &str = "host_validation_failed";
const MOST_HOSTS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RefusedHost {
    pub name: String,
    pub times: usize,
}

impl RefusedHost {
    /// Anyone can ask for any name, so the words leave the decision to a person
    /// who knows it.
    pub fn says(&self) -> String {
        let times = match self.times {
            1 => "once".to_owned(),
            times => format!("{times} times"),
        };
        format!("Asked for {times} and refused. Add it only if the name is yours.")
    }
}

pub(super) fn hosts() -> Vec<RefusedHost> {
    hosts_in(&recent())
}

fn recent() -> String {
    crate::dispatch::server_logs::newest_log_file()
        .and_then(|path| end_of(&path).ok())
        .unwrap_or_default()
}

pub(super) fn origins() -> Vec<RefusedHost> {
    origins_in(&recent())
}

pub(super) fn origins_in(text: &str) -> Vec<RefusedHost> {
    counted(text, "cors_origin_refused", "web_origin", |raw| {
        let url = url::Url::parse(raw).ok()?;
        (matches!(url.scheme(), "http" | "https") && url.origin().ascii_serialization() == raw)
            .then(|| raw.to_owned())
    })
}

fn end_of(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(LOOK_BACK_BYTES)))?;
    let mut bytes = Vec::new();
    file.take(LOOK_BACK_BYTES).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn hosts_in(text: &str) -> Vec<RefusedHost> {
    counted(text, MARKER, "host", host_name)
}

fn counted(
    text: &str,
    marker: &str,
    field: &str,
    parse: fn(&str) -> Option<String>,
) -> Vec<RefusedHost> {
    let json = format!("\"{field}\":\"");
    let plain = format!(" {field}=");
    let mut counted: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines().filter(|line| line.contains(marker)) {
        if let Some(host) = field_value(line, &json, &plain).and_then(parse) {
            *counted.entry(host).or_default() += 1;
        }
    }
    let mut hosts: Vec<RefusedHost> = counted
        .into_iter()
        .map(|(name, times)| RefusedHost { name, times })
        .collect();
    hosts.sort_by_key(|host| std::cmp::Reverse(host.times));
    hosts.truncate(MOST_HOSTS);
    hosts
}

fn field_value<'a>(line: &'a str, json: &str, plain: &str) -> Option<&'a str> {
    for (start, end) in [(json, '"'), (plain, ' ')] {
        if let Some(at) = line.find(start) {
            let rest = &line[at + start.len()..];
            return Some(rest.split(end).next().unwrap_or(rest).trim_matches('"'));
        }
    }
    None
}

/// Only a plain DNS name is worth offering: scanners ask for addresses.
fn host_name(value: &str) -> Option<String> {
    let name = value
        .trim_matches('"')
        .rsplit_once(':')
        .map_or(value, |(name, _)| name)
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let plain = name.contains('.')
        && name.len() <= 253
        && name.parse::<std::net::IpAddr>().is_err()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    plain.then_some(name)
}
