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
        match self.core.clear_pip_ask_answered_in_run(&run).await {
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
    use crate::domain::{Actor, RunState};
    use crate::runs::link::served::Served;
    use crate::runs::rig::{mock_harness, ready, Rig};

    const ASKS: &str = r#"{"capabilities": {"tool_call_limit_ms": 600000}}
{"prompt": null}
{"call": {"name": "ask", "input": {"question": "Which database should it use?"}}}
{"say": "Thanks."}
{"sleep": 600000}
{"end": "done"}"#;

    /// The rig on a mock harness whose agents each ask one question.
    async fn asking_rig(served: &Served) -> Rig {
        let mut rig = ready().await;
        let svc = std::sync::Arc::into_inner(rig.svc).expect("sole owner").with_harness(mock_harness(&rig.fx.core, served));
        rig.svc = std::sync::Arc::new(svc);
        rig
    }

    async fn asking_in_workstream(rig: &Rig, n: u32) -> (Run, String) {
        let (run, ws) = rig.launched_in_workstream(n).await;
        (rig.until(&run, "asked", |r| r.state == RunState::NeedsAnswer).await, ws)
    }

    #[tokio::test]
    async fn your_answer_to_a_run_answers_the_question_pip_passed_on_from_it_and_no_other() {
        let served = Served::new(ASKS, 4);
        let rig = asking_rig(&served).await;
        let (relayed, ws) = asking_in_workstream(&rig, 1).await;
        let open = || async { rig.fx.core.workstream(&rig.fx.scope, &ws).await.unwrap().unwrap().pip_ask };
        let cleared = || async { rig.fx.core.workstream_events(&rig.fx.scope, &ws).await.unwrap().into_iter().filter(|e| e.action == "pip_ask_cleared").map(|e| (e.actor, e.run_id, e.detail)).collect::<Vec<_>>() };

        rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "R1 asks which database. What should I tell it?", Some(&relayed.id)).await.unwrap();
        rig.svc.answer(&relayed.id, "Staging.").await.unwrap();
        assert_eq!(open().await, None, "the question Pip passed on is answered with the run's");
        assert_eq!(cleared().await, [(Actor::Person, Some(relayed.id.clone()), Some("answered".to_string()))]);

        let (other, _) = asking_in_workstream(&rig, 2).await;
        rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "Shall I open the pull request after?", None).await.unwrap();
        rig.svc.answer(&other.id, "Staging.").await.unwrap();
        assert_eq!(open().await.map(|a| a.question).as_deref(), Some("Shall I open the pull request after?"), "a question that names no run is about something else");
        assert_eq!(cleared().await.len(), 1);
        assert!(rig.fx.core.clear_pip_ask(&rig.fx.scope, &ws, "dismissed").await.unwrap());

        let (pips, _) = asking_in_workstream(&rig, 3).await;
        rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "R3 asks which database. What should I tell it?", Some(&pips.id)).await.unwrap();
        rig.svc.message_agent(&pips.id, "Staging.", Actor::Pip).await.unwrap();
        assert_eq!(open().await.and_then(|a| a.run), Some(pips.id.clone()), "Pip's own answer leaves its question to settle with you");
    }

    #[test]
    fn an_answer_is_one_to_four_thousand_characters_of_text() {
        assert_eq!(checked("  Use staging.  ").unwrap(), "Use staging.");
        assert!(checked(" \n ").is_err());
        assert!(checked("a\0b").is_err());
        assert!(checked(&"x".repeat(MAX_ANSWER_CHARS)).is_ok());
        assert!(checked(&"x".repeat(MAX_ANSWER_CHARS + 1)).is_err());
    }
}
