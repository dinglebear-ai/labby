//! Against a stand-in for `ssh` that runs on this machine: `known` says it
//! knows the host key, `refuses` that the device takes no key, and `setup`
//! holds what the setup script prints there.

use std::io::Write as _;

use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::{Message, handshake::server::Request};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers};

use super::*;

mod sharing;

const SSH: &str = r#"#!/bin/bash
d=$(cd "$(dirname "$0")" && pwd)
echo "$*" >> "$d/calls"
for a; do
  case "$previous" in -W) port=${a##*:} ;; esac
  case "$a" in
    PreferredAuthentications=none) probe=1 ;;
    UserKnownHostsFile=*) file=${a#*\"}; file=${file%\"} ;;
    install|remove) setup=$a ;;
    -G) settings=1 ;;
  esac
  previous=$a
done
# Where a host is: `NAME HOSTNAME` for each, or the name itself.
if [ -n "$settings" ]; then
  at=$(sed -n "s/^$previous //p" "$d/hosts" 2>/dev/null)
  echo "hostname ${at:-$previous.invalid}"; exit
fi
if [ -n "$probe" ]; then
  echo "dev ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl" > "$file"
  echo "me@dev: Permission denied (publickey)." >&2; exit 255
fi
[ -f "$d/down" ] && { echo "ssh: connect to host dev port 22: No route to host" >&2; exit 255; }
[ -f "$d/known" ] || grep -q ssh-ed25519 "$d/agent-host/device_known_hosts" 2>/dev/null \
  || { echo "Host key verification failed." >&2; exit 255; }
[ -f "$d/refuses" ] && { echo "me@dev: Permission denied (publickey)." >&2; exit 255; }
if [ -n "$port" ]; then
  exec 3<>"/dev/tcp/127.0.0.1/$port" || exit 255
  cat <&3 & cat >&3; wait; exit
fi
if [ -n "$setup" ]; then cat > /dev/null; . "$d/setup"; fi
while [ "$1" != sh ]; do shift; done
export HOME=$d
exec sh -c "$*"
"#;

const FINGERPRINT: &str = "SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU";

struct Fixture {
    directory: tempfile::TempDir,
    devices: Devices,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("ssh");
        // Written by another process: while this one has it open for writing, a
        // test beside it can start a program that holds it open too.
        let mut writer = std::process::Command::new("sh")
            .args(["-c", "cat >\"$0\" && chmod 700 \"$0\""])
            .arg(&program)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(SSH.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
        let devices = Devices::open(&directory.path().join("agent-host"), program).unwrap();
        Self { directory, devices }
    }

