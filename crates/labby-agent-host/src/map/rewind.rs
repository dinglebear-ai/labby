//! Going back to an earlier point of a session, asked for by a client
//! (`chat/truncated`) or done by the agent (ACP `session/rewind` and
//! `session_rewound`). For an agent without `session/rewind`, the host goes on
//! in another of its sessions, that ends there ([`GoBack`]).
//!
//! The chat a client truncated is cut at once. The host keeps the turns that
//! went, and puts them back when the agent does not go back with it. A message
//! sent meanwhile waits for the answer.

use std::time::Duration;

use ahp_types::actions::StateAction;
use ahp_types::state::{ActiveTurn, ChatState};
use serde_json::{Value, json};

use super::turns::{Shown, Side, field, now_ms, text};
use super::{AcpMapper, Deferred, Live, pass_through, without_mark};
use crate::host::{Dispatcher, GoBack, MapContext, Rewind};
use crate::{ProviderEvent, ProviderRuntime, SessionId};

/// The answer to a `session/rewind` the mapper sent, which it delivers to
/// itself through the provider event channel.
pub const REWIND_RESULT_METHOD: &str = "_labby/rewind_result";

/// Time to send the agent the `session/rewind` a client asked for, delivered
/// the same way: behind what the agent said while it was started for it.
pub(super) const REWIND_DUE_METHOD: &str = "_labby/rewind_due";

/// How long an agent may take to go back. It first has to stop the work the
/// removed part of the session started.
pub(super) const REWIND_TIMEOUT: Duration = Duration::from_mins(1);

/// A `session/rewind` the agent has not answered.
#[derive(Debug)]
pub(super) struct Rewinding {
    rewind: Rewind,
    /// The request is on its way.
    sent: bool,
    /// The agent reported it done.
    done: bool,
}

fn actions(raw: Vec<Value>) -> Vec<StateAction> {
    raw.into_iter()
        .filter_map(|raw| serde_json::from_value(raw).ok())
        .collect()
}

/// The actions that open a turn again as it was. Cutting a chat's history
/// drops its open turn too.
fn reopen(turn: &ActiveTurn) -> Vec<Value> {
    let start = json!({
        "type": "chat/turnStarted",
        "turnId": turn.id,
        "startedAt": turn.started_at,
        "message": turn.message,
    });
    let parts = turn
        .response_parts
        .iter()
        .map(|part| json!({"type": "chat/responsePart", "turnId": turn.id, "part": part}));
    let usage = turn
        .usage
        .iter()
        .map(|usage| json!({"type": "chat/usage", "turnId": turn.id, "usage": usage}));
    std::iter::once(start).chain(parts).chain(usage).collect()
}

/// Put back the turns a refused rewind took, where they were.
fn put_back(state: &ChatState, rewind: &Rewind) -> Vec<StateAction> {
    let mut turns = state.turns.clone();
    let at = match &rewind.kept {
        None => 0,
        Some(kept) => match turns.iter().position(|turn| turn.id == *kept) {
            Some(at) => at + 1,
            None => return Vec::new(),
        },
    };
    turns.splice(at..at, rewind.removed.iter().cloned());
    show_instead(state, &turns)
}

/// Show `turns` in place of those the chat has. Its open turn stays.
pub(super) fn show_instead(
    state: &ChatState,
    turns: &[ahp_types::state::Turn],
) -> Vec<StateAction> {
    let mut raw = vec![
        json!({"type": "chat/truncated"}),
        json!({"type": "chat/turnsLoaded", "turns": turns}),
    ];
    raw.extend(state.active_turn.iter().flat_map(reopen));
    actions(raw)
}

