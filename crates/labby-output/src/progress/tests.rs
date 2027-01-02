use super::*;
use crate::theme::{ColorPolicy, RenderEnv};

#[test]
fn json_progress_is_hidden() {
    let format = OutputFormat::from_json_flag(
        true,
        ColorPolicy::Color,
        RenderEnv {
            stream_is_tty: true,
            no_color: false,
            term: Some("xterm-256color".into()),
            colorterm: None,
            lang: Some("en_US.UTF-8".into()),
            lab_symbols: None,
            columns: Some(80),
            ci: false,
        },
    );
    let progress = ProgressPhase::spinner(format, "Waiting");
    assert!(progress.bar.is_hidden());
}

#[test]
fn ci_progress_is_hidden() {
    let format = OutputFormat::from_json_flag(
        false,
        ColorPolicy::Auto,
        RenderEnv {
            stream_is_tty: true,
            no_color: false,
            term: Some("xterm-256color".into()),
            colorterm: None,
            lang: Some("en_US.UTF-8".into()),
            lab_symbols: None,
            columns: Some(80),
            ci: true,
        },
    );
    let progress = ProgressPhase::spinner(format, "Waiting");
    assert!(progress.bar.is_hidden());
}
