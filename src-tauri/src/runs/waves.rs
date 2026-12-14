//! The person's Start, Decline, Resume and Stop of a wave, as the `waves_act` command does them.

use std::sync::Arc;

use super::service::RunService;
use crate::error::Result;
use crate::inbox::Core;

#[derive(serde::Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub enum WaveAction {
    Start,
    Decline,
    Resume,
    /// Ends a wave on the host for good: running, cut or failed.
    Stop,
}

/// Does `action` to wave `id` for the person, and returns its account. Start checks the goals document and gates file
/// again; Resume sends the pipeline's own resume, or the blocked entries' finish, as the person's message, never "carry on".
pub async fn act(core: &Core, runs: &Arc<RunService>, id: &str, action: WaveAction) -> Result<String> {
    let scope = core.wave_scope(id).await?;
    match action {
        WaveAction::Start => {
            let wave = core.wave_to_start(&scope, id).await?;
            runs.start_wave_on_host(&scope, &wave).await?;
        }
        WaveAction::Decline => core.decline_wave(&scope, id).await?,
        // A wave started before the host was one agent, and resumes as it did.
        WaveAction::Resume => match core.wave_in(&scope, id).await? {
            wave if wave.on_host() => runs.resume_wave_on_host(&scope, &wave).await?,
            _ => {
                let (run, message) = core.wave_to_resume(&scope, id).await?;
                runs.message_for_the_person(&run, message).await?;
            }
        },
        // A wave started as one agent is stopped as its agent is, from its run.
        WaveAction::Stop => match core.wave_in(&scope, id).await? {
            wave if wave.on_host() => runs.stop_wave_on_host(&wave, super::wave_host::YOU_STOPPED).await?,
            _ => return Err(crate::error::Error::Proposal("Stop this wave's agent from its run.".into())),
        },
    }
    Ok(scope.connection_id)
}
