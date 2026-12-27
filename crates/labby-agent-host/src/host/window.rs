//! Windowed delivery: AHP 1.1's flow control for one subscription.
//!
//! What a windowed subscription sends waits here until the client's window has
//! room and the socket takes the next message, so nothing piles up between
//! the two. [`Outbound`] is the socket's end: it takes turns between the
//! windowed subscriptions and everything else on the connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ahp_types::state::ChannelReceiveLimits;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use super::backlog::Queued;

/// The most a client can have the host send it before it answers with credit.
const MOST_CLIENT_RECEIVE: Window = Window {
    bytes: 4 << 20,
    frame: 128 << 10,
};
/// What a client can send the host before the host answers with credit.
pub(super) const HOST_RECEIVE: Window = Window {
    bytes: 1 << 20,
    frame: 128 << 10,
};
/// The smallest `maxFrameBytes` the protocol allows, and the smallest frame
/// worth its envelope.
const MIN_FRAME: u64 = 1024;
/// The most a connection's unfinished framed messages can hold together, in
/// UTF-16 bytes: as much text as the socket takes in one message.
pub(super) const MOST_JOINED: usize = 8 << 20;
/// Snapshots one subscription can have waiting. Each `subscribe` adds one.
const MOST_SNAPSHOTS: usize = 4;

/// The limits of one direction, in UTF-16 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    pub(super) bytes: u64,
    pub(super) frame: u64,
}

impl Window {
    /// The limits the host sends within, for what a client offers. `Ok(None)`
    /// when a frame could not carry a character of this channel's messages.
    pub(super) fn accept(
        channel: &str,
        offer: &ChannelReceiveLimits,
    ) -> Result<Option<Self>, &'static str> {
        let bytes = u64::try_from(offer.window_bytes).unwrap_or(0);
        let frame = u64::try_from(offer.max_frame_bytes).unwrap_or(0);
        if bytes == 0 {
            return Err("windowBytes must be above 0");
        }
        if frame < MIN_FRAME {
            return Err("maxFrameBytes must be at least 1024");
        }
        let accepted = Self {
            bytes: bytes.min(MOST_CLIENT_RECEIVE.bytes),
            frame: frame.min(MOST_CLIENT_RECEIVE.frame),
        };
        let fits = |window: Self| size(&frame_text(channel, "", true)) + WIDEST <= window.frame;
        Ok((fits(accepted) && fits(HOST_RECEIVE)).then_some(accepted))
    }

    pub(super) fn to_json(self) -> Value {
        json!({"windowBytes": self.bytes, "maxFrameBytes": self.frame})
    }
}

/// A message's size as the protocol counts it: two bytes for each UTF-16 unit.
pub(super) fn size(text: &str) -> u64 {
    text.encode_utf16().count() as u64 * 2
}

fn frame_text(channel: &str, data: &str, last: bool) -> String {
    let mut params = json!({"channel": channel, "data": data});
    if last {
        params["final"] = json!(true);
    }
    json!({"jsonrpc": "2.0", "method": "channel/frame", "params": params}).to_string()
}

/// The size of the widest character of a JSON text inside a frame.
const WIDEST: u64 = 12;

/// The first piece of `text` as a frame of at most `room` bytes, and its length.
fn cut(channel: &str, text: &str, room: u64) -> (String, usize) {
    let envelope = size(&frame_text(channel, "", true));
    let mut left = room.saturating_sub(envelope).max(WIDEST);
    let mut end = 0;
    for c in text.chars() {
        let cost = match c {
            '"' | '\\' => 4,
            c if c < ' ' => WIDEST,
            c => c.len_utf16() as u64 * 2,
        };
        if cost > left {
            break;
        }
        left -= cost;
        end += c.len_utf8();
    }
    (frame_text(channel, &text[..end], end == text.len()), end)
}

