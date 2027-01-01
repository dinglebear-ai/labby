//! Keeps a session's [`summary`] up to date in its `_meta`.

use ahp_types::actions::StateAction;
use serde_json::{Map, Value};

use super::{Core, now};
use crate::summary::{self, notices};

impl Core {
    /// Send clients an adapter message verbatim as `_meta.acp`, and the notice
    /// in it, if any.
    pub(in crate::host) fn pass_through(&mut self, uri: &str, acp: Value) -> Result<u64, String> {
        let notice = notices::of(&acp);
        let turn = self.running_turn(uri);
        self.update_meta(uri, |meta| {
            if let Some(notice) = &notice {
                notices::add(meta, notice, turn.as_deref(), &now());
            }
            meta.insert("acp".to_owned(), acp);
        })
    }

    /// Add a notice that came in no message that is passed on as it is.
    pub(in crate::host) fn notify(&mut self, uri: &str, notice: &notices::Notice) {
        let turn = self.running_turn(uri);
        // Fails only for a session that is gone.
        drop(self.update_meta(uri, |meta| {
            notices::add(meta, notice, turn.as_deref(), &now());
        }));
    }

    fn running_turn(&self, uri: &str) -> Option<String> {
        let chat = self.sessions.get(uri)?.state.default_chat.as_ref()?;
        let turn = self.chats.get(chat)?.state.active_turn.as_ref()?;
        Some(turn.id.clone())
    }

    /// Bring what follows from a session's other `_meta` up to date with it.
    /// `before` is what it was.
    pub(super) fn summarize(
        &self,
        uri: &str,
        before: Option<&Map<String, Value>>,
        meta: &mut Map<String, Value>,
    ) {
        let changed = |key: &str| before.and_then(|before| before.get(key)) != meta.get(key);
        let login = changed(crate::map::AUTH_KEY);
        let usage = changed(crate::map::CONTEXT_KEY) || changed(crate::map::QUOTA_KEY);
        if login {
            // With no login known any more, what was said of it is over too.
            let auth = meta.get(crate::map::AUTH_KEY);
            match auth.and_then(notices::signed_out) {
                Some(notice) => {
                    notices::add(meta, &notice, self.running_turn(uri).as_deref(), &now());
                }
                None => notices::signed_in(meta),
            }
        }
        if usage {
            let usage = self.usage_of(uri, meta);
            summary::set(meta, "usage", usage);
        }
    }

    fn usage_of(&self, uri: &str, meta: &Map<String, Value>) -> Option<Value> {
        let entry = self.sessions.get(uri)?;
        let chat = entry.state.default_chat.as_ref();
        let chat = chat.and_then(|chat| self.chats.get(chat));
        let cached_in_input = super::past_use::counts_cached(entry.provider);
        summary::usage::of(chat.map(|chat| &chat.state), meta, cached_in_input)
    }

    /// Add up again what a session's own chat used, after an action on it.
    pub(super) fn count_usage(&mut self, chat: &str, action: &StateAction) {
        if !matches!(
            action,
            StateAction::ChatUsage(_)
                | StateAction::ChatTurnsLoaded(_)
                | StateAction::ChatTruncated(_)
        ) {
            return;
        }
        let Some(uri) = self.session_of(chat) else {
            return;
        };
        let Some(state) = self.sessions.get(&uri).map(|entry| &entry.state) else {
            return;
        };
        // A subagent's tokens are its own chat's.
        if state.default_chat.as_deref() != Some(chat) {
            return;
        }
        // What the session said of its context counts the turns that are gone.
        let key = crate::map::CONTEXT_KEY;
        let stale = |meta: &Map<String, Value>| meta.contains_key(key);
        if matches!(action, StateAction::ChatTruncated(_)) && state.meta.as_ref().is_some_and(stale)
        {
            // This adds up the usage too.
            drop(self.update_meta(&uri, |meta| drop(meta.remove(key))));
            return;
        }
        let empty = Map::new();
        let meta = state.meta.as_ref().unwrap_or(&empty);
        let usage = self.usage_of(&uri, meta);
        if summary::of(meta, "usage") != usage.as_ref() {
            // Fails only for a session that is gone.
            drop(self.update_meta(&uri, |meta| summary::set(meta, "usage", usage)));
        }
    }
}
