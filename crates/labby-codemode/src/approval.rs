//! Asking a person on Labby's own page, for an app that cannot show a question
//! while the run goes on. The run does not wait: the call fails with an address,
//! and a later run that makes the same call finds the answer.

use serde_json::Value;

/// What a call finds when it asks by page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageAnswer {
    /// The person said yes, and this call has used that up.
    Approved,
    Declined,
    /// The person can answer at `address`, for `seconds` more.
    Waiting {
        address: String,
        seconds: u64,
    },
    /// Too many questions wait already.
    Full,
}

/// Asks the person behind one run. Installed by a surface that knows who that
/// is and has a page to show.
pub trait ApprovalPage: std::fmt::Debug + Send + Sync {
    /// The answer to this very `question` about this very `call`, or else where
    /// to give it.
    fn ask(&self, question: &str, call: &Value) -> PageAnswer;

    /// Whether [`Self::ask`] would find an answer.
    fn answered(&self, question: &str, call: &Value) -> bool;

    /// Close the question, because the person answered it in their app.
    fn withdraw(&self, question: &str, call: &Value);
}