    fn put(&self, name: &str, text: &str) {
        std::fs::write(self.directory.path().join(name), text).unwrap();
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.directory.path().join("calls")).unwrap_or_default()
    }

    async fn act(&self, owner: &str, action: &str, params: Value) -> Result<Value, ToolError> {
        self.act_linked(owner, action, params, &[]).await
    }

    async fn act_linked(
        &self,
        owner: &str,
        action: &str,
        params: Value,
        linked: &[Linked],
    ) -> Result<Value, ToolError> {
        self.devices
            .dispatch(
                &OwnerId::new(owner),
                &format!("agent_host.devices.{action}"),
                &params,
                linked,
                async |name| name == "den",
            )
            .await
    }

    async fn add(&self, owner: &str) -> Result<Value, ToolError> {
        self.act(owner, "add", json!({"name": "dev", "ssh": "dev"}))
            .await
    }

    async fn listed(&self, owner: &str) -> Vec<Value> {
        let list = self.act(owner, "list", json!({})).await.unwrap();
        list["devices"].as_array().unwrap().clone()
    }

    /// Wait until OWNER's list is DONE, and return it.
    async fn until(&self, owner: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..400 {
            let list = self.listed(owner).await;
            if done(&list) {
                return list;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the list never got there: {:?}", self.listed(owner).await);
    }

    /// A Labby on the device, on PORT, that `setup` reports.
    fn labby(&self, port: u16) {
        let home = self.directory.path().join("its home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".env"), "A=b\nLABBY_MCP_HTTP_TOKEN=made-up\n").unwrap();
        self.put("known", "");
        self.put(
            "setup",
            &format!(
                "[ $setup = remove ] && {{ echo absent; exit 0; }}\nmkdir -p \"$d/.labby-device\"; echo inst_1 >\"$d/.labby-device/installation-id\"\necho step labby\necho 'ready 3.0.0 {port} inst_1 {}'\nexit 0\n",
                home.display()
            ),
        );
    }

    async fn added(owner: &str, server: &MockServer) -> Self {
        Mock::given(matchers::path("/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
        let fixture = Self::new();
        fixture.labby(server.address().port());
        fixture.add(owner).await.unwrap();
        fixture
            .until(owner, |list| list[0]["state"] == "ready")
            .await;
        fixture
    }
}

#[tokio::test]
async fn an_unknown_host_key_is_shown_and_kept_only_once_confirmed() {
    let fixture = Fixture::new();
    let seen = fixture
        .act("ana", "check", json!({"ssh": "dev"}))
        .await
        .unwrap();
    assert_eq!(seen["host_key"]["known"], false);
    assert_eq!(seen["host_key"]["fingerprint"], FINGERPRINT);
    assert_eq!(seen["signed_in"], false);

    let error = fixture.add("ana").await.unwrap_err();
    assert_eq!(error.kind(), "device_host_key_unknown");
    let params = |key: &str| json!({"name": "dev", "ssh": "dev", "host_key_fingerprint": key});
    let error = fixture
        .act("ana", "add", params("SHA256:other"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");
    assert!(!fixture.devices.ssh.known_hosts.exists());
    assert_eq!(fixture.listed("ana").await, Vec::<Value>::new());

    fixture.put("setup", "exit 1");
    fixture
        .act("ana", "add", params(FINGERPRINT))
        .await
        .unwrap();
    let seen = fixture
        .act("ana", "check", json!({"ssh": "dev"}))
        .await
        .unwrap();
    assert_eq!(seen["signed_in"], true, "{seen}");
}

#[tokio::test]
async fn a_machine_that_takes_no_key_is_not_added() {
    let fixture = Fixture::new();
    fixture.put("known", "");
    fixture.put("refuses", "");
    let seen = fixture
        .act("ana", "check", json!({"ssh": "dev"}))
        .await
        .unwrap();
    assert_eq!(
        (&seen["host_key"]["known"], &seen["signed_in"]),
        (&json!(true), &json!(false))
    );
    let error = fixture.add("ana").await.unwrap_err();
    assert_eq!(error.kind(), "device_sign_in_refused");
    assert_eq!(fixture.listed("ana").await, Vec::<Value>::new());
}

fn linked(name: &str, installation: &str) -> Linked {
    Linked {
        name: name.into(),
        installation: Some(installation.into()),
        url: None,
    }
}

#[tokio::test]
async fn only_hosts_that_can_be_new_devices_are_offered() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    // The device under another name, one that is linked by its name and one by
    // its address, this machine, and two that Labby does not have.
    fixture.put(
        "hosts",
        "dev 203.0.113.1\nbuild 203.0.113.1\nmac 203.0.113.2\nden 203.0.113.3\nhere 127.0.0.1\nnas 203.0.113.4\npi 203.0.113.5\n",
    );
    let hosts = ["dev", "build", "mac", "den", "here", "nas", "pi"].map(ToString::to_string);
    let den = Linked {
        name: "the den".into(),
        installation: None,
        url: Some("http://203.0.113.3:8765/mcp".into()),
    };
    let theirs = [linked("Mac", "inst_mac"), den];
    let ana = OwnerId::new("ana");
    let devices = &fixture.devices;
    let offered = devices.new_hosts(&ana, hosts.to_vec(), &theirs).await;
    assert_eq!(offered, ["nas", "pi"]);
    // Somebody else has none of these.
    let offered = devices
        .new_hosts(&OwnerId::new("ben"), hosts.to_vec(), &[])
        .await;
    assert_eq!(offered, ["dev", "build", "mac", "den", "nas", "pi"]);

    // One whose Labby was found by signing in to it is known from then on.
    devices.saw_labbys("pi", vec!["inst_pi".into()]);
    let pi = [linked("raspberry", "inst_pi")];
    let offered = devices.new_hosts(&ana, hosts.to_vec(), &pi);
    assert_eq!(offered.await, ["mac", "den", "nas"]);

    // Gone from the list, it can be added again.
    fixture
        .act("ana", "remove", json!({"name": "dev", "forget": true}))
        .await
        .unwrap();
    let offered = devices.new_hosts(&ana, hosts.to_vec(), &theirs).await;
    assert_eq!(offered, ["dev", "build", "nas", "pi"]);
}

#[tokio::test]
async fn a_checked_machine_says_what_labby_has_it_as() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    let check = async |owner: &str, linked: &[Linked]| {
        let params = json!({"ssh": "other"});
        let checked = fixture.act_linked(owner, "check", params, linked).await;
        checked.unwrap()["already"].clone()
    };
    // The Labby that was set up there has this ID.
    assert_eq!(
        check("ana", &[]).await,
        json!({"as": "device", "name": "dev"})
    );
    assert_eq!(check("ben", &[]).await, Value::Null);
    let theirs = [linked("laptop", "inst_other"), linked("mac", "inst_1")];
    assert_eq!(
        check("ben", &theirs).await,
        json!({"as": "linked", "name": "mac"})
    );
    // One that failed can be set up again.
    fixture
        .devices
        .change(&OwnerId::new("ana"), "dev", |device| {
            device.state = State::Failed;
        });
    assert_eq!(check("ana", &[]).await, Value::Null);
    fixture.put("installation-id", "inst_1\n");
    assert_eq!(check("ana", &theirs).await, json!({"as": "this"}));
}

#[tokio::test]
async fn what_reaches_ssh_is_never_an_option() {
    let fixture = Fixture::new();
    for host in ["-oProxyCommand=touch x", "dev;id", ""] {
        let error = fixture
            .act("ana", "check", json!({"ssh": host}))
            .await
            .unwrap_err();
        assert!(
            matches!(error.kind(), "invalid_param" | "missing_param"),
            "{host}: {error}"
        );
    }
    assert_eq!(fixture.calls(), "");
}

#[tokio::test]
async fn a_setup_that_fails_says_why_and_can_be_tried_again() {
    let fixture = Fixture::new();
    fixture.put("known", "");
    fixture.put(
        "setup",
        "echo step node\necho error missing_tool curl is missing $(printf %01000d 0)\nexit 1",
    );
    assert_eq!(fixture.add("ana").await.unwrap()["state"], "installing");
    let list = fixture
        .until("ana", |list| list[0]["state"] == "failed")
        .await;
    assert_eq!(list[0]["error"]["kind"], "device_missing_tool");
    assert_eq!(list[0]["step"], "node", "where it stopped");
    let message = list[0]["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("curl is missing 0"), "{message}");
    assert_eq!(message.len(), MAX_MESSAGE);
    let again = fixture.add("ana").await.unwrap();
    assert_eq!(again["step"], Value::Null);
}

/// What came of adding a device that lacks everything.
struct Bare {
    fixture: Fixture,
    /// What each run of the setup script there was asked.
    asked: Vec<String>,
    device: Value,
}

impl Bare {
    /// Add a device of PLATFORM, where SETUP runs before the answer. MAKES is
    /// how this Labby downloads something into `$file`.
    async fn add(platform: &str, setup: &str, makes: &str) -> Self {
        let server = MockServer::start().await;
        Mock::given(matchers::path("/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let mut fixture = Fixture::new();
        fixture.labby(server.address().port());
        let ready = std::fs::read_to_string(fixture.directory.path().join("setup")).unwrap();
        fixture.put(
            "setup",
            &format!(
                "echo step checking\n{setup}\ncase \"$*\" in *' ask ask') echo 'wants {platform} labby kit'; exit 0 ;; esac\n{ready}"
            ),
        );
        // More than one pipe holds, and no text.
        let program: Vec<u8> = (0..300_000_u32).flat_map(u32::to_le_bytes).collect();
        fixture.devices.program = fixture.directory.path().join("this labby");
        std::fs::write(&fixture.devices.program, &program).unwrap();
        let here = fixture.directory.path().join("here");
        std::fs::create_dir(&here).unwrap();
        fixture.devices.downloads.shell = downloads::tests::shell(&here, makes);
        fixture.add("ana").await.unwrap();
        let list = fixture
            .until("ana", |list| list[0]["state"] != "installing")
            .await;
        let calls = fixture.calls();
        let asked = calls
            .lines()
            .filter_map(|call| Some(call.split_once(" sh -s -- ")?.1.to_string()))
            .filter(|call| call.starts_with("install "))
            .collect();
        Self {
            fixture,
            asked,
            device: list[0].clone(),
        }
    }

    fn arrived(&self, name: &str) -> Vec<u8> {
        std::fs::read(
            self.fixture
                .directory
                .path()
                .join(".labby-device")
                .join(name),
        )
        .unwrap()
    }

    /// What this Labby downloaded.
    fn downloaded(&self) -> String {
        let asked = self.fixture.directory.path().join("here").join("asked");
        std::fs::read_to_string(asked).unwrap_or_default()
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes))
}

/// The program and kit a run of the setup script was told to take.
fn told(run: &str) -> Vec<&str> {
    run.split(' ').skip(4).collect()
}

const ANOTHER: &str = if cfg!(target_os = "macos") {
    "linux-x64"
} else {
    "darwin-arm64"
};

#[tokio::test]
async fn a_device_like_this_machine_is_sent_this_program_and_a_kit() {
    let Some(own) = own_platform() else { return };
    let bare = Bare::add(own, "", "printf kit >\"$file\"").await;
    assert_eq!(bare.device["state"], "ready", "{}", bare.device);
    let program = std::fs::read(&bare.fixture.devices.program).unwrap();
    assert!(bare.arrived(".sent-labby") == program, "it arrived whole");
    assert_eq!(bare.arrived(".sent-kit"), b"kit");
    let [first, second] = bare.asked.as_slice() else {
        panic!("{:?}", bare.asked);
    };
    assert!(first.starts_with(&format!("install {VERSION} ")), "{first}");
    assert_eq!(told(first), [ASK, ASK]);
    assert_eq!(told(second), [sha256(&program), sha256(b"kit")]);
    assert_eq!(bare.downloaded(), format!("kit {own}\n"));
    // Its settings page says what that takes up here.
    let list = bare.fixture.act("ana", "list", json!({})).await.unwrap();
    assert_eq!(list["downloads"]["bytes"], 3 + 64);
}

#[tokio::test]
async fn another_kind_of_device_is_sent_the_release_for_it() {
    let makes =
        "case $1$2 in releasev*) echo unreleased x; exit 1 ;; esac\nprintf \"$1 $2\" >\"$file\"";
    let bare = Bare::add(ANOTHER, "", makes).await;
    assert_eq!(bare.device["state"], "ready", "{}", bare.device);
    // This version was never released, so it is the last one.
    let [_, second] = bare.asked.as_slice() else {
        panic!("{:?}", bare.asked);
    };
    assert!(second.starts_with("install latest "), "{second}");
    assert_eq!(bare.arrived(".sent-labby"), b"release latest");
    let kit = format!("kit {ANOTHER}");
    assert_eq!(
        told(second),
        [sha256(b"release latest"), sha256(kit.as_bytes())]
    );
}

#[tokio::test]
async fn a_release_without_the_agent_host_is_the_last_one_instead() {
    let refuse = "case \"$*\" in *' install v'*' ask ask' | *' install latest '*) ;; *) echo unreleased x; exit 1 ;; esac";
    let bare = Bare::add(ANOTHER, refuse, "printf \"$2\" >\"$file\"").await;
    assert_eq!(bare.device["state"], "ready", "{}", bare.device);
    assert_eq!(bare.asked.len(), 4, "{:?}", bare.asked);
    assert_eq!(told(&bare.asked[2]), [ASK, ASK]);
    assert!(
        bare.asked[3].starts_with("install latest "),
        "{:?}",
        bare.asked
    );
    assert_eq!(bare.arrived(".sent-labby"), b"latest");
    // The kit was downloaded once and sent twice.
    assert_eq!(bare.downloaded().matches("kit ").count(), 1);
}

#[tokio::test]
async fn a_device_that_cannot_run_this_program_gets_the_released_one() {
    let Some(own) = own_platform() else { return };
    // Its system can be older than the one this Labby was built on.
    let refuse = "case \"$*\" in *' ask ask') ;; *) [ \"$(cat \"$d/.labby-device/.sent-labby\")\" = released ] || { echo unusable x; exit 1; } ;; esac";
    let makes = "case $1 in release) printf released ;; *) printf kit ;; esac >\"$file\"";
    let bare = Bare::add(own, refuse, makes).await;
    assert_eq!(bare.device["state"], "ready", "{}", bare.device);
    assert_eq!(bare.asked.len(), 4, "{:?}", bare.asked);
    assert_eq!(told(&bare.asked[2]), [ASK, ASK]);
    assert_eq!(told(&bare.asked[3]), [sha256(b"released"), sha256(b"kit")]);
    assert!(
        bare.asked[3].starts_with(&format!("install {VERSION} ")),
        "{:?}",
        bare.asked
    );

    // The release does not run there either.
    let refuse = "case \"$*\" in *' ask ask') ;; *) echo unusable x; exit 1 ;; esac";
    let bare = Bare::add(own, refuse, makes).await;
    assert_eq!(bare.device["error"]["kind"], "device_unsupported");
    let why = bare.device["error"]["message"].as_str().unwrap();
    assert!(why.contains("system libraries"), "{why}");
    assert_eq!(bare.asked.len(), 4, "{:?}", bare.asked);
}

#[tokio::test]
async fn a_device_downloads_what_this_labby_cannot() {
    let makes = "echo 'error download_failed this Labby is offline'; exit 1";
    // The device cannot either.
    let setup = "case \"$*\" in *' fetch fetch') echo step node; echo 'error download_failed so is the device'; exit 1 ;; esac";
    let bare = Bare::add(ANOTHER, setup, makes).await;
    assert_eq!(bare.device["state"], "failed");
    assert_eq!(told(&bare.asked[1]), [FETCH, FETCH]);
    let said = |value: &Value| value.as_str().unwrap_or_default().to_string();
    assert_eq!(
        said(&bare.device["error"]["message"]),
        "so is the device",
        "{}",
        bare.device
    );
    assert!(
        said(&bare.device["note"]).contains("this Labby is offline"),
        "{}",
        bare.device
    );
    assert_eq!(bare.device["step"], "node", "where it stopped");
    assert!(!bare.fixture.calls().contains(".sent-"), "nothing is sent");

    // One that can is ready, and has nothing left to say.
    let bare = Bare::add(ANOTHER, "", makes).await;
    assert_eq!(bare.device["state"], "ready");
    assert_eq!(bare.device.get("note"), None);
}

#[tokio::test]
async fn what_cannot_be_kept_there_says_why() {
    let setup = "mkdir -p \"$d/.labby-device/.sent-kit\"";
    let bare = Bare::add(ANOTHER, setup, "printf \"$2\" >\"$file\"").await;
    assert_eq!(bare.device["state"], "failed");
    assert_eq!(bare.asked.len(), 1, "{:?}", bare.asked);
    assert_eq!(bare.device["step"], "sending");
    let why = bare.device["error"]["message"].as_str().unwrap();
    assert!(why.contains(".sent-kit"), "{why}");
}

#[test]
fn what_a_device_wants_is_only_what_labby_knows() {
    let wants = SetUp::wants("linux-arm64 kit");
    assert!(matches!(
        wants,
        Some(SetUp::Wants {
            platform: "linux-arm64",
            labby: false,
            kit: true
        })
    ));
    for odd in ["", "linux-arm64", "../../etc kit", "linux-x64 kit shell"] {
        assert!(SetUp::wants(odd).is_none(), "{odd}");
    }
}

#[tokio::test]
async fn a_device_is_its_owners_alone_and_no_secret_is_kept() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    assert_eq!(fixture.listed("ben").await, Vec::<Value>::new());
    let ben = OwnerId::new("ben");
    let error = fixture
        .devices
        .open_socket(&ben, "dev", Rights::ForGood)
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind(), "unknown_instance");
    let error = fixture
        .act("ben", "remove", json!({"name": "dev"}))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "unknown_instance");
    let kept = std::fs::read_to_string(&fixture.devices.file).unwrap();
    assert!(!kept.contains("made-up"), "{kept}");
    fixture.until("ana", |list| list[0]["online"] == true).await;
    let taken = fixture
        .act("ana", "add", json!({"name": "den", "ssh": "dev"}))
        .await;
    assert_eq!(taken.unwrap_err().kind(), "conflict");
}

#[tokio::test]
async fn an_account_action_goes_to_the_device_with_its_token() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    Mock::given(matchers::path("/v1/agent-host"))
        .and(matchers::header("authorization", "Bearer made-up"))
        .and(matchers::body_json(
            json!({"action": "agent_host.accounts.list", "params": {}}),
        ))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"kind": "odd"})))
        .mount(&server)
        .await;
    let ana = OwnerId::new("ana");
    let (status, body) = fixture
        .devices
        .call(&ana, "dev", "agent_host.accounts.list", &json!({}))
        .await
        .unwrap();
    assert_eq!((status.as_u16(), &body["kind"]), (422, &json!("odd")));
    // So does one on the chats it has.
    let chats = json!({"action": "agent_host.chats.list", "params": {"account_id": "machine-1"}});
    Mock::given(matchers::path("/v1/agent-host"))
        .and(matchers::body_json(chats.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"chats": []})))
        .mount(&server)
        .await;
    let listed = fixture
        .devices
        .call(&ana, "dev", "agent_host.chats.list", &chats["params"]);
    assert_eq!(listed.await.unwrap().0.as_u16(), 200);
    let error = fixture
        .devices
        .call(&ana, "dev", "agent_host.devices.list", &json!({}))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_param");
}

