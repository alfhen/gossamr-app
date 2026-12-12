//! An in-memory `ClaudeCli` for tests that need to script what `claude` does without running a process.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;

use super::cli::{AgentEntry, AuthStatus, ClaudeCli, CliError, CliResult, ShortId};

pub struct Scripted {
    pub version: String,
    pub logged_in: bool,
    pub config_dir: PathBuf,
    pub list_fails: bool,
    /// What Claude's own listing shows: sessions an earlier release started, and interactive ones.
    pub sessions: Vec<AgentEntry>,
    /// Every id `claude stop` was run with.
    pub stops: Vec<String>,
    pub stop_fails: bool,
    /// What a failing `claude stop` says, in place of a plain failure.
    pub stop_says: Option<String>,
    /// `stop:<id>` in the order they happened.
    pub calls: Vec<String>,
    pub listings: usize,
}

pub struct FakeCli(pub Mutex<Scripted>);

impl FakeCli {
    pub fn new() -> Self {
        Self(Mutex::new(Scripted {
            version: "2.1.286 (Claude Code)".into(),
            logged_in: true,
            config_dir: std::env::temp_dir().join("gossamr-fake-claude-config"),
            list_fails: false,
            sessions: vec![],
            stops: vec![],
            stop_fails: false,
            stop_says: None,
            calls: vec![],
            listings: 0,
        }))
    }

    pub fn with(&self, f: impl FnOnce(&mut Scripted)) {
        f(&mut self.0.lock().unwrap());
    }

    /// A session as Claude's listing shows it, working, in `cwd`.
    pub fn session(id: &str, cwd: &Path) -> AgentEntry {
        AgentEntry {
            id: Some(id.into()),
            session_id: Some(format!("{id}-0000-4000-8000-000000000000")),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            kind: Some("background".into()),
            state: Some("working".into()),
            status: Some("busy".into()),
            pid: Some(4242),
            ..AgentEntry::default()
        }
    }
}

#[async_trait]
impl ClaudeCli for FakeCli {
    async fn version(&self) -> CliResult<String> {
        Ok(self.0.lock().unwrap().version.clone())
    }

    async fn auth_status(&self) -> CliResult<AuthStatus> {
        let s = self.0.lock().unwrap();
        Ok(AuthStatus { logged_in: s.logged_in, config_directory: Some(s.config_dir.clone()), projects_directory: Some(s.config_dir.join("projects")), ..AuthStatus::default() })
    }

    async fn agents(&self, _all: bool) -> CliResult<Vec<AgentEntry>> {
        let mut s = self.0.lock().unwrap();
        s.listings += 1;
        if s.list_fails {
            return Err(CliError::Failed { code: Some(1), stderr: "daemon unavailable".into() });
        }
        Ok(s.sessions.clone())
    }

    async fn stop(&self, id: &ShortId) -> CliResult<()> {
        let mut s = self.0.lock().unwrap();
        if s.stop_fails {
            return Err(CliError::Failed { code: Some(1), stderr: s.stop_says.clone().unwrap_or_else(|| "couldn't stop".into()) });
        }
        s.stops.push(id.to_string());
        s.calls.push(format!("stop:{id}"));
        if let Some(e) = s.sessions.iter_mut().find(|e| e.id.as_deref() == Some(id.as_str())) {
            e.state = Some("stopped".into());
            e.pid = None;
        }
        Ok(())
    }

    fn binary(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/opt/fake/bin/claude"))
    }
}
