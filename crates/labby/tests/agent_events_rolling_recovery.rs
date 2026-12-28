//! Two explicitly identified local builds, real authenticated offline state
//! recovery. Not a signed release-pair or automatic rolling qualification.
#![cfg(all(target_os = "linux", feature = "gateway", feature = "proxy-testkit"))]

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::{DirBuilderExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

fn private_file(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(fs::read(path).unwrap()))
}

fn command(binary: &Path, fixture: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(binary);
    command
        .env_clear()
        .env("HOME", fixture.join("home"))
        .env("LABBY_HOME", fixture.join("installation"))
        .env("TMPDIR", fixture.join("tmp"))
        .env("XDG_CONFIG_HOME", fixture.join("xdg/config"))
        .env("XDG_CACHE_HOME", fixture.join("xdg/cache"))
        .env("XDG_RUNTIME_DIR", fixture.join("xdg/runtime"))
        .env("PATH", "/usr/bin:/bin")
        .env("LABBY_AUTH_MODE", "bearer")
        .env("LABBY_MCP_HTTP_TOKEN", "owned-schema-recovery-fixture")
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .env("LABBY_RECOVERY_KEY_PATH", fixture.join("key"))
        .env("LABBY_LOG_DIR", fixture.join("logs"))
        .kill_on_drop(true)
        .stdin(Stdio::null());
    command
}

struct Daemon {
    child: tokio::process::Child,
    ready: Value,
}

impl Daemon {
    async fn start(binary: &Path, fixture: &Path) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut child = command(binary, fixture)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let ready = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "owned daemon exited before observation"
                );
                if let Ok(health) = client.get(format!("{base}/health")).send().await
                    && let Ok(health) = health.json::<Value>().await
                    && health["pid"] == pid
                    && let Ok(ready) = client.get(format!("{base}/ready")).send().await
                    && let Ok(ready) = ready.json::<Value>().await
                    && matches!(ready["status"].as_str(), Some("ready" | "degraded"))
                {
                    break ready;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .expect("owned daemon observation deadline");
        Self { child, ready }
    }

    async fn stop(mut self) {
        let pid = self.child.id().unwrap();
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
        let status = tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .expect("owned daemon stop deadline")
            .unwrap();
        assert!(status.success(), "owned daemon stop: {status}");
    }
}

async fn state(binary: &Path, fixture: &Path, args: &[&str]) -> Value {
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        command(binary, fixture)
            .arg("--json")
            .arg("state")
            .args(args)
            .output(),
    )
    .await
    .expect("offline state deadline")
    .unwrap();
    assert!(
        output.status.success(),
        "owned offline state command {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn inspect_db(path: &Path, version: i64, receipts: bool) {
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let actual: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(actual, version);
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='agent_event_delivery_proof')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(exists, receipts);
    let message: String = db
        .query_row(
            "SELECT message FROM agent_notices WHERE id='owned-recovery-notice'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(message, "prior durable notice");
    if receipts {
        let proof: (bool, bool) = db
            .query_row(
                "SELECT legacy_unknown,escaped_unknown FROM agent_event_delivery_proof WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            proof,
            (true, false),
            "v5 history cannot be inferred terminal"
        );
    }
    let quick: String = db
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(quick, "ok");
}

#[tokio::test]
#[ignore = "requires an explicit exact local v5 prior fixture binary and SHA-256"]
async fn prior_v5_image_restores_real_authenticated_bundle_after_v6_migration() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let prior = PathBuf::from(
        std::env::var_os("LABBY_ROLLING_V5_PRIOR_BINARY").expect("prior fixture path"),
    );
    let expected = std::env::var("LABBY_ROLLING_V5_PRIOR_SHA256").expect("prior fixture digest");
    let candidate = PathBuf::from(env!("CARGO_BIN_EXE_labby"));
    assert!(prior.is_absolute() && candidate.is_absolute());
    assert_eq!(digest(&prior), expected);
    assert_ne!(
        digest(&candidate),
        expected,
        "test requires distinct prior and candidate images"
    );
    let root = tempfile::tempdir().unwrap();
    let fixture = root.path();
    for directory in [
        "home",
        "installation",
        "tmp",
        "xdg/config",
        "xdg/cache",
        "xdg/runtime",
        "logs",
    ] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(fixture.join(directory))
            .unwrap();
    }
    let installation = fixture.join("installation");
    private_file(
        &installation.join("config.toml"),
        b"gateway_import_mode = \"off\"\n",
    );
    private_file(&fixture.join("key"), &[7; 32]);

    let old = Daemon::start(&prior, fixture).await;
    assert_eq!(old.ready["status"], "ready");
    old.stop().await;
    let database = installation.join("agent-notifications/inbox.sqlite3");
    {
        let db = rusqlite::Connection::open(&database).unwrap();
        let version: i64 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 5, "prior fixture must actually have schema v5");
        // Synthetic offline seed in the owned database, no external receiver.
        db.execute("INSERT INTO agent_inboxes(id,recipient,scope,expires,last_seq) VALUES('owned-recovery-inbox','owned-recipient','test',?1,1)", [i64::MAX]).unwrap();
        db.execute("INSERT INTO agent_notices(id,inbox_id,producer,dedupe_key,payload,source,level,message,created,expires,seq) VALUES('owned-recovery-notice','owned-recovery-inbox','fixture','fixture','{}','fixture','info','prior durable notice',0,?1,1)", [i64::MAX]).unwrap();
    }
    inspect_db(&database, 5, false);
    let backup = fixture.join("backup");
    let backup_arg = backup.to_str().unwrap();
    assert_eq!(
        state(&prior, fixture, &["export", "--output", backup_arg]).await["committed"],
        true
    );
    assert_eq!(
        state(&prior, fixture, &["verify", "--bundle", backup_arg]).await["operation"],
        "verify"
    );

    // Ordinary fixture-owner maintenance start, not a rolling release.
    let new = Daemon::start(&candidate, fixture).await;
    assert_eq!(new.ready["status"], "ready");
    new.stop().await;
    inspect_db(&database, 6, true);

    // The actual old image cannot read the newer notice schema. It degrades
    // the capability instead of rewriting it or silently resetting history.
    let refused = Daemon::start(&prior, fixture).await;
    assert_eq!(refused.ready["status"], "degraded");
    assert!(
        refused.ready["degraded"]
            .to_string()
            .contains("agent_notifications_unavailable")
    );
    refused.stop().await;
    inspect_db(&database, 6, true);

    // The same authenticated bundle and exact prior image recover the old
    // schema before the prior daemon is allowed to start normally again.
    assert_eq!(
        state(
            &prior,
            fixture,
            &["restore", "--bundle", backup_arg, "--yes"]
        )
        .await["committed"],
        true
    );
    inspect_db(&database, 5, false);
    let restored = Daemon::start(&prior, fixture).await;
    assert_eq!(restored.ready["status"], "ready");
    restored.stop().await;
    inspect_db(&database, 5, false);
}