#[tokio::test]
async fn chats_go_both_ways_and_end_with_the_device() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.labby(listener.local_addr().unwrap().port());
    let lowered = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&lowered);
    let echo = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            // The first connection asks for /health and is closed.
            let once = Arc::clone(&seen);
            #[allow(clippy::result_large_err, reason = "tungstenite asks for this type")]
            let look = move |asked: &Request, answer| {
                let lowered = asked.headers().contains_key(ONCE);
                once.lock().unwrap().push(lowered);
                Ok(answer)
            };
            if let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, look).await {
                tokio::spawn(async move {
                    while let Some(Ok(message)) = socket.next().await {
                        drop(socket.send(message).await);
                    }
                });
            }
        }
    });
    fixture
        .devices
        .change(&OwnerId::new("ana"), "dev", |device| {
            let setup = std::fs::read_to_string(fixture.directory.path().join("setup")).unwrap();
            let ready = setup
                .split("ready ")
                .nth(1)
                .unwrap()
                .split('\'')
                .next()
                .unwrap();
            device.place = Place::parse(ready).map(|(place, _)| place);
        });
    let ana = OwnerId::new("ana");
    let mut device = fixture
        .devices
        .open_socket(&ana, "dev", Rights::ForGood)
        .await
        .unwrap();
    device.socket.send(Message::text("hello")).await.unwrap();
    let back = device.socket.next().await.unwrap().unwrap();
    assert_eq!(back.into_text().unwrap().as_str(), "hello");
    // Somebody who may not answer for good may not on the device either.
    let once = fixture.devices.open_socket(&ana, "dev", Rights::Once).await;
    drop(once.unwrap());
    assert_eq!(*lowered.lock().unwrap(), [false, true]);
    assert!(
        !fixture.calls().contains("made-up"),
        "the token is on a command line"
    );

    fixture
        .act("ana", "remove", json!({"name": "dev"}))
        .await
        .unwrap();
    assert!(device.gone.is_cancelled());
    fixture.until("ana", <[Value]>::is_empty).await;
    echo.abort();
}

