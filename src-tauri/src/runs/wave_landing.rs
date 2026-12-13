//! After a wave on the host ends done or blocked, each pull request it made ready is landed through `Core::land`, with
//! what its workflow's journal says of it, in a repo you set to "merge when all five hold". A wave that stopped, failed
//! or was cut lands nothing.

use harness::api::Op;

use super::service::RunService;
use crate::domain::wave::HostEnd;
use crate::domain::wave_landing;

impl RunService {
    /// Lands what wave `wave_id`'s workflow, run `run`, made ready, once the wave ended done or blocked, and keeps on
    /// the wave how each landed.
    pub(super) async fn land_wave(&self, wave_id: &str, run: &str) {
        let Ok(Some(wave)) = self.core.wave_by_id(wave_id).await else { return };
        if !matches!(self.core.wave_ended(wave_id).await, Ok(Some(HostEnd::Done | HostEnd::Blocked))) {
            return;
        }
        // Landed once already, by an earlier settle of the same end: a second would find it merged and say it is blocked.
        if !wave.landing.is_empty() {
            return;
        }
        let Some(args) = wave.args.clone() else { return };
        let Some(on) = self.harness.as_ref() else { return };
        let summary = match on.link.call(Op::Workflow { run: run.to_owned(), answers: true }).await {
            Ok(summary) => summary,
            Err(why) => {
                eprintln!("couldn't read the journal of wave {wave_id} to land it: {why}");
                return;
            }
        };
        let found = wave_landing::found(&args, &summary);
        match self.core.land_wave(&wave, found).await {
            Ok(true) => (self.changed)(&wave.connection_id),
            Ok(false) => {}
            Err(e) => eprintln!("couldn't land wave {wave_id}: {e}"),
        }
    }
}
