//! Requests, actions and notifications of the root, session and chat channels.

use ahp_types::commands::{
    CompletionsResult, FetchTurnsResult, ListSessionsResult, MoveChatResult, ReconnectResult,
    ResolveSessionConfigResult, SessionConfigCompletionsResult,
};
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use serde_json::{Value, json};

use super::Report;
use super::agents::{GO, REPLY};
use super::peer::{Check, Host, Peer, ROOT, Session, ensure, message, started, text};

const NOWHERE: &str = "ahp-session:/nowhere";

fn has(list: &Value, is: impl Fn(&Value) -> bool) -> bool {
    list.as_array().is_some_and(|items| items.iter().any(is))
}

/// The handshake, and requests that make no sense.
pub(crate) async fn connections(host: &Host, report: &Report) {
    report
        .check("request/initialize/ok", async {
            let peer = Peer::open(host, "hello").await?;
            let hello = peer.hello(&["9.9.9", "1.1.0"]).await.map_err(text)?;
            ensure(
                hello.protocol_version == "1.1.0",
                format!("agreed on {}", hello.protocol_version),
            )?;
            let root = hello.snapshots.first().ok_or("no root snapshot")?;
            let state = serde_json::to_value(&root.state).map_err(text)?;
            ensure(root.resource == ROOT, "a snapshot of another channel")?;
            for agent in ["talker", "asker", "holder", "locked", "crasher", "rewinder"] {
                ensure(
                    has(&state["agents"], |listed| listed["provider"] == agent),
                    format!("{agent} is not among the agents: {state}"),
                )?;
            }
            let triggers = hello.completion_trigger_characters;
            ensure(
                triggers == Some(vec!["/".to_owned(), "@".to_owned()]),
                format!("completions are asked for at {triggers:?}"),
            )?;
            peer.conforms().await
        })
        .await;
    let old = Peer::open(host, "old").await;
    let refusal = report
        .take("request/initialize/refused", async {
            let error = old.as_ref().map_err(Clone::clone)?.hello(&["0.0.1"]).await;
            let Err(ahp::ClientError::Rpc(error)) = error else {
                return Err(format!("version 0.0.1 got {error:?}"));
            };
            ensure(
                error.code == ahp_codes::UNSUPPORTED_PROTOCOL_VERSION,
                format!("refused with {error:?}"),
            )?;
            Ok(error)
        })
        .await;
    report
        .check("request/initialize/refused-lists-versions", async {
            let error = refusal.ok_or("not refused")?;
            let listed = serde_json::to_value(error.data).map_err(text)?;
            ensure(
                has(&listed["supportedVersions"], Value::is_string),
                format!("the error lists no supported versions: {listed}"),
            )
        })
        .await;
    report
        .check("request/initialize/refused-closes", async {
            old.as_ref().map_err(Clone::clone)?.closed().await
        })
        .await;
    report
        .check("request/ping/ok", async {
            let peer = Peer::start(host, "ping").await?;
            peer.client.ping().await.map_err(text)?;
            peer.conforms().await
        })
        .await;
    report
        .check("connection/request-before-initialize", async {
            let peer = Peer::open(host, "early").await?;
            peer.fails("listSessions", json!({"channel": ROOT}))
                .await
                .map(drop)
        })
        .await;
    report
        .check("connection/unknown-method", async {
            let peer = Peer::start(host, "unknown").await?;
            let answer = peer
                .client
                .request::<_, Value>("noSuchRequest", json!({"channel": ROOT}))
                .await;
            ensure(
                matches!(&answer, Err(ahp::ClientError::Rpc(error))
                    if error.code == rpc_codes::METHOD_NOT_FOUND),
                format!("got {answer:?}"),
            )
        })
        .await;
    report
        .check("connection/invalid-params", async {
            let peer = Peer::start(host, "invalid").await?;
            let params = json!({"channel": ROOT, "text": 7});
            peer.refused("completions", params, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
}

/// A session from its creation to its end, and coming back to it.
pub(crate) async fn lifecycle(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "lifecycle").await?;
    // Not the folder of the file cases: a watch there can end with any session
    // that has it.
    let folder = host.uri("own");
    let more = json!({"workingDirectories": [folder], "progressToken": "start-up"});
    let session = peer.session(host, "talker", more).await?;
    let mine = |params: &Value| params["summary"]["resource"] == session.uri.as_str();

    report
        .check("request/createSession/ok", async {
            let state = peer.state(&session.uri).await?;
            ensure(state["provider"] == "talker", format!("{state}"))?;
            ensure(
                state["workingDirectories"] == json!([folder]),
                format!("{state}"),
            )?;
            let started = host.sent("talker", "session/new");
            ensure(
                started
                    .iter()
                    .any(|new| host.work.join("own") == *new["cwd"].as_str().unwrap_or_default()),
                format!("the agent was not started in the folder: {started:?}"),
            )
        })
        .await;
    report
        .check("request/createSession/refused", async {
            let again = json!({"channel": session.uri, "provider": "talker"});
            peer.refused("createSession", again, ahp_codes::SESSION_ALREADY_EXISTS)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/createSession/refused-provider", async {
            let params = json!({"channel": NOWHERE, "provider": "nobody"});
            peer.refused("createSession", params, ahp_codes::PROVIDER_NOT_FOUND)
                .await
                .map(drop)
        })
        .await;
    report
        .check("notification/root/sessionAdded", async {
            let added = peer.notified("root/sessionAdded", mine).await?;
            ensure(added["summary"]["provider"] == "talker", format!("{added}"))
        })
        .await;
    report
        .check("notification/root/progress", async {
            peer.seen(|message| {
                (message["method"] == "root/progress"
                    && message["params"]["progressToken"] == "start-up")
                    .then_some(())
            })
            .ok_or_else(|| "the session started without a progress notification".to_owned())
        })
        .await;
    report
        .check("request/listSessions/ok", async {
            let list = |params| peer.call::<ListSessionsResult>("listSessions", params);
            let all = list(json!({"channel": ROOT})).await?;
            let found = all.items.iter().find(|item| item.resource == session.uri);
            ensure(
                found.is_some_and(|item| item.provider == "talker"),
                "the session is not in the list",
            )?;
            let other = peer.session(host, "holder", json!({})).await?;
            // Every page, one session at a time.
            let mut paged = Vec::new();
            let mut cursor = None;
            loop {
                let mut params = json!({"channel": ROOT, "limit": 1});
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                let page = list(params).await?;
                ensure(page.items.len() <= 1, "more items than the limit")?;
                paged.extend(page.items.into_iter().map(|item| item.resource));
                cursor = page.next_cursor;
                if cursor.is_none() || paged.len() > 50 {
                    break;
                }
            }
            ensure(
                paged.contains(&session.uri) && paged.contains(&other.uri),
                format!("the pages leave out a session: {paged:?}"),
            )
        })
        .await;
    report
        .check("request/listSessions/refused", async {
            let params = json!({"channel": ROOT, "cursor": "not a cursor"});
            peer.refused("listSessions", params, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
    reconnects(host, report, &peer, &session).await;
    unsubscribes(host, report, &peer, &session).await;
    report
        .check("request/disposeChat/ok", async {
            peer.call::<()>("disposeChat", json!({"channel": session.chat}))
                .await?;
            let gone = |action: &Value| action["chat"] == session.chat.as_str();
            peer.action(&session.uri, "session/chatRemoved", gone)
                .await?;
            let state = peer.state(&session.uri).await?;
            ensure(
                state["chats"] == json!([]),
                format!("the chat is still listed: {state}"),
            )?;
            peer.fails("subscribe", json!({"channel": session.chat}))
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/disposeChat/refused", async {
            let params = json!({"channel": "ahp-chat:/nowhere"});
            peer.refused("disposeChat", params, ahp_codes::NOT_FOUND)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/disposeSession/ok", async {
            peer.call::<()>("disposeSession", json!({"channel": session.uri}))
                .await?;
            let all: ListSessionsResult =
                peer.call("listSessions", json!({"channel": ROOT})).await?;
            ensure(
                all.items.iter().all(|item| item.resource != session.uri),
                "the session is still in the list",
            )?;
            peer.fails("subscribe", json!({"channel": session.uri}))
                .await
                .map(drop)
        })
        .await;
    report
        .check("notification/root/sessionRemoved", async {
            let gone = |params: &Value| params["session"] == session.uri.as_str();
            peer.notified("root/sessionRemoved", gone).await.map(drop)
        })
        .await;
    report
        .check("request/disposeSession/refused", async {
            let params = json!({"channel": NOWHERE});
            peer.refused("disposeSession", params, ahp_codes::SESSION_NOT_FOUND)
                .await
                .map(drop)
        })
        .await;
    peer.conforms().await
}

async fn reconnects(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    // A client that leaves after `title`, and comes back when more happened.
    let away = async |id: &str, known: &str| -> Check<(Peer, ReconnectResult)> {
        let first = Peer::start(host, id).await?;
        first.state(&session.uri).await?;
        let before = format!("before {id} left");
        peer.act(&session.uri, title(&before)).await?;
        let seq = first
            .wait("the title before leaving", |message| {
                (message["params"]["action"]["title"] == before.as_str())
                    .then(|| message["params"]["serverSeq"].clone())
            })
            .await?;
        first.client.shutdown().await;
        peer.act(&session.uri, title(&format!("while {id} was away")))
            .await?;
        let back = Peer::open(host, known).await?;
        let result = back
            .call(
                "reconnect",
                json!({"channel": ROOT, "clientId": known, "lastSeenServerSeq": seq,
                    "subscriptions": [session.uri, NOWHERE]}),
            )
            .await?;
        Ok((back, result))
    };
    // Whether the client is subscribed again.
    let hears = async |back: &Peer| -> Check {
        peer.act(&session.uri, title("after the return")).await?;
        back.action(&session.uri, "session/titleChanged", |action| {
            action["title"] == "after the return"
        })
        .await
        .map(drop)
    };
    report
        .check("request/reconnect/ok", async {
            let (back, result) = away("returning", "returning").await?;
            let result = serde_json::to_value(result).map_err(text)?;
            ensure(result["type"] == "replay", format!("no replay: {result}"))?;
            let titles: Vec<&Value> = result["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|envelope| &envelope["action"])
                .filter(|action| action["type"] == "session/titleChanged")
                .map(|action| &action["title"])
                .collect();
            ensure(
                titles == ["while returning was away"],
                format!("replayed {titles:?}"),
            )?;
            ensure(result["missing"] == json!([NOWHERE]), format!("{result}"))?;
            hears(&back).await?;
            back.conforms().await
        })
        .await;
    report
        .check("request/reconnect/ok-snapshot", async {
            let (back, result) = away("forgotten", "somebody-else").await?;
            let result = serde_json::to_value(result).map_err(text)?;
            ensure(
                result["type"] == "snapshot",
                format!("no snapshot: {result}"),
            )?;
            let snapshots = result["snapshots"].as_array().ok_or("no snapshots")?;
            ensure(
                snapshots.len() == 1
                    && snapshots[0]["resource"] == session.uri.as_str()
                    && snapshots[0]["state"]["title"] == "while forgotten was away",
                format!("{result}"),
            )?;
            hears(&back).await?;
            back.conforms().await
        })
        .await;
    report
        .check("request/reconnect/refused", async {
            let back = Peer::open(host, "nameless").await?;
            let params = json!({"channel": ROOT, "lastSeenServerSeq": 0, "subscriptions": []});
            back.refused("reconnect", params, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
}

async fn unsubscribes(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    report
        .check("client-notification/unsubscribe", async {
            let leaving = Peer::start(host, "leaving").await?;
            leaving.state(&session.uri).await?;
            leaving
                .client
                .unsubscribe(session.uri.clone())
                .await
                .map_err(text)?;
            // The host has read the notification once it answers this.
            leaving.client.ping().await.map_err(text)?;
            peer.act(&session.uri, title("nobody left to hear it"))
                .await?;
            // The root channel still tells this client of the same change, and
            // does so after the session's own channel would have.
            leaving
                .notified("root/sessionSummaryChanged", |params| {
                    params["session"] == session.uri.as_str()
                        && params["changes"]["title"] == "nobody left to hear it"
                })
                .await?;
            let heard = leaving.seen(|message| {
                (message["params"]["channel"] == session.uri.as_str()).then(|| message.clone())
            });
            ensure(heard.is_none(), format!("still told of {heard:?}"))?;
            leaving.keeps_to_the_protocol()
        })
        .await;
    report
        .check("notification/root/sessionSummaryChanged", async {
            peer.act(&session.uri, title("a new summary")).await?;
            peer.notified("root/sessionSummaryChanged", |params| {
                params["session"] == session.uri.as_str()
                    && params["changes"]["title"] == "a new summary"
            })
            .await
            .map(drop)
        })
        .await;
}

fn title(title: &str) -> Value {
    json!({"type": "session/titleChanged", "title": title})
}

/// A session that answers at once: turns, settings, folders and flags.
pub(crate) async fn talking(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "talking").await?;
    let more = json!({"workingDirectories": [host.uri("own")]});
    let session = peer.session(host, "talker", more).await?;
    let Session { uri, chat, watcher } = &session;

    report
        .check("channel/session", async {
            let state = watcher.state(uri).await?;
            ensure(
                has(&state["chats"], |listed| {
                    listed["resource"] == chat.as_str()
                }),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("channel/chat", async {
            let state = watcher.state(chat).await?;
            ensure(state["resource"] == chat.as_str(), format!("{state}"))
        })
        .await;
    report
        .check("request/subscribe/ok", async {
            // Not only a snapshot: what happens next reaches the subscriber.
            peer.act(uri, title("seen by the subscriber")).await?;
            watcher
                .action(uri, "session/titleChanged", |action| {
                    action["title"] == "seen by the subscriber"
                })
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/subscribe/refused", async {
            for nowhere in [NOWHERE, "ahp-chat:/nowhere", "nonsense"] {
                let params = json!({"channel": nowhere});
                peer.refused("subscribe", params, ahp_codes::NOT_FOUND)
                    .await?;
            }
            Ok(())
        })
        .await;
    report
        .check("client-notification/dispatchAction", async {
            peer.act(uri, title("dispatched")).await?;
            let state = watcher.state(uri).await?;
            ensure(state["title"] == "dispatched", format!("{state}"))
        })
        .await;
    report
        .check("action/unknown-channel-is-ignored", async {
            for nowhere in [NOWHERE, "ahp-chat:/nowhere"] {
                let action = json!({"channel": nowhere, "clientSeq": 9_000,
                    "action": title("to nobody")});
                peer.client
                    .notify("dispatchAction", action)
                    .await
                    .map_err(text)?;
            }
            peer.client.ping().await.map_err(text)?;
            let echo = peer.seen(|message| {
                (message["params"]["origin"]["clientSeq"] == 9_000).then(|| message.clone())
            });
            ensure(echo.is_none(), format!("the host answered {echo:?}"))
        })
        .await;
    report
        .check("action/server-only-is-rejected", async {
            let done = json!({"type": "chat/turnComplete", "turnId": "x", "duration": 1});
            peer.rejected(chat, done).await?;
            peer.rejected(uri, json!({"type": "session/ready"})).await
        })
        .await;
    report
        .check("action/wrong-channel-is-rejected", async {
            peer.rejected(chat, title("not a chat's")).await
        })
        .await;
    turns(host, report, &peer, &session).await;
    models(host, report, &peer, &session).await;
    chats(host, report, &peer, &session).await;
    folders(host, report, &peer, &session).await;
    flags(report, &peer, &session).await;
    // Folder changes reopen the agent. Keep settings replies out of the
    // before-and-after snapshots that check rejected folder changes.
    settings(host, report, &peer, &session).await;
    watcher.conforms().await?;
    peer.conforms().await
}

async fn turns(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    let Session { chat, watcher, .. } = session;
    report
        .check("action/chat/turnStarted/ok", async {
            peer.say(chat, "first").await?;
            let end = watcher.ended(chat, "first").await?;
            ensure(end["type"] == "chat/turnComplete", format!("{end}"))?;
            let prompts = host.sent("talker", "session/prompt");
            ensure(
                has(&json!(prompts), |prompt| {
                    prompt["prompt"] == json!([{"type": "text", "text": "first"}])
                }),
                format!("the agent never got the message: {prompts:?}"),
            )?;
            let state = watcher.state(chat).await?;
            let turn = &state["turns"][0];
            ensure(
                turn["id"] == "first" && turn["message"]["text"] == "first",
                format!("{state}"),
            )?;
            ensure(
                has(&turn["responseParts"], |part| part["content"] == REPLY),
                format!("the reply is not in the chat: {turn}"),
            )
        })
        .await;
    report
        .check("notification/action", async {
            // The reply reached a client that did not ask, as it was written.
            let is = |action: &Value| action["turnId"] == "first";
            watcher.action(chat, "chat/turnStarted", is).await?;
            let said = watcher.seen(|message| {
                (message["params"]["channel"] == chat.as_str()
                    && message.to_string().contains(REPLY))
                .then_some(())
            });
            said.ok_or_else(|| "the reply was not sent as an action".to_owned())
        })
        .await;
    report
        .check("action/chat/turnStarted/refused", async {
            peer.rejected(chat, started("first")).await
        })
        .await;
    report
        .check("request/fetchTurns/ok", async {
            peer.say(chat, "second").await?;
            peer.ended(chat, "second").await?;
            let params = json!({"channel": chat, "view": {"turns": 1}});
            let page: Value = peer.call("subscribe", params).await?;
            let state = &page["snapshot"]["state"];
            let shown = |state: &Value| {
                ["first", "second"].map(|id| has(&state["turns"], |turn| turn["id"] == id))
            };
            let cursor = &state["turnsNextCursor"];
            ensure(
                shown(state) == [false, true] && cursor.is_string(),
                format!("not the newest turn with a cursor: {state}"),
            )?;
            let params = json!({"channel": chat, "cursor": cursor});
            peer.call::<FetchTurnsResult>("fetchTurns", params).await?;
            peer.action(chat, "chat/turnsLoaded", |action| {
                has(&action["turns"], |turn| turn["id"] == "first")
                    && action["turnsNextCursor"].is_null()
            })
            .await?;
            let state = peer.state(chat).await?;
            ensure(shown(&state) == [true, true], format!("{state}"))
        })
        .await;
    report
        .check("request/fetchTurns/refused", async {
            let params = json!({"channel": chat, "cursor": "not a cursor"});
            peer.refused("fetchTurns", params, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
    report
        .check("action/chat/pendingMessageSet/ok", async {
            // Nothing runs, so the host has to take it from the queue at once.
            peer.act(chat, queue("queued", "a queued message")).await?;
            let is = |action: &Value| action["queuedMessageId"] == "queued";
            let start = peer.action(chat, "chat/turnStarted", is).await?;
            let turn = start["turnId"].as_str().ok_or("no turn id")?;
            peer.ended(chat, turn).await?;
            let prompts = json!(host.sent("talker", "session/prompt"));
            ensure(
                has(&prompts, |prompt| {
                    prompt["prompt"][0]["text"] == "a queued message"
                }),
                format!("the agent never got it: {prompts}"),
            )?;
            let state = peer.state(chat).await?;
            ensure(
                !has(&state["queuedMessages"], |held| held["id"] == "queued"),
                format!("it is still queued: {state}"),
            )
        })
        .await;
    report
        .check("request/completions/ok", async {
            let params =
                json!({"channel": chat, "kind": "userMessage", "text": "/pl", "offset": 3});
            let result: CompletionsResult = peer.call("completions", params).await?;
            let items = serde_json::to_value(result.items).map_err(text)?;
            ensure(
                has(&items, |item| {
                    item["insertText"]
                        .as_str()
                        .is_some_and(|text| text.contains("/plan"))
                }),
                format!("the agent's command is not offered: {items}"),
            )
        })
        .await;
    report
        .check("request/completions/refused", async {
            let params = json!({"channel": "ahp-chat:/nowhere", "kind": "userMessage",
                "text": "/pl", "offset": 3});
            peer.refused("completions", params, ahp_codes::NOT_FOUND)
                .await?;
            let params =
                json!({"channel": chat, "kind": "userMessage", "text": "/pl", "offset": 4});
            peer.refused("completions", params, rpc_codes::INVALID_PARAMS)
                .await
                .map(drop)
        })
        .await;
}

fn queue(id: &str, text: &str) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": id, "message": message(text)})
}

/// Messages that name a model. The agent has to have it before the message.
async fn models(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    let Session { uri, chat, .. } = session;
    let to = |action: Value, model: &str| {
        let mut action = action;
        action["message"]["model"] = json!({"id": model});
        action
    };
    // The model the agent was last given when it got the message.
    let sent_to = |text: &str| {
        let mut model = Value::Null;
        for message in host.transcript("talker") {
            let params = &message["params"];
            if message["method"] == "session/set_config_option" && params["configId"] == "model" {
                model = params["value"].clone();
            } else if message["method"] == "session/prompt" && params["prompt"][0]["text"] == text {
                return model;
            }
        }
        Value::Null
    };
    report
        .check("action/chat/turnStarted/ok-model", async {
            peer.act(chat, to(started("to the large one"), "large"))
                .await?;
            let end = peer.ended(chat, "to the large one").await?;
            ensure(end["type"] == "chat/turnComplete", format!("{end}"))?;
            let model = sent_to("to the large one");
            ensure(model == "large", format!("it went to {model}"))?;
            let state = peer.state(uri).await?;
            let values = &state["config"]["values"];
            ensure(values["model"] == "large", format!("{values}"))?;
            let state = peer.state(chat).await?;
            ensure(
                has(&state["turns"], |turn| {
                    turn["id"] == "to the large one" && turn["message"]["model"]["id"] == "large"
                }),
                format!("the turn does not say its model: {state}"),
            )
        })
        .await;
    report
        .check("action/chat/turnStarted/refused-model", async {
            peer.rejected(chat, to(started("to nobody"), "huge")).await
        })
        .await;
    report
        .check("action/chat/pendingMessageSet/ok-model", async {
            let queued = to(queue("small", "to the small one"), "small");
            peer.act(chat, queued).await?;
            let is = |action: &Value| action["queuedMessageId"] == "small";
            let start = peer.action(chat, "chat/turnStarted", is).await?;
            let turn = start["turnId"].as_str().ok_or("no turn id")?;
            peer.ended(chat, turn).await?;
            let model = sent_to("to the small one");
            ensure(model == "small", format!("it went to {model}"))
        })
        .await;
}

/// What a message can point to: files of the session, and another chat, whose
/// messages the agent then gets.
async fn mentions(host: &Host, report: &Report, peer: &Peer, chat: &str, other: &str) {
    let with = |turn: &str, attached: Value| {
        let mut action = started(turn);
        action["message"]["attachments"] = json!([attached]);
        action
    };
    report
        .check("request/completions/ok-mention", async {
            for (text, named) in [("read @note", "notes.txt"), ("as in @second", other)] {
                let params = json!({"channel": chat, "kind": "userMessage",
                    "text": text, "offset": text.len()});
                let result: CompletionsResult = peer.call("completions", params).await?;
                let items = serde_json::to_value(result.items).map_err(self::text)?;
                ensure(
                    has(&items, |item| {
                        let attached = &item["attachment"];
                        let to = attached["uri"].as_str().or(attached["resource"].as_str());
                        to.is_some_and(|to| to.ends_with(named))
                    }),
                    format!("{named} is not offered: {items}"),
                )?;
            }
            Ok(())
        })
        .await;
    report
        .check("action/chat/turnStarted/ok-chat-attached", async {
            let attached = json!({"type": "chat", "label": "Second", "resource": other});
            peer.act(chat, with("what was said there?", attached))
                .await?;
            peer.ended(chat, "what was said there?").await?;
            let prompts = host.sent("talker", "session/prompt");
            let told = prompts.iter().map(|prompt| prompt["prompt"].to_string());
            ensure(
                told.into_iter().any(|told| {
                    told.contains("what was said there?") && told.contains("in the second chat")
                }),
                "the agent was not told what was said in the attached chat",
            )?;
            // Clients see up to where.
            let state = peer.state(chat).await?;
            let pinned = json!({"type": "chat", "label": "Second", "resource": other,
                "endTurn": "in the second chat"});
            ensure(
                has(&state["turns"], |turn| {
                    turn["message"]["attachments"] == json!([pinned])
                }),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/chat/turnStarted/refused-chat-attached", async {
            for attached in [
                json!({"type": "chat", "label": "None", "resource": "ahp-chat:/nowhere"}),
                json!({"type": "chat", "label": "Second", "resource": other, "endTurn": "none"}),
            ] {
                peer.rejected(chat, with("to nobody", attached)).await?;
            }
            Ok(())
        })
        .await;
}

async fn chats(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    let Session { uri, chat, .. } = session;
    let second = "ahp-chat:/a-second-chat";
    report
        .check("request/createChat/ok", async {
            let params = json!({"channel": uri, "chat": second, "title": "Second"});
            peer.call::<()>("createChat", params).await?;
            let state = peer.state(uri).await?;
            ensure(
                has(&state["chats"], |listed| listed["resource"] == second),
                format!("{state}"),
            )?;
            let state = peer.state(second).await?;
            ensure(state["title"] == "Second", format!("{state}"))?;
            peer.say(second, "in the second chat").await?;
            let end = peer.ended(second, "in the second chat").await?;
            ensure(end["type"] == "chat/turnComplete", format!("{end}"))
        })
        .await;
    mentions(host, report, peer, chat, second).await;
    report
        .check("request/createChat/refused", async {
            let params = json!({"channel": NOWHERE, "chat": "ahp-chat:/homeless"});
            peer.fails("createChat", params).await.map(drop)
        })
        .await;
    report
        .check("request/createChat/refused-duplicate", async {
            let params = json!({"channel": uri, "chat": chat});
            peer.refused("createChat", params, ahp_codes::ALREADY_EXISTS)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/moveChat/ok", async {
            let to_front = json!({"channel": second,
                "destination": {"kind": "session", "session": uri}});
            peer.call::<MoveChatResult>("moveChat", to_front).await?;
            let state = peer.state(uri).await?;
            ensure(
                state["chats"][0]["resource"] == second,
                format!("the chat is not first: {state}"),
            )
        })
        .await;
    let aside = "ahp-chat:/a-side-chat";
    report
        .check("request/createChat/ok-side-chat", async {
            let state = peer.state(second).await?;
            let turn = state["turns"][0]["id"].clone();
            let source = json!({"kind": "sideChat", "chat": second, "turnId": turn});
            let params = json!({"channel": uri, "chat": aside, "source": source});
            peer.call::<()>("createChat", params).await?;
            let state = peer.state(aside).await?;
            ensure(state["origin"] == source, format!("{state}"))?;
            ensure(state["turns"] == json!([]), format!("{state}"))?;
            peer.say(aside, "just asking").await?;
            peer.ended(aside, "just asking").await?;
            let prompts = host.sent("talker", "session/prompt");
            let told = prompts.iter().map(|prompt| prompt["prompt"].to_string());
            ensure(
                told.into_iter().any(|told| {
                    told.contains("just asking") && told.contains("in the second chat")
                }),
                "the agent was not told what was said in the source chat",
            )?;
            // The client sees what the person wrote.
            let state = peer.state(aside).await?;
            ensure(
                state["turns"][0]["message"]["text"] == "just asking",
                format!("{state}"),
            )
        })
        .await;
    report
        .check("request/moveChat/ok-new-session", async {
            let params = json!({"channel": aside, "destination": {"kind": "newSession"}});
            let moved: MoveChatResult = peer.call("moveChat", params).await?;
            ensure(moved.session != *uri, "it is in the same session")?;
            let state = peer.state(&moved.session).await?;
            ensure(state["defaultChat"] == aside, format!("{state}"))?;
            let left = peer.state(uri).await?;
            ensure(
                !has(&left["chats"], |listed| listed["resource"] == aside),
                format!("still listed in the session it left: {left}"),
            )?;
            peer.say(aside, "still here").await?;
            let end = peer.ended(aside, "still here").await?;
            ensure(end["type"] == "chat/turnComplete", format!("{end}"))
        })
        .await;
    report
        .check("request/moveChat/refused", async {
            let onto_itself = json!({"channel": chat,
                "destination": {"kind": "session", "session": uri, "after": chat}});
            peer.fails("moveChat", onto_itself).await.map(drop)
        })
        .await;
}

async fn settings(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    let Session { uri, chat, .. } = session;
    report
        .check("request/resolveSessionConfig/ok", async {
            let params = json!({"channel": ROOT, "provider": "talker", "config": {"mode": "code"}});
            let result: ResolveSessionConfigResult =
                peer.call("resolveSessionConfig", params).await?;
            let result = serde_json::to_value(result).map_err(text)?;
            ensure(
                result["schema"]["properties"]["mode"]["enum"] == json!(["ask", "code"])
                    && result["values"]["mode"] == "code",
                format!("{result}"),
            )
        })
        .await;
    report
        .check("request/resolveSessionConfig/ok-before-a-session", async {
            let params = json!({"channel": ROOT, "provider": "planner"});
            let mut last = Value::Null;
            // Labby asks the agent in the background once a client is there.
            for _ in 0..500 {
                let result: ResolveSessionConfigResult =
                    peer.call("resolveSessionConfig", params.clone()).await?;
                last = serde_json::to_value(result).map_err(text)?;
                if last["schema"]["properties"]["model"]["enum"] == json!(["deep", "quick"]) {
                    return ensure(
                        host.sent("planner", "session/new").is_empty(),
                        "a session was started for it".to_owned(),
                    );
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(format!("{last}"))
        })
        .await;
    report
        .check("request/resolveSessionConfig/refused", async {
            let params = json!({"channel": ROOT, "provider": "nobody"});
            peer.refused(
                "resolveSessionConfig",
                params,
                ahp_codes::PROVIDER_NOT_FOUND,
            )
            .await
            .map(drop)
        })
        .await;
    report
        .check("request/sessionConfigCompletions/ok", async {
            let params = json!({"channel": ROOT, "provider": "talker",
                "property": "model", "query": "lar"});
            let result: SessionConfigCompletionsResult =
                peer.call("sessionConfigCompletions", params).await?;
            let items = serde_json::to_value(result.items).map_err(text)?;
            ensure(
                has(&items, |item| item["value"] == "large"),
                format!("{items}"),
            )
        })
        .await;
    report
        .check("request/sessionConfigCompletions/refused", async {
            let params = json!({"channel": ROOT, "provider": "nobody", "property": "model"});
            peer.fails("sessionConfigCompletions", params)
                .await
                .map(drop)
        })
        .await;
    report
        .check("action/session/configChanged/ok", async {
            let change = json!({"type": "session/configChanged", "config": {"mode": "code"}});
            peer.act(uri, change).await?;
            host.until("the agent to get the mode", || {
                host.sent("talker", "session/set_mode")
                    .iter()
                    .any(|set| set["modeId"] == "code")
                    .then_some(())
            })
            .await?;
            let state = peer.state(uri).await?;
            ensure(
                state["config"]["values"]["mode"] == "code",
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/session/configChanged/refused", async {
            for config in [json!({"mode": "nonsense"}), json!({"nonsense": 1})] {
                peer.rejected(
                    uri,
                    json!({"type": "session/configChanged", "config": config}),
                )
                .await?;
            }
            Ok(())
        })
        .await;
    report
        .check("action/chat/configChanged/ok", async {
            let state = peer.state(uri).await?;
            let offered = state["config"]["schema"]["properties"].as_object();
            let (key, value) = offered
                .into_iter()
                .flatten()
                .filter(|(_, property)| property["chatMutable"] == true)
                .find_map(|(key, property)| Some((key, property["enum"].get(1)?)))
                .ok_or("no setting can be changed for one chat")?;
            peer.act(
                chat,
                json!({"type": "chat/configChanged", "config": {key: value}}),
            )
            .await?;
            let state = peer.state(chat).await?;
            ensure(state["config"]["values"][key] == *value, format!("{state}"))
        })
        .await;
    report
        .check("action/chat/configChanged/refused", async {
            peer.rejected(
                chat,
                json!({"type": "chat/configChanged", "config": {"nonsense": 1}}),
            )
            .await
        })
        .await;
    report
        .check("action/root/configChanged/ok", async {
            let state = peer.state(ROOT).await?;
            ensure(
                state["config"]["schema"]["properties"]["acp_v2"]["default"] == true
                    && state["config"]["values"]["acp_v2"] == true,
                "the host should advertise and offer ACP v2 by default",
            )?;
            let properties = state["config"]["schema"]["properties"].as_object();
            let key = properties
                .into_iter()
                .flatten()
                .find(|(_, property)| property["type"] == "boolean" && property["readOnly"] != true)
                .map(|(key, _)| key)
                .ok_or("the host has no root setting to change")?;
            let value = state["config"]["values"][key] != true;
            peer.act(
                ROOT,
                json!({"type": "root/configChanged", "config": {key: value}}),
            )
            .await?;
            let state = peer.state(ROOT).await?;
            ensure(state["config"]["values"][key] == value, format!("{state}"))
        })
        .await;
    report
        .check("action/root/configChanged/refused", async {
            peer.rejected(
                ROOT,
                json!({"type": "root/configChanged", "config": {"nonsense": 1}}),
            )
            .await
        })
        .await;
    report
        .check("channel/root", async {
            let state = peer.state(ROOT).await?;
            ensure(
                has(&state["agents"], |agent| agent["provider"] == "talker"),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("channel/root/lists-models", async {
            // Those of an agent with no session too, once it was asked.
            let listed = |state: &Value, name: &str| {
                let agents = state["agents"].as_array().into_iter().flatten();
                let mut agents = agents.filter(|agent| agent["provider"] == name);
                let models = agents.next().map(|agent| agent["models"].clone());
                models.unwrap_or_default()
            };
            let state = peer.state(ROOT).await?;
            ensure(
                listed(&state, "planner")
                    == json!([{"id": "deep", "provider": "planner", "name": "Deep"},
                        {"id": "quick", "provider": "planner", "name": "Quick"}]),
                format!("{state}"),
            )?;
            let models = listed(&state, "talker");
            ensure(
                has(&models, |model| model["id"] == "large"),
                format!("the last session's models are not listed: {models}"),
            )
        })
        .await;
    report
        .check("channel/root/counts-sessions", async {
            let state = peer.state(ROOT).await?;
            ensure(
                state["activeSessions"]
                    .as_i64()
                    .is_some_and(|open| open >= 1),
                format!(
                    "the open session is not counted: {}",
                    state["activeSessions"]
                ),
            )
        })
        .await;
}

async fn folders(host: &Host, report: &Report, peer: &Peer, session: &Session) {
    let Session { uri, chat, .. } = session;
    let (first, added, moved) = (host.uri("own"), host.uri("added"), host.uri("moved"));
    // Whether the agent, not only the session's state, has a folder.
    let told = |name: &str| {
        let path = host.work.join(name).display().to_string();
        host.transcript("talker").iter().any(|message| {
            message["method"].as_str() != Some("session/prompt")
                && message.to_string().contains(&format!("\"{path}\""))
        })
    };
    let change = |kind: &str, directory: &str| json!({"type": kind, "directory": directory});
    let several = async {
        let state = peer.state(ROOT).await?;
        let agents = state["agents"].as_array();
        let talker = agents
            .into_iter()
            .flatten()
            .find(|agent| agent["provider"] == "talker");
        ensure(
            talker.is_some_and(|agent| {
                agent["capabilities"]["multipleWorkingDirectories"].is_object()
            }),
            "the host does not say that the agent takes several folders",
        )
    }
    .await;
    report
        .check("action/session/workingDirectorySet/ok", async {
            several.clone()?;
            peer.act(uri, change("session/workingDirectorySet", &added))
                .await?;
            let state = peer.state(uri).await?;
            ensure(
                state["workingDirectories"] == json!([first, added]),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/session/workingDirectorySet/reaches-agent", async {
            peer.say(chat, "with another folder").await?;
            peer.ended(chat, "with another folder").await?;
            ensure(told("added"), "the agent was never told of the folder")
        })
        .await;
    report
        .check("action/chat/workingDirectorySet/ok", async {
            peer.act(chat, change("chat/workingDirectorySet", &first))
                .await?;
            let state = peer.state(chat).await?;
            ensure(
                has(&state["workingDirectories"], |listed| {
                    *listed == first.as_str()
                }),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/chat/workingDirectorySet/refused", async {
            peer.rejected(
                chat,
                change("chat/workingDirectorySet", "file:///elsewhere"),
            )
            .await
        })
        .await;
    report
        .check("action/chat/workingDirectoryRemoved/ok", async {
            // The first folder stays, since an agent has to run somewhere.
            peer.act(chat, change("chat/workingDirectorySet", &added))
                .await?;
            let state = peer.state(chat).await?;
            ensure(
                state["workingDirectories"] == json!([first, added]),
                format!("{state}"),
            )?;
            peer.act(chat, change("chat/workingDirectoryRemoved", &added))
                .await?;
            let state = peer.state(chat).await?;
            ensure(
                state["workingDirectories"] == json!([first]),
                format!("{state}"),
            )
        })
        .await;
    report
        .check("action/session/workingDirectoryReplaced/ok", async {
            several.clone()?;
            let replace = json!({"type": "session/workingDirectoryReplaced",
                "directory": added, "replacement": moved});
            peer.act(uri, replace).await?;
            let state = peer.state(uri).await?;
            ensure(
                state["workingDirectories"] == json!([first, moved]),
                format!("{state}"),
            )
        })
        .await;
    report
        .check(
            "action/session/workingDirectoryReplaced/reaches-agent",
            async {
                peer.say(chat, "with a moved folder").await?;
                peer.ended(chat, "with a moved folder").await?;
                ensure(told("moved"), "the agent was never told of the folder")
            },
        )
        .await;
    report
        .check("action/session/workingDirectoryRemoved/ok", async {
            several.clone()?;
            peer.act(uri, change("session/workingDirectoryRemoved", &moved))
                .await?;
            let state = peer.state(uri).await?;
            ensure(
                state["workingDirectories"] == json!([first]),
                format!("{state}"),
            )
        })
        .await;
}

async fn flags(report: &Report, peer: &Peer, session: &Session) {
    let Session { uri, chat, .. } = session;
    // `SessionStatus`: 32 is read and 64 is archived.
    for (channel, kind, flag, bit) in [
        (uri, "session/isReadChanged", "isRead", 32),
        (uri, "session/isArchivedChanged", "isArchived", 64),
        (chat, "chat/isReadChanged", "isRead", 32),
        (chat, "chat/isArchivedChanged", "isArchived", 64),
    ] {
        report
            .check(&format!("action/{kind}/ok"), async {
                for on in [true, false] {
                    peer.act(channel, json!({"type": kind, flag: on})).await?;
                    let state = peer.state(channel).await?;
                    let set = state["status"].as_i64().ok_or("no status")? & bit != 0;
                    ensure(set == on, format!("{flag} {on} left {}", state["status"]))?;
                }
                Ok(())
            })
            .await;
    }
    report
        .check("action/session/titleChanged/ok", async {
            peer.act(uri, title("A title")).await?;
            let state = peer.state(uri).await?;
            ensure(state["title"] == "A title", format!("{state}"))
        })
        .await;
    report
        .check("action/chat/draftChanged/ok", async {
            let draft = json!({"type": "chat/draftChanged", "draft": message("half a tho")});
            peer.act(chat, draft).await?;
            let state = peer.state(chat).await?;
            ensure(state["draft"]["text"] == "half a tho", format!("{state}"))?;
            peer.act(chat, json!({"type": "chat/draftChanged"})).await?;
            let state = peer.state(chat).await?;
            ensure(
                state["draft"].is_null(),
                format!("the draft stayed: {state}"),
            )
        })
        .await;
}

/// An agent that asks before it acts.
pub(crate) async fn asking(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "asking").await?;
    let Session { uri, chat, watcher } = &peer
        .session(
            host,
            "asker",
            json!({"workingDirectories": [host.uri("own")]}),
        )
        .await?;
    peer.say(chat, "ask").await?;
    // What the agent got as the answer to its n-th question.
    let answer = async |n: usize| -> Check<Value> {
        let id = format!("agent-{n}");
        host.until(&format!("the answer to question {n}"), || {
            let lines = host.transcript("asker");
            let answer = lines.iter().find(|message| message["id"] == id.as_str())?;
            Some(answer["result"].clone())
        })
        .await
    };
    let confirm = |call: &str, more: Value| {
        let mut action = json!({"type": "chat/toolCallConfirmed", "turnId": "ask",
            "toolCallId": call});
        for (key, value) in more.as_object().into_iter().flatten() {
            action[key] = value.clone();
        }
        action
    };
    let yes = json!({"approved": true, "confirmed": "user-action", "selectedOptionId": "yes"});
    report
        .check("action/chat/toolCallConfirmed/ok", async {
            peer.action(chat, "chat/toolCallReady", |action| {
                action["toolCallId"] == "allowed"
            })
            .await?;
            peer.act(chat, confirm("allowed", yes.clone())).await?;
            let answer = answer(0).await?;
            ensure(
                answer["outcome"] == json!({"outcome": "selected", "optionId": "yes"}),
                format!("the agent was told {answer}"),
            )
        })
        .await;
    report
        .check("action/chat/toolCallConfirmed/ok-denied", async {
            peer.action(chat, "chat/toolCallReady", |action| {
                action["toolCallId"] == "denied"
            })
            .await?;
            let no = json!({"approved": false, "reason": "denied", "selectedOptionId": "no"});
            peer.act(chat, confirm("denied", no)).await?;
            let answer = answer(1).await?;
            ensure(
                answer["outcome"] == json!({"outcome": "selected", "optionId": "no"}),
                format!("the agent was told {answer}"),
            )
        })
        .await;
    report
        .check("action/chat/toolCallConfirmed/refused", async {
            peer.rejected(chat, confirm("allowed", yes.clone())).await?;
            peer.rejected(chat, confirm("nonsense", yes)).await
        })
        .await;
    forms(report, &peer, uri, chat, answer).await;
    // This agent does not take several folders, which these are only for.
    let one = host.uri("own");
    for (kind, action) in [
        ("Set", json!({"directory": host.uri("added")})),
        ("Removed", json!({"directory": one})),
        (
            "Replaced",
            json!({"directory": one, "replacement": host.uri("moved")}),
        ),
    ] {
        let kind = format!("session/workingDirectory{kind}");
        report
            .check(&format!("action/{kind}/refused"), async {
                let mut action = action;
                action["type"] = json!(kind);
                peer.rejected(uri, action).await
            })
            .await;
    }
    watcher.conforms().await?;
    peer.conforms().await
}

async fn forms(
    report: &Report,
    peer: &Peer,
    uri: &str,
    chat: &str,
    answer: impl AsyncFn(usize) -> Check<Value>,
) {
    // The id of the request that asks for this field.
    let asks = async |field: &str| -> Check<String> {
        let is = |action: &Value| has(&action["request"]["questions"], |one| one["id"] == field);
        let asked = peer.action(chat, "chat/inputRequested", is).await?;
        let id = asked["request"]["id"].as_str().ok_or("no request id")?;
        Ok(id.to_owned())
    };
    let answered = |state: &str, value: &str| json!({"state": state, "value": {"kind": "text", "value": value}});
    let fill = |request: &str, answer: Value| {
        json!({"type": "chat/inputAnswerChanged", "requestId": request,
            "questionId": "color", "answer": answer})
    };
    let complete = |request: &str, answers: Value| {
        json!({"type": "chat/inputCompleted", "requestId": request,
            "response": "accept", "answers": answers})
    };
    report
        .check("action/chat/inputAnswerChanged/ok", async {
            let request = asks("color").await?;
            let state = peer.state(uri).await?;
            ensure(
                has(&state["inputNeeded"], |need| {
                    need.to_string().contains(&request)
                }),
                format!("the session does not say that it waits: {state}"),
            )?;
            peer.act(chat, fill(&request, answered("draft", "gre")))
                .await?;
            let state = peer.state(chat).await?;
            ensure(
                state["activeTurn"].to_string().contains("\"gre\""),
                format!("the draft answer is not kept: {state}"),
            )
        })
        .await;
    report
        .check("action/chat/inputAnswerChanged/refused", async {
            peer.rejected(chat, fill("nonsense", answered("draft", "red")))
                .await
        })
        .await;
    report
        .check("action/chat/inputAnswerChanged/refused-invalid", async {
            let request = asks("color").await?;
            let bare = [
                json!({"state": "submitted"}),
                json!({"state": "submitted", "value": {"kind": "text"}}),
            ];
            for (seq, answer) in (8_000..).zip(bare) {
                peer.rejects_malformed(chat, seq, fill(&request, answer))
                    .await?;
            }
            Ok(())
        })
        .await;
    report
        .check("action/chat/inputCompleted/ok", async {
            let request = asks("color").await?;
            let answers = json!({"color": answered("submitted", "green")});
            peer.act(chat, complete(&request, answers)).await?;
            let answer = answer(2).await?;
            ensure(
                answer == json!({"action": "accept", "content": {"color": "green"}}),
                format!("the agent was told {answer}"),
            )
        })
        .await;
    report
        .check("action/chat/inputCompleted/refused", async {
            peer.rejected(chat, complete("nonsense", json!({}))).await
        })
        .await;
    report
        .check("action/chat/inputCompleted/refused-incomplete", async {
            let request = asks("shape").await?;
            peer.rejected(chat, complete(&request, json!({}))).await
        })
        .await;
}

/// A turn that runs until it is stopped, and the messages behind it.
pub(crate) async fn holding(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "holding").await?;
    let Session { chat, watcher, .. } = &peer.session(host, "holder", json!({})).await?;
    let cancel = |turn: &str| json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 0});
    report
        .check("action/chat/turnCancelled/refused", async {
            peer.rejected(chat, cancel("nothing runs")).await
        })
        .await;
    peer.say(chat, "long").await?;
    report
        .check("action/chat/turnStarted/refused-busy", async {
            peer.rejected(chat, started("another")).await
        })
        .await;
    let waiting = async || -> Check<Vec<String>> {
        let state = peer.state(chat).await?;
        let list = state["queuedMessages"].as_array().cloned();
        let ids = list.unwrap_or_default().into_iter();
        Ok(ids
            .filter_map(|held| held["id"].as_str().map(str::to_owned))
            .collect())
    };
    let remove = |kind: &str, id: &str| json!({"type": "chat/pendingMessageRemoved", "kind": kind, "id": id});
    report
        .check("action/chat/pendingMessageSet/ok-waits", async {
            for id in ["q1", "q2", "q3"] {
                peer.act(chat, queue(id, id)).await?;
            }
            let ids = waiting().await?;
            ensure(ids == ["q1", "q2", "q3"], format!("queued {ids:?}"))
        })
        .await;
    report
        .check("action/chat/queuedMessagesReordered/ok", async {
            let order = json!({"type": "chat/queuedMessagesReordered", "order": ["q3", "q1"]});
            peer.act(chat, order).await?;
            let ids = waiting().await?;
            ensure(ids == ["q3", "q1", "q2"], format!("now {ids:?}"))
        })
        .await;
    report
        .check("action/chat/pendingMessageRemoved/refused", async {
            peer.rejected(chat, remove("queued", "nonsense")).await?;
            peer.rejected(chat, remove("steering", "q1")).await
        })
        .await;
    report
        .check("action/chat/pendingMessageRemoved/ok", async {
            peer.act(chat, remove("queued", "q1")).await?;
            let ids = waiting().await?;
            ensure(ids == ["q3", "q2"], format!("now {ids:?}"))
        })
        .await;
    report
        .check("action/chat/turnCancelled/ok", async {
            peer.act(chat, cancel("long")).await?;
            host.until("the agent to be told to stop", || {
                (!host.sent("holder", "session/cancel").is_empty()).then_some(())
            })
            .await?;
            let state = peer.state(chat).await?;
            let turn = &state["turns"][0];
            ensure(
                turn["id"] == "long" && turn["state"] == "cancelled",
                format!("{state}"),
            )
        })
        .await;
    watcher.conforms().await?;
    peer.conforms().await
}

/// An agent that stops in the middle of a turn, and one that goes back.
pub(crate) async fn recovering(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "recovering").await?;
    let Session { chat, watcher, .. } = &peer.session(host, "crasher", json!({})).await?;
    peer.say(chat, "interrupted").await?;
    let end = peer.ended(chat, "interrupted").await?;
    let resume = |turn: &str| json!({"type": "chat/turnResume", "turnId": turn});
    report
        .check("action/chat/turnResume/refused", async {
            peer.rejected(chat, resume("nonsense")).await
        })
        .await;
    report
        .check("action/chat/turnResume/ok", async {
            ensure(
                end["type"] == "chat/error" && end["part"]["resumable"] == true,
                format!("{end}"),
            )?;
            peer.act(chat, resume("interrupted")).await?;
            peer.action(chat, "chat/turnComplete", |action| {
                action["turnId"] == "interrupted"
            })
            .await?;
            let prompts = json!(host.sent("crasher", "session/prompt"));
            ensure(
                prompts.as_array().is_some_and(|sent| sent.len() == 2)
                    && prompts[1]["prompt"][0]["text"] == "interrupted",
                format!("the agent got {prompts}"),
            )?;
            let state = peer.state(chat).await?;
            ensure(
                has(&state["turns"][0]["responseParts"], |part| {
                    part["content"] == "m1"
                }),
                format!("the answer is not in the chat: {state}"),
            )
        })
        .await;
    watcher.conforms().await?;
    // One client asks for the session. Another one is there before it is ready.
    let early = Peer::start(host, "early").await?;
    let is_early = async {
        let ours = |params: &Value| params["summary"]["provider"] == "rewinder";
        let added = early.notified("root/sessionAdded", ours).await?;
        let uri = added["summary"]["resource"].as_str().ok_or("no uri")?;
        let state = early.state(uri).await?;
        std::fs::write(host.transcripts.join(GO), "").map_err(text)?;
        ensure(state["lifecycle"] == "creating", format!("{state}"))
    };
    let (session, is_early) = tokio::join!(peer.session(host, "rewinder", json!({})), is_early);
    let Session { uri, chat, watcher } = &session?;
    report
        .check(
            "channel/session/tells-an-early-client-its-settings",
            async {
                is_early?;
                let state = peer.state(uri).await?;
                ensure(
                    state["config"]["values"]["speed"] == "slow",
                    format!("the session has no settings: {state}"),
                )?;
                early.action(uri, "session/ready", |_| true).await?;
                let refreshed = early.state(uri).await?;
                ensure(
                    refreshed["config"] == state["config"]
                        && refreshed["config"]["schema"]["properties"]["speed"].is_object(),
                    "resubscribing after ready did not restore the settings".to_owned(),
                )?;
                early.keeps_to_the_protocol()?;
                early.conforms().await
            },
        )
        .await;
    for turn in ["one", "two"] {
        peer.say(chat, turn).await?;
        peer.ended(chat, turn).await?;
    }
    let cut = |turn: &str| json!({"type": "chat/truncated", "turnId": turn});
    report
        .check("action/chat/truncated/refused", async {
            peer.rejected(chat, cut("nonsense")).await
        })
        .await;
    report
        .check("action/chat/truncated/ok", async {
            peer.act(chat, cut("one")).await?;
            host.until("the agent to go back", || {
                host.sent("rewinder", "session/rewind")
                    .iter()
                    .any(|back| back["cursorId"] == "c2")
                    .then_some(())
            })
            .await?;
            let state = peer.state(chat).await?;
            let turns = state["turns"].as_array().map(Vec::len);
            ensure(
                turns == Some(1) && state["turns"][0]["id"] == "one",
                format!("{state}"),
            )
        })
        .await;
    // The next message goes to a session of the agent that has nothing before it:
    // a copy, or a new one of an agent that offers no way back.
    let folder = json!({"workingDirectories": [host.uri("anew")]});
    let plain = peer.session(host, "talker", folder).await?;
    // Other cases start sessions of the talker meanwhile, in other folders.
    let starts = |agent: &str, method: &str| {
        let anew = host.work.join("anew").display().to_string();
        let sent = host.sent(agent, method);
        let ours = sent
            .iter()
            .filter(|start| agent != "talker" || start["cwd"] == anew.as_str());
        ours.count()
    };
    peer.say(&plain.chat, "cut").await?;
    peer.ended(&plain.chat, "cut").await?;
    for (case, agent, chat, method) in [
        ("ok-copy", "rewinder", chat, "session/fork"),
        ("ok-anew", "talker", &plain.chat, "session/new"),
    ] {
        report
            .check(&format!("action/chat/truncated/{case}"), async {
                let before = starts(agent, method);
                peer.act(chat, json!({"type": "chat/truncated"})).await?;
                peer.say(chat, "after").await?;
                let end = peer.ended(chat, "after").await?;
                ensure(end["type"] == "chat/turnComplete", format!("{end}"))?;
                let started = starts(agent, method);
                ensure(
                    started == before + 1,
                    format!("{method}: {before}, then {started}"),
                )?;
                let state = peer.state(chat).await?;
                let turns = state["turns"].as_array().map(Vec::len);
                ensure(
                    turns == Some(1) && state["turns"][0]["id"] == "after",
                    format!("{state}"),
                )
            })
            .await;
    }
    plain.watcher.conforms().await?;
    watcher.conforms().await?;
    peer.conforms().await
}

/// What a client brings to a session: tools, plugins and sign-ins.
pub(crate) async fn contributing(host: &Host, report: &Report) -> Check {
    let peer = Peer::start(host, "contributing").await?;
    let servers = json!([{"name": "files", "command": "true", "args": [], "env": []}]);
    let more = json!({"workingDirectories": [host.uri("")],
        "_meta": {"acp": {"mcpServers": servers}}});
    let Session { uri, chat, watcher } = &peer.session(host, "talker", more).await?;
    let active = |client: &str| {
        json!({"type": "session/activeClientSet", "activeClient": {
            "clientId": client,
            "tools": [{"name": "conformance_tool", "description": "Belongs to the client"}],
            "customizations": [{"type": "plugin", "id": "conformance-plugin",
                "uri": "virtual://conformance/plugin", "name": "Conformance"}],
        }})
    };
    let leave = |client: &str| json!({"type": "session/activeClientRemoved", "clientId": client});
    let present = async || -> Check<bool> {
        let state = peer.state(uri).await?;
        Ok(has(&state["activeClients"], |client| {
            client["clientId"] == peer.id.as_str()
                && client["tools"][0]["name"] == "conformance_tool"
        }))
    };
    report
        .check("action/session/activeClientSet/ok", async {
            peer.act(uri, active(&peer.id)).await?;
            ensure(present().await?, "the client is not listed")
        })
        .await;
    report
        .check("action/session/activeClientSet/refused", async {
            peer.rejected(uri, active("somebody-else")).await
        })
        .await;
    client_tools(host, report, &peer, chat).await;
    customizations(report, &peer, uri).await;
    super::surfaces::reviewing(host, report, &peer, watcher, uri, chat).await;
    super::surfaces::files(host, report).await?;
    report
        .check("action/session/activeClientRemoved/refused", async {
            peer.rejected(uri, leave("somebody-else")).await
        })
        .await;
    report
        .check("action/session/activeClientRemoved/ok", async {
            ensure(present().await?, "the client was not listed before")?;
            peer.act(uri, leave(&peer.id)).await?;
            ensure(!present().await?, "the client is still listed")
        })
        .await;
    let listed = async || -> Check<bool> {
        let state = peer.state(uri).await?;
        Ok(has(&state["activeClients"], |client| {
            client["clientId"] == peer.id.as_str()
        }))
    };
    report
        .check("action/session/activeClientSet/ok-without-tools", async {
            let client = json!({"clientId": peer.id, "tools": []});
            peer.act(
                uri,
                json!({"type": "session/activeClientSet", "activeClient": client}),
            )
            .await?;
            ensure(listed().await?, "the client is not listed")
        })
        .await;
    report
        .check(
            "action/session/activeClientRemoved/ok-without-tools",
            async {
                ensure(listed().await?, "the client was not listed before")?;
                peer.act(uri, leave(&peer.id)).await?;
                ensure(!listed().await?, "the client is still listed")
            },
        )
        .await;
    signing_in(host, report, &peer).await;
    watcher.conforms().await?;
    peer.conforms().await
}

async fn client_tools(host: &Host, report: &Report, peer: &Peer, chat: &str) {
    let action = |kind: &str| {
        let mut action = json!({"type": kind, "turnId": "tools", "toolCallId": "nonsense"});
        let more = match kind {
            "chat/toolCallComplete" => {
                json!({"result": {"success": true, "pastTenseMessage": "Done"}})
            }
            "chat/toolCallResultConfirmed" => json!({"approved": true}),
            _ => json!({"content": []}),
        };
        for (key, value) in more.as_object().into_iter().flatten() {
            action[key] = value.clone();
        }
        action
    };
    let calls = lent_tool(host, peer, chat).await;
    for (kind, outcome) in [
        "chat/toolCallContentChanged",
        "chat/toolCallComplete",
        "chat/toolCallResultConfirmed",
    ]
    .into_iter()
    .zip(calls)
    {
        report
            .check(&format!("action/{kind}/ok"), async { outcome })
            .await;
        report
            .check(&format!("action/{kind}/refused"), async {
                peer.rejected(chat, action(kind)).await
            })
            .await;
    }
}

/// Have the agent call the client's tool twice, and answer as the client: the
/// outcomes of showing the first call's progress, of completing it, and of
/// confirming the second one's result.
async fn lent_tool(host: &Host, peer: &Peer, chat: &str) -> [Check; 3] {
    const FIRST: &str = "tool-conformance_tool-0";
    const SECOND: &str = "tool-conformance_tool-1";
    let running = async |id: &str| -> Check {
        peer.action(chat, "chat/toolCallReady", |action| {
            action["toolCallId"] == id && action["confirmed"] == "not-needed"
        })
        .await?;
        let call = shown_call(peer, chat, id).await?;
        let owner = json!({"kind": "client", "clientId": peer.id});
        ensure(
            call["status"] == "running"
                && call["contributor"] == owner
                && call["toolName"] == "conformance_tool",
            format!("the call shows as {call}"),
        )
    };
    let act = async |id: &str, kind: &str, more: Value| -> Check {
        let mut action = json!({"type": kind, "turnId": "tools", "toolCallId": id});
        for (key, value) in more.as_object().into_iter().flatten() {
            action[key] = value.clone();
        }
        peer.act(chat, action).await
    };
    let told = |what: &str| {
        let lines = host.transcript("talker");
        lines.iter().any(|line| line.to_string().contains(what))
    };
    let text = |text: &str| json!([{"type": "text", "text": text}]);
    let progress = async {
        // The host accepts the client before the agent hears of its tools.
        host.until("the agent to be offered the client's tool", || {
            told("conformance_tool").then_some(())
        })
        .await?;
        let words = "conformance_tool conformance_tool";
        let mut turn = started("tools");
        turn["message"]["text"] = json!(words);
        peer.act(chat, turn).await?;
        running(FIRST).await?;
        act(
            FIRST,
            "chat/toolCallContentChanged",
            json!({"content": text("halfway")}),
        )
        .await?;
        let call = shown_call(peer, chat, FIRST).await?;
        ensure(call["content"] == text("halfway"), format!("{call}"))
    }
    .await;
    if progress.is_err() {
        return [progress.clone(), progress.clone(), progress];
    }
    let complete = async {
        let result = json!({"success": true, "pastTenseMessage": "Ran it",
            "content": text("the first result")});
        act(FIRST, "chat/toolCallComplete", json!({"result": result})).await?;
        let call = shown_call(peer, chat, FIRST).await?;
        ensure(call["status"] == "completed", format!("{call}"))?;
        running(SECOND).await?;
        ensure(told("the first result"), "the agent did not get the result")
    }
    .await;
    let confirm = async {
        let result = json!({"success": true, "pastTenseMessage": "Ran it again",
            "content": text("the second result")});
        let more = json!({"result": result, "requiresResultConfirmation": true});
        act(SECOND, "chat/toolCallComplete", more).await?;
        let call = shown_call(peer, chat, SECOND).await?;
        ensure(
            call["status"] == "pending-result-confirmation",
            format!("{call}"),
        )?;
        ensure(
            !told("the second result"),
            "the agent got a result before the person allowed it",
        )?;
        act(
            SECOND,
            "chat/toolCallResultConfirmed",
            json!({"approved": true}),
        )
        .await?;
        peer.ended(chat, "tools").await?;
        ensure(
            told("the second result"),
            "the agent did not get the result",
        )
    }
    .await;
    [progress, complete, confirm]
}

/// A tool call of the chat's turn `tools` as its state has it.
async fn shown_call(peer: &Peer, chat: &str, id: &str) -> Check<Value> {
    let state = peer.state(chat).await?;
    let parts = state["activeTurn"]["responseParts"].as_array();
    let mut calls = parts.into_iter().flatten().map(|part| &part["toolCall"]);
    calls
        .find(|call| call["toolCallId"] == id)
        .cloned()
        .ok_or_else(|| format!("the chat shows no call {id}: {state}"))
}

async fn customizations(report: &Report, peer: &Peer, uri: &str) {
    report
        .check("action/session/customizationToggled/ok", async {
            let enabled = async || -> Check<Option<Value>> {
                let state = peer.state(uri).await?;
                let list = state["customizations"].as_array().cloned();
                Ok(list
                    .unwrap_or_default()
                    .into_iter()
                    .find(|one| one["id"] == "conformance-plugin")
                    .map(|one| one["enablement"].clone()))
            };
            enabled()
                .await?
                .ok_or("the session does not list the client's plugin")?;
            let off = json!([{"kind": "session", "enabled": false}]);
            let toggle = json!({"type": "session/customizationToggled",
                "id": "conformance-plugin", "enablement": off});
            peer.act(uri, toggle).await?;
            let now = enabled().await?;
            ensure(now == Some(off), format!("now {now:?}"))
        })
        .await;
    for (kind, becomes) in [
        ("session/mcpServerStopRequested", "stopped"),
        ("session/mcpServerStartRequested", "ready"),
        ("session/mcpServerBackgroundRequested", "ready"),
    ] {
        report
            .check(&format!("action/{kind}/ok"), async {
                let state = peer.state(uri).await?;
                let list = state["customizations"].as_array();
                let server = list
                    .into_iter()
                    .flatten()
                    .find(|one| one["type"] == "mcpServer")
                    .ok_or("the session does not list its MCP server")?;
                let id = server["id"].clone();
                peer.act(uri, json!({"type": kind, "id": id})).await?;
                peer.action(uri, "session/mcpServerStateChanged", |action| {
                    action["id"] == id && action["state"]["kind"] == becomes
                })
                .await
                .map(drop)
            })
            .await;
    }
}

async fn signing_in(host: &Host, report: &Report, peer: &Peer) {
    report
        .check("request/authenticate/ok", async {
            let state = peer.state(ROOT).await?;
            let agents = state["agents"].as_array();
            let resource = agents
                .into_iter()
                .flatten()
                .find_map(|agent| agent["protectedResources"][0]["resource"].as_str())
                .ok_or("no agent says what it needs a sign-in for")?;
            let params =
                json!({"channel": ROOT, "resource": resource, "token": "not-a-real-token"});
            peer.call::<ahp_types::commands::AuthenticateResult>("authenticate", params)
                .await
                .map(drop)
        })
        .await;
    report
        .check("request/authenticate/refused", async {
            let params = json!({"channel": ROOT, "resource": "https://unknown.example",
                "token": "not-a-real-token"});
            peer.fails("authenticate", params).await.map(drop)
        })
        .await;
    report
        .check("notification/auth/required", async {
            let session = peer.session(host, "locked", json!({})).await?;
            let chat = &session.chat;
            peer.say(chat, "let me in").await?;
            let end = peer.ended(chat, "let me in").await?;
            ensure(end["type"] == "chat/error", format!("{end}"))?;
            peer.seen(|message| (message["method"] == "auth/required").then_some(()))
                .ok_or_else(|| "the agent wants a sign-in and the client was not told".to_owned())
        })
        .await;
}
