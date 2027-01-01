use super::*;
use crate::{ColorPolicy, RenderEnv};
use serde_json::json;

fn json_format() -> OutputFormat {
    OutputFormat::from_json_flag(true, ColorPolicy::Auto, RenderEnv::stdout())
}

fn human_format() -> OutputFormat {
    OutputFormat::from_json_flag(false, ColorPolicy::Plain, RenderEnv::stdout())
}

#[test]
fn json_format_is_compact() {
    let val = json!({"name": "test", "count": 42});
    let out = render(&val, json_format()).unwrap();
    assert!(!out.contains('\n'), "Json format must be single-line");
}

#[test]
fn human_format_is_pretty() {
    let val = json!({"name": "test", "count": 42});
    let out = render(&val, human_format()).unwrap();
    assert!(out.contains('\n'), "Human format must be multi-line");
}

#[test]
fn formats_differ() {
    let val = json!({"a": 1});
    let human = render(&val, human_format()).unwrap();
    let json = render(&val, json_format()).unwrap();
    assert_ne!(human, json, "Human and Json must produce different output");
}

#[test]
fn from_json_flag() {
    assert!(json_format().is_json());
    assert!(human_format().is_human());
}

#[test]
fn health_rows_render_as_status_table() {
    let val = json!([
        {
            "service": "gateway-alpha",
            "reachable": true,
            "auth_ok": true,
            "version": "5.17.2",
            "latency_ms": 41,
            "message": "healthy"
        },
        {
            "service": "unifi",
            "reachable": false,
            "auth_ok": false,
            "version": null,
            "latency_ms": 0,
            "message": "not configured"
        }
    ]);

    let out = render(&val, human_format()).unwrap();
    assert!(out.contains("Service Health"));
    assert!(out.contains("gateway-alpha"));
    assert!(out.contains("unifi"));
    assert!(out.contains("✓") || out.contains("ok"));
    assert!(out.contains("✗") || out.contains('x'));
}

#[test]
fn doctor_report_renders_summary() {
    let val = json!({
        "findings": [
            {"service": "gateway-alpha", "check": "env:GATEWAY_ALPHA_URL", "severity": "ok", "message": "GATEWAY_ALPHA_URL is set"},
            {"service": "gateway-alpha", "check": "env:GATEWAY_ALPHA_API_KEY", "severity": "fail", "message": "GATEWAY_ALPHA_API_KEY is missing"}
        ]
    });

    let out = render(&val, human_format()).unwrap();
    assert!(out.contains("Doctor Report"));
    // Service-grouped summary: per-service row, not per-check.
    assert!(out.contains("gateway-alpha"));
    assert!(out.contains("env"));
    assert!(out.contains("✓") || out.contains("ok"));
    assert!(out.contains("✗") || out.contains('x'));
    // Per-check detail is hidden in default (grouped) mode.
    assert!(!out.contains("is set"));
    assert!(!out.contains("is missing"));
}

#[test]
fn catalog_renders_nested_layout_without_key_count_artifacts() {
    let val = serde_json::json!({
        "services": [
            {
                "name": "gateway-alpha",
                "description": "Example gateway",
                "category": "upstream",
                "status": "available",
                "requires_http_subject": false,
                "actions": [
                    {"name": "status.get", "description": "", "destructive": false, "params": [], "returns": ""},
                    {"name": "status.update", "description": "", "destructive": false, "params": [], "returns": ""},
                    {"name": "health.list", "description": "", "destructive": false, "params": [], "returns": ""},
                    {"name": "health.reset", "description": "", "destructive": true, "params": [], "returns": ""},
                    {"name": "history.list", "description": "", "destructive": false, "params": [], "returns": ""},
                    {"name": "root.list", "description": "", "destructive": false, "params": [], "returns": ""},
                    {"name": "tag.list", "description": "", "destructive": false, "params": [], "returns": ""}
                ]
            }
        ]
    });
    let out = render(&val, human_format()).unwrap();
    let plain = strip_ansi_escapes::strip_str(&out);
    assert!(plain.contains("Lab"));
    assert!(plain.contains("gateway-alpha"));
    assert!(plain.contains("upstream"));
    assert!(plain.contains("7 actions"));
    assert!(plain.contains("status.get"));
    assert!(plain.contains("(+"));
    assert!(plain.contains("more"));
    assert!(plain.contains("labby help gateway-alpha"));
    // The old `{5 keys}` artifact must not appear.
    assert!(
        !plain.contains("{5 keys}"),
        "nested ActionEntry rendered as '{{N keys}}' artifact"
    );
    assert!(!plain.contains("keys}"), "any 'keys}}' artifact leaked");
}

fn human_at(columns: usize, symbols: super::super::theme::SymbolMode) -> OutputFormat {
    OutputFormat::from_json_flag(
        false,
        ColorPolicy::Plain,
        RenderEnv {
            stream_is_tty: false,
            no_color: false,
            term: Some("dumb".into()),
            colorterm: None,
            lang: Some("C".into()),
            lab_symbols: Some(match symbols {
                super::super::theme::SymbolMode::Unicode => "unicode".into(),
                super::super::theme::SymbolMode::Ascii => "ascii".into(),
            }),
            columns: Some(columns),
            ci: false,
        },
    )
}

#[test]
fn narrow_tables_use_scannable_key_value_blocks() {
    let value = json!([
        {"name": "gateway-alpha", "status": "healthy", "message": "ready"},
        {"name": "gateway-beta", "status": "degraded", "message": "authentication required"}
    ]);
    let out = render(&value, human_at(40, super::super::theme::SymbolMode::Ascii)).unwrap();
    assert!(out.contains("name"));
    assert!(out.contains("gateway-alpha"));
    assert!(out.contains("\n\nname"));
    assert!(!out.contains('─'));
    assert!(!out.contains("\x1b["));
}

#[test]
fn ascii_mode_removes_unicode_structure_symbols() {
    let value = json!({"servers": [{"name": "alpha"}], "enabled": true});
    let out = render(&value, human_at(80, super::super::theme::SymbolMode::Ascii)).unwrap();
    for symbol in ['•', '▸', '✓', '✗', '⚠', '─', '·', '∅'] {
        assert!(
            !out.contains(symbol),
            "unexpected unicode symbol {symbol:?}: {out}"
        );
    }
    assert!(!out.contains("\x1b["));
}