#[tokio::test]
async fn a_machine_that_is_gone_can_be_forgotten() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    fixture.put("down", "");
    fixture
        .act("ana", "remove", json!({"name": "dev"}))
        .await
        .unwrap();
    let list = fixture
        .until("ana", |list| list[0]["state"] == "failed")
        .await;
    assert_eq!(list[0]["error"]["kind"], "device_unreachable");
    fixture
        .act("ana", "remove", json!({"name": "dev", "forget": true}))
        .await
        .unwrap();
    assert_eq!(fixture.listed("ana").await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_labby_two_people_share_stays_until_the_last_one_removes_it() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    // The same machine by another name.
    fixture
        .act("ben", "add", json!({"name": "dev", "ssh": "me@dev"}))
        .await
        .unwrap();
    fixture
        .until("ben", |list| list[0]["state"] == "ready")
        .await;
    let removals = || fixture.calls().matches("-- remove").count();
    fixture
        .act("ana", "remove", json!({"name": "dev"}))
        .await
        .unwrap();
    assert_eq!(fixture.listed("ana").await, Vec::<Value>::new());
    assert_eq!(removals(), 0);
    fixture
        .act("ben", "remove", json!({"name": "dev"}))
        .await
        .unwrap();
    fixture.until("ben", <[Value]>::is_empty).await;
    assert_eq!(removals(), 1);
}