impl AcpMapper {
    /// A client cut the session's chat: have the agent go back with it.
    /// `attached` says why no agent runs, if none does.
    pub(super) async fn ask_rewind<P>(
        &self,
        context: &MapContext<'_, P>,
        rewind: Rewind,
        attached: Result<(), String>,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let how = rewind.how;
        self.with(context.session, |live| {
            live.chat = Some(rewind.chat.clone());
            live.only_read = 0;
            live.rewinding = Some(Rewinding {
                rewind,
                sent: false,
                done: false,
            });
        });
        // A new session starts with the next message.
        let answer = match attached {
            Err(why) => Some(json!({"error": why})),
            Ok(()) => (how == GoBack::New).then(|| json!({})),
        };
        if let Some(answer) = answer {
            self.rewind_result(
                context.provider,
                context.dispatcher,
                context.session,
                &answer,
            )
            .await;
            return;
        }
        // An agent that had to be started may still be telling its history, and
        // can have other ids for its cursors now.
        let due = ProviderEvent::Notification {
            session_id: context.session.clone(),
            method: REWIND_DUE_METHOD.to_owned(),
            params: json!({}),
        };
        if self.events.send(due).await.is_err() {
            tracing::debug!(surface = "agent_host", "provider event sink closed");
        }
    }

