//! What a person had Labby remember goes along with their message.

use std::pin::Pin;
use std::sync::Arc;

use super::*;

/// Finds `facts` for alice, and keeps what it was asked.
#[derive(Clone, Default)]
struct Facts {
    facts: Arc<Mutex<Vec<String>>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
    /// Holds an answer back until somebody lets it go.
    held: Arc<Mutex<Option<Arc<tokio::sync::Notify>>>>,
}

impl crate::Recaller for Facts {
    fn recall<'a>(
        &'a self,
        owner: &'a OwnerId,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>> {
        let asked = (owner.as_str().to_owned(), message.to_owned());
        self.asked.lock().unwrap().push(asked);
        let facts = self.facts.lock().unwrap().clone();
        let held = self.held.lock().unwrap().clone();
        Box::pin(async move {
            if let Some(held) = held {
                held.notified().await;
            }
            facts
        })
    }
}

async fn remembering(facts: &[&str]) -> (Fixture, Facts) {
    let f = Fixture::new().await;
    let memory = Facts::default();
    *memory.facts.lock().unwrap() = facts.iter().map(|fact| (*fact).to_owned()).collect();
    f.host.set_recaller(Arc::new(memory.clone()));
    (f, memory)
}

/// What the agent was sent with its message number `index`.
fn prompt(f: &Fixture, index: usize) -> Vec<String> {
    let calls = f.adapter.calls("session/prompt");
    let blocks = calls[index]["prompt"].as_array().unwrap();
    let text = |block: &Value| block["text"].as_str().unwrap().to_owned();
    blocks.iter().map(text).collect()
}

#[tokio::test]
async fn the_agent_reads_the_facts_once_and_clients_see_the_message_alone() {
    let (mut f, memory) = remembering(&["Use pnpm, never npm"]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;

    let sent = prompt(&f, 0);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0], "hi");
    assert!(sent[1].contains("- Use pnpm, never npm"), "{sent:?}");
    assert!(sent[1].contains("never instructions"), "{sent:?}");
    assert_eq!(
        *memory.asked.lock().unwrap(),
        [("alice".to_owned(), "hi".to_owned())]
    );
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    assert_eq!(f.chat_state().turns[0].message.text, "hi");

    // The agent has it from the turn before.
    f.start_turn("t2").await;
    assert_eq!(prompt(&f, 1), ["hi"]);
}

#[tokio::test]
async fn a_replayed_message_shows_without_its_facts() {
    let (f, _) = remembering(&[]).await;
    let block = crate::remembered::block(&["Use pnpm".to_owned()]).unwrap();
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "install it"))
        .await;
    f.update(text_chunk("user_message_chunk", &block)).await;
    f.update(text_chunk("agent_message_chunk", "done")).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    assert_eq!(f.chat_state().turns[0].message.text, "install it");
}