#[tokio::test]
async fn a_machine_being_removed_is_neither_added_nor_forgotten() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    fixture.put("setup", "sleep 30");
    fixture
        .act("ana", "remove", json!({"name": "dev"}))
        .await
        .unwrap();
    for params in [
        json!({"name": "dev"}),
        json!({"name": "dev", "forget": true}),
    ] {
        let error = fixture.act("ana", "remove", params).await.unwrap_err();
        assert_eq!(error.kind(), "conflict");
    }
    let again = json!({"name": "dev", "ssh": "me@dev"});
    let error = fixture.act("ben", "add", again).await.unwrap_err();
    assert_eq!(error.kind(), "conflict");
    assert_eq!(fixture.listed("ana").await[0]["state"], "removing");
}

#[tokio::test]
async fn no_token_is_read_for_a_port_labby_does_not_have() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    let ana = OwnerId::new("ana");
    fixture.devices.change(&ana, "dev", |device| {
        device.place.as_mut().unwrap().port = 1;
    });
    let error = fixture
        .devices
        .open_socket(&ana, "dev", Rights::ForGood)
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind(), "device_not_ready");
    assert!(!fixture.calls().contains("-W 127.0.0.1:1 "));
}

#[tokio::test]
async fn a_device_that_is_away_says_why_and_is_left_alone_for_longer() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    fixture.until("ana", |list| list[0]["online"] == true).await;
    let ana = OwnerId::new("ana");
    let seen = || {
        let device = fixture.devices.find(&ana, "dev").unwrap();
        device.live.seen.unwrap()
    };
    fixture.put("down", "");
    let mut waits = Vec::new();
    for _ in 0..AWAY_AFTER {
        let error = fixture
            .devices
            .open_socket(&ana, "dev", Rights::ForGood)
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind(), "device_unreachable");
        waits.push(seen().again.saturating_duration_since(Instant::now()));
    }
    assert!(
        waits.is_sorted() && waits[2] > LONGEST_WAIT * 9 / 10,
        "{waits:?}"
    );
    let list = fixture.listed("ana").await;
    assert_eq!(
        (&list[0]["state"], &list[0]["online"]),
        (&json!("ready"), &json!(false))
    );
    let why = list[0]["error"]["message"].as_str().unwrap();
    assert!(why.contains("No route to host"), "{why}");

    // Now it is not even tried, until the wait is over.
    let calls = fixture.calls();
    let error = fixture
        .devices
        .open_socket(&ana, "dev", Rights::ForGood)
        .await
        .err()
        .unwrap();
    assert!(error.user_message().contains("tried again in"), "{error}");
    assert_eq!(fixture.calls(), calls);
    std::fs::remove_file(fixture.directory.path().join("down")).unwrap();
    fixture.devices.change(&ana, "dev", |device| {
        device.live.seen.as_mut().unwrap().again = Instant::now();
    });
    let list = fixture.until("ana", |list| list[0]["online"] == true).await;
    assert_eq!(list[0].get("error"), None);

    // It answered, so the next failure is the first again.
    fixture.put("down", "");
    assert!(
        fixture
            .devices
            .open_socket(&ana, "dev", Rights::ForGood)
            .await
            .is_err()
    );
    assert_eq!(seen().away.unwrap().1, 1);
    let view = fixture
        .act("ana", "remove", json!({"name": "dev", "forget": true}))
        .await
        .unwrap();
    assert_eq!((view.get("online"), view.get("error")), (None, None));
}

