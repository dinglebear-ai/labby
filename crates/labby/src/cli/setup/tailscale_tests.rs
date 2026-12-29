use std::os::unix::fs::PermissionsExt as _;

use super::*;
use crate::cli::setup::onboarding::read_env;

const NAME: &str = "box.example.ts.net";

/// A stand-in for `tailscale` that keeps its mappings as `port|backend` lines.
const FAKE: &str = r#"#!/usr/bin/env bash
set -u
here="$(cd "$(dirname "$0")" && pwd)"
printf '%s\n' "$*" >> "$here/calls"
touch "$here/mappings"
if [[ "$*" == "status --json" ]]; then
  certs='["box.example.ts.net"]'; [[ -f "$here/no-https" ]] && certs=null
  printf '{"BackendState":"Running","Self":{"Online":true,"DNSName":"box.example.ts.net."},"CertDomains":%s}\n' "$certs"
  exit 0
fi
if [[ "$*" == "serve status --json" ]]; then
  tcp=''; web=''
  while IFS='|' read -r port backend; do
    [[ -z "$port" ]] && continue
    tcp+="${tcp:+,}\"$port\":{\"HTTPS\":true}"
    web+="${web:+,}\"box.example.ts.net:$port\":{\"Handlers\":{\"/\":{\"Proxy\":\"$backend\"}}}"
  done < "$here/mappings"
  printf '{"TCP":{%s},"Web":{%s}}\n' "$tcp" "$web"
  exit 0
fi
if [[ "$1 $2" == "serve --yes" ]]; then
  if [[ "$3" == "--bg" && -f "$here/denied" ]]; then echo 'Access denied: serve config denied' >&2; exit 1; fi
  if [[ "$3" == "--bg" ]]; then echo "${4#--https=}|$5" >> "$here/mappings"; exit 0; fi
  if [[ "$4" == "off" ]]; then
    grep -v "^${3#--https=}|" "$here/mappings" > "$here/kept"; mv "$here/kept" "$here/mappings"; exit 0
  fi
fi
exit 2
"#;

struct Computer {
    folder: tempfile::TempDir,
    place: Place,
    port: u16,
}

impl Computer {
    /// A running Labby whose people sign in at a plain local address.
    async fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let bin = folder.path().join("bin");
        let root = folder.path().join("labby");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Another process writes the program, so that no test thread holds it
        // open for writing when a second one starts it.
        let source = folder.path().join("source");
        std::fs::write(&source, FAKE).unwrap();
        let executable = bin.join("tailscale");
        let installed = std::process::Command::new("install")
            .args(["-m", "755"])
            .args([&source, &executable])
            .status()
            .unwrap();
        assert!(installed.success());

        let port = a_labby().await;
        let computer = Self {
            place: Place {
                executable,
                root,
                operator_env: None,
            },
            folder,
            port,
        };
        computer.save(&format!(
            "LABBY_MCP_HTTP_PORT={port}\nLABBY_AUTH_MODE=oauth\nLABBY_MCP_HTTP_TOKEN=secret\nLABBY_PUBLIC_URL=http://127.0.0.1:{port}\nLABBY_SERVER_URL=http://127.0.0.1:{port}\n"
        ));
        computer
    }

    fn env(&self) -> PathBuf {
        self.place.root.join(".env")
    }

    fn save(&self, env: &str) {
        std::fs::write(self.env(), env).unwrap();
    }

    fn saved(&self) -> String {
        std::fs::read_to_string(self.env()).unwrap()
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.path().join("bin").join(name)
    }

    fn mappings(&self) -> String {
        std::fs::read_to_string(self.file("mappings")).unwrap_or_default()
    }

    /// Whether anything asked Tailscale to change something.
    fn changed_tailscale(&self) -> bool {
        std::fs::read_to_string(self.file("calls"))
            .unwrap_or_default()
            .lines()
            .any(|call| call.starts_with("serve --yes"))
    }

    fn record(&self) -> Option<Record> {
        Record::read(&self.place.root).unwrap()
    }

    fn local(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    async fn on(&self) -> Result<Outcome> {
        turn_on(&self.place, None, Consent::Given).await
    }

    async fn off(&self) -> Result<Outcome> {
        turn_off(&self.place, Consent::Given).await
    }
}

/// A server that says it is Labby, on a port of its own.
async fn a_labby() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let document = axum::Json(json!({"paletteCatalogUrl": "/c", "paletteExecuteUrl": "/e"}));
    let router = axum::Router::new().route(
        "/.well-known/labby.json",
        axum::routing::get(move || async move { document }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await });
    port
}

fn url_of(outcome: Outcome) -> String {
    match outcome {
        Outcome::On { url, .. } => url,
        other => panic!("expected a new address, got {other:?}"),
    }
}

