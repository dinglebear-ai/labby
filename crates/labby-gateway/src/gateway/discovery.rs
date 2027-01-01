pub mod claude_code;
pub mod claude_desktop;
pub mod codex;
pub mod cursor;
pub mod gemini;
pub mod opencode;
pub mod vscode;
pub mod windsurf;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use labby_runtime::gateway_config::{ImportSource, UpstreamConfig};

/// A single MCP server discovered from an external config file.
#[derive(Debug, Clone)]
pub struct DiscoveredServer {
    pub name: String,
    pub spec: UpstreamConfig,
    pub source_client: String,
    pub source_path: String,
    pub env_key_count: usize,
}

#[derive(Debug, Clone)]
pub struct DiscoveryReport {
    pub servers: Vec<DiscoveredServer>,
    pub scanned_clients: Vec<String>,
    pub matched_paths: Vec<String>,
    pub discovered_by_client: BTreeMap<String, usize>,
    pub duplicates_omitted: usize,
}

pub(crate) fn normalize_discovered_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(128));
    let mut previous_was_dash = false;

    for ch in raw.trim().chars() {
        let next = if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            ch
        } else {
            '-'
        };

        if next == '-' && previous_was_dash {
            continue;
        }
        out.push(next);
        previous_was_dash = next == '-';

        if out.len() >= 128 {
            break;
        }
    }

    let normalized = out.trim_matches(['-', '_', '.']).to_string();
    if normalized.is_empty() {
        "mcp-server".to_string()
    } else {
        normalized
    }
}

/// Scan all known MCP config locations and return deduplicated discovered servers.
///
/// Deduplication is by name; first-seen wins. Clients are scanned in a stable
/// order: cursor, claude-code, claude-desktop, codex, windsurf, opencode, vscode, gemini.
/// GitHub Copilot is covered by the vscode scanner (Copilot uses VS Code's mcp.json).
pub fn discover_all(home: &Path) -> Vec<DiscoveredServer> {
    discover_with_report(home, &[]).servers
}

pub fn discover_with_report(home: &Path, selected_clients: &[String]) -> DiscoveryReport {
    discover_with_report_roots(home, selected_clients, None)
}

fn discover_with_report_roots(
    home: &Path,
    selected_clients: &[String],
    appdata_override: Option<&Path>,
) -> DiscoveryReport {
    let mut seen: HashMap<String, DiscoveredServer> = HashMap::new();
    let mut ordered: Vec<String> = Vec::new();
    let client_selected = |client: &str| {
        selected_clients.is_empty() || selected_clients.iter().any(|selected| selected == client)
    };
    let mut scans = Vec::new();
    if client_selected("cursor") {
        scans.push(("cursor", cursor::discover(home)));
    }
    if client_selected("claude-code") {
        scans.push(("claude-code", claude_code::discover(home)));
    }
    if client_selected("claude-desktop") {
        scans.push(("claude-desktop", claude_desktop::discover(home)));
    }
    if client_selected("codex") {
        scans.push(("codex", codex::discover(home)));
    }
    if client_selected("windsurf") {
        scans.push(("windsurf", windsurf::discover(home)));
    }
    if client_selected("opencode") {
        scans.push((
            "opencode",
            if let Some(appdata) = appdata_override {
                opencode::discover_with_roots(home, Some(&home.join(".config")), Some(appdata))
            } else {
                opencode::discover(home)
            },
        ));
    }
    if client_selected("vscode") {
        scans.push((
            "vscode",
            if let Some(appdata) = appdata_override {
                vscode::discover_with_appdata(home, Some(appdata))
            } else {
                vscode::discover(home)
            },
        ));
    }
    if client_selected("gemini") {
        scans.push(("gemini", gemini::discover(home)));
    }
    let scanned_clients = scans
        .iter()
        .map(|(client, _)| (*client).to_string())
        .collect();
    let mut discovered_by_client = BTreeMap::new();
    let mut matched_paths = BTreeSet::new();
    let mut all = Vec::new();
    for (client, servers) in scans {
        discovered_by_client.insert(client.to_string(), servers.len());
        matched_paths.extend(servers.iter().map(|server| server.source_path.clone()));
        all.extend(servers);
    }
    let discovered_count = all.len();

    for server in all {
        if !seen.contains_key(&server.name) {
            ordered.push(server.name.clone());
            seen.insert(server.name.clone(), server);
        }
    }

    let servers = ordered
        .into_iter()
        .filter_map(|name| seen.remove(&name))
        .collect::<Vec<_>>();
    DiscoveryReport {
        duplicates_omitted: discovered_count.saturating_sub(servers.len()),
        servers,
        scanned_clients,
        matched_paths: matched_paths.into_iter().collect(),
        discovered_by_client,
    }
}