/// A message waiting for room in a window.
#[derive(Debug)]
enum Body {
    Text(String),
    /// More text for a chat, which text that comes later can join.
    Delta(Value),
}

#[derive(Debug)]
struct Message {
    body: Body,
    /// How much of the text has gone out in frames.
    framed: usize,
    snapshot: bool,
}

#[derive(Debug)]
enum Item {
    /// What follows waits for the result of this `subscribe`.
    Gate(u64),
    Message(Message),
}

/// What the host still has to send on one windowed subscription.
#[derive(Debug)]
struct Outgoing {
    window: Window,
    opened: u64,
    sent: u64,
    consumed: u64,
    queue: VecDeque<Item>,
    /// A closed resource has only its promised snapshots/in-flight frame and final notice left.
    finishing: bool,
}

/// Whether `envelope` only adds text to a part of a chat's answer.
fn adds_text(envelope: &Value) -> bool {
    let kind = envelope["action"]["type"].as_str();
    matches!(kind, Some("chat/delta" | "chat/reasoning"))
        && envelope["action"].as_object().map(serde_json::Map::len) == Some(4)
        && envelope["action"]["content"].is_string()
        && envelope.get("origin").is_none()
}

/// Add the text of `next` to `last` when both are for the same part.
fn join(last: &mut Value, next: &Value) -> bool {
    let same = ["type", "turnId", "partId"]
        .iter()
        .all(|key| last["action"][key] == next["action"][key]);
    let (true, Some(more), Value::String(text)) = (
        same,
        next["action"]["content"].as_str(),
        &mut last["action"]["content"],
    ) else {
        return false;
    };
    text.push_str(more);
    last["serverSeq"] = next["serverSeq"].clone();
    true
}

impl Outgoing {
    /// The next message or frame the window has room for, and how much text
    /// it took from the queue.
    fn next(&mut self, channel: &str) -> Option<(String, usize)> {
        while let Some(Item::Gate(id)) = self.queue.front() {
            if *id > self.opened {
                return None;
            }
            self.queue.pop_front();
        }
        let outstanding = self.sent - self.consumed;
        if outstanding >= self.window.bytes {
            return None;
        }
        let Some(Item::Message(message)) = self.queue.front_mut() else {
            return None;
        };
        if let Body::Delta(envelope) = &message.body {
            message.body = Body::Text(super::state::notification("action", envelope.clone()));
        }
        let Body::Text(text) = &mut message.body else {
            return None;
        };
        let (out, taken, done) = if message.framed == 0 && size(text) <= self.window.frame {
            let text = std::mem::take(text);
            let taken = text.len();
            (text, taken, true)
        } else {
            let room = (self.window.bytes - outstanding).max(MIN_FRAME);
            let rest = &text[message.framed..];
            let (frame, taken) = cut(channel, rest, room.min(self.window.frame));
            let done = taken == rest.len();
            message.framed += taken;
            (frame, taken, done)
        };
        if done {
            self.queue.pop_front();
        }
        self.sent += size(&out);
        Some((out, taken))
    }

    fn snapshots(&self) -> usize {
        let waits = |item: &&Item| matches!(item, Item::Message(message) if message.snapshot);
        self.queue.iter().filter(waits).count()
    }
}

/// The result of a `subscribe` is on its way to the client: what waited for
/// it can follow.
#[derive(Debug)]
pub(super) struct Opened {
    channel: String,
    id: u64,
    window: Window,
}

/// What the host puts in a connection's queue.
#[derive(Debug)]
pub(super) enum Out {
    Text(Queued),
    Opened(Opened),
}

#[derive(Debug, Default)]
struct State {
    subs: HashMap<String, Outgoing>,
    /// The subscriptions in the order of their turns.
    turns: VecDeque<String>,
    ids: u64,
    /// Text waiting behind the snapshots, in bytes, over all subscriptions.
    waiting: usize,
    unopened: Vec<Opened>,
}

