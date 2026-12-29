//! Files, terminals, automations, forwarding, delivery and the other parts of
//! the protocol beside sessions and chats.

use std::process::Command;

use ahp_types::commands::{
    CreateResourceWatchResult, CreateTcpConnectionResult, FetchAutomationRunsResult,
    InitializeResult, InvokeChangesetOperationResult, ListAutomationTriggerDefinitionsResult,
    ResourceCopyResult, ResourceDeleteResult, ResourceListResult, ResourceMkdirResult,
    ResourceMoveResult, ResourceReadResult, ResourceRequestResult, ResourceResolveResult,
    ResourceWriteResult, RunAutomationResult, SubscribeResult,
};
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::Report;
use super::peer::{Check, Host, Peer, ROOT, ensure, file_uri, message, text, within};

fn has(list: &Value, is: impl Fn(&Value) -> bool) -> bool {
    list.as_array().is_some_and(|items| items.iter().any(is))
}

/// The files the cases use, in a repository with a change that is not
/// committed.
pub(crate) fn prepare(work: &std::path::Path) -> Check {
    for folder in ["own", "anew", "added", "moved", "watched", "full"] {
        std::fs::create_dir(work.join(folder)).map_err(text)?;
    }
    for (name, content) in [
        ("read.txt", "hello"),
        ("copied.txt", "copy me"),
        ("moving.txt", "move me"),
        ("deleted.txt", "delete me"),
        ("versioned.txt", "one"),
        ("full/file.txt", "keep me"),
        ("own/notes.txt", "note this"),
        ("changed.txt", "before\n"),
    ] {
        std::fs::write(work.join(name), content).map_err(text)?;
    }
    for args in [
        &["init", "-q"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "start",
        ],
    ] {
        let done = Command::new("git").current_dir(work).args(args).status();
        ensure(
            done.map_err(text)?.success(),
            format!("git {args:?} failed"),
        )?;
    }
    std::fs::write(work.join("changed.txt"), "after\n").map_err(text)
}

