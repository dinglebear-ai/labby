//! What a person had Labby remember goes along with their message.

use std::pin::Pin;
use std::sync::Arc;

use super::*;

/// Finds `facts` for alice, and keeps what it was asked.
#[derive(Clone, Default)]
struct Facts {
    facts: Arc<Mutex<Vec<String>>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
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
        Box::pin(async move { facts })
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
