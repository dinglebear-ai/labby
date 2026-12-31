//! Subscriptions with windowed delivery: what a client offers, what it sends
//! on one, and how one goes on after a reconnect.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ahp_types::commands::{ChannelDeliveryResumeOptions, SubscribeParams};
use ahp_types::errors::{ahp_error_codes as ahp_codes, json_rpc_error_codes as rpc_codes};
use serde_json::{Value, json};

use super::{ConnId, Core, RpcError, SubInfo, notification, rpc_error};
use crate::host::dispatchable::{Kind, kind_of, session_id_of};
use crate::host::window::{HOST_RECEIVE, Incoming, MOST_JOINED, Pushed, Received, Window, size};

/// What each windowed subscription of a `reconnect` goes on with, `None` for
/// one that windowed delivery cannot carry.
type Offers = BTreeMap<String, Option<Offer>>;

#[derive(Debug, Clone, Copy)]
pub(super) struct Offer {
    window: Window,
    /// The last serverSeq the client applied on the channel.
    applied: Option<u64>,
}

/// Check the `windows` of a `reconnect` before anything changes.
pub(super) fn resume_offers(
    windows: &ChannelDeliveryResumeOptions,
    subscriptions: &[String],
) -> Result<Offers, RpcError> {
    let invalid = |why: String| rpc_error(rpc_codes::INVALID_PARAMS, why);
    let mut offers = Offers::new();
    for item in &windows.items {
        let channel = &item.channel;
        if !subscriptions.contains(channel) {
            return Err(invalid(format!(
                "{channel} is in windows but not in subscriptions; add it there"
            )));
        }
        let window = Window::accept(channel, &item.flow_control.receive)
            .map_err(|why| invalid(why.to_owned()))?;
        let applied = item
            .last_applied_server_seq
            .and_then(|seq| u64::try_from(seq).ok());
        let offer = window.map(|window| Offer { window, applied });
        if offers.insert(channel.clone(), offer).is_some() {
            return Err(invalid(format!(
                "{channel} is in windows twice; name it once"
            )));
        }
    }
    Ok(offers)
}

pub(super) fn flow_control(window: Window) -> Value {
    json!({"clientReceive": window.to_json(), "hostReceive": HOST_RECEIVE.to_json()})
}

pub(super) fn snapshot_message(channel: &str, snapshot: &Value) -> String {
    let params = json!({"channel": channel, "snapshot": snapshot});
    notification("channel/snapshot", params)
}

/// A client's action that waits: one on its automations or on a run for the
/// store, and a message for the history of a chat it attaches.
pub(in crate::host) struct LaterAction {
    pub(in crate::host) channel: String,
    pub(in crate::host) client_seq: i64,
    pub(in crate::host) action: Value,
}

impl Core {
    /// A `subscribe` request, with windowed delivery when the client offers it.
    pub(in crate::host) fn subscribe_as(
        &mut self,
        conn: ConnId,
        params: &SubscribeParams,
        turns: Option<usize>,
    ) -> Result<Value, RpcError> {
        if let Some(answer) = self.subscribe_tcp(conn, params) {
            return answer;
        }
        let channel = params.channel.as_str();
        if self.visible_inc(conn, channel).is_none() {
            let mut why = format!("channel not found: {channel}");
            if let Some(more) = super::telemetry::why_not(channel) {
                why.push_str("; ");
                why.push_str(more);
            }
            return Err(rpc_error(ahp_codes::NOT_FOUND, why));
        }
        let window = params
            .flow_control
            .as_ref()
            .map(|offer| Window::accept(channel, &offer.receive))
            .transpose()
            .map_err(|why| rpc_error(rpc_codes::INVALID_PARAMS, why))?
            .flatten();
        let entry = self.conns.get(&conn);
        let full = entry.and_then(|entry| match window {
            Some(_) if !entry.windows.has_room(channel) => {
                Some("the snapshots of earlier subscribe requests still wait for credit; send channel/credit for them first")
            }
            // It would have to pass the window, or be lost.
            None if entry.windows.waits(channel) => {
                Some("data on the channel still waits for credit; send channel/credit for it before ending the window")
            }
            _ => None,
        });
        if let Some(why) = full {
            return Err(rpc_error(rpc_codes::INVALID_REQUEST, why));
        }
        let snapshot = self
            .subscribe(conn, channel, turns)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let entry = self
            .conns
            .get_mut(&conn)
            .ok_or_else(|| rpc_error(rpc_codes::INTERNAL_ERROR, "connection closed"))?;
        let Some(window) = window else {
            entry.windows.close(channel);
            if let Some(incoming) = entry.incoming.get_mut(channel) {
                incoming.end();
            }
            return Ok(json!({"snapshot": snapshot}));
        };
        let first = snapshot_message(channel, &snapshot);
        entry.windows.open(channel, window, Some(first), Vec::new());
        let incoming = entry.incoming.entry(channel.to_owned()).or_default();
        incoming.go_on();
        self.had_window(conn, channel);
        Ok(json!({"flowControl": flow_control(window)}))
    }