/// One connection's windowed subscriptions, as the host sends on them.
#[derive(Debug, Default)]
pub(super) struct Windows {
    state: Mutex<State>,
    changed: Notify,
    /// A subscription has nothing left to send.
    drained: Notify,
}

/// What became of a message for a channel.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pushed {
    /// The channel is not windowed here; the message is still to be sent.
    Ordinary,
    Waits,
    /// The client let too much pile up.
    Overflow,
}

impl Windows {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a subscription can take another snapshot.
    pub(super) fn has_room(&self, channel: &str) -> bool {
        let state = self.lock();
        let sub = state.subs.get(channel);
        sub.is_none_or(|sub| sub.snapshots() < MOST_SNAPSHOTS)
    }

    /// Start a windowed subscription, or change the one there is, with what it
    /// sends first. Nothing goes out before [`Self::take_opened`]'s entry for it
    /// has passed the connection's queue.
    pub(super) fn open(
        &self,
        channel: &str,
        window: Window,
        snapshot: Option<String>,
        actions: Vec<String>,
    ) {
        let mut state = self.lock();
        state.ids += 1;
        let id = state.ids;
        if !state.subs.contains_key(channel) {
            state.turns.push_back(channel.to_owned());
        }
        state.waiting += actions.iter().map(String::len).sum::<usize>();
        let sub = state
            .subs
            .entry(channel.to_owned())
            .or_insert_with(|| Outgoing {
                window,
                opened: 0,
                sent: 0,
                consumed: 0,
                queue: VecDeque::new(),
                finishing: false,
            });
        sub.queue.push_back(Item::Gate(id));
        let message = |text, snapshot| {
            Item::Message(Message {
                body: Body::Text(text),
                framed: 0,
                snapshot,
            })
        };
        sub.queue
            .extend(snapshot.map(|snapshot| message(snapshot, true)));
        sub.queue
            .extend(actions.into_iter().map(|action| message(action, false)));
        state.unopened.push(Opened {
            channel: channel.to_owned(),
            id,
            window,
        });
    }

    /// What to queue right behind the result of a `subscribe` or `reconnect`.
    pub(super) fn take_opened(&self) -> Vec<Out> {
        let opened = std::mem::take(&mut self.lock().unopened);
        opened.into_iter().map(Out::Opened).collect()
    }

    fn opened(&self, opened: Opened) {
        if let Some(sub) = self.lock().subs.get_mut(&opened.channel) {
            // One for a subscription that ended is followed by a later one,
            // and until then the gate stays shut.
            sub.opened = opened.id;
            sub.window = opened.window;
        }
    }

    /// Queue a message for a windowed channel. `envelope` is the action in it,
    /// if it is one; `most` is what may wait on the whole connection, in bytes.
    pub(super) fn push(
        &self,
        channel: &str,
        text: &str,
        envelope: Option<&Value>,
        most: usize,
    ) -> Pushed {
        let mut state = self.lock();
        let State { subs, waiting, .. } = &mut *state;
        let Some(sub) = subs.get_mut(channel) else {
            return Pushed::Ordinary;
        };
        if sub.finishing {
            return Pushed::Waits;
        }
        let delta = envelope.filter(|envelope| adds_text(envelope));
        if let Some(next) = delta
            && let Some(Item::Message(Message {
                body: Body::Delta(last),
                ..
            })) = sub.queue.back_mut()
            && join(last, next)
        {
            // Without the quotes, which the text it joins has already.
            *waiting += next["action"]["content"].to_string().len() - 2;
        } else {
            *waiting += text.len();
            let body = match delta {
                Some(envelope) => Body::Delta(envelope.clone()),
                None => Body::Text(text.to_owned()),
            };
            sub.queue.push_back(Item::Message(Message {
                body,
                framed: 0,
                snapshot: false,
            }));
        }
        if *waiting > most {
            return Pushed::Overflow;
        }
        drop(state);
        self.changed.notify_one();
        Pushed::Waits
    }

