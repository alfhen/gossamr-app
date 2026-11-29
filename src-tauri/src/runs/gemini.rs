//! `GeminiBackend`: what a Gemini run needs of a backend. A Gemini run is only ever a harness session (`agy acp`), so
//! there is no old path to launch, watch, resume or clean up; the harness does each, and this names the program.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::backend::{BackendError, BackendResult, Folders, LaunchRequest, Observations, Purpose, RemoveOutcome, ResumeRequest, Resumed, RunBackend, Session, Waits, Watched};
use super::cli::ShortId;
use super::failure::Failure;
use super::trust::Refusal;
use crate::domain::Run;

const HARNESS_ONLY: &str = "Gemini runs only on the harness.";

pub struct GeminiBackend {
    binary: PathBuf,
}

impl GeminiBackend {
    pub fn new(binary: PathBuf) -> Self {
        Self { binary }
    }
}

fn harness_only<T>() -> BackendResult<T> {
    Err(BackendError::Other(HARNESS_ONLY.into()))
}

#[async_trait]
impl RunBackend for GeminiBackend {
    async fn preflight(&self, _clone: &Path) -> std::result::Result<(), Failure> {
        Err(Failure::Harness(HARNESS_ONLY.into()))
    }

    /// agy has no status command and no trust step; the harness's driver says when it is signed out.
    async fn preflight_on_harness(&self, _clone: &Path) -> std::result::Result<(), Failure> {
        Ok(())
    }

    async fn launch(&self, _req: &LaunchRequest) -> std::result::Result<Session, Failure> {
        Err(Failure::Harness(HARNESS_ONLY.into()))
    }

    fn binary(&self) -> Option<PathBuf> {
        Some(self.binary.clone())
    }

    async fn folders(&self) -> Folders {
        Folders::default()
    }

    async fn observe(&self, _watched: &[Watched], _dirs: &Folders, _now: DateTime<Utc>) -> BackendResult<Observations> {
        Ok(Observations::default())
    }

    async fn find(&self, _run: &Run, _dirs: &Folders) -> BackendResult<Option<Session>> {
        Ok(None)
    }

    async fn final_answer(&self, _run: &Run, _dirs: &Folders) -> Option<String> {
        None
    }

    async fn signed_in(&self) -> BackendResult<bool> {
        Ok(true)
    }

    async fn trust_file(&self) -> std::result::Result<Option<PathBuf>, Refusal> {
        Ok(None)
    }

    async fn ready_for_answer(&self, _session: &Session, _run: &Run) -> BackendResult<bool> {
        Ok(false)
    }

    async fn open_elsewhere(&self, _session: &Session, _run: &Run) -> BackendResult<bool> {
        Ok(false)
    }

    /// Nothing of the old path runs for Gemini.
    async fn stop(&self, _session: &Session) -> BackendResult<()> {
        Ok(())
    }

    async fn resume(&self, _session: &Session, _req: &ResumeRequest, _waits: &Waits) -> BackendResult<Resumed> {
        harness_only()
    }

    async fn remove(&self, _run: &Run, _leftovers: &[ShortId], _waits: &Waits) -> BackendResult<RemoveOutcome> {
        harness_only()
    }

    async fn prepare_attach(&self, _session: &Session) -> BackendResult<bool> {
        harness_only()
    }

    fn attach_words(&self, _session: &Session) -> Vec<String> {
        Vec::new()
    }

    fn terminal_words(&self, purpose: Purpose) -> Option<Vec<String>> {
        // `agy` with no words signs in when no one is.
        matches!(purpose, Purpose::SignIn).then(Vec::new)
    }

    fn scratch_dir(&self, _session: &Session, _dirs: &Folders) -> BackendResult<PathBuf> {
        harness_only()
    }
}
