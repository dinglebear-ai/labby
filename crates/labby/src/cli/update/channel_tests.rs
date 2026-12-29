use super::*;

#[tokio::test]
async fn dry_run_uses_the_channel_saved_with_the_installation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".labby-update-channel"), "dev\n").unwrap();
    let format = OutputFormat::from_json_flag(
        true,
        crate::output::ColorPolicy::Plain,
        crate::output::RenderEnv::stdout(),
    );
    let args = |version: &str, channel| UpdateArgs {
        channel,
        automatic: false,
        auto_update: None,
        version: version.into(),
        install_dir: Some(dir.path().to_path_buf()),
        stage: false,
        rolling: false,
        activate: false,
        rolling_capabilities: false,
        dry_run: true,
    };
    let lookup = async |tag: &str, channel| {
        let expected = if tag == "v3.0.0-dev.3" {
            crate::self_update::UpdateChannel::Dev
        } else {
            crate::self_update::UpdateChannel::Stable
        };
        assert_eq!(channel, expected);
        Ok(tag.to_owned())
    };
    let stable = Some(crate::self_update::UpdateChannel::Stable);
    assert!(
        run_with_lookup(args("v3.0.0-dev.3", None), format, lookup)
            .await
            .is_ok()
    );
    assert!(
        run_with_lookup(args("v2.11.0", None), format, lookup)
            .await
            .is_err()
    );
    assert!(
        run_with_lookup(args("v2.11.0", stable), format, lookup)
            .await
            .is_ok()
    );
}

#[test]
fn preparation_flags_are_explicit_and_conflict_with_activation_modes() {
    use clap::Parser as _;
    for flag in ["--stage", "--rolling"] {
        let cli = crate::cli::Cli::try_parse_from(["labby", "host", "update", flag]).unwrap();
        let crate::cli::Command::Update(args) = cli.command.into_operation() else {
            panic!("must use update handler");
        };
        assert_eq!(args.stage, flag == "--stage");
        assert_eq!(args.rolling, flag == "--rolling");
        for incompatible in ["--automatic", "--dry-run"] {
            assert!(
                crate::cli::Cli::try_parse_from(["labby", "host", "update", flag, incompatible])
                    .is_err()
            );
        }
    }
    assert!(
        crate::cli::Cli::try_parse_from(["labby", "host", "update", "--stage", "--rolling"])
            .is_err()
    );
}

#[test]
fn rolling_activation_requires_explicit_rolling_mode() {
    use clap::Parser as _;
    assert!(crate::cli::Cli::try_parse_from(["labby", "host", "update", "--activate"]).is_err());
    assert!(
        crate::cli::Cli::try_parse_from(["labby", "host", "update", "--rolling", "--activate"])
            .is_ok()
    );
    assert!(!crate::self_update::rolling::local_capability().supports_handoff());
}