    /// The client released data. Says whether it could have.
    pub(super) fn credit(&self, channel: &str, consumed: u64) -> bool {
        let mut state = self.lock();
        let Some(sub) = state.subs.get_mut(channel) else {
            return true;
        };
        let possible = consumed <= sub.sent;
        sub.consumed = sub.consumed.max(consumed.min(sub.sent));
        drop(state);
        self.changed.notify_one();
        possible
    }

    /// Wait until a subscription has nothing left to send. Returns the most
    /// its next message can be without being cut into frames.
    pub(super) async fn drained(&self, channel: &str) -> u64 {
        loop {
            // Made before the check, so a change between the two wakes it.
            let drained = self.drained.notified();
            {
                let state = self.lock();
                match state.subs.get(channel) {
                    Some(sub) if !sub.is_drained() => {}
                    Some(sub) => return sub.window.frame,
                    None => return MIN_FRAME,
                }
            }
            drained.await;
        }
    }

    /// Whether the client was sent all there was, but for a new snapshot.
    pub(super) fn is_told(&self, channel: &str) -> bool {
        let state = self.lock();
        let told = |item: &Item| !matches!(item, Item::Message(message) if !message.snapshot);
        let sub = state.subs.get(channel);
        sub.is_none_or(|sub| sub.queue.iter().all(told))
    }

    /// Drop what still waits on a subscription, and keep the subscription.
    pub(super) fn discard(&self, channel: &str) {
        let mut state = self.lock();
        let State { subs, waiting, .. } = &mut *state;
        if let Some(sub) = subs.get_mut(channel) {
            *waiting = waiting.saturating_sub(sub.waiting());
            sub.queue.retain(|item| matches!(item, Item::Gate(_)));
        }
    }

    /// Finish an ordinarily closed resource under its existing window. Promised
    /// snapshots and any message whose framing already began must stay in order;
    /// later, wholly unsent actions are no longer useful. Forget the window once
    /// the final notice has been sent. Explicit unsubscribe still drops it now.
    pub(super) fn finish(&self, channel: &str, notice: &str, most: usize) -> Pushed {
        let mut state = self.lock();
        let State { subs, waiting, .. } = &mut *state;
        let Some(sub) = subs.get_mut(channel) else {
            return Pushed::Ordinary;
        };
        if sub.finishing {
            return Pushed::Waits;
        }
        let before = sub.waiting();
        sub.queue.retain(|item| match item {
            Item::Gate(_) => true,
            Item::Message(message) => message.snapshot || message.framed != 0,
        });
        // Normal snapshots are accounted separately. A closed resource can
        // no longer be read again, so count its entire retained queue against
        // the existing connection limit until the final notice is sent.
        sub.finishing = true;
        *waiting = waiting.saturating_sub(before) + sub.waiting() + notice.len();
        sub.queue.push_back(Item::Message(Message {
            body: Body::Text(notice.to_owned()),
            framed: 0,
            snapshot: false,
        }));
        if *waiting > most {
            return Pushed::Overflow;
        }
        drop(state);
        self.changed.notify_one();
        Pushed::Waits
    }

    /// An explicit unsubscribe can still cancel a final notice waiting for credit.
    pub(super) fn cancel_finish(&self, channel: &str) {
        let mut state = self.lock();
        if state.subs.get(channel).is_some_and(|sub| sub.finishing) {
            state.close(channel);
        }
    }

    /// End a windowed subscription.
    pub(super) fn close(&self, channel: &str) {
        self.lock().close(channel);
    }

    /// Whether something still waits on a subscription.
    pub(super) fn waits(&self, channel: &str) -> bool {
        let state = self.lock();
        let sub = state.subs.get(channel);
        let waits = |item: &Item| matches!(item, Item::Message(_));
        sub.is_some_and(|sub| sub.queue.iter().any(waits))
    }

    /// The text waiting behind the snapshots, in bytes.
    pub(super) fn waiting(&self) -> usize {
        self.lock().waiting
    }

