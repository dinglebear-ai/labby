use super::*;

fn env(
    stream_is_tty: bool,
    no_color: bool,
    term: Option<&str>,
    colorterm: Option<&str>,
) -> RenderEnv {
    RenderEnv {
        stream_is_tty,
        no_color,
        term: term.map(str::to_string),
        colorterm: colorterm.map(str::to_string),
        lang: Some("en_US.UTF-8".to_string()),
        lab_symbols: None,
        columns: Some(100),
        ci: false,
    }
}

#[test]
fn auto_tty_without_no_color_prefers_truecolor_when_available() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Auto,
        env(true, false, Some("xterm-256color"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::TrueColor);
}

#[test]
fn auto_non_tty_disables_color() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Auto,
        env(false, false, Some("xterm-256color"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::Plain);
}

#[test]
fn auto_with_no_color_disables_color() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Auto,
        env(true, true, Some("xterm-256color"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::Plain);
}

#[test]
fn forced_color_ignores_no_color_and_non_tty() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Color,
        env(false, true, Some("xterm-256color"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::TrueColor);
}

#[test]
fn plain_forces_unstyled_output() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Plain,
        env(true, false, Some("xterm-256color"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::Plain);
}

fn theme_at(level: ColorLevel) -> CliTheme {
    CliTheme::from_context(RenderContext {
        level,
        symbols: SymbolMode::Unicode,
        columns: 100,
        interactive: false,
    })
}

#[test]
fn accents_emit_aurora_truecolor_triples() {
    // (method output, expected dark-mode Aurora RGB)
    let t = theme_at(ColorLevel::TrueColor);
    let cases = [
        (t.accent("x"), "38;2;41;182;246"), // accent-primary #29b6f6
        (t.service_name("x"), "38;2;249;168;196"), // accent-pink    #f9a8c4
        (t.info("x"), "38;2;114;200;245"),  // info           #72c8f5
        (t.success("x"), "38;2;125;211;199"), // success        #7dd3c7
        (t.warn("x"), "38;2;198;163;107"),  // warn           #c6a36b
        (t.error("x"), "38;2;199;132;144"), // error          #c78490
    ];
    for (rendered, escape) in cases {
        assert!(
            rendered.contains(escape),
            "expected truecolor escape {escape}, got: {rendered:?}"
        );
    }
}

#[test]
fn accents_emit_aurora_ansi256_indices() {
    let t = theme_at(ColorLevel::Ansi256);
    let cases = [
        (t.service_name("x"), aurora::SERVICE_NAME),
        (t.info("x"), aurora::INFO),
    ];
    for (rendered, idx) in cases {
        assert!(
            rendered.contains(&format!("38;5;{idx}")),
            "expected ansi256 index {idx}, got: {rendered:?}"
        );
    }
}

#[test]
fn plain_level_strips_all_accent_escapes() {
    let t = theme_at(ColorLevel::Plain);
    for rendered in [t.info("x"), t.service_name("x")] {
        assert_eq!(rendered, "x", "plain mode must not emit escapes");
    }
}

#[test]
fn symbol_mode_falls_back_to_ascii_for_dumb_term() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Auto,
        RenderEnv {
            stream_is_tty: true,
            no_color: false,
            term: Some("dumb".to_string()),
            colorterm: None,
            lang: Some("C".to_string()),
            lab_symbols: None,
            columns: Some(80),
            ci: false,
        },
    );
    assert_eq!(ctx.symbols, SymbolMode::Ascii);
}

#[test]
fn auto_disables_style_and_animation_in_ci() {
    let mut environment = env(true, false, Some("xterm-256color"), Some("truecolor"));
    environment.ci = true;
    let ctx = RenderContext::from_policy(ColorPolicy::Auto, environment);
    assert_eq!(ctx.level, ColorLevel::Plain);
    assert!(!ctx.animations_enabled());
}

#[test]
fn auto_disables_style_and_animation_for_dumb_terminal() {
    let ctx = RenderContext::from_policy(
        ColorPolicy::Auto,
        env(true, false, Some("dumb"), Some("truecolor")),
    );
    assert_eq!(ctx.level, ColorLevel::Plain);
    assert_eq!(ctx.symbols, SymbolMode::Ascii);
    assert!(!ctx.animations_enabled());
}

#[test]
fn terminal_width_is_bounded_for_predictable_layouts() {
    let mut narrow = env(true, false, Some("xterm-256color"), None);
    narrow.columns = Some(12);
    let mut wide = narrow.clone();
    wide.columns = Some(999);
    assert_eq!(
        RenderContext::from_policy(ColorPolicy::Auto, narrow).columns,
        40
    );
    assert_eq!(
        RenderContext::from_policy(ColorPolicy::Auto, wide).columns,
        240
    );
}