#[tokio::test]
async fn one_yes_publishes_the_gateway_and_off_puts_everything_back() {
    let computer = Computer::new().await;
    std::fs::write(computer.file("mappings"), "443|http://127.0.0.1:3000\n").unwrap();
    let before = computer.saved();

    let outcome = computer.on().await.unwrap();
    assert!(outcome.text().contains("Restart Labby"));
    let url = url_of(outcome);
    let record = computer.record().unwrap();
    assert_eq!(url, format!("https://{NAME}:{}", record.port));
    assert_eq!(
        computer.mappings(),
        format!(
            "443|http://127.0.0.1:3000\n{}|{}\n",
            record.port,
            computer.local()
        )
    );
    for key in [PUBLIC_URL, SERVER_URL] {
        assert_eq!(read_env(&computer.env(), key), Some(url.clone()), "{key}");
    }
    let calls = std::fs::read_to_string(computer.file("calls")).unwrap();
    assert!(!calls.contains("funnel") && !calls.contains("reset"));

    assert_eq!(
        computer.off().await.unwrap(),
        Outcome::Off {
            mapping: MappingState::Exact,
            url,
            restored: true
        }
    );
    assert_eq!(computer.mappings(), "443|http://127.0.0.1:3000\n");
    assert_eq!(computer.saved(), before);
    assert_eq!(computer.record(), None);
    assert_eq!(computer.off().await.unwrap(), Outcome::NotSetUp);
}

#[tokio::test]
async fn nothing_changes_without_a_yes() {
    let computer = Computer::new().await;
    let before = computer.saved();

    let refused = turn_on(&computer.place, None, Consent::Missing)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("Add --yes"), "{refused}");
    let preview = turn_on(&computer.place, None, Consent::Preview)
        .await
        .unwrap();
    assert!(preview.text().contains(&format!("https://{NAME}:")));
    assert!(!computer.changed_tailscale());
    assert_eq!(computer.saved(), before);
    assert_eq!(computer.record(), None);

    computer.on().await.unwrap();
    let after = (computer.saved(), computer.mappings());
    turn_off(&computer.place, Consent::Missing)
        .await
        .unwrap_err();
    turn_off(&computer.place, Consent::Preview).await.unwrap();
    assert_eq!((computer.saved(), computer.mappings()), after);
}

#[tokio::test]
async fn a_port_that_is_taken_is_never_touched() {
    let computer = Computer::new().await;
    let taken = PORTS.map(|port| format!("{port}|http://127.0.0.1:3000\n"));
    std::fs::write(computer.file("mappings"), taken[..4].concat()).unwrap();

    let error = turn_on(&computer.place, Some(PORTS[0]), Consent::Given)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already"), "{error}");
    assert_eq!(computer.mappings(), taken[..4].concat());

    url_of(computer.on().await.unwrap());
    assert_eq!(computer.record().unwrap().port, PORTS[4]);
    computer.off().await.unwrap();
    assert_eq!(computer.mappings(), taken[..4].concat());
}

#[tokio::test]
async fn off_leaves_a_mapping_that_somebody_changed() {
    let computer = Computer::new().await;
    computer.on().await.unwrap();
    let port = computer.record().unwrap().port;
    let theirs = format!("{port}|http://127.0.0.1:3000\n");
    std::fs::write(computer.file("mappings"), &theirs).unwrap();

    let outcome = computer.off().await.unwrap();
    assert!(outcome.text().contains("left alone"));
    assert_eq!(computer.mappings(), theirs);
    assert_eq!(
        read_env(&computer.env(), PUBLIC_URL),
        Some(computer.local())
    );
}

#[tokio::test]
async fn off_keeps_an_address_that_somebody_chose_later() {
    let computer = Computer::new().await;
    computer.on().await.unwrap();
    let theirs = "https://labby.example.com";
    onboarding::merge_env(
        &computer.env(),
        vec![EnvEntry::new(PUBLIC_URL, theirs).force()],
    )
    .unwrap();

    let outcome = computer.off().await.unwrap();
    assert!(matches!(
        outcome,
        Outcome::Off {
            restored: false,
            ..
        }
    ));
    assert_eq!(
        read_env(&computer.env(), PUBLIC_URL).as_deref(),
        Some(theirs)
    );
    assert_eq!(computer.mappings(), "");
}

#[tokio::test]
async fn a_refusal_by_tailscale_leaves_no_trace() {
    let computer = Computer::new().await;
    let before = computer.saved();
    std::fs::write(computer.file("denied"), "").unwrap();

    let error = format!("{:#}", computer.on().await.unwrap_err());
    assert!(error.contains("Access denied"), "{error}");
    assert_eq!(computer.saved(), before);
    assert_eq!(computer.record(), None);
}

#[tokio::test]
async fn settings_that_cannot_be_written_take_the_address_down_again() {
    let computer = Computer::new().await;
    let before = computer.saved();
    // The second file fails, after the first one was written.
    let elsewhere = computer.folder.path().join("operator");
    std::fs::create_dir(&elsewhere).unwrap();
    let theirs = elsewhere.join("their.env");
    std::fs::write(&theirs, format!("LABBY_SERVER_URL={}\n", computer.local())).unwrap();
    let mut place = Place {
        operator_env: Some(theirs),
        ..computer.place
    };
    let lock = elsewhere.join("their.env.lock");
    std::fs::create_dir(&lock).unwrap();

    let failed = turn_on(&place, None, Consent::Given).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        std::fs::read_to_string(place.root.join(".env")).unwrap(),
        before
    );
    let bin = computer.folder.path().join("bin");
    assert_eq!(std::fs::read_to_string(bin.join("mappings")).unwrap(), "");
    assert_eq!(Record::read(&place.root).unwrap(), None);

    // Without the obstacle, the operator's own file follows as well.
    std::fs::remove_dir(&lock).unwrap();
    let url = url_of(turn_on(&place, None, Consent::Given).await.unwrap());
    let theirs = place.operator_env.take().unwrap();
    assert_eq!(read_env(&theirs, SERVER_URL), Some(url));
}