/// Needs a session that works in the folder of the test.
pub(crate) async fn files(host: &Host, report: &Report) -> Check {
    let peer = &Peer::start(host, "files").await?;
    // No session works in this folder.
    let outside = file_uri(&host.transcripts.join("talker"));
    let on_disk = |name: &str| std::fs::read_to_string(host.work.join(name)).ok();
    let at = |name: &str| json!({"channel": ROOT, "uri": host.uri(name)});
    let from_to = |from: &str, to: &str| json!({"channel": ROOT, "source": host.uri(from), "destination": host.uri(to)});
    let missing = async |method: &str, params: Value| {
        peer.refused(method, params, ahp_codes::NOT_FOUND)
            .await
            .map(drop)
    };
    report
        .check("request/resourceRequest/ok", async {
            let params = json!({"channel": ROOT, "uri": host.uri(""), "read": true, "write": true});
            peer.call::<ResourceRequestResult>("resourceRequest", params)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/resourceRequest/refused", async {
            for uri in [outside.as_str(), "unmediated://host/thing"] {
                let params = json!({"channel": ROOT, "uri": uri, "read": true});
                peer.refused("resourceRequest", params, ahp_codes::PERMISSION_DENIED)
                    .await?;
            }
            Ok(())
        })
        .await;
    report
        .check("request/resourceRead/ok", async {
            let read = async |params| {
                peer.call::<ResourceReadResult>("resourceRead", params)
                    .await
            };
            let decoded = |result: ResourceReadResult| -> Check<(String, Option<i64>)> {
                let result = serde_json::to_value(result).map_err(text)?;
                let data = result["data"].as_str().ok_or("no data")?;
                let data = if result["encoding"] == "base64" {
                    String::from_utf8(BASE64.decode(data).map_err(text)?).map_err(text)?
                } else {
                    data.to_owned()
                };
                Ok((data, result["size"].as_i64()))
            };
            let whole = decoded(read(at("read.txt")).await?)?;
            ensure(whole.0 == "hello", format!("{whole:?}"))?;
            let mut part = at("read.txt");
            part["position"] = json!(1);
            part["length"] = json!(3);
            // A host may ignore the range, but then gives no size.
            let part = decoded(read(part).await?)?;
            ensure(
                part == ("ell".to_owned(), Some(5)) || part == ("hello".to_owned(), None),
                format!("{part:?}"),
            )
        })
        .await;
    report
        .check("request/resourceRead/refused", async {
            missing("resourceRead", at("absent.txt")).await?;
            let params = json!({"channel": ROOT, "uri": outside});
            peer.refused("resourceRead", params, ahp_codes::PERMISSION_DENIED)
                .await?;
            let mut negative = at("read.txt");
            negative["position"] = json!(-1);
            peer.refused("resourceRead", negative, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/resourceWrite/ok", async {
            let write = |data: &str, more: Value| {
                let mut params = at("written.txt");
                params["data"] = json!(data);
                params["encoding"] = json!("utf-8");
                for (key, value) in more.as_object().into_iter().flatten() {
                    params[key] = value.clone();
                }
                params
            };
            let raw = BASE64.encode("raw");
            for (data, more, now) in [
                ("new", json!({}), "new"),
                ("abcdef", json!({}), "abcdef"),
                ("X", json!({"position": 3}), "abcX"),
                ("Y", json!({"mode": "append"}), "abcXY"),
                ("Z", json!({"mode": "insert", "position": 1}), "aZbcXY"),
                (raw.as_str(), json!({"encoding": "base64"}), "raw"),
            ] {
                peer.call::<ResourceWriteResult>("resourceWrite", write(data, more))
                    .await?;
                let is = on_disk("written.txt");
                ensure(
                    is.as_deref() == Some(now),
                    format!("{is:?} should be {now}"),
                )?;
            }
            Ok(())
        })
        .await;
    report
        .check("request/resourceWrite/refused", async {
            let write = |name: &str, more: (&str, Value)| {
                let mut params = at(name);
                params["data"] = json!("lost");
                params["encoding"] = json!("utf-8");
                params[more.0] = more.1;
                params
            };
            missing(
                "resourceWrite",
                write("absent/file.txt", ("createOnly", json!(false))),
            )
            .await?;
            let create = write("versioned.txt", ("createOnly", json!(true)));
            peer.refused("resourceWrite", create, ahp_codes::ALREADY_EXISTS)
                .await?;
            let stale = write("versioned.txt", ("ifMatch", json!("an old version")));
            peer.refused("resourceWrite", stale, ahp_codes::CONFLICT)
                .await?;
            let kept = on_disk("versioned.txt");
            ensure(kept.as_deref() == Some("one"), format!("now {kept:?}"))
        })
        .await;
    report
        .check("request/resourceList/ok", async {
            let list: ResourceListResult = peer.call("resourceList", at("")).await?;
            let list = serde_json::to_value(list.entries).map_err(text)?;
            for (name, kind) in [("read.txt", "file"), ("full", "directory")] {
                ensure(
                    has(&list, |entry| {
                        entry["name"] == name && entry["type"] == kind
                    }),
                    format!("no {kind} {name} in {list}"),
                )?;
            }
            ensure(
                !has(&list, |entry| entry["name"] == "file.txt"),
                "the list goes into folders",
            )
        })
        .await;
    report
        .check("request/resourceList/refused", async {
            missing("resourceList", at("absent")).await?;
            peer.fails("resourceList", at("read.txt")).await.map(drop)
        })
        .await;
    report
        .check("request/resourceCopy/ok", async {
            let copy = from_to("copied.txt", "copy.txt");
            peer.call::<ResourceCopyResult>("resourceCopy", copy)
                .await?;
            let both = [on_disk("copied.txt"), on_disk("copy.txt")];
            ensure(
                both.iter().all(|one| one.as_deref() == Some("copy me")),
                format!("{both:?}"),
            )
        })
        .await;
    report
        .check("request/resourceCopy/refused", async {
            missing("resourceCopy", from_to("absent.txt", "copy.txt")).await?;
            let mut onto = from_to("copied.txt", "read.txt");
            onto["failIfExists"] = json!(true);
            peer.refused("resourceCopy", onto, ahp_codes::ALREADY_EXISTS)
                .await?;
            ensure(
                on_disk("read.txt").as_deref() == Some("hello"),
                "it was overwritten",
            )
        })
        .await;
    report
        .check("request/resourceMove/ok", async {
            let go = from_to("moving.txt", "full/moved.txt");
            peer.call::<ResourceMoveResult>("resourceMove", go).await?;
            let (old, new) = (on_disk("moving.txt"), on_disk("full/moved.txt"));
            ensure(
                old.is_none() && new.as_deref() == Some("move me"),
                format!("{old:?} and {new:?}"),
            )
        })
        .await;
    report
        .check("request/resourceMove/refused", async {
            missing("resourceMove", from_to("absent.txt", "elsewhere.txt")).await?;
            let mut onto = from_to("versioned.txt", "read.txt");
            onto["failIfExists"] = json!(true);
            peer.refused("resourceMove", onto, ahp_codes::ALREADY_EXISTS)
                .await?;
            ensure(
                on_disk("read.txt").as_deref() == Some("hello"),
                "it was overwritten",
            )
        })
        .await;
    report
        .check("request/resourceDelete/ok", async {
            peer.call::<ResourceDeleteResult>("resourceDelete", at("deleted.txt"))
                .await?;
            ensure(on_disk("deleted.txt").is_none(), "the file is still there")
        })
        .await;
    report
        .check("request/resourceDelete/refused", async {
            missing("resourceDelete", at("absent.txt")).await?;
            peer.fails("resourceDelete", at("full")).await?;
            ensure(
                on_disk("full/file.txt").is_some(),
                "a full folder was deleted",
            )
        })
        .await;
    report
        .check("request/resourceResolve/ok", async {
            let got: ResourceResolveResult = peer.call("resourceResolve", at("read.txt")).await?;
            let got = serde_json::to_value(got).map_err(text)?;
            ensure(
                got["type"] == "file" && got["uri"] == host.uri("read.txt") && got["size"] == 5,
                format!("{got}"),
            )
        })
        .await;
    report
        .check("request/resourceResolve/refused", async {
            missing("resourceResolve", at("absent.txt")).await
        })
        .await;
    report
        .check("request/resourceMkdir/ok", async {
            // Like `mkdir -p`: parents too, and again without complaint.
            for _ in 0..2 {
                peer.call::<ResourceMkdirResult>("resourceMkdir", at("deep/er"))
                    .await?;
            }
            ensure(
                host.work.join("deep/er").is_dir(),
                "there is no such folder",
            )
        })
        .await;
    report
        .check("request/resourceMkdir/refused", async {
            peer.refused("resourceMkdir", at("read.txt"), ahp_codes::ALREADY_EXISTS)
                .await
                .map(drop)
        })
        .await;
    watches(host, report, peer).await;
    peer.conforms().await
}

async fn watches(host: &Host, report: &Report, peer: &Peer) {
    let watch = |name: &str| json!({"channel": ROOT, "uri": host.uri(name), "recursive": true});
    let opened = report
        .take("request/createResourceWatch/ok", async {
            let opened: CreateResourceWatchResult =
                peer.call("createResourceWatch", watch("watched")).await?;
            ensure(
                opened.channel.starts_with("ahp-resource-watch:/"),
                format!("an odd channel: {}", opened.channel),
            )?;
            peer.state(&opened.channel).await?;
            std::fs::write(host.work.join("watched/new.txt"), "new").map_err(text)?;
            peer.action(&opened.channel, "resourceWatch/changed", |action| {
                has(&action["changes"]["items"], |change| {
                    change["uri"] == host.uri("watched/new.txt")
                })
            })
            .await?;
            Ok(opened.channel)
        })
        .await;
    report
        .check("channel/resource-watch", async {
            let state = peer.state(&opened.ok_or("no watch was opened")?).await?;
            ensure(
                state["root"] == host.uri("watched") && state["recursive"] == true,
                format!("{state}"),
            )
        })
        .await;
    report
        .check("request/createResourceWatch/refused", async {
            peer.refused("createResourceWatch", watch("absent"), ahp_codes::NOT_FOUND)
                .await
                .map(drop)
        })
        .await;
}

pub(crate) async fn terminals(host: &Host, report: &Report) -> Check {
    let peer = &Peer::start(host, "terminals").await?;
    let watcher = Peer::start(host, "watching a terminal").await?;
    let uri = "ahp-terminal:/conformance";
    let create = json!({"channel": uri, "claim": {"kind": "client", "clientId": peer.id},
        "name": "conformance", "cwd": host.uri(""), "cols": 80, "rows": 24});
    let listed = async || -> Check<bool> {
        let state = peer.state(ROOT).await?;
        Ok(has(&state["terminals"], |one| one["resource"] == uri))
    };
    let opened = report
        .take("request/createTerminal/ok", async {
            peer.call::<()>("createTerminal", create.clone()).await?;
            ensure(listed().await?, "the root does not list the terminal")?;
            watcher
                .action(ROOT, "root/terminalsChanged", |action| {
                    has(&action["terminals"], |one| one["resource"] == uri)
                })
                .await
                .map(drop)
        })
        .await;
    // The host does not answer an action on a channel it lacks.
    let there = || opened.ok_or_else(|| "no terminal was opened".to_owned());
    report
        .check("request/createTerminal/refused", async {
            peer.fails("createTerminal", create).await.map(drop)
        })
        .await;
    report
        .check("channel/terminal", async {
            there()?;
            watcher.state(uri).await?;
            let state = peer.state(uri).await?;
            ensure(
                state["lifecycle"]["status"] == "running"
                    && state["claim"]["clientId"] == peer.id.as_str()
                    && state["cols"] == 80
                    && state["rows"] == 24,
                format!("{state}"),
            )
        })
        .await;
    // Type a line and wait until the terminal shows what only its output has.
    let types = async |line: &str, shows: &str| -> Check {
        let input = json!({"type": "terminal/input", "data": format!("{line}\n")});
        peer.act(uri, input).await?;
        within(shows, async {
            while !peer.state(uri).await?["content"]
                .to_string()
                .contains(shows)
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Ok(())
        })
        .await?;
        peer.action(uri, "terminal/data", |_| true).await.map(drop)
    };
    report
        .check("action/terminal/input/ok", async {
            there()?;
            types("echo sum-$((40 + 2))", "sum-42").await?;
            let state = peer.state(uri).await?;
            // Not every machine has a shell that tells of its commands.
            ensure(
                state["supportsCommandDetection"] != true
                    || has(&state["content"], |part| {
                        part["commandLine"] == "echo sum-$((40 + 2))"
                            && part["output"]
                                .as_str()
                                .is_some_and(|out| out.contains("sum-42"))
                    }),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/terminal/resized/ok", async {
            there()?;
            peer.act(
                uri,
                json!({"type": "terminal/resized", "cols": 97, "rows": 31}),
            )
            .await?;
            let state = peer.state(uri).await?;
            ensure(
                state["cols"] == 97 && state["rows"] == 31,
                format!("{state}"),
            )?;
            types("stty size", "31 97").await
        })
        .await;
    report
        .check("action/terminal/titleChanged/ok", async {
            there()?;
            peer.act(
                uri,
                json!({"type": "terminal/titleChanged", "title": "Renamed"}),
            )
            .await?;
            let state = peer.state(uri).await?;
            ensure(state["title"] == "Renamed", format!("{state}"))
        })
        .await;
    report
        .check("action/terminal/cleared/ok", async {
            there()?;
            peer.act(uri, json!({"type": "terminal/cleared"})).await?;
            let state = peer.state(uri).await?;
            ensure(
                !state["content"].to_string().contains("sum-42"),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/terminal/claimed/refused", async {
            there()?;
            let claim = json!({"kind": "client", "clientId": watcher.id});
            watcher
                .rejected(uri, json!({"type": "terminal/claimed", "claim": claim}))
                .await
        })
        .await;
    report
        .check("action/terminal/claimed/ok", async {
            there()?;
            // Only a connected client can hold a terminal.
            let claim = json!({"kind": "client", "clientId": watcher.id});
            peer.act(uri, json!({"type": "terminal/claimed", "claim": claim}))
                .await?;
            let state = peer.state(uri).await?;
            ensure(state["claim"] == claim, format!("{state}"))
        })
        .await;
    watcher.conforms().await?;
    report
        .check("request/disposeTerminal/ok", async {
            peer.call::<()>("disposeTerminal", json!({"channel": uri}))
                .await?;
            ensure(!listed().await?, "the root still lists the terminal")?;
            peer.fails("subscribe", json!({"channel": uri}))
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/disposeTerminal/refused", async {
            peer.fails(
                "disposeTerminal",
                json!({"channel": "ahp-terminal:/nowhere"}),
            )
            .await
            .map(drop)
        })
        .await;
    peer.conforms().await
}

/// The parts a host says in its `initialize` result that it has.
pub(crate) async fn optional(host: &Host, report: &Report) -> Check {
    let peer = &Peer::open(host, "optional").await?;
    let hello = peer
        .hello(&[ahp_types::PROTOCOL_VERSION])
        .await
        .map_err(text)?;
    automations(host, report, peer, &hello).await;
    forwarding(report, peer, &hello).await;
    telemetry(host, report, peer, &hello).await?;
    windows(report, peer).await;
    peer.conforms().await
}

const AUTOMATIONS: &str = "ahp-automations://";

async fn automations(host: &Host, report: &Report, peer: &Peer, hello: &InitializeResult) {
    let offered = async || {
        hello
            .automations
            .is_some()
            .then_some(())
            .ok_or_else(|| "the host offers no automations".to_owned())
    };
    let uri = "ahp-automation:/conformance";
    let definition = |title: &str, agent: &str| {
        // The protocol wants this origin on an automation's message.
        let message = json!({"text": title, "origin": {"kind": "automation"}});
        json!({"title": title, "message": message, "enabled": true, "triggers": [],
            "session": {"provider": agent, "workingDirectories": [host.uri("")]}})
    };
    let entry = async |uri: &str| -> Check<Option<Value>> {
        let state = peer.state(AUTOMATIONS).await?;
        let entries = state["entries"].as_array().cloned();
        let mut entries = entries.unwrap_or_default().into_iter();
        Ok(entries.find(|entry| entry["resource"] == uri))
    };
    let create = async |uri: &str, title: &str, agent: &str| -> Check {
        offered().await?;
        let action = json!({"type": "automation/createRequested", "resource": uri,
            "definition": definition(title, agent)});
        peer.state(AUTOMATIONS).await?;
        peer.act(AUTOMATIONS, action).await?;
        peer.action(AUTOMATIONS, "automation/set", |action| {
            action["automation"]["resource"] == uri
        })
        .await
        .map(drop)
    };
    let run = async |uri: &str, request: &str| -> Check<String> {
        let params = json!({"channel": AUTOMATIONS, "automation": uri, "requestId": request});
        let run: RunAutomationResult = peer.call("runAutomation", params).await?;
        Ok(run.resource)
    };
    let reaches = async |run: &str, status: &str| -> Check {
        // One that ended goes nowhere else.
        let last = [status, "completed", "failed", "cancelled"];
        let done = |state: &Value| {
            last.iter()
                .any(|last| state["lifecycle"]["status"] == *last)
        };
        let mut state = peer.state(run).await?;
        if !done(&state) {
            state = peer
                .action(run, "automationRun/lifecycleChanged", done)
                .await?;
        }
        ensure(
            state["lifecycle"]["status"] == status,
            format!("not {status}: {state}"),
        )
    };
    report
        .check("request/listAutomationTriggerDefinitions/ok", async {
            let params = json!({"channel": ROOT, "provider": "talker"});
            peer.call::<ListAutomationTriggerDefinitionsResult>(
                "listAutomationTriggerDefinitions",
                params,
            )
            .await
            .map(drop)
        })
        .await;
    report
        .check("request/listAutomationTriggerDefinitions/refused", async {
            let params = json!({"channel": ROOT, "provider": "nobody"});
            peer.fails("listAutomationTriggerDefinitions", params)
                .await
                .map(drop)
        })
        .await;
    report
        .check("action/automation/createRequested/ok", async {
            create(uri, "Say hello", "talker").await?;
            let entry = entry(uri).await?.ok_or("the automation is not listed")?;
            ensure(
                entry["definition"]["title"] == "Say hello",
                format!("{entry}"),
            )
        })
        .await;
    report
        .check("action/automation/createRequested/refused", async {
            offered().await?;
            let mut wrong = definition("Say hello", "talker");
            wrong["message"] = message("Not from an automation");
            let action = json!({"type": "automation/createRequested",
                "resource": "ahp-automation:/wrong", "definition": wrong});
            peer.rejected(AUTOMATIONS, action).await
        })
        .await;
    report
        .check("channel/automations", async {
            offered().await?;
            let state = peer.state(AUTOMATIONS).await?;
            ensure(state["entries"].is_array(), format!("{state}"))
        })
        .await;
    report
        .check("action/automation/updateRequested/ok", async {
            offered().await?;
            let action = json!({"type": "automation/updateRequested", "resource": uri,
                "changes": {"title": "Say goodbye"}});
            peer.act(AUTOMATIONS, action).await?;
            peer.action(AUTOMATIONS, "automation/set", |action| {
                action["automation"]["definition"]["title"] == "Say goodbye"
            })
            .await?;
            let entry = entry(uri).await?.ok_or("the automation is gone")?;
            ensure(
                entry["definition"]["message"]["text"] == "Say hello",
                format!("the update changed more than the title: {entry}"),
            )
        })
        .await;
    let ran = report
        .take("request/runAutomation/ok", async {
            let first = run(uri, "once").await?;
            let again = run(uri, "once").await?;
            ensure(
                first == again,
                format!("one request ran twice: {first}, {again}"),
            )?;
            Ok(first)
        })
        .await;
    report
        .check("channel/automation-run", async {
            let run = ran.ok_or("nothing ran")?;
            reaches(&run, "completed").await?;
            let state = peer.state(&run).await?;
            ensure(
                state["automation"] == uri
                    && state["sessions"]
                        .as_array()
                        .is_some_and(|all| all.len() == 1),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("request/runAutomation/refused", async {
            let params = json!({"channel": AUTOMATIONS, "automation": "ahp-automation:/nowhere",
                "requestId": "nothing"});
            peer.fails("runAutomation", params).await.map(drop)
        })
        .await;
    report
        .check("request/fetchAutomationRuns/ok", async {
            let params = json!({"channel": AUTOMATIONS, "automation": uri});
            peer.call::<FetchAutomationRunsResult>("fetchAutomationRuns", params)
                .await?;
            let entry = entry(uri).await?.ok_or("the automation is gone")?;
            ensure(has(&entry["runs"], |_| true), format!("no run in {entry}"))
        })
        .await;
    report
        .check("request/fetchAutomationRuns/refused", async {
            let params = json!({"channel": AUTOMATIONS, "automation": "ahp-automation:/nowhere"});
            peer.fails("fetchAutomationRuns", params).await.map(drop)
        })
        .await;
    report
        .check("action/automationRun/cancelRequested/ok", async {
            let long = "ahp-automation:/long";
            create(long, "Never ends", "runner").await?;
            let run = run(long, "long").await?;
            reaches(&run, "running").await?;
            let cancel = json!({"type": "automationRun/cancelRequested"});
            if let Err(why) = peer.act(&run, cancel).await {
                let state = peer.state(&run).await?;
                return Err(format!("{why}: {state}"));
            }
            reaches(&run, "cancelled").await
        })
        .await;
    report
        .check("action/automation/removed/ok", async {
            offered().await?;
            ensure(entry(uri).await?.is_some(), "there is nothing to remove")?;
            peer.act(
                AUTOMATIONS,
                json!({"type": "automation/removed", "resource": uri}),
            )
            .await?;
            ensure(
                entry(uri).await?.is_none(),
                "the automation is still listed",
            )
        })
        .await;
}

/// The limits the cases offer for windowed delivery: the smallest frame that
/// is allowed, so that any real state needs more than one.
fn flow() -> Value {
    json!({"receive": {"windowBytes": 2048, "maxFrameBytes": 1024}})
}

/// The size of a message as a window counts it: UTF-16, two bytes a unit.
fn size(message: &str) -> usize {
    message.encode_utf16().count() * 2
}

/// The data messages of a windowed subscription, joined from their frames.
/// Each is credited as it is read, or the host would have to stop.
struct Window<'a> {
    peer: &'a Peer,
    channel: &'a str,
    next: usize,
    consumed: usize,
}

impl Window<'_> {
    async fn message(&mut self) -> Check<Value> {
        let mut joined = String::new();
        loop {
            let message = self.peer.windowed(self.channel, self.next).await?;
            self.next += 1;
            self.consumed += size(&message.to_string());
            let credit = json!({"channel": self.channel, "consumedBytes": self.consumed});
            let client = &self.peer.client;
            client
                .notify("channel/credit", credit)
                .await
                .map_err(text)?;
            if message["method"] != "channel/frame" {
                return Ok(message);
            }
            joined.push_str(message["params"]["data"].as_str().unwrap_or_default());
            if message["params"]["final"] == true {
                return serde_json::from_str(&joined).map_err(text);
            }
        }
    }
}

/// A connection the host forwards to a server of ours, with its window.
async fn forwarded<'a>(peer: &'a Peer, uri: &'a str) -> Check<(tokio::net::TcpStream, Window<'a>)> {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(text)?;
    let port = server.local_addr().map_err(text)?.port();
    let params = json!({"channel": uri, "host": "127.0.0.1", "port": port});
    peer.call::<CreateTcpConnectionResult>("createTcpConnection", params)
        .await?;
    let (socket, _) = server.accept().await.map_err(text)?;
    let result: SubscribeResult = peer
        .call("subscribe", json!({"channel": uri, "flowControl": flow()}))
        .await?;
    ensure(
        result.flow_control.is_some(),
        "a TCP channel needs a window",
    )?;
    let window = Window {
        peer,
        channel: uri,
        next: 0,
        consumed: 0,
    };
    Ok((socket, window))
}

async fn forwarding(report: &Report, peer: &Peer, hello: &InitializeResult) {
    let uri = "ahp-tcp:/conformance";
    let connected = forwarded(peer, uri).await;
    let (mut link, why) = match connected {
        Ok(link) => (Some(link), String::new()),
        Err(why) => (None, why),
    };
    report
        .check("request/createTcpConnection/ok", async {
            ensure(link.is_some(), why.clone())?;
            ensure(
                hello.tcp_connections.is_some(),
                "the host does not say it has this",
            )
        })
        .await;
    report
        .check("request/createTcpConnection/refused", async {
            let closed = {
                let unused = std::net::TcpListener::bind("127.0.0.1:0").map_err(text)?;
                unused.local_addr().map_err(text)?.port()
            };
            let params = json!({"channel": "ahp-tcp:/refused", "host": "127.0.0.1",
                "port": closed});
            let code = ahp_codes::TCP_CONNECTION_OPEN_FAILED;
            peer.refused("createTcpConnection", params, code)
                .await
                .map(drop)
        })
        .await;
    report
        .check("channel/tcp", async {
            let (_, window) = link.as_mut().ok_or_else(|| why.clone())?;
            let first = window.message().await?;
            ensure(first["method"] == "channel/snapshot", format!("{first}"))
        })
        .await;
    report
        .check("client-notification/tcp/data", async {
            let (socket, _) = link.as_mut().ok_or_else(|| why.clone())?;
            let params = json!({"channel": uri, "data": BASE64.encode("ping")});
            peer.client.notify("tcp/data", params).await.map_err(text)?;
            let mut got = [0; 4];
            socket.read_exact(&mut got).await.map_err(text)?;
            ensure(&got == b"ping", format!("the server read {got:?}"))
        })
        .await;
    report
        .check("notification/tcp/data", async {
            let (socket, window) = link.as_mut().ok_or_else(|| why.clone())?;
            socket.write_all(b"pong").await.map_err(text)?;
            let data = window.message().await?;
            ensure(
                data["method"] == "tcp/data" && data["params"]["data"] == BASE64.encode("pong"),
                format!("{data}"),
            )
        })
        .await;
    report
        .check("client-notification/tcp/eof", async {
            let (socket, _) = link.as_mut().ok_or_else(|| why.clone())?;
            let params = json!({"channel": uri});
            peer.client.notify("tcp/eof", params).await.map_err(text)?;
            let rest = socket.read(&mut [0; 1]).await.map_err(text)?;
            ensure(rest == 0, "the server read more")
        })
        .await;
    report
        .check("notification/tcp/eof", async {
            let (socket, window) = link.as_mut().ok_or_else(|| why.clone())?;
            socket.shutdown().await.map_err(text)?;
            let end = window.message().await?;
            ensure(end["method"] == "tcp/eof", format!("{end}"))
        })
        .await;
    report
        .check("client-notification/tcp/reset", async {
            let uri = "ahp-tcp:/reset-by-client";
            let (mut socket, _) = forwarded(peer, uri).await?;
            let params = json!({"channel": uri});
            peer.client
                .notify("tcp/reset", params)
                .await
                .map_err(text)?;
            let end = within("the reset", async {
                Ok(socket.read(&mut [0; 1]).await.map_err(|error| error.kind()))
            })
            .await?;
            ensure(
                end == Err(std::io::ErrorKind::ConnectionReset),
                format!("the server saw {end:?}"),
            )
        })
        .await;
    report
        .check("notification/tcp/reset", async {
            let (socket, mut window) = forwarded(peer, "ahp-tcp:/reset-by-server").await?;
            window.message().await?;
            socket.set_zero_linger().map_err(text)?;
            drop(socket);
            let end = window.message().await?;
            ensure(end["method"] == "tcp/reset", format!("{end}"))
        })
        .await;
}

async fn telemetry(host: &Host, report: &Report, peer: &Peer, hello: &InitializeResult) -> Check {
    let offered = serde_json::to_value(&hello.telemetry).unwrap_or_default();
    let more = json!({"workingDirectories": [host.uri("own")]});
    let session = peer.session(host, "talker", more).await?;
    for (signal, method) in [
        ("logs", "otlp/exportLogs"),
        ("traces", "otlp/exportTraces"),
        ("metrics", "otlp/exportMetrics"),
    ] {
        report
            .check(&format!("notification/{method}"), async {
                let uri = offered[signal]
                    .as_str()
                    .ok_or_else(|| format!("the host offers no {signal}"))?;
                let uri = uri.split('{').next().unwrap_or(uri);
                peer.call::<Value>("subscribe", json!({"channel": uri}))
                    .await?;
                // The host tells of what sessions do, so one has to do something.
                let turn = format!("telemetry-{signal}");
                peer.say(&session.chat, &turn).await?;
                peer.ended(&session.chat, &turn).await?;
                peer.notified(method, |params| {
                    params["channel"] == uri && params["payload"].to_string().contains(&turn)
                })
                .await
                .map(drop)
            })
            .await;
    }
    report
        .check("channel/otlp", async {
            let uri = offered["logs"].as_str().ok_or("the host offers no logs")?;
            let uri = uri.split('{').next().unwrap_or(uri);
            peer.call::<SubscribeResult>("subscribe", json!({"channel": uri}))
                .await
                .map(drop)
        })
        .await;
    session.watcher.conforms().await
}

async fn windows(report: &Report, peer: &Peer) {
    let mut window = Window {
        peer,
        channel: ROOT,
        next: 0,
        consumed: 0,
    };
    let accepted = async {
        let params = json!({"channel": ROOT, "flowControl": flow()});
        let result: Value = peer.call("subscribe", params).await?;
        let limits = result["flowControl"].clone();
        ensure(!limits.is_null(), "the host declined windowed delivery")?;
        ensure(
            result["snapshot"].is_null(),
            "a windowed result has a snapshot",
        )?;
        Ok::<_, String>(limits)
    }
    .await;
    let first = match &accepted {
        Ok(_) => window.message().await,
        Err(why) => Err(why.clone()),
    };
    report
        .check("notification/channel/snapshot", async {
            let first = first.clone()?;
            ensure(
                first["method"] == "channel/snapshot"
                    && first["params"]["snapshot"]["resource"] == ROOT,
                format!("{first}"),
            )
        })
        .await;
    report
        .check("notification/channel/frame", async {
            first.clone()?;
            let frame = peer.seen(|message| {
                (message["method"] == "channel/frame").then(|| message.to_string())
            });
            let frame = frame.ok_or("a long snapshot was not cut into frames")?;
            ensure(size(&frame) <= 1024, "a frame is longer than the limit")
        })
        .await;
    report
        .check("client-notification/channel/credit", async {
            first.clone()?;
            // More than one window came in, so the host went on for the credit.
            ensure(
                window.consumed > 2048,
                "the snapshot is too short to need credit",
            )
        })
        .await;
    let change = json!({"jsonrpc": "2.0", "method": "dispatchAction", "params": {
        "channel": ROOT, "clientSeq": 7_000,
        "action": {"type": "root/configChanged", "config": {"nonsense": 1}}}})
    .to_string();
    report
        .check("client-notification/channel/frame", async {
            accepted.clone()?;
            let (head, tail) = change.split_at(change.len() / 2);
            for (data, last) in [(head, false), (tail, true)] {
                let params = json!({"channel": ROOT, "data": data, "final": last});
                peer.client
                    .notify("channel/frame", params)
                    .await
                    .map_err(text)?;
            }
            loop {
                let answer = window.message().await?;
                if answer["params"]["origin"]["clientSeq"] == 7_000 {
                    return Ok(());
                }
            }
        })
        .await;
    report
        .check("notification/channel/credit", async {
            let limits = accepted.clone()?;
            let window = limits["hostReceive"]["windowBytes"].as_u64();
            let window = usize::try_from(window.ok_or("no window")?).map_err(text)?;
            let message: Value = serde_json::from_str(&change).map_err(text)?;
            for _ in 0..=window / size(&change) {
                peer.client
                    .notify("dispatchAction", message["params"].clone())
                    .await
                    .map_err(text)?;
            }
            peer.notified("channel/credit", |params| {
                params["consumedBytes"]
                    .as_u64()
                    .is_some_and(|bytes| bytes > 0)
            })
            .await
            .map(drop)
        })
        .await;
}

/// What a session offers beside its chats, in a folder with a change.
pub(crate) async fn reviewing(
    host: &Host,
    report: &Report,
    peer: &Peer,
    watcher: &Peer,
    uri: &str,
    chat: &str,
) {
    report
        .check("channel/annotations", async {
            annotations(report, peer, uri).await
        })
        .await;
    let changeset = async {
        let state = peer.state(uri).await?;
        let offered = state["changesets"].as_array();
        let template = offered
            .into_iter()
            .flatten()
            .filter_map(|one| one["uriTemplate"].as_str())
            .find(|template| !template.contains('{'))
            .ok_or("the session offers no changeset")?;
        Ok::<_, String>(template.to_owned())
    }
    .await;
    // The changed file as the changeset lists it, once the host has looked.
    let shown = async || {
        let changeset = changeset.clone()?;
        let find = |state: &Value| {
            let files = state["files"].as_array().into_iter().flatten();
            let mut files = files.filter(|file| {
                let id = file["id"].as_str();
                id.is_some_and(|id| id.ends_with("/changed.txt"))
            });
            files.next().cloned()
        };
        let mut state = peer.state(&changeset).await?;
        if find(&state).is_none() {
            peer.wait("the changed file in the changeset", |message| {
                let params = &message["params"];
                (params["channel"] == changeset.as_str()
                    && params["action"].to_string().contains("/changed.txt"))
                .then_some(())
            })
            .await?;
            state = peer.state(&changeset).await?;
        }
        let file = find(&state).ok_or_else(|| format!("the changed file is missing: {state}"))?;
        Ok::<_, String>((state, file))
    };
    report
        .check("channel/changeset", async {
            let (_, file) = shown().await?;
            ensure(
                file["edit"]["before"].is_object() && file["edit"]["after"].is_object(),
                format!("the file has no two sides: {file}"),
            )
        })
        .await;
    report
        .check("action/changeset/filesReviewChanged/ok", async {
            let changeset = changeset.clone()?;
            let (_, file) = shown().await?;
            let review = json!({"type": "changeset/filesReviewChanged", "files": [file["id"]],
                "reviewed": true});
            watcher.state(&changeset).await?;
            peer.act(&changeset, review).await?;
            watcher
                .action(&changeset, "changeset/filesReviewChanged", |action| {
                    action["files"] == json!([file["id"]]) && action["reviewed"] == true
                })
                .await?;
            let (_, file) = shown().await?;
            ensure(file["reviewed"] == true, format!("{file}"))
        })
        .await;
    report
        .check("request/invokeChangesetOperation/ok", async {
            let changeset = changeset.clone()?;
            let (state, file) = shown().await?;
            let operation = state["operations"].as_array();
            let operation = operation
                .into_iter()
                .flatten()
                .find(|one| one["id"] == "revert")
                .ok_or("the changeset does not offer to put a file back")?;
            ensure(
                has(&operation["scopes"], |scope| scope == "resource"),
                format!("not for one file: {operation}"),
            )?;
            let target = json!({"kind": "resource", "resource": file["id"],
                "nonce": file["nonce"]});
            let params = json!({"channel": changeset, "operationId": operation["id"],
                "target": target});
            peer.call::<InvokeChangesetOperationResult>("invokeChangesetOperation", params)
                .await?;
            let left = std::fs::read_to_string(host.work.join("changed.txt")).map_err(text)?;
            ensure(left == "before\n", format!("the file has {left:?}"))
        })
        .await;
    report
        .check("request/invokeChangesetOperation/refused", async {
            let channel = changeset
                .clone()
                .unwrap_or_else(|_| "ahp-changeset:/nowhere".to_owned());
            let params = json!({"channel": channel, "operationId": "nonsense"});
            peer.fails("invokeChangesetOperation", params)
                .await
                .map(drop)
        })
        .await;
    report
        .check("channel/canvas", async {
            peer.say(chat, "show_artifact").await?;
            peer.ended(chat, "show_artifact").await?;
            let state = peer.state(chat).await?;
            let canvas = state["canvases"][0]["resource"]
                .as_str()
                .ok_or("the chat offers no canvas")?;
            let shown = peer.state(canvas).await?;
            ensure(shown["title"] == "The change", format!("{shown}"))?;
            let read = json!({"channel": ROOT, "uri": shown["uri"]});
            let read = peer
                .call::<ResourceReadResult>("resourceRead", read)
                .await?;
            let file = std::fs::read_to_string(host.work.join("changed.txt")).map_err(text)?;
            ensure(read.data == file, format!("{read:?}"))?;
            // The agent shows a new version of it.
            peer.say(chat, "show_artifact again").await?;
            peer.action(canvas, "canvas/stateChanged", |action| {
                let now = &action["canvas"]["uri"];
                now.is_string() && *now != shown["uri"]
            })
            .await?;
            peer.ended(chat, "show_artifact again").await?;
            let state = peer.state(chat).await?;
            ensure(
                state["canvases"].as_array().map(Vec::len) == Some(1),
                format!("{state}"),
            )
        })
        .await;
}

/// Reports each annotation action, and whether the channel is there at all.
async fn annotations(report: &Report, peer: &Peer, session: &str) -> Check {
    let state = peer.state(session).await?;
    let channel = state["annotations"]["resource"]
        .as_str()
        .ok_or_else(|| "the session offers no annotations".to_owned());
    let annotation = json!({"id": "a1", "origin": {"session": session},
        "resource": "file:///changed.txt", "resolved": false,
        "entries": [{"id": "e1", "text": "first"}]});
    for (kind, more, holds) in [
        (
            "set",
            json!({"annotation": annotation}),
            json!([{"id": "e1", "text": "first"}]),
        ),
        (
            "updated",
            json!({"annotationId": "a1", "resolved": true}),
            json!([{"id": "e1", "text": "first"}]),
        ),
        (
            "entrySet",
            json!({"annotationId": "a1", "entry": {"id": "e2", "text": "second"}}),
            json!([{"id": "e1", "text": "first"}, {"id": "e2", "text": "second"}]),
        ),
        (
            "entryRemoved",
            json!({"annotationId": "a1", "entryId": "e1"}),
            json!([{"id": "e2", "text": "second"}]),
        ),
        ("removed", json!({"annotationId": "a1"}), Value::Null),
    ] {
        report
            .check(&format!("action/annotations/{kind}/ok"), async {
                let channel = channel.clone()?;
                let mut action = more;
                action["type"] = json!(format!("annotations/{kind}"));
                peer.act(channel, action).await?;
                let state = peer.state(channel).await?;
                let now = &state["annotations"][0];
                ensure(
                    now["entries"] == holds
                        && (kind == "set" || holds.is_null() || now["resolved"] == true),
                    format!("{state}"),
                )
            })
            .await;
    }
    peer.state(channel?).await.map(drop)
}
