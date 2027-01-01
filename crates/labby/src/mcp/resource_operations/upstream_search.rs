//! Search on a connected server.
//!
//! The specification has no search, so the server cannot be asked. Labby walks
//! its directories instead, and reads its text files when words are wanted.
//! Every step goes through the operation or the read that the caller could make,
//! so a search shows nothing that they do not.
//!
//! One request does a bounded part of the walk and hands out a cursor for the
//! rest, so a page can be short or empty while there is more.

use std::time::{Duration, Instant};

use labby_codemode::labels::{DATA_LABELS_KEY, LabelSource, RunLabels};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use percent_encoding::percent_decode_str;
use rmcp::model::{
    ErrorCode, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    ResourceContents,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{DIRECTORY_TYPE, Method, Params, SNIPPET_META, is_text_type, operation_error};
use crate::dispatch::file_stash::{
    MAX_CURSOR_BYTES, ResourceOpError, decode_cursor, digest, encode_cursor, path_pattern,
};
use crate::mcp::server::LabMcpServer;

/// How many files and folders below it could not be looked at.
const UNREADABLE_META: &str = "ai.dinglebear.labby/unreadable";
/// What one request asks of the server.
const MAX_REQUESTS: usize = 48;
const MAX_TIME: Duration = Duration::from_secs(if cfg!(test) { 4 } else { 20 });
/// What one request gets even when that leaves less.
const MIN_STEP: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
const MAX_RESULTS: usize = 50;
/// How deep the walk goes below the directory that was named.
const MAX_DEPTH: usize = 32;
/// Longest text whose words are looked at.
const MAX_TEXT_BYTES: usize = 1024 * 1024;
const MAX_QUERY_BYTES: usize = 1024;
/// How many bytes of text an excerpt has on each side of the word.
const EXCERPT_BYTES: usize = 80;

/// A directory that the walk is in.
#[derive(Deserialize, Serialize)]
struct Place {
    uri: String,
    /// The page of it, and how many entries of that page are done.
    cursor: Option<String>,
    done: usize,
    #[serde(skip)]
    page: Option<Page>,
}

struct Page {
    entries: Vec<Value>,
    next: Option<String>,
}

impl Place {
    fn new(uri: String) -> Self {
        Self {
            uri,
            cursor: None,
            done: 0,
            page: None,
        }
    }
}

enum Step {
    Entry(Value),
    /// The directory has no more entries.
    Leave,
    /// Its next page is still to be listed.
    List,
}

impl Place {
    fn step(&mut self) -> Step {
        let Some(page) = &mut self.page else {
            return Step::List;
        };
        if let Some(entry) = page.entries.get_mut(self.done) {
            self.done += 1;
            return Step::Entry(entry.take());
        }
        match page.next.take() {
            // A server that repeats its cursor would never end.
            Some(next) if self.cursor.as_ref() != Some(&next) => {
                self.cursor = Some(next);
                self.done = 0;
                self.page = None;
                Step::List
            }
            _ => Step::Leave,
        }
    }
}

/// Where `uri` is below `root`, for the pattern. A server whose addresses do not
/// nest gives each file by its name alone.
fn relative(root: &str, uri: &str, name: &str) -> String {
    uri.strip_prefix(root)
        // A root such as `file:///` ends with the slash that others need.
        .and_then(|rest| {
            if root.ends_with('/') {
                Some(rest)
            } else {
                rest.strip_prefix('/')
            }
        })
        .filter(|rest| !rest.is_empty())
        .map_or_else(
            || name.to_owned(),
            |rest| percent_decode_str(rest).decode_utf8_lossy().into_owned(),
        )
}

/// An excerpt of `text` if it has every word, whatever their case.
fn excerpt(text: &str, words: &[String]) -> Option<String> {
    let lower = text.to_lowercase();
    let at = words
        .iter()
        .map(|word| lower.find(word.as_str()))
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .min()?;
    // Lowering the case can move a letter a little, which an excerpt survives.
    let start = text.floor_char_boundary(at.saturating_sub(EXCERPT_BYTES).min(text.len()));
    let end = text.ceil_char_boundary((at + EXCERPT_BYTES).min(text.len()));
    let mut shown = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if start > 0 {
        shown.insert(0, '…');
    }
    if end < text.len() {
        shown.push('…');
    }
    Some(shown)
}

/// Whether a file can have words: one that says it is no text, or is too long,
/// is not read.
fn may_have_words(entry: &Value) -> bool {
    entry["mimeType"].as_str().is_none_or(is_text_type)
        && entry["size"]
            .as_u64()
            .is_none_or(|size| size <= MAX_TEXT_BYTES as u64)
}

/// Whether the server said that this one thing cannot be had, and not that it
/// is failing.
fn says_no(error: &ErrorData) -> bool {
    error.code == ErrorCode::INVALID_PARAMS
        || error.code == ErrorCode::RESOURCE_NOT_FOUND
        || error
            .data
            .as_ref()
            .is_some_and(|data| data["reason"].is_string())
}

/// The data labels on a file that was read and on its entry, combined, for the
/// entry that now shows a part of it.
fn labels_of(read: &ReadResourceResult, entry: &Value) -> Option<Map<String, Value>> {
    if !enabled(McpExtension::Labels) {
        return None;
    }
    let labels = RunLabels::default();
    for answer in [&json!(read), entry] {
        labels.note_result("", answer, &LabelSource::Unknown);
    }
    labels.report().map(|report| report.schemes)
}

impl LabMcpServer {
    /// Read one file as `resources/read` would, interceptors included. `None`
    /// when they keep it from the caller or it is no finished answer.
    async fn read_for_search(
        &self,
        address: String,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<ReadResourceResult>, ErrorData> {
        let request = ReadResourceRequestParams::new(address);
        let Ok(call) = self.intercept_resource(&request, context).await else {
            return Ok(None);
        };
        let read = self.read_resource_impl(request, context.clone()).await?;
        let ReadResourceResponse::Complete(read) = read else {
            return Ok(None);
        };
        let shown = crate::mcp::interceptors::respond_result(call.as_ref(), read, context).await;
        Ok(shown.ok())
    }

    /// Search the directory at `uri` and below it.
    pub(super) async fn search_upstream(
        &self,
        uri: &str,
        params: &Value,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let refuse = |error| operation_error(Method::Search, uri, error);
        let request = Params::parse(Method::Search, params)?;
        let glob = request
            .glob
            .as_deref()
            .map(path_pattern)
            .transpose()
            .map_err(refuse)?;
        let words: Option<Vec<String>> = request.query.as_deref().map(|query| {
            query
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        });
        if glob.is_none() && words.is_none() {
            return Err(refuse(ResourceOpError::InvalidParams(
                "give a glob, a query, or both".into(),
            )));
        }
        if words.as_ref().is_some_and(Vec::is_empty)
            || request
                .query
                .as_ref()
                .is_some_and(|query| query.len() > MAX_QUERY_BYTES)
        {
            return Err(refuse(ResourceOpError::InvalidParams(format!(
                "the query must be from 1 to {MAX_QUERY_BYTES} bytes"
            ))));
        }
        let of = digest(
            "labby-upstream-search-v1",
            [
                uri,
                request.glob.as_deref().unwrap_or_default(),
                request.query.as_deref().unwrap_or_default(),
            ],
        );
        let mut places = decode_cursor::<Vec<Place>>(&of, request.cursor.as_deref())
            .map_err(refuse)?
            .unwrap_or_else(|| vec![Place::new(uri.to_owned())]);
        // A run can be held to some servers, which only `uri` was checked for.
        let server = uri
            .strip_prefix("lab://upstream/")
            .and_then(|rest| rest.find('/'))
            .map_or(uri, |end| &uri[..="lab://upstream/".len() + end]);
        if places.len() > MAX_DEPTH || places.iter().any(|place| !place.uri.starts_with(server)) {
            return Err(refuse(ResourceOpError::InvalidParams(
                "the cursor does not belong to this request".into(),
            )));
        }

        let started = Instant::now();
        let (mut requests, mut unreadable) = (0, 0_usize);
        let mut found = Vec::new();
        // The cursor does not hold the page that was listed last, so stopping
        // right after a slow listing would lead back to the same place.
        let mut just_listed = false;
        while let Some(place) = places.last_mut() {
            let spent = requests >= MAX_REQUESTS || started.elapsed() >= MAX_TIME;
            if found.len() >= MAX_RESULTS || (spent && !just_listed) {
                break;
            }
            just_listed = false;
            let left = MAX_TIME.saturating_sub(started.elapsed()).max(MIN_STEP);
            let mut entry = match place.step() {
                Step::Entry(entry) => entry,
                Step::Leave => {
                    places.pop();
                    continue;
                }
                Step::List => {
                    requests += 1;
                    let mut list = json!({ "uri": place.uri });
                    if let Some(cursor) = &place.cursor {
                        list["cursor"] = cursor.as_str().into();
                    }
                    let listed = tokio::time::timeout(
                        left,
                        Box::pin(self.upstream_resource_operation(
                            Method::List,
                            &place.uri,
                            list,
                            context,
                        )),
                    )
                    .await;
                    let Ok(listed) = listed else {
                        // The next call comes to this directory first, and has
                        // all its time for it.
                        if requests > 1 {
                            break;
                        }
                        if places.len() == 1 {
                            return Err(ErrorData::internal_error(
                                "the server took too long to list this directory",
                                Some(json!({ "uri": uri, "kind": "timeout" })),
                            ));
                        }
                        unreadable += 1;
                        places.pop();
                        continue;
                    };
                    match listed {
                        Ok(mut listed) => {
                            place.page = Some(Page {
                                entries: match listed["resources"].take() {
                                    Value::Array(entries) => entries,
                                    _ => Vec::new(),
                                },
                                next: listed["nextCursor"].as_str().map(str::to_owned),
                            });
                            just_listed = true;
                        }
                        Err(error) if places.len() > 1 && says_no(&error) => {
                            unreadable += 1;
                            places.pop();
                        }
                        Err(error) => return Err(error),
                    }
                    continue;
                }
            };
            let Some(address) = entry["uri"].as_str().map(str::to_owned) else {
                continue;
            };
            if entry["mimeType"] == DIRECTORY_TYPE {
                // One that leads back to where the walk is would never end.
                if places.iter().any(|place| place.uri == address) {
                    continue;
                }
                if places.len() < MAX_DEPTH {
                    places.push(Place::new(address));
                } else {
                    unreadable += 1;
                }
                continue;
            }
            let name = entry["name"].as_str().unwrap_or_default();
            if glob
                .as_ref()
                .is_some_and(|glob| !glob.is_match(relative(uri, &address, name)))
            {
                continue;
            }
            if let Some(words) = &words {
                if !may_have_words(&entry) {
                    continue;
                }
                requests += 1;
                let read =
                    tokio::time::timeout(left, Box::pin(self.read_for_search(address, context)))
                        .await;
                let Ok(read) = read else {
                    // The next call lists this directory again and then comes to
                    // this file. If that is what just happened, pass it over.
                    if requests <= 2 {
                        unreadable += 1;
                        continue;
                    }
                    if let Some(place) = places.last_mut() {
                        place.done -= 1;
                    }
                    break;
                };
                let read = match read {
                    Ok(Some(read)) => read,
                    Err(error) if !says_no(&error) => {
                        // The server is failing, so the files that are left
                        // are not passed over: go on from this one later.
                        if found.is_empty() {
                            return Err(error);
                        }
                        if let Some(place) = places.last_mut() {
                            place.done -= 1;
                        }
                        break;
                    }
                    _ => {
                        unreadable += 1;
                        continue;
                    }
                };
                let labels = labels_of(&read, &entry);
                let shown = read.contents.iter().find_map(|contents| match contents {
                    ResourceContents::TextResourceContents { text, .. }
                        if text.len() <= MAX_TEXT_BYTES =>
                    {
                        excerpt(text, words)
                    }
                    _ => None,
                });
                let Some(shown) = shown else { continue };
                if !entry["_meta"].is_object() {
                    entry["_meta"] = json!({});
                }
                entry["_meta"][SNIPPET_META] = shown.into();
                if let Some(schemes) = labels {
                    entry["_meta"][DATA_LABELS_KEY] = json!({ "schemes": schemes });
                }
            }
            found.push(entry);
        }

        let mut result = json!({
            "resources": found,
            "ttlMs": 0,
            "cacheScope": "private",
        });
        if !places.is_empty() {
            let cursor = encode_cursor(&of, places).map_err(refuse)?;
            if cursor.len() > MAX_CURSOR_BYTES {
                return Err(refuse(ResourceOpError::NotSupported(
                    "the addresses here are too long to search on; search a deeper directory"
                        .into(),
                )));
            }
            result["nextCursor"] = cursor.into();
        }
        if unreadable > 0 {
            result["_meta"] = json!({ UNREADABLE_META: unreadable });
        }
        Ok(result)
    }
}