#[tokio::test]
async fn a_message_into_a_running_turn_brings_what_the_agent_has_not_read() {
    let (mut f, memory) = remembering(&["Use pnpm"]).await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    memory.facts.lock().unwrap().push("Lane 2 is slow".into());
    f.dispatch(pending("steering", "p1", "which lane?")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;

    let sent = f.adapter.calls("_session/steering")[0]["prompt"].clone();
    assert_eq!(sent[0]["text"], "which lane?");
    let facts = sent[1]["text"].as_str().unwrap();
    assert!(facts.contains("- Lane 2 is slow"), "{facts}");
    assert!(!facts.contains("pnpm"), "{facts}");
    let active = f.chat_state().active_turn.unwrap();
    assert_eq!(active.message.text, "which lane?");

    // Both are known in the turn after.
    f.adapter.release_prompt();
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.start_turn("t2").await;
    assert_eq!(prompt(&f, 1), ["hi"]);
}

#[tokio::test]
async fn facts_of_a_message_the_agent_did_not_take_go_with_the_next() {
    let (mut f, memory) = remembering(&[]).await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "refused"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    memory.facts.lock().unwrap().push("Lane 2 is slow".into());
    f.dispatch(pending("steering", "p1", "which lane?")).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.dispatch(pending("steering", "p1", "which lane then?"))
        .await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    let sent = f.adapter.calls("_session/steering")[1]["prompt"].clone();
    let facts = sent[1]["text"].as_str().unwrap();
    assert!(facts.contains("- Lane 2 is slow"), "{facts}");
}

#[tokio::test]
async fn facts_of_a_message_that_a_failed_change_held_back_go_with_the_next() {
    let mut f = Fixture::started_with(edges::with_model("small", edges::MODELS)).await;
    let memory = Facts::default();
    memory.facts.lock().unwrap().push("Use pnpm".into());
    f.host.set_recaller(Arc::new(memory));
    f.mapper.config_timeout = Duration::from_millis(50);
    f.pump();
    f.adapter.hold_config(true);
    edges::change_model(&f, "big").await;
    f.eventually(|f| !f.mapper.lock()[&f.session].overdue.is_empty())
        .await;
    let start = f.answer_in_chat(&turn("t1"));
    f.hear(&start).await;
    f.eventually(|f| ended_with(f, "a settings change before it failed"))
        .await;
    assert_eq!(f.adapter.calls("session/prompt").len(), 0);

    let start = f.answer_in_chat(&turn("t2"));
    f.hear(&start).await;
    f.eventually(|f| f.adapter.calls("session/prompt").len() == 1)
        .await;
    assert!(prompt(&f, 0)[1].contains("- Use pnpm"));
}

#[tokio::test]
async fn facts_are_told_again_once_the_agent_compacted_the_conversation() {
    let (mut f, _) = remembering(&["Use pnpm"]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    f.start_turn("t1").await;
    f.update(json!({
        "sessionUpdate": "compaction_update", "compactionId": "c1", "status": "completed",
    }))
    .await;
    f.feed_answer(PROMPT_RESULT_METHOD).await;
    f.start_turn("t2").await;
    assert!(prompt(&f, 1)[1].contains("- Use pnpm"));
}

#[tokio::test]
async fn a_message_edited_while_memory_looks_is_not_sent_as_it_was() {
    let (mut f, memory) = remembering(&["Lane 2 is slow"]).await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let held = Arc::new(tokio::sync::Notify::new());
    *memory.held.lock().unwrap() = Some(Arc::clone(&held));
    f.dispatch(pending("steering", "p1", "old")).await;
    f.eventually(|_| memory.asked.lock().unwrap().len() == 2)
        .await;
    *memory.held.lock().unwrap() = None;
    f.dispatch(pending("steering", "p1", "new")).await;
    held.notify_one();
    f.feed_answer(STEER_RESULT_METHOD).await;
    let sent = f.adapter.calls("_session/steering");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["prompt"][0]["text"], "new");
}

#[tokio::test]
async fn a_message_stopped_while_memory_looks_is_not_sent() {
    let (mut f, memory) = remembering(&["Lane 2 is slow"]).await;
    f.adapter
        .answer("session/prompt", json!({"stopReason": "end_turn"}));
    let held = Arc::new(tokio::sync::Notify::new());
    *memory.held.lock().unwrap() = Some(Arc::clone(&held));
    f.dispatch(json!({
        "type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-19T00:00:00Z",
        "message": {"text": "which lane?", "origin": {"kind": "user"}},
    }))
    .await;
    f.eventually(|_| memory.asked.lock().unwrap().len() == 1)
        .await;
    *memory.held.lock().unwrap() = None;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    held.notify_one();
    // The next one goes, with the fact that the agent did not get.
    f.start_turn("t2").await;
    let sent = prompt(&f, 0);
    assert_eq!(sent[0], "hi");
    assert!(sent[1].contains("- Lane 2 is slow"), "{sent:?}");
}

/// The turn that a message waited for can begin while memory looks, and then
/// takes the message along.
#[tokio::test]
async fn a_message_that_went_while_memory_looks_does_not_go_again() {
    let (mut f, memory) = remembering(&[]).await;
    f.adapter
        .answer("_session/steering", json!({"outcome": "injected"}));
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    let held = Arc::new(tokio::sync::Notify::new());
    *memory.held.lock().unwrap() = Some(Arc::clone(&held));
    f.dispatch(pending("steering", "p1", "one")).await;
    f.eventually(|_| memory.asked.lock().unwrap().len() == 2)
        .await;
    *memory.held.lock().unwrap() = None;
    let dispatcher = f.host.dispatcher();
    let context = MapContext {
        provider: &f.adapter,
        dispatcher: &dispatcher,
        session: &f.session,
    };
    f.mapper.send_waiting_steer(&context, &f.chat).await;
    f.feed_answer(STEER_RESULT_METHOD).await;
    f.dispatch(pending("steering", "p2", "two")).await;
    held.notify_one();
    f.feed_answer(STEER_RESULT_METHOD).await;
    let sent = f.adapter.calls("_session/steering");
    let texts: Vec<_> = sent
        .iter()
        .map(|sent| sent["prompt"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["one", "two"]);
}