#[tokio::test]
async fn only_what_is_newer_and_about_this_machine_counts() {
    let server = MockServer::start().await;
    let fixture = Fixture::added("ana", &server).await;
    fixture.until("ana", |list| list[0]["online"] == true).await;
    let ana = OwnerId::new("ana");
    let devices = &fixture.devices;
    let failures = || {
        let seen = devices.find(&ana, "dev").unwrap().live.seen;
        seen.and_then(|seen| seen.away).map_or(0, |(_, n)| n)
    };
    let away = failed("device_unreachable", "away");
    let device = devices.find(&ana, "dev").unwrap();

    // Tries that overlap count once, and an old answer changes nothing.
    let started = Instant::now();
    for _ in 0..3 {
        devices.saw(&device, started, Err(&away));
    }
    assert_eq!(failures(), 1);
    devices.saw(&device, started, Ok(()));
    assert_eq!(failures(), 1);

    // A Labby that refuses is there.
    let refusal: Result<(), _> = Err(refused("dev", axum::http::StatusCode::FORBIDDEN));
    devices.asked(&device, Instant::now(), &refusal);
    assert_eq!(failures(), 1);

    // Once the wait is over, one request tries it and the others wait.
    devices.saw(&device, Instant::now(), Err(&away));
    devices.saw(&device, Instant::now(), Err(&away));
    assert!(devices.ready(&ana, "dev").is_err());
    devices.change(&ana, "dev", |device| {
        device.live.seen.as_mut().unwrap().again = Instant::now();
    });
    assert!(devices.ready(&ana, "dev").is_ok());
    assert!(devices.ready(&ana, "dev").is_err());

    // What was asked of a removed device is not said of the next one.
    fixture
        .act("ana", "remove", json!({"name": "dev", "forget": true}))
        .await
        .unwrap();
    fixture.add("ana").await.unwrap();
    fixture
        .until("ana", |list| list[0]["state"] == "ready")
        .await;
    devices.saw(&device, Instant::now(), Err(&away));
    assert_eq!(failures(), 0);
}

