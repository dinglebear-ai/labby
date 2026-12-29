//! How much of its plan an account has used.
//!
//! - **Codex** is asked each time: `codex app-server` in the account's own
//!   `CODEX_HOME` answers `account/rateLimits/read` without spending a message.
//! - **Claude** is not asked: the login Labby stores (`claude setup-token`) can
//!   run a chat but not read its plan's usage. Its adapter reports the limits
//!   while a chat runs, so Labby keeps the last report of each window, in
//!   memory, until that window resets.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

use crate::AccountId;

const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// How long Codex may take to stop once its input closed.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Most a Codex answer, and what comes before it, may take up.
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;
/// Where `claude-agent-acp` puts Claude Code's `rate_limit_info`: in an update,
/// and in the error of a turn that was refused.
const CLAUDE_REPORTS: [&str; 2] = ["/update/_meta/_claude~1rateLimit", "/error/data/rateLimit"];
/// Codex's id for the limits of the account itself, not of one model.
const CODEX_LIMIT: &str = "codex";
/// The plan windows Claude Code names, in display order.
const CLAUDE_WINDOWS: &[(&str, &str)] = &[
    ("five_hour", "5-hour"),
    ("seven_day", "Weekly"),
    ("seven_day_overage_included", "Weekly with extra usage"),
    ("seven_day_opus", "Weekly, Opus"),
    ("seven_day_sonnet", "Weekly, Sonnet"),
];

/// What an account has used of its plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountUsage {
    /// The account.
    pub account_id: AccountId,
    /// Its limits. Empty when they are not known: `message` then says why.
    pub windows: Vec<UsageWindow>,
    /// Whether a limit of the whole account is used up.
    pub limit_reached: bool,
    /// What the windows do not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl AccountUsage {
    /// When all used-up limits of the whole account have started over, if the
    /// provider said so for each.
    pub(super) fn free_from(&self) -> Option<jiff::Timestamp> {
        let used_up = |window: &&UsageWindow| window.limit_reached && !window.one_model;
        let resets: Option<Vec<_>> = self
            .windows
            .iter()
            .filter(used_up)
            .map(|window| window.resets_at)
            .collect();
        resets?.into_iter().max()
    }
}

/// One limit, such as the weekly one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// Its name for people.
    pub name: String,
    /// How much is used. `None` when the provider did not say.
    pub used_percent: Option<f64>,
    /// Whether it is used up. Work can still go on where the provider sells
    /// more on top of the plan.
    pub limit_reached: bool,
    /// Whether it counts for one model only.
    pub one_model: bool,
    /// When it starts over.
    pub resets_at: Option<jiff::Timestamp>,
    /// When the provider said this.
    pub read_at: jiff::Timestamp,
}

/// ACP's error code for a prompt that was refused because a quota is used up.
const QUOTA_EXCEEDED: i64 = -32003;

/// Whether `params`, of how a turn ended, say that it ended at a limit of its
/// account's plan.
pub(crate) fn refused_at_limit(params: &Value) -> bool {
    let error = &params["error"];
    error["code"] == json!(QUOTA_EXCEEDED)
        || error.pointer("/data/rateLimit/status") == Some(&json!("rejected"))
        // What codex-acp makes of a plan that is used up for the apps it is
        // shared with. Codex tried a few times by then.
        || error.pointer("/data/codexErrorInfo/responseTooManyFailedAttempts/httpStatusCode")
            == Some(&json!(429))
}

/// `(windows, message)`, the parts of [`AccountUsage`] a provider fills.
pub(super) type Reading = (Vec<UsageWindow>, Option<String>);

/// What was last said of each account's limits. Claude's windows go by their
/// own names.
#[derive(Clone, Default)]
pub(super) struct ClaudeReports(Arc<Mutex<HashMap<AccountId, Reports>>>);

#[derive(Default)]
struct Reports {
    windows: BTreeMap<&'static str, UsageWindow>,
    /// What Codex answered last, for when it cannot be asked.
    codex: Vec<UsageWindow>,
    /// When the account was last signed in to again, or removed. An agent that
    /// began before that runs under the old login.
    since: Option<Instant>,
}