    /// Remember that a client's subscription had a window. Other channels'
    /// actions can have overtaken what waited there.
    fn had_window(&mut self, conn: ConnId, uri: &str) {
        if let Some(key) = self.client_key(conn)
            && let Some(record) = self.clients.get_mut(&key)
            && let Some(info) = record.subs.get_mut(uri)
        {
            info.windowed = true;
        }
    }

    /// Go on with a windowed subscription on a client's new connection.
    /// `None` when the client can no longer see the channel.
    pub(super) fn resume_window(
        &mut self,
        conn: ConnId,
        uri: &str,
        offer: Offer,
        old: Option<&SubInfo>,
    ) -> Option<Value> {
        let inc = self.visible_inc(conn, uri)?;
        let owner = self.owner_of(conn)?;
        // The client has the channel's state once it applied the snapshot the
        // subscription began with, which is the floor. Zero can also be what a
        // client says that applied nothing.
        let applied = offer.applied.filter(|applied| {
            *applied > 0
                && *applied <= self.seq
                && self.ring.covers(*applied)
                && !self.missed_terminals(&owner, uri, *applied)
                && !self.missed_changeset(uri, *applied)
                && !self.missed_root(&owner, uri, *applied)
                // Pages are not kept for replay.
                && old.is_some_and(|old| {
                    old.inc == inc && *applied >= old.floor && old.turns.is_none()
                })
        });
        let missed = applied.map(|applied| {
            let key = super::automations::ring_key(&owner, uri);
            self.ring.since(&HashMap::from([(key, applied)]))
        });
        // A replay that nearly fills what may wait would end the connection
        // with the next action.
        let waiting = self.conns.get(&conn)?.windows.waiting();
        let room = (self.limits.replay_bytes / 2).saturating_sub(waiting);
        let missed = missed.filter(|missed| missed.iter().map(String::len).sum::<usize>() <= room);
        let (recovery, first, actions) = if kind_of(uri) == Some(Kind::Telemetry) {
            // It has no state, and what was missed is not sent again.
            self.subscribe(conn, uri, None)?;
            ("live", None, Vec::new())
        } else if let (Some(missed), Some(old)) = (missed, old) {
            self.add_subscriber(conn, uri);
            self.read_unread(uri);
            if let Some(key) = self.client_key(conn)
                && let Some(record) = self.clients.get_mut(&key)
            {
                record.subs.insert(uri.to_owned(), *old);
            }
            let actions = missed
                .iter()
                .filter_map(|envelope| serde_json::from_str(envelope).ok())
                .map(|envelope| notification("action", envelope))
                .collect();
            ("replay", None, actions)
        } else {
            let snapshot = self.subscribe(conn, uri, old.and_then(|old| old.turns))?;
            let first = snapshot_message(uri, &snapshot);
            ("snapshot", Some(first), Vec::new())
        };
        let entry = self.conns.get_mut(&conn)?;
        entry.windows.open(uri, offer.window, first, actions);
        entry.incoming.insert(uri.to_owned(), Incoming::default());
        self.had_window(conn, uri);
        Some(json!({
            "channel": uri,
            "flowControl": flow_control(offer.window),
            "recovery": recovery,
        }))
    }

    /// The result of a `subscribe` or `reconnect` is queued: let what follows
    /// it go out.
    pub(in crate::host) fn open_windows(&mut self, conn: ConnId) {
        let Some(entry) = self.conns.get(&conn) else {
            return;
        };
        for out in entry.windows.take_opened() {
            self.queue(conn, out);
        }
    }

    /// Send a data message for a channel, through its window if it has one.
    /// `envelope` is the action in it, if other text may join it.
    pub(super) fn send_on(
        &mut self,
        conn: ConnId,
        channel: &str,
        message: impl Into<Arc<String>>,
        envelope: Option<&Value>,
    ) {
        let Some(entry) = self.conns.get(&conn) else {
            return;
        };
        let message = message.into();
        let most = self.limits.replay_bytes;
        // Telemetry that nobody takes is dropped sooner than it ends a
        // connection with chats on it.
        if entry.windows.waits(channel)
            && entry.windows.waiting() + message.len() > most / 2
            && kind_of(channel) == Some(Kind::Telemetry)
        {
            return;
        }
        match entry.windows.push(channel, &message, envelope, most) {
            Pushed::Ordinary => self.tell(conn, message),
            Pushed::Waits => {}
            Pushed::Overflow => self.fell_behind(conn),
        }
    }

