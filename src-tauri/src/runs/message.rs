//! Pip's messages to an agent. Its harness session takes each one: the answer to a question it waits on, the next
//! prompt of a turn that ended, or a message to the turn under way.

use super::answer::{checked, labelled, Source, NOT_ON_THE_HARNESS};
use super::service::RunService;
use crate::domain::{Actor, Run};
use crate::error::{Error, Result};

/// What became of a message to an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// It answered a question the agent was waiting on.
    Answered,
    /// The agent's session was woken with it.
    Resumed,
    /// The agent is working; it gets the message in its turn.
    Queued,
}

/// Why a message to a run handed over to Terminal waits on the person, as `HANDED_OVER_ASK` in `src/types.ts`.
pub const HANDED_OVER_ASK: &str = "It was handed over to Terminal. Say whether you took it back there before Gossamr resumes it.";

fn refuse(message: impl Into<String>) -> Error {
    Error::Proposal(message.into())
}

impl RunService {
    /// Why Pip may not wake `run` now: its workstream is closed or paused, as `start_agent` words it.
    async fn workstream_hold(&self, run: &Run) -> Option<String> {
        let ws = run.spec.workstream.as_deref()?;
        let scope = self.core.scope_of(&run.connection_id).await.ok()?;
        let view = self.core.workstream(&scope, ws).await.ok()??.workstream;
        if view.closed_at.is_some() {
            return Some(format!("The workstream “{}” is closed.", view.title));
        }
        view.paused_reason.is_some().then(|| format!("The workstream “{}” is paused; only the person resumes it.", view.title))
    }

    /// Sends `text` to run `run_id` as `by`, under `by`'s label. Refused for a run that hasn't started, one handed over to Terminal, and
    /// one an earlier release started.
    pub async fn message_agent(&self, run_id: &str, text: &str, by: Actor) -> Result<(Run, Delivery)> {
        self.message_as(run_id, text, by, by.into()).await
    }

    /// Sends Gossamr's own `text` to run `run_id` because the person acted, such as a wave's Resume. It is held and
    /// refused as the person's message, but reaches the agent under Gossamr's label: the person did not write it.
    pub async fn message_for_the_person(&self, run_id: &str, text: &str) -> Result<(Run, Delivery)> {
        self.message_as(run_id, text, Actor::Person, Source::Gossamr).await
    }

    async fn message_as(&self, run_id: &str, text: &str, by: Actor, source: Source) -> Result<(Run, Delivery)> {
        let text = checked(text)?;
        let run = self.load(run_id).await?;
        if run.handed_over {
            return Err(refuse(HANDED_OVER_ASK));
        }
        if run.harness_session.is_none() && run.short_id.is_some() {
            return Err(refuse(NOT_ON_THE_HARNESS));
        }
        if let Some(why) = self.workstream_hold(&run).await.filter(|_| by == Actor::Pip) {
            return Err(refuse(why));
        }
        let _turn = self.launching.lock().await;
        let run = self.load(run_id).await?;
        // Read again under the lock: you may have paused the workstream while Pip's message waited for it.
        if let Some(why) = self.workstream_hold(&run).await.filter(|_| by == Actor::Pip) {
            return Err(refuse(why));
        }
        match self.send_on_harness(&run, &labelled(source, text)).await {
            Some(sent) => sent,
            None => Err(refuse(format!("This run is {}, so it takes no message.", run.state.as_str()))),
        }
    }
}