    /// Drop everything, for a connection that is over.
    pub(super) fn clear(&self) {
        *self.lock() = State::default();
    }

    /// The next message or frame of the subscription whose turn it is.
    fn next(&self) -> Option<String> {
        let mut state = self.lock();
        for _ in 0..state.turns.len() {
            state.turns.rotate_left(1);
            let State {
                subs,
                turns,
                waiting,
                ..
            } = &mut *state;
            let channel = turns.back()?;
            let Some(sub) = subs.get_mut(channel) else {
                continue;
            };
            let snapshots = sub.snapshots_first();
            if let Some((text, taken)) = sub.next(channel) {
                if !snapshots || sub.finishing {
                    *waiting = waiting.saturating_sub(taken);
                }
                if sub.is_drained() {
                    self.drained.notify_waiters();
                    if sub.finishing {
                        let channel = channel.clone();
                        state.close(&channel);
                    }
                }
                return Some(text);
            }
        }
        None
    }
}

impl Outgoing {
    fn is_drained(&self) -> bool {
        !self
            .queue
            .iter()
            .any(|item| matches!(item, Item::Message(_)))
    }

    /// Whether the next message is a snapshot.
    fn snapshots_first(&self) -> bool {
        let next = self.queue.iter().find_map(|item| match item {
            Item::Message(message) => Some(message.snapshot),
            Item::Gate(_) => None,
        });
        next == Some(true)
    }

    /// The text that waits behind the snapshots.
    fn waiting(&self) -> usize {
        self.queue
            .iter()
            .map(|item| match item {
                Item::Message(message) if !message.snapshot || self.finishing => {
                    match &message.body {
                        Body::Text(text) => text.len() - message.framed,
                        Body::Delta(envelope) => {
                            super::state::notification("action", envelope.clone()).len()
                        }
                    }
                }
                _ => 0,
            })
            .sum()
    }
}

impl State {
    fn close(&mut self, channel: &str) -> Option<Outgoing> {
        let sub = self.subs.remove(channel)?;
        self.turns.retain(|turn| turn != channel);
        self.unopened.retain(|opened| opened.channel != channel);
        self.waiting = self.waiting.saturating_sub(sub.waiting());
        Some(sub)
    }
}

/// The messages for one client, in the order to write them.
#[derive(Debug)]
pub struct Outbound(Source);

#[derive(Debug)]
enum Source {
    /// This host's own messages.
    Host {
        queue: mpsc::Receiver<Out>,
        windows: Arc<Windows>,
    },
    /// Another host's, which come in the order to write them.
    Relayed(mpsc::Receiver<String>),
}

impl From<mpsc::Receiver<String>> for Outbound {
    fn from(relayed: mpsc::Receiver<String>) -> Self {
        Self(Source::Relayed(relayed))
    }
}

impl Outbound {
    pub(super) const fn new(queue: mpsc::Receiver<Out>, windows: Arc<Windows>) -> Self {
        Self(Source::Host { queue, windows })
    }

    /// The messages in the ordinary queue.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        match &self.0 {
            Source::Host { queue, .. } => queue.len(),
            Source::Relayed(relayed) => relayed.len(),
        }
    }

    /// The next message for the client; `None` when the connection is over.
    /// Loses nothing when dropped before it is done.
    ///
    /// What waits in a window never overtakes the queue: a client that
    /// reconnects names the last action it saw on any channel, and the host
    /// takes it that every earlier one without a window arrived.
    pub async fn recv(&mut self) -> Option<String> {
        let (queue, windows) = match &mut self.0 {
            Source::Host { queue, windows } => (queue, windows),
            Source::Relayed(relayed) => return relayed.recv().await,
        };
        loop {
            let out = match queue.try_recv() {
                Ok(out) => Some(out),
                Err(mpsc::error::TryRecvError::Disconnected) => return None,
                Err(mpsc::error::TryRecvError::Empty) => {
                    if let Some(text) = windows.next() {
                        return Some(text);
                    }
                    tokio::select! {
                        out = queue.recv() => Some(out?),
                        () = windows.changed.notified() => None,
                    }
                }
            };
            match out {
                Some(Out::Text(text)) => return Some(text.take()),
                Some(Out::Opened(opened)) => windows.opened(opened),
                None => {}
            }
        }
    }
}

