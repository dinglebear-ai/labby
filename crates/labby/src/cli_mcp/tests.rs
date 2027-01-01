use rmcp::model::{
    ClientCapabilities, ElicitationCapability, FormElicitationCapability, ProtocolVersion,
    RequestMetaObject,
};

use super::*;

/// Stands in for `ssh`: `up` is this machine, `bare` has no command at all and
/// `cut` loses the connection right after the command ended.
const SSH: &str = r#"#!/bin/sh
while [ "$1" != -- ]; do shift; done
host=$2
shift 2
case $host in
up*) exec sh -c "$*" ;;
bare) sed 's/^program=.*/went none/' | sh -c "$*" ;;
cut) sh -c "$*" 2>/dev/null; exit 255 ;;
*) echo "ssh: connect to host $host port 22: Connection refused" >&2; exit 255 ;;
esac
"#;

fn server(manifest: &str) -> (tempfile::TempDir, CliMcp) {
    let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let ssh = directory.path().join("ssh");
    std::fs::write(&ssh, SSH).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = load(&directory, manifest).unwrap();
    let server = CliMcp {
        tools: manifest.tools,
        devices: manifest.devices,
        #[cfg(feature = "gateway")]
        ssh: crate::dispatch::agent_host::devices::ssh::Ssh {
            program: ssh,
            known_hosts: "/dev/null".into(),
        },
        slots: Semaphore::new(SLOTS),
        shutdown: tokio_util::sync::CancellationToken::new(),
    };
    (directory, server)
}

fn load(directory: &tempfile::TempDir, manifest: &str) -> Result<Manifest> {
    let file = directory.path().join("tools.toml");
    std::fs::write(&file, manifest)?;
    load_manifest(&file.canonicalize()?)
}

fn request(arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new("tool").with_arguments(arguments.as_object().unwrap().clone())
}

async fn call(server: &CliMcp, request: &CallToolRequestParams) -> CallToolResponse {
    let preset = &server.tools[0];
    let selected = preset
        .select(request.arguments.as_ref(), &server.devices)
        .unwrap();
    server.call(preset, &selected, request).await
}

fn done(response: CallToolResponse) -> (bool, Value) {
    let CallToolResponse::Complete(result) = response else {
        panic!("expected an answer: {response:?}");
    };
    let text = serde_json::to_value(&result.content).unwrap()[0]["text"].clone();
    (
        result.is_error == Some(true),
        result.structured_content.unwrap_or(text),
    )
}

const HELLO: &str = r#"
[[tools]]
name = "hello"
description = "Show a fixed greeting"
executable = "/usr/bin/printf"
args = ["%s"]
read_only = true
[tools.choices]
world = ["Hello world"]
"#;

const DEVICES: &str = r#"
devices = [
  { name = "one", ssh = "up-one", about = "a test machine" },
  { name = "two", ssh = "up-two" },
  { name = "bare", ssh = "bare" },
  { name = "gone", ssh = "gone" },
]
"#;

#[tokio::test]
async fn launches_only_the_approved_argv() {
    let (_directory, server) = server(HELLO);
    let answer = call(&server, &request(json!({"choice": "world"}))).await;
    assert_eq!(done(answer), (false, json!("Hello world")));
    let annotations = server.tools[0].tool(&[]).annotations.unwrap();
    assert_eq!(annotations.read_only_hint, Some(true));
}

#[test]
fn cannot_supply_raw_arguments() {
    let (_directory, server) = server(HELLO);
    let preset = &server.tools[0];
    for arguments in [
        json!({"choice": "--new-argument"}),
        json!({}),
        json!({"choice": "world", "args": "x"}),
        json!({"choice": "world", "device": "one"}),
    ] {
        let request = request(arguments);
        assert!(preset.select(request.arguments.as_ref(), &[]).is_err());
    }
    assert!(preset.select(None, &[]).is_err());
    assert!(checked_executable(Path::new("/usr/bin/bash")).is_err());
}

#[tokio::test]
async fn output_cap_is_enforced() {
    let limits = Limits {
        time: RUN_LIMIT,
        output: OUTPUT_LIMIT,
    };
    let bytes = vec![b'x'; OUTPUT_LIMIT + 1];
    assert!(read_capped(bytes.as_slice(), limits).await.is_err());
}