    /// A notification from a client. `text` is the message as it came. Returns
    /// an action for the automations, which are not changed under this lock.
    pub(in crate::host) fn notified(
        &mut self,
        conn: ConnId,
        method: &str,
        params: &Value,
        text: &str,
    ) -> Option<LaterAction> {
        let channel = params["channel"].as_str().unwrap_or_default();
        match method {
            "unsubscribe" => {
                self.unsubscribe(conn, channel);
                return None;
            }
            "channel/credit" => {
                self.credited(conn, channel, params);
                return None;
            }
            "tcp/reset" => {
                self.end_tcp(conn, channel);
                return None;
            }
            _ => {}
        }
        let entry = self.conns.get_mut(&conn)?;
        let held: usize = entry.incoming.values().map(Incoming::held).sum();
        let bytes = size(text);
        let tcp = entry.tunnels.contains_key(channel);
        let Some(incoming) = entry.incoming.get_mut(channel) else {
            return if tcp {
                self.tcp_sent(conn, channel, bytes, Some((method, params)));
                None
            } else {
                self.data(conn, method, params)
            };
        };
        if incoming.ignores(method) {
            return self.data(conn, method, params);
        }
        let later = match incoming.receive(method, params, bytes, MOST_JOINED.saturating_sub(held))
        {
            Ok(Received::Whole) if tcp => {
                self.tcp_sent(conn, channel, bytes, Some((method, params)));
                return None;
            }
            Ok(Received::Part) if tcp => {
                self.tcp_sent(conn, channel, bytes, None);
                return None;
            }
            Ok(Received::Joined(message)) if tcp => {
                let method = message["method"].as_str().unwrap_or_default();
                self.tcp_sent(conn, channel, bytes, Some((method, &message["params"])));
                return None;
            }
            Ok(Received::Whole) => self.data(conn, method, params),
            Ok(Received::Part) => None,
            Ok(Received::Joined(message)) => {
                let method = message["method"].as_str().unwrap_or_default();
                self.data(conn, method, &message["params"])
            }
            Err(reason) => {
                let session = self.session_id_for_log(channel);
                tracing::warn!(
                    surface = "agent_host",
                    action = "connection.window",
                    session,
                    reason,
                    "dropping an AHP client that broke the rules of windowed delivery"
                );
                self.drop_client(conn, "broke the rules of windowed delivery");
                return None;
            }
        };
        self.release(conn, channel, bytes);
        later
    }

    /// The host is done with this much of what a client sent on a channel.
    pub(super) fn release(&mut self, conn: ConnId, channel: &str, bytes: u64) {
        let total = self
            .conns
            .get_mut(&conn)
            .and_then(|entry| entry.incoming.get_mut(channel))
            .and_then(|incoming| incoming.release(bytes));
        if let Some(total) = total {
            let params = json!({"channel": channel, "consumedBytes": total});
            self.send(conn, notification("channel/credit", params));
        }
    }

    /// The session a channel belongs to, if it is one that clients know of.
    fn session_id_for_log(&self, channel: &str) -> Option<String> {
        let session = self.shown_in(&self.session_of(channel)?);
        session_id_of(&session).map(str::to_owned)
    }

    fn credited(&self, conn: ConnId, channel: &str, params: &Value) {
        let Some(consumed) = params["consumedBytes"].as_u64() else {
            return;
        };
        if let Some(entry) = self.conns.get(&conn)
            && !entry.windows.credit(channel, consumed)
        {
            let session = self.session_id_for_log(channel);
            tracing::warn!(
                surface = "agent_host",
                action = "connection.window",
                session,
                "an AHP client released more than it was sent"
            );
        }
    }

    /// A data message from a client, whole. Returns an action for the automations.
    pub(super) fn data(
        &mut self,
        conn: ConnId,
        method: &str,
        params: &Value,
    ) -> Option<LaterAction> {
        if method != "dispatchAction" {
            return None;
        }
        let channel = params["channel"].as_str().unwrap_or_default();
        let client_seq = params["clientSeq"].as_i64().unwrap_or_default();
        let waits = match kind_of(channel) {
            Some(Kind::Automations | Kind::AutomationRun) => true,
            Some(Kind::Chat) => self.read_for(conn, &params["action"]),
            _ => false,
        };
        if waits {
            return Some(LaterAction {
                channel: channel.to_owned(),
                client_seq,
                action: params["action"].clone(),
            });
        }
        self.dispatch_client(conn, channel, client_seq, &params["action"]);
        None
    }

    /// The text that waits on all windows, in bytes.
    #[cfg(test)]
    pub(in crate::host) fn waiting_on_windows(&self) -> usize {
        let waiting = |entry: &super::ConnEntry| entry.windows.waiting();
        self.conns.values().map(waiting).sum()
    }
}
