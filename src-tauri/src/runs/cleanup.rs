//! Removing the worktree of a finished run. The harness removes a session's, and refuses work that was never pushed.
//! A run an earlier release started has no session there: its agent is stopped if Claude still runs it, and git removes
//! its worktree and branch, just as unwilling to lose work.

use chrono::Utc;
use serde::Serialize;

use std::path::Path;

use super::repo::{remove_with_git, Git, Worktree};
use super::service::RunService;
use crate::domain::{Run, RunState};
use crate::error::{Error, Result};

/// The run's worktree and branch, removed through git alone: see `repo::remove_with_git`.
pub(crate) async fn remove_run_with_git(git: &Git, home: Option<&Path>, run: &Run) -> std::result::Result<Option<String>, String> {
    let branch = run.branch_name();
    // In turns with a launch's fetch and worktree add in the same clone.
    let _lock = match home {
        Some(home) => Some(super::fresh::lock_repo(home, &run.spec.repo).await.map_err(|e| e.to_string())?),
        None => None,
    };
    remove_with_git(git, home, Worktree { repo: &run.spec.repo, clone: &run.spec.clone_path, path: &run.expected_worktree, branch: &branch, base: &run.spec.base }).await
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Cleanup {
    Removed,
    /// The harness's or git's own explanation, unchanged.
    Refused { message: String },
}

/// Why Clean up leaves a run handed over to Terminal: Terminal resumes it in its worktree.
pub const HANDED_OVER_CLEANUP: &str = "Handed over to Terminal, which works in its worktree. Quit it there and press Resume here, or remove the worktree yourself once you are done there, then Clean up.";

/// A run handed over to Terminal whose worktree is still there: once you removed it, nothing resumes the session,
/// and the harness cleans it up.
fn terminal_works_in(run: &Run) -> bool {
    run.handed_over && run.expected_worktree.symlink_metadata().is_ok()
}

/// A run that is over and still has something to remove: its worktree, or an earlier session that was kept.
pub fn cleanable(run: &Run) -> bool {
    let over = matches!(run.state, RunState::Done | RunState::Failed | RunState::Stopped | RunState::Unknown);
    let on_harness = run.harness_session.is_some() && run.worktree_removed_at.is_none() && !terminal_works_in(run);
    over && (on_harness || run.short_id.is_some() && (run.worktree_removed_at.is_none() || !run.leftover_sessions().is_empty()))
}

fn refuse(message: impl Into<String>) -> Error {
    Error::Proposal(message.into())
}

/// Marks a run as being cleaned up until dropped, on every way out of `cleanup`.
struct Cleaning<'a>(&'a RunService, String);

impl Drop for Cleaning<'_> {
    fn drop(&mut self) {
        self.0.cleaning.lock().expect("cleaning lock poisoned").remove(&self.1);
    }
}

impl RunService {
    /// The run's worktree and branch through git alone, for a run an earlier release started.
    async fn remove_with_git(&self, run: &Run) -> Result<Option<String>> {
        let git: Git = self.git().await?;
        remove_run_with_git(&git, self.home.as_deref(), run).await.map_err(refuse)
    }

    /// Stops what Claude still runs of a run an earlier release started: a `--bg` session stays open after its run
    /// finished, and nothing else in the app reaches it now. A run whose instance was removed has no login to reach it
    /// through; a Codex run's `codex exec` ended with its turn.
    async fn stop_old_agent(&self, run: &Run) -> Result<()> {
        let tc = match self.observing_toolchain_of(run).await {
            Ok(tc) => tc,
            Err(super::toolchain::ToolchainError::UnknownInstance(_)) => return Ok(()),
            Err(e) => return Err(refuse(format!("Gossamr couldn't check that this run's agent stopped: {}", super::failure::Failure::from(e)))),
        };
        let Some(claude) = tc.claude() else { return Ok(()) };
        super::on_harness::stop_old_sessions(claude.as_ref(), run).await.map(drop).map_err(|e| refuse(format!("Gossamr couldn't stop this run's agent, so its worktree stays: {e}")))
    }

    /// Removes the run's worktree and branch. Never forces: unpushed work stays, and the harness or git says so. A run
    /// an earlier release started is cleaned up with git alone, and its sessions stay in its login's folder.
    pub async fn cleanup(&self, run_id: &str) -> Result<Cleanup> {
        if !self.cleaning.lock().expect("cleaning lock poisoned").insert(run_id.to_owned()) {
            return Err(refuse("This run is already being cleaned up."));
        }
        let _one_at_a_time = Cleaning(self, run_id.to_owned());
        let run = self.load(run_id).await?;
        if self.core.is_wave_call_unended(run_id).await {
            return Err(refuse(super::wave_host::WAVE_CALL_CLEANUP));
        }
        let worktree_pending = run.worktree_removed_at.is_none();
        if !worktree_pending && run.leftover_sessions().is_empty() {
            return Err(refuse("This run's worktree is already removed."));
        }
        if run.harness_session.is_some() && terminal_works_in(&run) {
            return Err(refuse(HANDED_OVER_CLEANUP));
        }
        if !cleanable(&run) {
            return Err(refuse(match run.state {
                RunState::Done | RunState::Failed | RunState::Stopped | RunState::Unknown => "This run has no session, so there is no worktree to remove.".to_owned(),
                other => format!("This run is {}. Stop it first, then clean it up.", other.as_str()),
            }));
        }
        if let Some(cleaned) = self.cleanup_on_harness(&run).await {
            return match cleaned? {
                Some(message) => Ok(Cleanup::Refused { message }),
                None => self.settle_cleanup(&run, true, false).await,
            };
        }
        self.stop_old_agent(&run).await?;
        if worktree_pending {
            if let Some(message) = self.remove_with_git(&run).await? {
                return Ok(Cleanup::Refused { message });
            }
        }
        self.settle_cleanup(&run, worktree_pending, true).await
    }

    /// Records what was removed. With `left`, the run's earlier sessions will never be reached: they stay in their
    /// login's folder, out of Gossamr's hands.
    async fn settle_cleanup(&self, run: &Run, worktree_pending: bool, left: bool) -> Result<Cleanup> {
        let _turn = self.launching.lock().await;
        let mut run = self.load(&run.id).await?;
        if worktree_pending {
            run.worktree_removed_at = Some(Utc::now());
            // Nothing opens its session in Terminal any more.
            let left = super::control::attempts(&self.terminal_dir(), &run.id);
            for file in left.open.into_iter().chain(left.claimed.into_iter().map(|(claim, _)| claim)) {
                let _ = std::fs::remove_file(file);
            }
        }
        run.sessions_left |= left;
        if left {
            run.earlier_sessions.iter_mut().for_each(|earlier| earlier.removed = true);
        }
        run.last_detail = Some("Worktree removed".into());
        self.store(&run).await?;
        Ok(Cleanup::Removed)
    }
}

#[cfg(test)]
mod tests;