/// A data message a client sent on a windowed subscription.
#[derive(Debug, PartialEq)]
pub(super) enum Received {
    Whole,
    /// A frame of a message that goes on.
    Part,
    /// The last frame, with the whole message.
    Joined(Value),
}

/// What a client sends on one windowed subscription.
#[derive(Debug, Default)]
pub(super) struct Incoming {
    received: u64,
    released: u64,
    credited: u64,
    joined: Option<String>,
    /// The subscription has no window any more. Frames the client began before
    /// it knew are still joined.
    ended: bool,
}

impl Incoming {
    /// The subscription goes on without a window.
    pub(super) const fn end(&mut self) {
        self.ended = true;
    }

    /// The subscription has a window again, or still.
    pub(super) fn go_on(&mut self) {
        if self.ended {
            *self = Self {
                joined: self.joined.take(),
                ..Self::default()
            };
        }
    }

    /// Whether a message is outside any window.
    pub(super) fn ignores(&self, method: &str) -> bool {
        self.ended && method != "channel/frame"
    }

    /// The text of the unfinished framed message, in UTF-16 bytes at most.
    pub(super) fn held(&self) -> usize {
        self.joined.as_ref().map_or(0, |text| text.len() * 2)
    }

    /// Count a data message, and join it when it is a frame. `room` is what
    /// the connection can still hold of unfinished messages. An error is a rule
    /// of the protocol that the client broke.
    pub(super) fn receive(
        &mut self,
        method: &str,
        params: &Value,
        bytes: u64,
        room: usize,
    ) -> Result<Received, &'static str> {
        if bytes > HOST_RECEIVE.frame {
            return Err("a message is larger than maxFrameBytes");
        }
        if self.received - self.credited >= HOST_RECEIVE.bytes {
            return Err("a message came while the window was full");
        }
        self.received += bytes;
        if method != "channel/frame" {
            return match self.joined {
                Some(_) => Err("a message came between the frames of another"),
                None => Ok(Received::Whole),
            };
        }
        let data = params["data"].as_str().unwrap_or_default();
        if data.is_empty() {
            return Err("a frame has no data");
        }
        if data.len() * 2 > room {
            return Err("the framed messages are too large");
        }
        let joined = self.joined.get_or_insert_default();
        joined.push_str(data);
        if params["final"] != true {
            return Ok(Received::Part);
        }
        let text = self.joined.take().unwrap_or_default();
        let message: Value =
            serde_json::from_str(&text).map_err(|_| "a framed message is not JSON")?;
        let inner = message["method"].as_str().unwrap_or_default();
        if message.get("id").is_some()
            || inner.is_empty()
            || inner == "channel/frame"
            || !ahp_types::notifications::counts_against_window(inner)
        {
            return Err("a framed message is not a data message");
        }
        if message["params"]["channel"] != params["channel"] {
            return Err("a framed message is for another channel");
        }
        Ok(Received::Joined(message))
    }

    #[cfg(test)]
    pub(super) const fn released(&self) -> u64 {
        self.released
    }

    /// The host is done with this much. Returns the total to tell the client,
    /// once that is a good part of the window.
    pub(super) fn release(&mut self, bytes: u64) -> Option<u64> {
        self.released += bytes;
        if self.released - self.credited < HOST_RECEIVE.bytes / 4 {
            return None;
        }
        self.credited = self.released;
        (!self.ended).then_some(self.released)
    }
}

#[cfg(test)]
mod tests;