/// Test-only override for the discovery root.
///
/// Discovery walks a real home directory looking for editor MCP configs. In a
/// test that must be pinned: on a developer machine that actually uses these
/// tools, discovery finds live servers and any import of them behaves
/// unpredictably (a stdio command outside the spawn-guard allowlist, for
/// instance), failing tests for reasons unrelated to what they assert.
#[cfg(test)]
static TEST_HOME_DIR: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn set_test_home_dir(path: Option<PathBuf>) {
    *TEST_HOME_DIR
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = path;
}

/// RAII pin for [`set_test_home_dir`].
///
/// The override is process-global and nextest runs tests concurrently in one
/// binary, so clearing it with a trailing call at the end of a test body leaks
/// the pin to unrelated tests whenever the body panics or returns early.
#[cfg(test)]
pub(crate) struct TestHomeDirGuard(Option<PathBuf>);

#[cfg(test)]
impl TestHomeDirGuard {
    pub(crate) fn set(path: PathBuf) -> Self {
        let previous = TEST_HOME_DIR
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        set_test_home_dir(Some(path));
        Self(previous)
    }
}

#[cfg(test)]
impl Drop for TestHomeDirGuard {
    fn drop(&mut self) {
        set_test_home_dir(self.0.take());
    }
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_HOME_DIR
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("test home dir lock")
        .clone()
    {
        return Some(path);
    }
    dirs::home_dir()
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn xdg_config_home(home: &Path) -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
}

pub(crate) fn extract_mcp_entries(
    value: &Value,
    allow_root_fallback: bool,
) -> Vec<(String, &Value)> {
    for key in &["mcpServers", "servers", "mcp"] {
        if let Some(map) = value.get(key).and_then(|v| v.as_object()) {
            return map.iter().map(|(k, v)| (k.clone(), v)).collect();
        }
    }
    if allow_root_fallback {
        if let Some(map) = value.as_object() {
            let looks_like_servers = map.values().any(|v| {
                v.as_object()
                    .map(|o| o.contains_key("command") || o.contains_key("url"))
                    .unwrap_or(false)
            });
            if looks_like_servers {
                return map.iter().map(|(k, v)| (k.clone(), v)).collect();
            }
        }
    }
    vec![]
}

pub(crate) fn read_json(path: &Path) -> Option<Value> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::debug!(
                path = %path.display(),
                kind = "io_error",
                error = %e,
                "discovery: skipping unreadable config"
            );
            return None;
        }
    };
    // Strip JSONC-style comments by using a lenient approach: serde_json doesn't
    // support JSONC natively, so strip line comments and block comments first.
    let stripped = strip_jsonc_comments(&raw);
    match serde_json::from_str(&stripped) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                kind = "decode_error",
                error = %e,
                "discovery: skipping malformed config"
            );
            None
        }
    }
}