impl Reports {
    /// Keep the newer of two reports of one window. Until a window resets, its
    /// use only grows.
    fn keep(&mut self, kind: &'static str, mut new: UsageWindow) {
        if let Some(old) = self.windows.get(kind) {
            if old.resets_at > new.resets_at {
                return;
            }
            if old.resets_at == new.resets_at {
                new.limit_reached |= old.limit_reached;
                if old.used_percent > new.used_percent {
                    new.used_percent = old.used_percent;
                    new.read_at = old.read_at;
                }
            }
        }
        self.windows.insert(kind, new);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeWindow {
    status: Option<String>,
    /// A fraction: 0.9 is 90%.
    utilization: Option<f64>,
    /// Unix seconds.
    resets_at: Option<f64>,
}

impl ClaudeReports {
    /// Keep what `params` says of the limits of `account`, from an agent
    /// whose login was picked at `began`.
    pub(super) fn note(&self, account: &AccountId, began: Instant, params: &Value) {
        let Some(report) = CLAUDE_REPORTS.iter().find_map(|at| params.pointer(at)) else {
            return;
        };
        let read_at = jiff::Timestamp::now();
        let named = report["rateLimitType"].as_str();
        let mut all = self.lock();
        let kept = all.entry(account.clone()).or_default();
        if kept.since.is_some_and(|since| began < since) {
            return;
        }
        for (kind, name) in CLAUDE_WINDOWS {
            let mut fields = report["unifiedWindows"][kind].clone();
            // The window the report is about has its own fields at the top.
            if named == Some(kind) {
                if !fields.is_object() {
                    fields = json!({});
                }
                for key in ["status", "utilization", "resetsAt"] {
                    if !report[key].is_null() {
                        fields[key] = report[key].clone();
                    }
                }
            }
            let Ok(window) = serde_json::from_value::<ClaudeWindow>(fields) else {
                continue;
            };
            let limit_reached = window.status.as_deref() == Some("rejected");
            // Without a reset time nothing would say when it is out of date.
            let Some(resets_at) = window.resets_at.and_then(unix_seconds) else {
                if limit_reached {
                    // What was said before is wrong now.
                    kept.windows.remove(kind);
                }
                continue;
            };
            let new = UsageWindow {
                name: (*name).to_owned(),
                used_percent: window.utilization.and_then(|used| percent(used * 100.0)),
                limit_reached,
                one_model: matches!(*kind, "seven_day_opus" | "seven_day_sonnet"),
                resets_at: Some(resets_at),
                read_at,
            };
            // The adapter can hold a report back for a turn or more, so it can
            // be older than one from another chat.
            kept.keep(kind, new);
        }
    }

    /// Take in what another Labby last heard of the limits of `account`, which
    /// it shares with this one or borrowed from it.
    pub(super) fn merge(&self, account: &AccountId, windows: Vec<UsageWindow>) {
        let mut all = self.lock();
        let kept = all.entry(account.clone()).or_default();
        for window in windows {
            let known = CLAUDE_WINDOWS.iter().find(|(_, name)| *name == window.name);
            if let Some((kind, _)) = known
                && window.resets_at.is_some()
            {
                kept.keep(kind, window);
            }
        }
    }

    /// Forget `account`: it is gone, or signed in to another login. Agents that
    /// still run under the old one are not listened to any more.
    pub(super) fn forget(&self, account: &AccountId) {
        let reports = Reports {
            since: Some(Instant::now()),
            ..Reports::default()
        };
        self.lock().insert(account.clone(), reports);
    }

    /// Whether `account` was signed in to again since `began`, when an agent's
    /// login was picked.
    pub(super) fn is_old_login(&self, account: &AccountId, began: Instant) -> bool {
        let since = self.lock().get(account).and_then(|kept| kept.since);
        since.is_some_and(|since| began < since)
    }

    /// What Codex answered, which is kept, or why it did not and what it said
    /// last: the limits of that which have not started over since.
    pub(super) fn or_last(
        &self,
        account: &AccountId,
        asked: Instant,
        answer: Result<(Reading, bool), &str>,
    ) -> (Reading, bool) {
        let mut reports = self.lock();
        let kept = reports.entry(account.clone()).or_default();
        match answer {
            Ok(((windows, message), hidden)) => {
                // One about the login before this one is not kept.
                if kept.since.is_none_or(|since| asked >= since) {
                    kept.codex.clone_from(&windows);
                    // Without a limit that cannot be kept, the rest would look
                    // as if there was use left.
                    let lost =
                        |window: &UsageWindow| window.limit_reached && window.resets_at.is_none();
                    if hidden || windows.iter().any(lost) {
                        kept.codex.clear();
                    }
                }
                ((windows, message), hidden)
            }
            Err(why) => {
                let now = jiff::Timestamp::now();
                let mut windows = kept.codex.clone();
                windows.retain(|window| window.resets_at.is_some_and(|at| at > now));
                let message = if windows.is_empty() {
                    why.to_owned()
                } else {
                    format!("{why}; this is the last known use")
                };
                ((windows, Some(message)), false)
            }
        }
    }

    /// That all of `account` is used up, and until when, if an agent said so.
    pub(super) fn used_up(&self, account: &AccountId) -> Option<String> {
        let (windows, _) = self.read(account);
        let used_up = |window: &&UsageWindow| window.limit_reached && !window.one_model;
        let resets = windows.iter().filter(used_up);
        let at = resets.filter_map(|window| window.resets_at).max()?;
        Some(format!(
            "At its limit until {}",
            at.strftime("%b %-d, %H:%M UTC")
        ))
    }

    pub(super) fn read(&self, account: &AccountId) -> Reading {
        let now = jiff::Timestamp::now();
        let reports = self.lock();
        let kept = reports.get(account);
        let windows: Vec<_> = CLAUDE_WINDOWS
            .iter()
            .filter_map(|(kind, _)| kept?.windows.get(kind))
            .filter(|window| window.resets_at.is_some_and(|at| at > now))
            .cloned()
            .collect();
        let message = windows.is_empty().then(|| {
            "not known yet; Claude reports its limits while a chat runs under this account".into()
        });
        (windows, message)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<AccountId, Reports>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Ask Codex about the account whose home is `home`. Also says whether Codex
/// refuses all work for a limit that no window shows. The error is why it is not
/// known.
pub(super) async fn codex(
    program: &Path,
    home: &Path,
    account: &AccountId,
) -> Result<(Reading, bool), &'static str> {
    if !home.join(super::codex::LOGIN_FILE).is_file() {
        return Err("not signed in; sign in to it again, then ask again");
    }
    let params = json!({"excludeResetCreditDetails": true});
    match ask_codex(
        program,
        home,
        "account/rateLimits/read",
        params,
        MAX_OUTPUT_BYTES,
    )
    .await
    {
        Ok(Ok(answer)) => Ok(codex_reading(&answer)),
        Ok(Err(error)) => {
            // Its text is the provider's, so only the code is logged.
            tracing::warn!(surface = "agent_host", %account, code = %error["code"], "codex did not give an account's usage");
            Err("Codex could not say; check that the account is still signed in")
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err("`codex` is not installed, or not on the PATH of the user Labby runs as")
        }
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            Err("Codex did not answer in time")
        }
        Err(error) => {
            tracing::warn!(surface = "agent_host", %account, %error, "could not read an account's usage from codex");
            Err("could not ask Codex")
        }
    }
}

/// One read-only request in this login's app server.
pub(crate) async fn ask_codex(
    program: &Path,
    home: &Path,
    method: &str,
    params: Value,
    max_bytes: u64,
) -> std::io::Result<Result<Value, Value>> {
    let mut command = super::codex::command(program, home);
    command
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut codex = super::Group::spawn(&mut command)?;
    let closed = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
    let mut stdin = codex.0.stdin.take().ok_or_else(closed)?;
    let stdout = codex.0.stdout.take().ok_or_else(closed)?;
    let mut lines = BufReader::new(stdout.take(max_bytes)).split(b'\n');

    let question = async {
        let client = json!({ "name": "labby", "version": env!("CARGO_PKG_VERSION") });
        for message in [
            json!({ "id": 1, "method": "initialize", "params": { "clientInfo": client } }),
            json!({ "method": "initialized" }),
        ] {
            stdin.write_all(format!("{message}\n").as_bytes()).await?;
        }
        let mut request = async |id: u64, method: &str, params: Value| {
            let query = json!({"id":id,"method":method,"params":params});
            stdin.write_all(format!("{query}\n").as_bytes()).await?;
            stdin.flush().await?;
            loop {
                let line = lines.next_segment().await?.ok_or_else(closed)?;
                // Ignore notifications and unrelated process output.
                let line = String::from_utf8_lossy(&line);
                let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if message.get("method").is_some() {
                    continue;
                }
                if (message["id"] == 1 || message["id"] == id) && message.get("error").is_some() {
                    return std::io::Result::Ok(Err(message["error"].take()));
                }
                if message["id"] == id {
                    return Ok(Ok(message["result"].take()));
                }
            }
        };
        let mut answer = request(2, method, params).await?;
        // A fresh server reports notLoaded for other processes' threads.
        // Ask the same server for only the newest turn's metadata on this page.
        if method == "thread/list"
            && let Ok(page) = &mut answer
            && let Some(rows) = page["data"].as_array_mut()
        {
            for (n, row) in rows.iter_mut().enumerate() {
                if row["status"]["type"] != "notLoaded" {
                    continue;
                }
                let params = json!({"threadId":row["id"],"limit":1,"sortDirection":"desc","itemsView":"notLoaded"});
                if let Ok(turns) = request(3 + n as u64, "thread/turns/list", params).await? {
                    row["turns"] = turns["data"].clone();
                }
            }
        }
        Ok(answer)
    };
    let answer = tokio::time::timeout(READ_TIMEOUT, question)
        .await
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()));
    // Codex stops when its input closes, also after no answer, so that it can
    // save a login it just renewed. What does not stop is killed.
    drop(stdin);
    drop(lines);
    tokio::time::timeout(STOP_TIMEOUT, codex.0.wait())
        .await
        .ok();
    answer
}