    /// Send the `session/rewind` that waits, unless a replay still goes on.
    pub(super) async fn send_rewind<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let due = self.with(session, |live| {
            if live.root.history.is_some() {
                return None;
            }
            let rewinding = live.rewinding.as_mut().filter(|waits| !waits.sent)?;
            rewinding.sent = true;
            let rewind = &mut rewinding.rewind;
            if let Some(now) = live.cursors.now(&rewind.cursor_id, &rewind.anchor) {
                rewind.cursor_id = now;
            }
            Some((rewind.how, rewind.cursor_id.clone()))
        });
        let Some((how, cursor_id)) = due else {
            return;
        };
        if how != GoBack::Rewind {
            // The agent runs in a session that ends there already.
            self.rewind_result(provider, dispatcher, session, &json!({}))
                .await;
            return;
        }
        self.spawn_request(
            provider,
            session,
            "session/rewind",
            json!({"cursorId": cursor_id}),
            REWIND_RESULT_METHOD,
            json!({}),
            Some(self.rewind_timeout),
        )
        .await;
    }

    pub(super) async fn rewind_result<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        if params.get("late").is_some() {
            // Its report, if it did go back after all, came with an update.
            return;
        }
        let asked = self.with(session, |live| {
            let rewinding = live.rewinding.as_ref()?;
            Some((rewinding.rewind.clone(), rewinding.done))
        });
        let Some((rewind, done)) = asked else {
            return;
        };
        match text(params, "error").filter(|_| !done) {
            None => {
                // The update that says so comes first, but only the answer
                // confirms it.
                let mut removed = rewind.removed_ids();
                let mut spent = rewind.cursor_id.as_str();
                let mut ended = false;
                if rewind.how != GoBack::Rewind {
                    // The end of a copy is still a point to go back to.
                    spent = "";
                    self.with(session, |live| live.cursors.forget_old());
                    // What the agent did by itself until it stopped.
                    let since = self.cut(dispatcher, session, &rewind.chat, rewind.kept.as_deref());
                    ended = !since.is_empty();
                    removed.extend(since);
                }
                if !done {
                    let empty = rewind.kept.is_none();
                    self.forget_removed(dispatcher, session, spent, &removed, empty);
                }
                if ended {
                    dispatcher.consume_queued(&rewind.chat);
                }
                self.with(session, |live| {
                    live.rewinding = None;
                    live.cursors_before = None;
                });
                self.tell_went_back(provider, dispatcher, session);
            }
            Some(error) => {
                let mut open = None;
                let mut whole = false;
                dispatcher.edit_chat(&rewind.chat, |state| {
                    open = state.active_turn.as_ref().map(|turn| turn.id.clone());
                    let actions = put_back(state, &rewind);
                    whole = !actions.is_empty();
                    actions
                });
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "chat/truncated", "error": error}),
                );
                let shows = if whole {
                    "The chat shows its whole history again."
                } else {
                    "The agent still knows the messages you removed."
                };
                let why = format!(
                    "Your message was not sent, because the agent did not go back to the earlier point: {error}. {shows}"
                );
                let unsent = self.with(session, |live| {
                    live.rewinding = None;
                    // The session it was copied from goes on, with its own.
                    let before = live.cursors_before.take();
                    if let Some(before) = before.filter(|_| rewind.how == GoBack::Fork) {
                        live.root.history = None;
                        live.cursors = before;
                    }
                    let Some(waiting) = live.deferred.take() else {
                        // One a client has sent whose turn has not come here yet.
                        let mapper = live.mapper();
                        let unseen = |id: &String| {
                            mapper.is_ahead() || mapper.active_turn_id() != Some(id.as_str())
                        };
                        live.refused_turn = open.filter(unseen).map(|turn| (turn, why));
                        return None;
                    };
                    live.refused.clear();
                    let Deferred {
                        turn_id,
                        started_ms,
                        shown,
                        ..
                    } = waiting;
                    Some(live.refuse(&turn_id, started_ms, shown, &why))
                });
                self.publish(dispatcher, session, unsent.unwrap_or_default());
                self.show_cursors(dispatcher, session);
            }
        }
        dispatcher.rewind_over(&dispatcher.session_uri(session));
        self.start_deferred(provider, dispatcher, session).await;
    }

    /// The agent went back to a cursor: because a client asked, or by itself,
    /// as when someone runs its undo command.
    pub(super) fn session_rewound(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) {
        let update = field(params, "update");
        let cursor_id = text(update, "cursorId").unwrap_or_default();
        let show = || {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": without_mark(params)}),
            );
        };
        if child.is_some() {
            // Nothing cuts a subagent's chat, which only shows what it did.
            self.with(session, |live| live.cursors.remove(child, cursor_id, &[]));
            self.show_cursors(dispatcher, session);
            show();
            return;
        }
        let asked = self.with(session, |live| {
            let rewinding = live
                .rewinding
                .as_mut()
                .filter(|rewinding| rewinding.rewind.cursor_id == cursor_id)?;
            rewinding.done = true;
            Some((
                rewinding.rewind.kept.clone(),
                rewinding.rewind.removed_ids(),
            ))
        });
        let Some(chat) = self.chat_of(dispatcher, session) else {
            return;
        };
        if let Some((kept, mut removed)) = asked {
            if update.get("_meta").is_some() || params.get("_meta").is_some() {
                show();
            }
            // Also what the agent did by itself until it went back.
            let since = self.cut(dispatcher, session, &chat, kept.as_deref());
            let ended = !since.is_empty();
            removed.extend(since);
            self.forget_removed(dispatcher, session, cursor_id, &removed, kept.is_none());
            if ended {
                dispatcher.consume_queued(&chat);
            }
            return;
        }
        show();
        let place = self.with(session, |live| live.cursors.place(cursor_id));
        // What stays: all up to a turn, or nothing; and whether that is exact.
        let kept = place.and_then(|(turn, side)| match side {
            Side::Before => dispatcher
                .turn_before(&chat, &turn)
                .map(|kept| (kept, true)),
            Side::Inside | Side::After => dispatcher
                .has_turn(&chat, &turn)
                .then_some((Some(turn), side == Side::After)),
        });
        let removed = kept.as_ref().map_or_else(Vec::new, |(kept, _)| {
            self.cut(dispatcher, session, &chat, kept.as_deref())
        });
        if !kept.as_ref().is_some_and(|(_, exact)| *exact) {
            self.say_went_back(dispatcher, session);
        }
        // Nor can the host tell what is left when it cannot place the point.
        let empty = kept.is_none_or(|(kept, _)| kept.is_none());
        self.forget_removed(dispatcher, session, cursor_id, &removed, empty);
        // The turn that ended as cancelled for this did not start what is
        // queued behind it.
        if !removed.is_empty() {
            dispatcher.consume_queued(&chat);
        }
    }

    /// The chat shows more than the agent knows now: say so, in the open turn
    /// or below the last one.
    fn say_went_back(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let notice = json!({
            "sessionUpdate": "notice",
            "title": "The agent went back to an earlier point",
            "description": "It no longer knows all of the messages above.",
            "severity": "info",
        });
        let open = self.with(session, |live| {
            let mapper = live.mapper();
            mapper.active_turn_id()?;
            mapper.map(&notice, now_ms())
        });
        match open {
            Some(actions) => self.publish(dispatcher, session, actions),
            None => self.idle_notice(dispatcher, session, &notice),
        }
    }

    /// Cut what the session's chat shows below the turn `kept`, or all of it,
    /// because the agent no longer has it. Returns the turns that went.
    fn cut(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        chat: &str,
        kept: Option<&str>,
    ) -> Vec<String> {
        let known = self.with(session, |live| {
            live.mapper().active_heard().map(str::to_owned)
        });
        let mut removed = Vec::new();
        let mut emptied = None;
        dispatcher.edit_chat(chat, |state| {
            let active = state.active_turn.as_ref();
            let after = match kept {
                None => 0,
                Some(kept) => match state.turns.iter().position(|turn| turn.id == *kept) {
                    Some(at) => at + 1,
                    // The open turn, with nothing below it.
                    None => return Vec::new(),
                },
            };
            removed.extend(state.turns[after..].iter().map(|turn| turn.id.clone()));
            // A turn the agent has not heard of yet comes after all this. What
            // shows in it already does not.
            let mut stays = active
                .filter(|turn| known.as_deref() != Some(turn.id.as_str()))
                .cloned();
            if let Some(turn) = &mut stays {
                if !turn.response_parts.is_empty() || turn.usage.is_some() {
                    turn.response_parts.clear();
                    turn.usage = None;
                    emptied = Some(turn.id.clone());
                }
            } else {
                removed.extend(active.map(|turn| turn.id.clone()));
            }
            if removed.is_empty() && emptied.is_none() {
                return Vec::new();
            }
            let mut cut = json!({"type": "chat/truncated"});
            if let Some(kept) = kept {
                cut["turnId"] = json!(kept);
            }
            let mut raw = vec![cut];
            raw.extend(stays.iter().flat_map(reopen));
            actions(raw)
        });
        if let Some(turn) = emptied {
            self.with(session, |live| {
                live.mapper().start_over(&turn);
                if let Some(waits) = live.deferred.as_mut().filter(|waits| waits.turn_id == turn) {
                    waits.shown = Shown::default();
                }
                live.root.parked.clear();
                live.root.forms.clear();
            });
        }
        if let Some(gone) = known.filter(|known| removed.contains(known)) {
            self.with(session, |live| live.end_removed(&gone));
        }
        removed
    }

    /// The agent went back to a cursor, which ends that one and those in what
    /// it removed. `empty` when nothing is left.
    fn forget_removed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        cursor_id: &str,
        removed: &[String],
        empty: bool,
    ) {
        self.with(session, |live| {
            live.cursors.remove(None, cursor_id, removed);
            live.went_back = Some((removed.to_vec(), empty));
        });
        self.show_cursors(dispatcher, session);
    }

    /// Have the session's instructions sent again if they were in what went.
    pub(super) fn tell_went_back<P: ProviderRuntime>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
    ) {
        let Some((removed, empty)) = self.with(session, |live| live.went_back.take()) else {
            return;
        };
        if provider.instruct_again(session, &removed, empty) {
            dispatcher.instructions_due(&dispatcher.session_uri(session));
        }
    }
}

impl Live {
    /// The chat no longer has the open turn: nothing it asked or ran is left.
    fn end_removed(&mut self, turn_id: &str) {
        let mapper = self.root.mapper();
        if mapper.active_turn_id() == Some(turn_id) {
            drop(mapper.close_active("cancelled", now_ms(), None));
        }
        self.root.parked.clear();
        self.root.forms.clear();
    }
}