/// Strip `//` line comments and `/* */` block comments from JSON-like text.
fn strip_jsonc_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    let mut in_string = false;

    while let Some(ch) = chars.next() {
        match ch {
            '"' if !in_string => {
                in_string = true;
                out.push(ch);
            }
            '"' if in_string => {
                in_string = false;
                out.push(ch);
            }
            '\\' if in_string => {
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '/' if !in_string => match chars.peek() {
                Some('/') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if c == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                }
                Some('*') => {
                    chars.next();
                    let mut prev = ' ';
                    for c in chars.by_ref() {
                        if prev == '*' && c == '/' {
                            break;
                        }
                        prev = c;
                    }
                }
                _ => out.push(ch),
            },
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn entry_to_upstream(
    name: &str,
    entry: &Value,
    source_client: &str,
    source_path: &str,
    imported_at: &str,
) -> Option<UpstreamConfig> {
    let command = entry
        .get("command")
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(arr) => arr.first().and_then(|v| v.as_str()).map(String::from),
            _ => None,
        })
        .or_else(|| {
            entry
                .get("executable")
                .and_then(Value::as_str)
                .map(String::from)
        });

    let url = entry
        .get("url")
        .or_else(|| entry.get("baseUrl"))
        .or_else(|| entry.get("base_url"))
        .or_else(|| entry.get("serverUrl"))
        .or_else(|| entry.get("server_url"))
        .and_then(Value::as_str)
        .map(String::from);

    if command.is_none() && url.is_none() {
        tracing::trace!(
            name = %name,
            source_client = %source_client,
            source_path = %source_path,
            reason = "missing command and url",
            "discovery: skipping entry with no command or url"
        );
        return None;
    }

    let args: Vec<String> = if command.is_some() {
        // If command was an array, remaining elements are args
        match entry.get("command") {
            Some(Value::Array(arr)) if arr.len() > 1 => arr[1..]
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            _ => entry
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        }
    } else {
        vec![]
    };

    let normalized_name = normalize_discovered_name(name);
    let transport_fingerprint = transport_fingerprint(url.as_deref(), command.as_deref(), &args);
    Some(UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        name: normalized_name.clone(),
        enabled: false,
        url,
        command,
        args,
        env: BTreeMap::new(),
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        proxy_resources: true,
        proxy_prompts: true,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: Some(
            ImportSource::new(source_client, source_path, imported_at)
                .with_server_name(normalized_name)
                .with_transport_fingerprint(transport_fingerprint),
        ),
        priority: 1.0,
    })
}

fn canonical_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_lowercase()
}

fn transport_fingerprint(url: Option<&str>, command: Option<&str>, args: &[String]) -> String {
    let mut hasher = Sha256::new();
    match (url, command) {
        (Some(url), _) => {
            hasher.update(b"http\0");
            hasher.update(canonical_url(url).as_bytes());
        }
        (_, Some(command)) => {
            hasher.update(b"stdio\0");
            hasher.update(command.trim().as_bytes());
            for arg in args {
                hasher.update(b"\0");
                hasher.update(arg.as_bytes());
            }
        }
        _ => hasher.update(b"unknown"),
    }
    hex::encode(hasher.finalize())
}

pub(crate) fn env_key_count(entry: &Value) -> usize {
    entry
        .get("env")
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len)
}