/// The windows of Codex's answer. `rateLimitsByLimitId` has all its limits, and
/// an older Codex sends only `rateLimits`.
fn codex_reading(answer: &Value) -> (Reading, bool) {
    let read_at = jiff::Timestamp::now();
    let mut buckets: Vec<(Option<&str>, &Value)> = match answer["rateLimitsByLimitId"].as_object() {
        Some(all) if !all.is_empty() => all
            .iter()
            .map(|(id, bucket)| {
                let other = (id != CODEX_LIMIT).then_some(id.as_str());
                let name = other.map(|id| bucket["limitName"].as_str().unwrap_or(id));
                (name, bucket)
            })
            .collect(),
        _ => vec![(None, &answer["rateLimits"])],
    };
    // The account's own limits, which have no name here, then the others.
    buckets.sort_by_key(|(name, _)| *name);

    let mut windows = Vec::new();
    let mut blocked = Vec::new();
    let mut account_refused = answer["ordinaryUsageAllowed"] == json!(false);
    let mut account_shown = false;
    for (limit, bucket) in buckets {
        let named = |name: String| match limit {
            Some(limit) => format!("{name}, {limit}"),
            None => name,
        };
        let from = windows.len();
        for window in [&bucket["primary"], &bucket["secondary"]] {
            let Some(used) = window["usedPercent"].as_f64() else {
                continue;
            };
            windows.push(UsageWindow {
                name: named(window_name(window["windowDurationMins"].as_u64())),
                used_percent: percent(used),
                limit_reached: used >= 100.0,
                one_model: limit.is_some(),
                resets_at: window["resetsAt"].as_f64().and_then(unix_seconds),
                read_at,
            });
        }
        let spent = bucket["spendControlReached"] == json!(true);
        let spending = &bucket["individualLimit"];
        if let Some(left) = spending["remainingPercent"].as_f64()
            && spending["limit"] != json!("unlimited")
        {
            windows.push(UsageWindow {
                name: named("Spending limit".to_owned()),
                used_percent: percent(100.0 - left),
                limit_reached: spent || left <= 0.0,
                one_model: limit.is_some(),
                resets_at: spending["resetsAt"].as_f64().and_then(unix_seconds),
                read_at,
            });
        }
        // Codex can refuse work for a reason no window of its shows.
        let refused = spent || !bucket["rateLimitReachedType"].is_null();
        let shown = windows[from..].iter().any(|window| window.limit_reached);
        match limit {
            Some(limit) if refused && !shown => {
                blocked.push(format!("Codex says the limit for {limit} is reached"));
            }
            Some(_) => {}
            None => {
                account_refused |= refused;
                account_shown = shown;
            }
        }
    }
    let hidden = account_refused && !account_shown;
    if hidden {
        blocked.insert(0, "Codex says this account has reached a limit".to_owned());
    }
    let message = if !blocked.is_empty() {
        Some(blocked.join("; "))
    } else if windows.is_empty() {
        Some("Codex named no limits for this account".to_owned())
    } else {
        None
    };
    ((windows, message), hidden)
}

fn window_name(minutes: Option<u64>) -> String {
    match minutes {
        Some(10_080) => "Weekly".to_owned(),
        Some(minutes) if minutes > 0 && minutes % 1440 == 0 => format!("{}-day", minutes / 1440),
        Some(minutes) if minutes > 0 && minutes % 60 == 0 => format!("{}-hour", minutes / 60),
        Some(minutes) if minutes > 0 => format!("{minutes}-minute"),
        _ => "Limit".to_owned(),
    }
}

fn percent(used: f64) -> Option<f64> {
    (used.is_finite() && used >= 0.0).then(|| (used * 10.0).round() / 10.0)
}

fn unix_seconds(seconds: f64) -> Option<jiff::Timestamp> {
    // A float cast saturates, and `from_second` refuses what is out of range.
    #[allow(clippy::cast_possible_truncation)]
    let seconds = seconds.is_finite().then_some(seconds as i64)?;
    jiff::Timestamp::from_second(seconds).ok()
}

#[cfg(test)]
mod tests;
