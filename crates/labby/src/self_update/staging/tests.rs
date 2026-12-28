use super::*;

fn catalog(tag: &str) -> Vec<Release> {
    let asset = host_release_asset().expect("test platform");
    serde_json::from_value(json!([{
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "assets": [{"name": asset}, {"name": format!("{asset}.sha256")}]
    }]))
    .unwrap()
}

async fn synthetic_install(
    stage: &Path,
    tag: &str,
    _lock: fs::File,
    _channel: UpdateChannel,
) -> Result<()> {
    fs::write(stage.join("labby"), b"synthetic candidate only")?;
    let archive = "a".repeat(64);
    let artifact = stage.join(".labby-install/artifacts").join(&archive);
    fs::create_dir_all(&artifact)?;
    fs::copy(stage.join("labby"), artifact.join("labby"))?;
    fs::write(
        stage.join(".labby-install/receipt"),
        format!(
            "format=1\nsource=release\nrequested_version={tag}\nresolved_version={tag}\nsha256={}\nartifact_sha256={archive}\n",
            digest(&stage.join("labby"))?
        ),
    )?;
    Ok(())
}

#[tokio::test]
async fn explicit_stage_is_separate_from_live_binary_and_receipt() {
    let installation = tempfile::tempdir().unwrap();
    let root = installation.path();
    fs::write(root.join("labby"), b"running binary").unwrap();
    fs::create_dir(root.join(".labby-install")).unwrap();
    fs::write(root.join(".labby-install/receipt"), b"live receipt").unwrap();
    let result = stage_with_catalog(
        root,
        "v9.9.9",
        None,
        false,
        async { Ok(catalog("v9.9.9")) },
        synthetic_install,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.installed);
    assert!(result.deferred);
    assert_eq!(fs::read(root.join("labby")).unwrap(), b"running binary");
    assert_eq!(
        fs::read(root.join(".labby-install/receipt")).unwrap(),
        b"live receipt"
    );
    assert_eq!(result.candidate, root.join(STAGED_DIRECTORY).join("labby"));
    assert_eq!(
        fs::read(&result.candidate).unwrap(),
        b"synthetic candidate only"
    );
    assert_eq!(
        result.previous_sha256.as_deref(),
        Some(digest(&root.join("labby")).unwrap().as_str())
    );
    assert_eq!(result.sha256, digest(&result.candidate).unwrap());
    assert!(revalidate(root, &result).await.is_ok());
    // The exact same stage may be reused without another installer invocation.
    let unexpected =
        async |_stage: &Path, _tag: &str, _lock: fs::File, _channel: UpdateChannel| -> Result<()> {
            panic!("existing verified stage should be reused")
        };
    let again = stage_with_catalog(
        root,
        "v9.9.9",
        None,
        false,
        async { Ok(catalog("v9.9.9")) },
        unexpected,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(again.sha256, result.sha256);
    // A changed candidate cannot reuse a previous release receipt.
    fs::write(&result.candidate, b"different staged binary").unwrap();
    assert!(revalidate(root, &result).await.is_err());
    assert!(
        stage_with_catalog(
            root,
            "v9.9.9",
            None,
            false,
            async { Ok(catalog("v9.9.9")) },
            synthetic_install
        )
        .await
        .is_err()
    );
    fs::write(&result.candidate, b"synthetic candidate only").unwrap();
    // The separate cached artifact must agree with the active staged copy.
    let cached = root
        .join(STAGED_DIRECTORY)
        .join(".labby-install/artifacts")
        .join("a".repeat(64))
        .join("labby");
    fs::write(&cached, b"changed artifact").unwrap();
    assert!(
        stage_with_catalog(
            root,
            "v9.9.9",
            None,
            false,
            async { Ok(catalog("v9.9.9")) },
            synthetic_install
        )
        .await
        .is_err()
    );
    fs::write(&cached, b"synthetic candidate only").unwrap();
    // Changed live generation is never silently overwritten or staged for.
    fs::write(root.join("labby"), b"different live binary").unwrap();
    assert!(
        stage_with_catalog(
            root,
            "v9.9.9",
            None,
            false,
            async { Ok(catalog("v9.9.9")) },
            synthetic_install
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn unknown_or_mismatched_receipt_cannot_publish_candidate() {
    let installation = tempfile::tempdir().unwrap();
    let root = installation.path();
    let mismatch = async |stage: &Path, _tag: &str, lock: fs::File, channel| {
        synthetic_install(stage, "v1.0.0", lock, channel).await
    };
    let result = stage_with_catalog(
        root,
        "v9.9.9",
        None,
        false,
        async { Ok(catalog("v9.9.9")) },
        mismatch,
    )
    .await;
    assert!(result.is_err());
    assert!(!root.join(STAGED_DIRECTORY).exists());
    assert!(!root.join("labby").exists());
    assert!(
        !fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(STAGED_PREFIX))
    );
}

#[tokio::test]
async fn interrupted_live_transaction_is_not_changed_by_staging() {
    let installation = tempfile::tempdir().unwrap();
    let root = installation.path();
    let journal = root.join(".labby-install/activation-journal");
    fs::create_dir_all(&journal).unwrap();
    fs::write(journal.join("state"), b"prepared").unwrap();
    let result = stage_with_catalog(
        root,
        "v9.9.9",
        None,
        false,
        async { Ok(catalog("v9.9.9")) },
        synthetic_install,
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fs::read(journal.join("state")).unwrap(), b"prepared");
    assert!(!root.join(STAGED_DIRECTORY).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn opt_in_auto_stages_only_newer_release_without_replacing_running_image() {
    use std::os::unix::fs::PermissionsExt as _;
    let installation = tempfile::tempdir().unwrap();
    let root = installation.path();
    let current = b"#!/bin/sh\nprintf 'labby 1.0.0\\n'\n";
    fs::write(root.join("labby"), current).unwrap();
    fs::set_permissions(root.join("labby"), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        stage_with_catalog(
            root,
            "latest",
            None,
            true,
            async { Ok(catalog("v1.0.0")) },
            synthetic_install
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(!root.join(STAGED_DIRECTORY).exists());
    let staged = stage_with_catalog(
        root,
        "latest",
        None,
        true,
        async { Ok(catalog("v2.0.0")) },
        synthetic_install,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(staged.version, "v2.0.0");
    assert!(staged.deferred && !staged.installed);
    assert_eq!(fs::read(root.join("labby")).unwrap(), current);
    assert!(staged.candidate.is_file());
}