pub(crate) fn scan_paths(
    paths: &[PathBuf],
    source_client: &str,
    allow_root_fallback: bool,
) -> Vec<DiscoveredServer> {
    let now = jiff::Timestamp::now().to_string();
    let mut results = Vec::new();

    for path in paths {
        let Some(value) = read_json(path) else {
            continue;
        };
        let path_str = path.to_string_lossy().to_string();
        let entries = extract_mcp_entries(&value, allow_root_fallback);
        for (name, entry) in entries {
            if let Some(spec) = entry_to_upstream(&name, entry, source_client, &path_str, &now) {
                results.push(DiscoveredServer {
                    name: spec.name.clone(),
                    spec,
                    source_client: source_client.to_string(),
                    source_path: path_str.clone(),
                    env_key_count: env_key_count(entry),
                });
            }
        }
        // Don't stop at first path — scan all paths and let caller dedup if needed.
    }

    results
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn strip_jsonc_comments_handles_all_cases() {
        let cases: &[(&str, &str)] = &[
            // URL strings with // must not be stripped
            (
                r#"{"url": "https://host/path"}"#,
                r#"{"url": "https://host/path"}"#,
            ),
            // Block comment markers inside string survive
            (
                r#"{"key": "/* not stripped */"}"#,
                r#"{"key": "/* not stripped */"}"#,
            ),
            // Line comment after value is stripped
            ("{\"k\": 1} // comment", "{\"k\": 1} "),
            // Block comment stripped
            ("{/* x */\"k\":1}", "{\"k\":1}"),
            // Unterminated block — no panic, rest is empty
            ("{\"k\": 1} /* never closed", "{\"k\": 1} "),
        ];
        for (input, expected) in cases {
            assert_eq!(
                &super::strip_jsonc_comments(input),
                expected,
                "input: {input:?}"
            );
        }
    }

    #[test]
    fn strip_jsonc_comments_preserves_newlines_in_line_comments() {
        let input = "{\n// comment line\n\"k\":1\n}";
        let output = super::strip_jsonc_comments(input);
        // The newline after the comment should be preserved
        assert!(output.contains('\n'));
        assert!(!output.contains("comment line"));
        assert!(output.contains("\"k\":1"));
    }

    #[test]
    fn strip_jsonc_comments_escaped_backslash_before_closing_quote() {
        // Escaped backslash before closing quote: string ends at the quote after \\
        // The // comment that follows should be stripped
        let input = r#"{"k": "end\\"}//comment"#;
        let output = super::strip_jsonc_comments(input);
        assert!(
            !output.contains("comment"),
            "line comment should be stripped: {output:?}"
        );
        assert!(
            output.contains("end\\\\"),
            "escaped backslash in string should survive: {output:?}"
        );
    }

    #[test]
    fn strip_jsonc_comments_nested_block_comment_markers_in_string() {
        // Block comment markers inside a string must not terminate the string
        let input = r#"{"k": "a /* b */"}"#;
        let output = super::strip_jsonc_comments(input);
        assert_eq!(output, r#"{"k": "a /* b */"}"#);
    }

    #[test]
    fn entry_to_upstream_command_array_extracts_first_as_command() {
        let entry = json!({"command": ["node", "server.js"]});
        let spec = super::entry_to_upstream("x", &entry, "test", "/p", "2026-01-01T00:00:00Z")
            .expect("should produce spec");
        assert_eq!(spec.command.as_deref(), Some("node"));
        assert_eq!(spec.args, vec!["server.js"]);
    }

    #[test]
    fn entry_to_upstream_normalizes_external_names_to_gateway_names() {
        let entry = json!({"command": "npx", "args": ["-y", "shadcn-ui-mcp"]});
        let spec = super::entry_to_upstream(
            "shadcn/ui",
            &entry,
            "gemini",
            "/home/alice/.gemini/mcp.json",
            "2026-01-01T00:00:00Z",
        )
        .expect("should produce spec");

        assert_eq!(spec.name, "shadcn-ui");
        spec.validate().expect("normalized import name is valid");
    }

    #[test]
    fn entry_to_upstream_single_element_array_uses_sibling_args() {
        // len==1 array falls through to read the sibling "args" key
        let entry = json!({"command": ["node"], "args": ["x", "y"]});
        let spec = super::entry_to_upstream("x", &entry, "test", "/p", "2026-01-01T00:00:00Z")
            .expect("should produce spec");
        assert_eq!(spec.command.as_deref(), Some("node"));
        assert_eq!(spec.args, vec!["x", "y"]);
    }

    #[test]
    fn entry_to_upstream_multi_element_array_ignores_sibling_args() {
        // len>1 array: remaining elements ARE the args, sibling ignored
        let entry = json!({"command": ["node", "s.js"], "args": ["ignored"]});
        let spec = super::entry_to_upstream("x", &entry, "test", "/p", "2026-01-01T00:00:00Z")
            .expect("should produce spec");
        assert_eq!(spec.command.as_deref(), Some("node"));
        assert_eq!(spec.args, vec!["s.js"]);
    }

    #[test]
    fn entry_to_upstream_empty_array_yields_none() {
        let entry = json!({"command": []});
        assert!(
            super::entry_to_upstream("x", &entry, "test", "/p", "2026-01-01T00:00:00Z").is_none()
        );
    }

    #[test]
    fn entry_to_upstream_non_string_array_element_yields_none() {
        let entry = json!({"command": [42, "server.js"]});
        assert!(
            super::entry_to_upstream("x", &entry, "test", "/p", "2026-01-01T00:00:00Z").is_none()
        );
    }

    #[test]
    fn imported_upstream_does_not_copy_raw_env_values() {
        let entry = json!({
            "command": "example-mcp",
            "args": ["--serve"],
            "env": {
                "API_TOKEN": "secret-token",
                "MODE": "local"
            }
        });

        let spec = super::entry_to_upstream(
            "example",
            &entry,
            "test-client",
            "/home/alice/.config/test/mcp.json",
            "2026-05-14T00:00:00Z",
        )
        .expect("upstream spec");

        assert_eq!(super::env_key_count(&entry), 2);
        assert!(spec.env.is_empty());
        assert!(!spec.enabled);
        assert!(spec.imported_from.is_some());
    }

    #[test]
    fn extract_mcp_entries_prefers_mcp_servers_over_servers() {
        let v = serde_json::json!({
            "mcpServers": {"a": {"command": "x"}},
            "servers":    {"b": {"command": "y"}}
        });
        let entries = super::extract_mcp_entries(&v, false);
        let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["a"]);
    }

    #[test]
    fn extract_mcp_entries_root_fallback_disabled_returns_empty() {
        let v = serde_json::json!({"a": {"command": "x"}});
        assert_eq!(
            super::extract_mcp_entries(&v, false),
            Vec::<(String, &serde_json::Value)>::new()
        );
    }

    #[test]
    fn extract_mcp_entries_root_fallback_skips_non_server_root() {
        let v = serde_json::json!({"theme": "dark", "version": 1});
        assert_eq!(
            super::extract_mcp_entries(&v, true),
            Vec::<(String, &serde_json::Value)>::new()
        );
    }

    #[test]
    fn extract_mcp_entries_root_fallback_returns_server_looking_keys() {
        let v = serde_json::json!({
            "a": {"command": "node"},
            "b": {"url": "https://h"}
        });
        let entries = super::extract_mcp_entries(&v, true);
        assert_eq!(entries.len(), 2);
    }

    #[test]
    fn extract_mcp_entries_root_fallback_enabled_but_mcp_servers_key_present_uses_it() {
        // When mcpServers is present, root fallback is never reached
        let v = serde_json::json!({
            "mcpServers": {"canonical": {"command": "c"}},
            "root_server": {"command": "r"}
        });
        let entries = super::extract_mcp_entries(&v, true);
        let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["canonical"]);
    }

    #[test]
    fn discover_all_deduplicates_by_name_first_seen_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();

        // Cursor config with "shared" server — scanned first
        let cursor_dir = home.join(".cursor");
        std::fs::create_dir_all(&cursor_dir).unwrap();
        std::fs::write(
            cursor_dir.join("mcp.json"),
            r#"{"mcpServers": {"shared": {"command": "from-cursor"}}}"#,
        )
        .unwrap();

        // Claude Code settings.json with same "shared" server — scanned second
        let claude_dir = home.join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("settings.json"),
            r#"{"mcpServers": {"shared": {"command": "from-claude-code"}}}"#,
        )
        .unwrap();

        let results = super::discover_all(home);

        // cursor wins (first-seen)
        let shared: Vec<_> = results.iter().filter(|s| s.name == "shared").collect();
        assert_eq!(shared.len(), 1, "shared should appear exactly once");
        assert_eq!(
            shared[0].source_client, "cursor",
            "cursor should win as first-seen"
        );
        assert_eq!(
            shared[0].spec.command.as_deref(),
            Some("from-cursor"),
            "cursor command should be preserved"
        );
    }

    #[test]
    fn explained_discovery_covers_every_supported_client_and_reports_deduplication() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let write = |path: std::path::PathBuf, body: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };

        write(
            home.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"cursor-fixture":{"command":"cursor"},"shared":{"command":"cursor"}}}"#,
        );
        write(
            home.join(".claude/settings.json"),
            r#"{"mcpServers":{"claude-code-fixture":{"command":"claude-code"},"shared":{"command":"claude-code"}}}"#,
        );
        write(
            home.join(".codex/config.toml"),
            "[mcp_servers.codex-fixture]\ncommand = \"codex\"\n",
        );
        write(
            home.join(".codeium/windsurf/mcp_config.json"),
            r#"{"mcpServers":{"windsurf-fixture":{"command":"windsurf"}}}"#,
        );
        write(
            home.join(".gemini/mcp.json"),
            r#"{"mcpServers":{"gemini-fixture":{"command":"gemini"}}}"#,
        );

        #[cfg(target_os = "macos")]
        {
            write(
                home.join("Library/Application Support/Claude/claude_desktop_config.json"),
                r#"{"mcpServers":{"claude-desktop-fixture":{"command":"desktop"}}}"#,
            );
            write(
                home.join("Library/Application Support/Code/User/mcp.json"),
                r#"{"servers":{"vscode-fixture":{"command":"vscode"}}}"#,
            );
        }
        #[cfg(target_os = "windows")]
        {
            write(
                home.join("AppData/Roaming/Claude/claude_desktop_config.json"),
                r#"{"mcpServers":{"claude-desktop-fixture":{"command":"desktop"}}}"#,
            );
            write(
                home.join("AppData/Roaming/Code/User/mcp.json"),
                r#"{"servers":{"vscode-fixture":{"command":"vscode"}}}"#,
            );
            write(
                home.join("AppData/Roaming/opencode/opencode.json"),
                r#"{"mcp":{"opencode-fixture":{"command":"opencode"}}}"#,
            );
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            write(
                home.join(".config/Claude/claude_desktop_config.json"),
                r#"{"mcpServers":{"claude-desktop-fixture":{"command":"desktop"}}}"#,
            );
            write(
                home.join(".config/Code/User/mcp.json"),
                r#"{"servers":{"vscode-fixture":{"command":"vscode"}}}"#,
            );
        }
        #[cfg(not(target_os = "windows"))]
        write(
            home.join(".config/opencode/opencode.json"),
            r#"{"mcp":{"opencode-fixture":{"command":"opencode"}}}"#,
        );

        let report =
            super::discover_with_report_roots(home, &[], Some(&home.join("AppData/Roaming")));
        assert_eq!(report.scanned_clients.len(), 8);
        assert!(
            report
                .scanned_clients
                .iter()
                .all(|client| report.discovered_by_client.contains_key(client))
        );
        assert_eq!(report.duplicates_omitted, 1);
        for name in [
            "cursor-fixture",
            "claude-code-fixture",
            "claude-desktop-fixture",
            "codex-fixture",
            "windsurf-fixture",
            "opencode-fixture",
            "vscode-fixture",
            "gemini-fixture",
            "shared",
        ] {
            assert!(
                report.servers.iter().any(|server| server.name == name),
                "missing {name}"
            );
        }
        assert!(
            report
                .servers
                .iter()
                .all(|server| server.spec.env.is_empty())
        );
    }
}