#[test]
fn a_manifest_says_what_its_tools_do() {
    let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    for (from, to) in [
        ("read_only = true", ""),
        ("read_only = true", "read_only = false"),
        ("read_only = true", "read_only = true\neffect = \"destroy\""),
        ("[\"%s\"]", "[\"%s\", \"purge\"]"),
        ("executable = \"/usr/bin/printf\"", ""),
        ("executable = \"/usr/bin/printf\"", "command = \"ssh\""),
        ("executable = \"/usr/bin/printf\"", "command = \"docker\""),
        ("read_only = true", "read_only = true\ntimeout_seconds = 61"),
        (
            "read_only = true",
            "read_only = true\nworking_directory = \"/no-such-directory\"",
        ),
        (
            "[tools.choices]",
            "values = { name = { description = \"A name\", list = [\"a\"] } }\n[tools.choices]",
        ),
    ] {
        let manifest = HELLO.replace(from, to);
        assert_ne!(manifest, HELLO);
        assert!(load(&directory, &manifest).is_err(), "{manifest}");
    }
    load(&directory, HELLO).unwrap();

    let losing = HELLO.replace("read_only = true", "effect = \"destroy\"");
    load(&directory, &losing).unwrap();
    // A person's answer would come at another time than the question's.
    for (from, to) in [("%s", "%s{now}"), ("Hello world", "Hello {now}")] {
        let error = load(&directory, &losing.replace(from, to)).err().unwrap();
        assert!(error.to_string().contains("exact command"), "{error}");
    }
}

#[test]
fn a_value_is_never_read_for_places_itself() {
    let places = [("{now}", "12"), ("{a}", "{b}{now}"), ("{b}", "x")]
        .map(|(place, value)| (place.to_owned(), value.to_owned()));
    assert_eq!(fill("{a}-{b}-{now}-{c}", &places), "{b}{now}-x-12-{c}");
}

#[test]
fn a_person_sees_where_each_word_ends() {
    assert_eq!(shown("pool/a@b"), "pool/a@b");
    assert_eq!(shown("a b"), "'a b'");
    assert_eq!(shown("it's"), r"'it'\''s'");
    assert_eq!(shown(""), "''");
}

#[cfg(feature = "gateway")]
#[test]
fn a_device_has_a_name_and_a_destination_of_its_own() {
    let directory = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    for devices in [
        r#"{ name = "all" }"#,
        r#"{ name = "a", ssh = "-oProxyCommand=x" }"#,
        r#"{ name = "a" }, { name = "a", ssh = "b" }"#,
    ] {
        let manifest = format!("devices = [{devices}]\n{HELLO}");
        assert!(load(&directory, &manifest).is_err(), "{devices}");
    }
    let manifest: Manifest = toml::from_str(&format!("{DEVICES}{HELLO}")).unwrap();
    check_devices(&manifest.devices, false).unwrap();
    // No key or setting of SSH can be read there.
    let error = check_devices(&manifest.devices, true).unwrap_err();
    assert!(error.to_string().contains("file isolation"), "{error}");
    check_devices(&[], true).unwrap();
}

