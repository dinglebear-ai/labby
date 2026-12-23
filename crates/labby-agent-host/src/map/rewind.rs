//! Going back to an earlier point of a session, asked for by a client
//! (`chat/truncated`) or done by the agent (ACP v2 `session/rewind` and
//! `session_rewound`).
//!
//! The chat a client truncated is cut at once. The host keeps the turns that
//! went, and puts them back when the agent does not go back with it. A message
//! sent meanwhile waits for the answer.

use std::time::Duration;

use ahp_types::actions::StateAction;
use ahp_types::state::{ActiveTurn, ChatState};
use serde_json::{Value, json};

use super::turns::{field, now_ms, text};
use super::{AcpMapper, Live, pass_through, without_mark};
use crate::host::{Dispatcher, MapContext, Rewind};
use crate::{ProviderRuntime, SessionId};

/// The answer to a `session/rewind` the mapper sent, which it delivers to
/// itself through the provider event channel.
pub const REWIND_RESULT_METHOD: &str = "_labby/rewind_result";

/// How long an agent may take to go back. It first has to stop the work the
/// removed part of the session started.
const REWIND_TIMEOUT: Duration = Duration::from_mins(1);

/// A `session/rewind` the agent has not answered.
#[derive(Debug)]
pub(super) struct Rewinding {
    rewind: Rewind,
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
        let params = json!({"cursorId": rewind.cursor_id});
        self.with(context.session, |live| {
            live.chat = Some(rewind.chat.clone());
            live.rewinding = Some(Rewinding {
                rewind,
                done: false,
            });
        });
        if let Err(why) = attached {
            let failed = json!({"error": why});
            self.rewind_result(
                context.provider,
                context.dispatcher,
                context.session,
                &failed,
            )
            .await;
            return;
        }
        self.spawn_request(
            context.provider,
            context.session,
            "session/rewind",
            params,
            REWIND_RESULT_METHOD,
            json!({}),
            Some(REWIND_TIMEOUT),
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
        let Some(Rewinding { rewind, done }) = self.with(session, |live| live.rewinding.take())
        else {
            return;
        };
        match text(params, "error").filter(|_| !done) {
            None => {
                // The update that says so comes first, but only the answer
                // confirms it.
                self.forget_removed(
                    dispatcher,
                    session,
                    &rewind.cursor_id,
                    &rewind.removed_ids(),
                );
            }
            Some(error) => {
                dispatcher.edit_chat(&rewind.chat, |state| put_back(state, &rewind));
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "chat/truncated", "error": error}),
                );
                let unsent = self.with(session, |live| {
                    let waiting = live.deferred.take()?;
                    live.refused.clear();
                    let why = format!(
                        "Your message was not sent, because the agent did not go back to the earlier point: {error}. The chat shows its whole history again."
                    );
                    let mapper = live.mapper();
                    let mut actions =
                        mapper.begin_local(&waiting.turn_id, waiting.started_ms, waiting.shown);
                    actions.extend(mapper.close_active("error", now_ms(), Some(&why)));
                    Some(actions)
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
            Some(rewinding.rewind.removed_ids())
        });
        let removed = match asked {
            Some(removed) => {
                if update.get("_meta").is_some() || params.get("_meta").is_some() {
                    show();
                }
                removed
            }
            None => {
                show();
                self.cut(dispatcher, session, cursor_id)
            }
        };
        self.forget_removed(dispatcher, session, cursor_id, &removed);
    }

    /// Cut the session's chat where the agent went back to by itself. Returns
    /// the turns that went.
    fn cut(&self, dispatcher: &Dispatcher, session: &SessionId, cursor_id: &str) -> Vec<String> {
        let chat = self.chat_of(dispatcher, session);
        let (place, old) = self.with(session, |live| {
            let old = live.mapper().active_heard().map(str::to_owned);
            (live.cursors.place(cursor_id), old)
        });
        // What stays: all up to a turn, or nothing.
        let kept = chat
            .as_deref()
            .zip(place)
            .and_then(|(chat, (turn, opens))| {
                if opens {
                    return dispatcher.turn_before(chat, &turn).map(|kept| (kept, true));
                }
                dispatcher
                    .has_turn(chat, &turn)
                    .then_some((Some(turn), false))
            });
        let mut removed = Vec::new();
        if let (Some(chat), Some((kept, _))) = (&chat, &kept) {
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
                // A turn the agent has not heard of yet comes after all this.
                let stays = active.filter(|turn| old.as_deref() != Some(turn.id.as_str()));
                if stays.is_none() {
                    removed.extend(active.map(|turn| turn.id.clone()));
                }
                if removed.is_empty() {
                    return Vec::new();
                }
                let mut cut = json!({"type": "chat/truncated"});
                if let Some(kept) = kept {
                    cut["turnId"] = json!(kept);
                }
                let mut raw = vec![cut];
                raw.extend(stays.into_iter().flat_map(reopen));
                actions(raw)
            });
        }
        if let Some(old) = old.filter(|old| removed.contains(old)) {
            self.with(session, |live| live.end_removed(&old));
        }
        if !kept.is_some_and(|(_, whole)| whole) {
            let notice = json!({
                "title": "The agent went back to an earlier point",
                "description": "It no longer knows all of the messages above.",
                "severity": "info",
            });
            self.idle_notice(dispatcher, session, &notice);
        }
        removed
    }

    /// A rewind ends its cursor and those in what it removed.
    fn forget_removed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        cursor_id: &str,
        removed: &[String],
    ) {
        self.with(session, |live| {
            live.cursors.remove(None, cursor_id, removed)
        });
        self.show_cursors(dispatcher, session);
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
