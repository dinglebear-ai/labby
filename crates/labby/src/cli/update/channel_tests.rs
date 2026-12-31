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