/// A program on `up`, and the manifest of a tool that runs it there.
#[cfg(feature = "gateway")]
fn with_program(program: &str) -> (tempfile::TempDir, CliMcp) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("program");
    let done = std::process::Command::new("sh")
        .args([
            "-c",
            "printf '#!/bin/sh\\n%s\\n' \"$1\" >\"$0\" && chmod 700 \"$0\"",
        ])
        .args([path.as_os_str(), program.as_ref()])
        .status()
        .unwrap();
    assert!(done.success());
    let manifest = format!(
        r#"
devices = [{{ name = "up", ssh = "up" }}, {{ name = "cut", ssh = "cut" }}]
[[tools]]
name = "act"
description = "Act."
executable = {path:?}
args = ['back\', "it's"]
working_directory = {:?}
effect = "change"
timeout_seconds = 1
"#,
        directory.path().canonicalize().unwrap()
    );
    let (stand_in, mut server) = server(&manifest);
    // `ssh` stands beside the program, and goes with it.
    let ssh = directory.path().join("ssh");
    std::fs::rename(&server.ssh.program, &ssh).unwrap();
    server.ssh.program = ssh;
    drop(stand_in);
    (directory, server)
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn how_a_command_ended_is_never_taken_for_the_machine() {
    for status in [1, 97, 98, 255] {
        let (_directory, server) = with_program(&format!("echo did; echo no >&2; exit {status}"));
        let (error, answer) = done(call(&server, &request(json!({"device": "up"}))).await);
        assert!(error);
        assert_eq!(answer["failed"]["up"], "no", "{status}: {answer}");
    }
    // It ran there, and nobody knows how it went.
    let (_directory, server) = with_program("echo did");
    let (error, answer) = done(call(&server, &request(json!({"device": "cut"}))).await);
    assert!(error);
    let said = answer["failed"]["cut"].as_str().unwrap();
    assert!(said.contains("may have done"), "{said}");
}

/// One of the two runs while the clock's second turns.
#[cfg(feature = "gateway")]
#[tokio::test]
async fn a_command_that_fails_as_the_second_turns_is_not_slow() {
    let (_directory, server) = with_program("echo no >&2; sleep 0.55; exit 1");
    let ask = request(json!({"device": "up"}));
    let later = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        call(&server, &ask).await
    };
    let answers = tokio::join!(call(&server, &ask), later);
    for answer in <[_; 2]>::from(answers) {
        assert_eq!(done(answer).1["failed"]["up"], "no");
    }
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn a_command_gets_its_words_in_its_directory_or_does_not_run() {
    let (directory, server) = with_program("pwd; printf '%s|' \"$@\"; echo ran >>ran");
    let ask = request(json!({"device": "up"}));
    let (error, answer) = done(call(&server, &ask).await);
    assert!(!error, "{answer}");
    let at = directory.path().canonicalize().unwrap();
    assert_eq!(
        answer["devices"]["up"],
        format!("{}\nback\\|it's|", at.display())
    );
    let mut server = server;
    server.tools[0].working_directory = at.join("gone");
    let (error, answer) = done(call(&server, &ask).await);
    assert!(error);
    let said = answer["failed"]["up"].as_str().unwrap();
    assert!(said.contains("it has no directory"), "{said}");
    let ran = std::fs::read_to_string(at.join("ran")).unwrap();
    assert_eq!(ran, "ran\n");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn what_a_command_started_ends_at_its_deadline() {
    let (directory, server) = with_program("(sleep 3; echo late >late) & sleep 20");
    let (_, answer) = done(call(&server, &request(json!({"device": "up"}))).await);
    assert_eq!(answer["failed"]["up"], "it took longer than 1 seconds");
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!directory.path().join("late").exists());
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn asks_every_device_and_says_which_did_not_answer() {
    let manifest = format!(
        "{DEVICES}{}",
        HELLO.replace("Hello world", "it's $HOME; id")
    );
    let (_directory, server) = server(&manifest);
    let schema = Value::Object(
        server.tools[0]
            .tool(&server.devices)
            .input_schema
            .as_ref()
            .clone(),
    );
    assert_eq!(
        schema["properties"]["device"]["enum"],
        json!(["one", "two", "bare", "gone", "all"])
    );
    assert_eq!(schema["required"], json!(["choice", "device"]));

    let answer = call(
        &server,
        &request(json!({"choice": "world", "device": "all"})),
    )
    .await;
    let (error, answer) = done(answer);
    assert!(!error);
    // The words reached the program as they are: no shell read them there.
    assert_eq!(
        answer["devices"],
        json!({"one": "it's $HOME; id", "two": "it's $HOME; id"})
    );
    assert!(
        answer["unreachable"]["gone"]
            .as_str()
            .unwrap()
            .contains("gone")
    );
    assert!(!answer.to_string().contains("bare"));

    let answer = call(
        &server,
        &request(json!({"choice": "world", "device": "bare"})),
    )
    .await;
    let (error, answer) = done(answer);
    assert!(error && answer.as_str().unwrap().contains("bare does not have"));
    let answer = call(
        &server,
        &request(json!({"choice": "world", "device": "gone"})),
    )
    .await;
    let (error, answer) = done(answer);
    assert!(error && answer["unreachable"]["gone"].is_string());
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn the_device_keeps_the_deadline() {
    let manifest = format!(
        r#"{DEVICES}
[[tools]]
name = "slow"
description = "Take long"
command = "sleep"
args = ["20"]
read_only = true
timeout_seconds = 1
"#
    );
    let (_directory, server) = server(&manifest);
    let started = std::time::Instant::now();
    let (error, answer) = done(call(&server, &request(json!({"device": "one"}))).await);
    assert!(error && started.elapsed() < Duration::from_secs(8));
    assert_eq!(answer["failed"]["one"], "it took longer than 1 seconds");
}

/// `printf` stands in for a command that changes things: it says what it got.
fn with_value(effect: &str) -> String {
    format!(
        r#"{DEVICES}
[[tools]]
name = "act"
description = "Act on a thing."
command = "printf"
args = ["did %s", "{{thing}}"]
effect = "{effect}"
[tools.values.thing]
description = "A thing the device has"
list = ['a b\nthing\n']
"#
    )
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn a_name_must_be_one_the_device_lists() {
    let (_directory, server) = server(&with_value("change"));
    let tool = server.tools[0].tool(&server.devices);
    let hints = tool.annotations.unwrap();
    assert_eq!(hints.read_only_hint, Some(false));
    assert_eq!(hints.destructive_hint, Some(false));
    assert!(tool.description.unwrap().contains("changes something"));
    assert_eq!(
        tool.input_schema["properties"]["device"]["description"],
        "one: a test machine"
    );
    // What changes something runs on one device at a time.
    let all = request(json!({"device": "all", "thing": "thing"}));
    let preset = &server.tools[0];
    assert!(
        preset
            .select(all.arguments.as_ref(), &server.devices)
            .is_err()
    );
    let option = request(json!({"device": "one", "thing": "-v"}));
    assert!(
        preset
            .select(option.arguments.as_ref(), &server.devices)
            .is_err()
    );

    let good = request(json!({"device": "one", "thing": "a b"}));
    let (error, answer) = done(call(&server, &good).await);
    assert!(!error, "{answer}");
    assert_eq!(answer["devices"]["one"], "did a b");
    let other = request(json!({"device": "one", "thing": "a"}));
    let (error, answer) = done(call(&server, &other).await);
    assert!(error);
    assert_eq!(
        answer["failed"]["one"],
        "it lists no thing `a`. It has: a b, thing"
    );
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn what_loses_data_asks_the_person_each_time() {
    let (_directory, server) = server(&with_value("destroy"));
    let mut asked = request(json!({"device": "one", "thing": "thing"}));
    let (error, answer) = done(call(&server, &asked).await);
    assert!(
        error
            && answer
                .as_str()
                .unwrap()
                .contains("cannot show them the question")
    );

    let capabilities = ClientCapabilities::builder()
        .enable_elicitation_with(
            ElicitationCapability::new().with_form(FormElicitationCapability::new()),
        )
        .build();
    asked.meta = Some(RequestMetaObject::with_client_context(
        ProtocolVersion::V_2026_07_28,
        Implementation::new("test", "1"),
        capabilities,
    ));
    let answered = |asked: &CallToolRequestParams, question: CallToolResponse, yes: bool| {
        let CallToolResponse::InputRequired(question) = question else {
            panic!("expected a question: {question:?}");
        };
        let text = serde_json::to_string(&question).unwrap();
        assert!(
            text.contains("Run `printf 'did %s' thing` on one?"),
            "{text}"
        );
        let mut answer = asked.clone();
        answer.request_state = question.request_state;
        answer.input_responses = Some(BTreeMap::from([(
            "destructive_confirmation".into(),
            json!({"action": "accept", "content": {"confirm": yes}}),
        )]));
        answer
    };
    let yes = answered(&asked, call(&server, &asked).await, true);
    // The yes was for this device: it does not run on another.
    let mut elsewhere = answered(&asked, call(&server, &asked).await, true);
    elsewhere.arguments = request(json!({"device": "two", "thing": "thing"})).arguments;
    let (error, answer) = done(call(&server, &elsewhere).await);
    assert!(error && answer.as_str().unwrap().contains("Nothing was run"));
    let (error, answer) = done(call(&server, &yes).await);
    assert!(!error);
    assert_eq!(answer["devices"]["one"], "did thing");
    // And it counts once.
    assert!(done(call(&server, &yes).await).0);
    let no = answered(&asked, call(&server, &asked).await, false);
    assert!(done(call(&server, &no).await).0);
}
