//! Sending an answer, the person's or Pip's, to an agent that asked a question. The run's harness session takes it:
//! the answer to its open question, or the prompt that wakes it.

use super::service::RunService;
use crate::domain::Run;
use crate::error::{Error, Result};

pub const MAX_ANSWER_CHARS: usize = 4_000;

fn refuse(message: impl Into<String>) -> Error {
    Error::Proposal(message.into())
}

pub(super) fn checked(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(refuse("Write an answer first."));
    }
    if text.contains('\0') || text.chars().count() > MAX_ANSWER_CHARS {
        return Err(refuse(format!("An answer can be up to {MAX_ANSWER_CHARS} characters of plain text.")));
    }
    Ok(text)
}

impl RunService {
    /// Answers a run that is asking a question. The run carries on under the same session.
    pub async fn answer(&self, run_id: &str, text: &str) -> Result<Run> {
        self.answer_with(run_id, text, false).await
    }

    /// `answer` from the page, where `took_back` says the person took a run handed over to Terminal back.
    pub async fn answer_took_back(&self, run_id: &str, text: &str, took_back: bool) -> Result<Run> {
        self.answer_with(run_id, text, took_back).await
    }

    async fn answer_with(&self, run_id: &str, text: &str, took_back: bool) -> Result<Run> {
        let text = checked(text)?;
        let _turn = self.launching.lock().await;
        let mut run = self.load(run_id).await?;
        // When it began asking: what Pip asked you about it since then is the same question.
        let asking_since = run.last_progress_at;
        if run.handed_over && !took_back {
            return Err(refuse(super::message::HANDED_OVER_ASK));
        }
        if run.handed_over {
            if let Some(taken) = self.take_back_on_harness(&run).await {
                run = taken?;
            }
        }
        let run = match self.send_on_harness(&run, text).await {
            Some(sent) => sent.map(|(run, _)| run)?,
            None => return Err(refuse(NOT_ON_THE_HARNESS)),
        };
        match self.core.clear_pip_ask_answered_in_run(&run, asking_since).await {
            Ok(true) => (self.changed)(&run.connection_id),
            Ok(false) => {}
            Err(e) => eprintln!("couldn't clear Pip's question about run {}: {e}", run.id),
        }
        Ok(run)
    }
}

/// Why a run an earlier release started takes no answer or message: the move to the harness stopped it.
pub(super) const NOT_ON_THE_HARNESS: &str = "An earlier version of Gossamr started this agent, and it was stopped when agents moved to the harness. Ask Pip to start it again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_one_to_four_thousand_characters_of_text() {
        assert_eq!(checked("  Use staging.  ").unwrap(), "Use staging.");
        assert!(checked(" \n ").is_err());
        assert!(checked("a\0b").is_err());
        assert!(checked(&"x".repeat(MAX_ANSWER_CHARS)).is_ok());
        assert!(checked(&"x".repeat(MAX_ANSWER_CHARS + 1)).is_err());
    }
}
