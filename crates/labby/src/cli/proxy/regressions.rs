#[cfg(feature = "gateway")]
use super::*;

#[test]
#[cfg(feature = "gateway")]
fn local_exposure_binds_the_requested_port() {
    let args = parse(["proxy", "--local", "--auth", "none", "--port", "18765", "x"]);
    let prefs = args.resolve_preferences(&LabConfig::default());
    let local = local_runtime_preferences(&prefs).unwrap();
    assert_eq!(local.port.fixed(), Some(18_765));

    // A port saved for local exposure is the loopback port too.
    let mut config = LabConfig::default();
    config.proxy.exposure = crate::proxy::config::ProxyExposure::Local;
    config.proxy.auth = crate::proxy::config::ProxyAuthMode::None;
    config.proxy.port = crate::proxy::config::ProxyPortPreference::Fixed(18_766);
    let prefs = parse(["proxy", "x"]).resolve_preferences(&config);
    let local = local_runtime_preferences(&prefs).unwrap();
    assert_eq!(local.port.fixed(), Some(18_766));
}

#[test]
#[cfg(feature = "gateway")]
fn local_override_ignores_a_port_saved_for_publication() {
    let mut config = LabConfig::default();
    config.proxy.exposure = crate::proxy::config::ProxyExposure::Funnel;
    config.proxy.auth = crate::proxy::config::ProxyAuthMode::Oauth;
    config.proxy.port = crate::proxy::config::ProxyPortPreference::Fixed(443);
    let prefs = parse(["proxy", "--local", "--auth", "none", "x"]).resolve_preferences(&config);
    assert_eq!(
        local_runtime_preferences(&prefs).unwrap().port.fixed(),
        None
    );
    let prefs = parse(["proxy", "--local", "--auth", "none", "--port", "18765", "x"])
        .resolve_preferences(&config);
    assert_eq!(
        local_runtime_preferences(&prefs).unwrap().port.fixed(),
        Some(18_765)
    );
}