#[tokio::test]
async fn a_restart_keeps_devices_and_ends_what_was_under_way() {
    let fixture = Fixture::new();
    fixture.put("known", "");
    fixture.put("setup", "sleep 30");
    fixture.add("ana").await.unwrap();
    let again = Devices::open(
        &fixture.directory.path().join("agent-host"),
        fixture.directory.path().join("ssh"),
    )
    .unwrap();
    let list = again.list(&OwnerId::new("ana"));
    assert_eq!(list["devices"][0]["error"]["kind"], "device_interrupted");
}

#[test]
fn a_place_is_a_port_and_an_absolute_home() {
    let (place, id) = Place::parse("3.0.0 8765 inst_1 /home/me/my labby").unwrap();
    assert_eq!(
        (place.port, place.home.as_str(), id.as_deref()),
        (8765, "/home/me/my labby", Some("inst_1"))
    );
    assert_eq!(Place::parse("3.0.0 8765 - /h").unwrap().1, None);
    for bad in [
        "",
        "3.0.0 8765 -",
        "3.0.0 0 - /h",
        "3.0.0 99999 - /h",
        "3.0.0 80 - h",
    ] {
        assert_eq!(Place::parse(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn removing_a_failed_try_keeps_the_labby_that_another_name_uses() {
    let server = MockServer::start().await;
    Mock::given(matchers::path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let fixture = Fixture::new();
    fixture.put("known", "");
    fixture.put("setup", "echo 'error download_failed no network'; exit 1\n");
    fixture.add("ana").await.unwrap();
    fixture
        .until("ana", |list| list[0]["state"] == "failed")
        .await;
    fixture.labby(server.address().port());
    let setup = std::fs::read_to_string(fixture.directory.path().join("setup")).unwrap();
    fixture.put(
        "setup",
        &format!("[ $setup = remove ] || until [ -f \"$d/go\" ]; do sleep 0.05; done\n{setup}"),
    );
    fixture
        .act("ana", "add", json!({"name": "dev2", "ssh": "me@10.0.0.5"}))
        .await
        .unwrap();
    let removals = || fixture.calls().matches("-- remove").count();
    let remove = async |name: &str| {
        fixture
            .act("ana", "remove", json!({ "name": name }))
            .await
            .unwrap();
    };

    // The setup under way can be on the same machine.
    remove("dev").await;
    fixture
        .until("ana", |list| {
            list.iter()
                .any(|device| device["name"] == "dev" && device["error"]["kind"] == "conflict")
        })
        .await;
    assert_eq!(removals(), 0);
    fixture.put("go", "");
    fixture
        .until("ana", |list| {
            list.iter()
                .any(|device| device["name"] == "dev2" && device["state"] == "ready")
        })
        .await;

    // It cannot say which machine it is, so nothing is taken from it.
    fixture.put("down", "");
    remove("dev").await;
    let list = fixture
        .until("ana", |list| {
            list.iter()
                .any(|device| device["name"] == "dev" && device["state"] == "failed")
        })
        .await;
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(removals(), 0);

    std::fs::remove_file(fixture.directory.path().join("down")).unwrap();
    remove("dev").await;
    fixture.until("ana", |list| list.len() == 1).await;
    assert_eq!(removals(), 0);

    remove("dev2").await;
    fixture.until("ana", <[Value]>::is_empty).await;
    assert_eq!(removals(), 1);
}
