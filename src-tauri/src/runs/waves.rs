//! The person's Start, Decline and Resume of a wave, as the `waves_act` command does them.

use std::sync::Arc;

use super::service::RunService;
use crate::agent::AgentDriver;
use crate::domain::Actor;
use crate::error::{Error, Result};
use crate::inbox::Core;

#[derive(serde::Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub enum WaveAction {
    Start,
    Decline,
    Resume,
}

/// Does `action` to wave `id` for the person, and returns its account. Start checks the goals document and gates file
/// again; Resume sends the pipeline's own resume, or the blocked entries' finish, as the person's message, never "carry on".
pub async fn act(core: &Core, runs: &Arc<RunService>, id: &str, action: WaveAction) -> Result<String> {
    let scope = core.wave_scope(id).await?;
    match action {
        WaveAction::Start => {
            let wave = core.wave_to_start(&scope, id).await?;
            let plan = runs.plan(&wave.repo, "", &format!("wave {}", wave.entries.join(" "))).await.map_err(Error::Proposal)?;
            let run = core.start_wave(&scope, &wave, plan).await?;
            runs.clone().begin(run.id).await?;
        }
        WaveAction::Decline => core.decline_wave(&scope, id).await?,
        WaveAction::Resume => {
            let (run, message) = core.wave_to_resume(&scope, id).await?;
            runs.message_agent(&run, message, Actor::Person).await?;
        }
    }
    Ok(scope.connection_id)
}