#[tokio::test]
async fn a_second_run_keeps_the_address_and_mends_what_is_missing() {
    let computer = Computer::new().await;
    let original = computer.local();
    let url = url_of(computer.on().await.unwrap());
    assert_eq!(
        computer.on().await.unwrap(),
        Outcome::Unchanged { url: url.clone() }
    );

    // Tailscale was reset.
    std::fs::write(computer.file("mappings"), "").unwrap();
    assert_eq!(url_of(computer.on().await.unwrap()), url);

    // Labby moved to another port.
    let moved = a_labby().await;
    onboarding::merge_env(
        &computer.env(),
        vec![EnvEntry::new("LABBY_MCP_HTTP_PORT", moved.to_string()).force()],
    )
    .unwrap();
    assert_eq!(url_of(computer.on().await.unwrap()), url);
    let port = computer.record().unwrap().port;
    assert_eq!(
        computer.mappings(),
        format!("{port}|http://127.0.0.1:{moved}\n")
    );

    // Another port on request, and a refusal on the way to it.
    let other = PORTS[4];
    std::fs::write(computer.file("denied"), "").unwrap();
    turn_on(&computer.place, Some(other), Consent::Given)
        .await
        .unwrap_err();
    assert_eq!(computer.record().unwrap().url, url);
    std::fs::remove_file(computer.file("denied")).unwrap();
    let new = url_of(
        turn_on(&computer.place, Some(other), Consent::Given)
            .await
            .unwrap(),
    );
    assert_eq!(new, format!("https://{NAME}:{other}"));
    assert_eq!(read_env(&computer.env(), SERVER_URL), Some(new));
    assert_eq!(
        computer.mappings(),
        format!("{other}|http://127.0.0.1:{moved}\n")
    );

    computer.off().await.unwrap();
    assert_eq!(read_env(&computer.env(), PUBLIC_URL), Some(original));
    assert_eq!(
        read_env(&computer.env(), SERVER_URL),
        Some(format!("http://127.0.0.1:{moved}"))
    );
}

#[tokio::test]
async fn an_unsafe_or_unsuitable_gateway_is_refused_before_any_change() {
    let computer = Computer::new().await;
    let port = computer.port;
    let base = format!("LABBY_MCP_HTTP_PORT={port}\n");
    for (settings, reason) in [
        (base.clone(), "neither a token nor a sign-in"),
        (
            format!("{base}LABBY_MCP_HTTP_TOKEN=secret\nLABBY_WEB_UI_AUTH_DISABLED=true\n"),
            "sign-in turned off",
        ),
        (
            format!(
                "{base}LABBY_MCP_HTTP_TOKEN=secret\nLABBY_PUBLIC_URL=https://labby.example.com\n"
            ),
            "already has its own address",
        ),
        (
            format!("{base}LABBY_MCP_HTTP_TOKEN=secret\nLABBY_MCP_HTTP_HOST=192.0.2.4\n"),
            "listens only on 192.0.2.4",
        ),
        (
            "LABBY_MCP_HTTP_PORT=1\nLABBY_MCP_HTTP_TOKEN=secret\n".to_owned(),
            "no Labby answers",
        ),
    ] {
        computer.save(&settings);
        let error = computer.on().await.unwrap_err().to_string();
        assert!(error.contains(reason), "{reason}: {error}");
        assert_eq!(computer.saved(), settings);
    }
    computer.save(&format!("{base}LABBY_MCP_HTTP_TOKEN=secret\n"));
    std::fs::write(computer.file("no-https"), "").unwrap();
    let error = computer.on().await.unwrap_err().to_string();
    assert!(error.contains("HTTPS is off for your tailnet"), "{error}");
    assert!(!computer.changed_tailscale());
    assert_eq!(computer.record(), None);
}

#[tokio::test]
async fn a_provider_with_a_list_of_addresses_is_named_with_the_new_one() {
    let computer = Computer::new().await;
    let mut settings = computer.saved();
    settings.push_str("LABBY_AUTH_PROVIDER=google\nLABBY_GOOGLE_CLIENT_ID=id\nLABBY_GOOGLE_CLIENT_SECRET=secret\nLABBY_AUTH_ADMIN_EMAIL=owner@example.com\n");
    computer.save(&settings);
    let Outcome::On { url, callback, .. } = computer.on().await.unwrap() else {
        panic!("expected a new address");
    };
    assert_eq!(callback, Some(format!("{url}/auth/google/callback")));
}
