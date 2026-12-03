//! The `claude` command line, for what the app still asks of Claude outside the harness: whether a login is signed in,
//! the sessions Claude lists (Resume here's check that Terminal let go of one), and the one-time stop of an agent an
//! earlier release started in the background.

use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use super::env::RunEnv;
use crate::error::Error;

const QUICK: Duration = Duration::from_secs(15);
const STDERR_KEPT: usize = 2048;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("Couldn't run claude: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("claude took too long to answer")]
    TimedOut,
    #[error("claude failed: {}", last_line(.stderr))]
    Failed { code: Option<i32>, stderr: String },
    #[error("Unexpected output from claude: {0}")]
    Output(String),
}

impl From<CliError> for Error {
    fn from(e: CliError) -> Self {
        Error::Claude(e.to_string())
    }
}

pub type CliResult<T> = std::result::Result<T, CliError>;

fn last_line(s: &str) -> &str {
    s.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no message")
}

/// The eight hex characters `claude` uses to name a background session. Validated so it can't carry a path or
/// shell syntax into a file name or command.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ShortId(String);

impl TryFrom<String> for ShortId {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        Self::parse(&s).ok_or_else(|| format!("not a session id: {s}"))
    }
}

impl ShortId {
    pub fn parse(s: &str) -> Option<Self> {
        (s.len() == 8 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ShortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One row of Claude's own session listing (`agents --json`). Every field is optional because interactive sessions lack several and newer
/// versions add and rename things; `state` and `status` stay strings so an unknown value is carried, not rejected.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentEntry {
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub kind: Option<String>,
    pub started_at: Option<i64>,
    pub name: Option<String>,
    pub state: Option<String>,
    pub status: Option<String>,
    pub waiting_for: Option<String>,
    pub needs: Option<String>,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthStatus {
    pub logged_in: bool,
    pub auth_method: Option<String>,
    pub api_provider: Option<String>,
    pub config_directory: Option<PathBuf>,
    pub projects_directory: Option<PathBuf>,
}

pub fn parse_agents(json: &str) -> CliResult<Vec<AgentEntry>> {
    let v: Value = serde_json::from_str(json).map_err(|e| CliError::Output(e.to_string()))?;
    let rows = v.as_array().ok_or_else(|| CliError::Output("expected a list of sessions".into()))?;
    Ok(rows
        .iter()
        .filter(|r| r.is_object())
        .map(|r| AgentEntry {
            id: text(r, "id"),
            session_id: text(r, "sessionId"),
            cwd: text(r, "cwd"),
            kind: text(r, "kind"),
            started_at: r.get("startedAt").and_then(Value::as_i64),
            name: text(r, "name"),
            state: text(r, "state"),
            status: text(r, "status"),
            waiting_for: text(r, "waitingFor"),
            needs: text(r, "needs"),
            pid: r.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()),
        })
        .collect())
}

pub fn parse_auth_status(json: &str) -> CliResult<AuthStatus> {
    let v: Value = serde_json::from_str(json).map_err(|e| CliError::Output(e.to_string()))?;
    Ok(AuthStatus {
        logged_in: v.get("loggedIn").and_then(Value::as_bool).unwrap_or(false),
        auth_method: text(&v, "authMethod"),
        api_provider: text(&v, "apiProvider"),
        config_directory: text(&v, "configDirectory").map(PathBuf::from),
        projects_directory: text(&v, "projectsDirectory").map(PathBuf::from),
    })
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::to_owned)
}

#[async_trait]
pub trait ClaudeCli: Send + Sync {
    async fn version(&self) -> CliResult<String>;
    async fn auth_status(&self) -> CliResult<AuthStatus>;
    async fn agents(&self, all: bool) -> CliResult<Vec<AgentEntry>>;
    async fn stop(&self, id: &ShortId) -> CliResult<()>;
    /// The `claude` this runs, for a command that has to start the same one in a terminal.
    fn binary(&self) -> Option<PathBuf> {
        None
    }
}

pub struct SystemCli {
    binary: PathBuf,
    env: Arc<RunEnv>,
}

struct Output {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn failure(&self) -> CliError {
        let message = if self.stderr.trim().is_empty() { &self.stdout } else { &self.stderr };
        CliError::Failed { code: self.code, stderr: tail(message) }
    }
}

impl SystemCli {
    pub fn new(binary: PathBuf, env: Arc<RunEnv>) -> Self {
        Self { binary, env }
    }

    async fn run(&self, args: &[&str]) -> CliResult<Output> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(args);
        self.env.apply(cmd.as_std_mut());
        // stdin must be closed: with it open, claude treats it as the prompt.
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
        let out = tokio::time::timeout(QUICK, child.wait_with_output()).await.map_err(|_| CliError::TimedOut)??;
        Ok(Output {
            ok: out.status.success(),
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    async fn succeed(&self, args: &[&str]) -> CliResult<Output> {
        let out = self.run(args).await?;
        if out.ok {
            Ok(out)
        } else {
            Err(out.failure())
        }
    }
}

fn tail(s: &str) -> String {
    let skip = s.chars().count().saturating_sub(STDERR_KEPT);
    s.chars().skip(skip).collect()
}

#[async_trait]
impl ClaudeCli for SystemCli {
    async fn version(&self) -> CliResult<String> {
        Ok(self.succeed(&["--version"]).await?.stdout.trim().to_owned())
    }

    async fn auth_status(&self) -> CliResult<AuthStatus> {
        // Signed out may exit non-zero while still printing the JSON.
        let out = self.run(&["auth", "status", "--json"]).await?;
        parse_auth_status(&out.stdout).map_err(|e| if out.ok { e } else { out.failure() })
    }

    async fn agents(&self, all: bool) -> CliResult<Vec<AgentEntry>> {
        let args: &[&str] = if all { &["agents", "--json", "--all"] } else { &["agents", "--json"] };
        parse_agents(&self.succeed(args).await?.stdout)
    }

    async fn stop(&self, id: &ShortId) -> CliResult<()> {
        self.succeed(&["stop", id.as_str()]).await.map(drop)
    }

    fn binary(&self) -> Option<PathBuf> {
        Some(self.binary.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/test-fixtures/agents/").to_owned() + name).unwrap()
    }

    #[test]
    fn short_ids_are_eight_lowercase_hex_and_nothing_path_like() {
        assert!(ShortId::parse("0123abcd").is_some());
        for bad in ["", "0123abc", "0123abcde", "0123ABCD", "../abcd1", "abcd/123", "abcd 123", "0123abc\n", "\u{e9}123abcd", "-rf00000"] {
            assert!(ShortId::parse(bad).is_none(), "{bad:?}");
        }
        assert_eq!(serde_json::to_string(&ShortId::parse("0123abcd").unwrap()).unwrap(), "\"0123abcd\"");
    }

    #[test]
    fn agents_fixture_from_2_1_286() {
        let rows = parse_agents(&fixture("agents-2.1.286.json")).unwrap();
        assert_eq!(rows.len(), 8);
        let working = &rows[0];
        assert_eq!(working.id.as_deref(), Some("1a2b3c4d"));
        assert_eq!(working.cwd.as_deref(), Some("/work/example/.claude/worktrees/ce-1-fix-login-9f3a"));
        assert_eq!((working.state.as_deref(), working.status.as_deref(), working.pid), (Some("working"), Some("busy"), Some(51001)));
        let question = &rows[1];
        assert_eq!((question.state.as_deref(), question.status.as_deref()), (Some("blocked"), Some("idle")));
        let permission = &rows[2];
        assert_eq!((permission.status.as_deref(), permission.waiting_for.as_deref()), (Some("waiting"), Some("permission prompt")));
        assert_eq!(rows[3].state.as_deref(), Some("done"));
        assert_eq!((rows[4].state.as_deref(), rows[4].pid), (Some("stopped"), None));
        assert_eq!((rows[5].state.as_deref(), rows[5].status.as_deref(), rows[5].pid), (Some("blocked"), None, None));
        let interactive = &rows[6];
        assert_eq!((interactive.kind.as_deref(), interactive.id.as_deref(), interactive.state.as_deref()), (Some("interactive"), None, None));
        for r in rows.iter().filter(|r| r.id.is_some()) {
            assert_eq!(&r.session_id.as_deref().unwrap()[..8], r.id.as_deref().unwrap(), "the short id is the session id's first eight characters");
        }
    }

    #[test]
    fn agents_tolerates_unknown_missing_and_mistyped_fields() {
        let rows = parse_agents(&fixture("agents-unknown.json")).unwrap();
        assert_eq!(rows.len(), 3, "non-objects are skipped");
        assert_eq!((rows[0].state.as_deref(), rows[0].status.as_deref()), (Some("paused-by-quota"), Some("throttled")));
        assert_eq!(rows[0].needs.as_deref(), Some("login required \u{2014} run /login"));
        assert_eq!(rows[1], AgentEntry { id: Some("adbecfd0".into()), kind: Some("background".into()), ..Default::default() });
        assert_eq!((rows[2].started_at, rows[2].pid, rows[2].state.clone()), (None, None, None));
        assert!(parse_agents("[]").unwrap().is_empty());
        assert!(parse_agents("{\"agents\":[]}").is_err());
        assert!(parse_agents("not json").is_err());
        assert!(parse_agents("").is_err());
    }

    #[test]
    fn auth_status_reads_only_what_is_needed() {
        let signed_in = parse_auth_status(
            r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"a@b.c","orgId":"o","configDirectory":"/home/x/.claude","projectsDirectory":"/home/x/.claude/projects"}"#,
        )
        .unwrap();
        assert!(signed_in.logged_in);
        assert_eq!(signed_in.config_directory.as_deref(), Some(std::path::Path::new("/home/x/.claude")));
        assert!(!format!("{signed_in:?}").contains("a@b.c"));
        let out = parse_auth_status(r#"{"loggedIn":false}"#).unwrap();
        assert!(!out.logged_in && out.config_directory.is_none());
        assert!(parse_auth_status("nope").is_err());
    }


    mod through_the_real_spawner {
        use super::*;

        const FAKE: &str = harness::testing::FAKE_CLAUDE;

        struct Rig {
            dir: PathBuf,
            cli: SystemCli,
        }

        impl Rig {
            fn new(tag: &str, scenario: &str) -> Self {
                let dir = std::env::temp_dir().join(format!("gossamr-runs-cli-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join("scenario");
                std::fs::write(&file, scenario).unwrap();
                let env = RunEnv::from_pairs([
                    ("PATH", "/usr/bin:/bin".to_string()),
                    ("HOME", dir.to_string_lossy().into_owned()),
                    ("FAKE_CLAUDE_SCENARIO", file.to_string_lossy().into_owned()),
                ]);
                Self { cli: SystemCli::new(PathBuf::from(FAKE), Arc::new(env)), dir }
            }
        }

        impl Drop for Rig {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        #[tokio::test]
        async fn version_and_auth() {
            let rig = Rig::new("basics", "version=2.1.286 (Claude Code)\n");
            assert_eq!(rig.cli.version().await.unwrap(), "2.1.286 (Claude Code)");
            let auth = rig.cli.auth_status().await.unwrap();
            assert!(auth.logged_in);
            assert_eq!(auth.config_directory.unwrap(), rig.dir.join("config"));
        }

        #[tokio::test]
        async fn signed_out_still_reports_its_config_directory() {
            let rig = Rig::new("signedout", "logged_in=0\n");
            let auth = rig.cli.auth_status().await.unwrap();
            assert!(!auth.logged_in);
            assert!(auth.config_directory.is_some());
        }

        #[tokio::test]
        async fn a_session_an_earlier_release_started_is_listed_and_stopped_by_its_short_id() {
            let rig = Rig::new("stop", "interactive=1\n");
            std::fs::write(rig.dir.join("sessions"), "a0000001\ta0000001-0000-4000-8000-000000000000\t/work/wt\tGossamr: CA-1 investigate\tworking\n").unwrap();
            let id = ShortId::parse("a0000001").unwrap();
            let listed = rig.cli.agents(false).await.unwrap();
            assert_eq!((listed[0].id.as_deref(), listed[0].pid), (Some("a0000001"), Some(4242)));
            assert_eq!(listed[1].kind.as_deref(), Some("interactive"));
            rig.cli.stop(&id).await.unwrap();
            assert!(rig.cli.agents(false).await.unwrap().iter().all(|e| e.id.as_deref() != Some("a0000001")), "stopped");
            assert_eq!(rig.cli.agents(true).await.unwrap()[0].state.as_deref(), Some("stopped"), "--all still lists it");
            let gone = rig.cli.stop(&ShortId::parse("a0000002").unwrap()).await.unwrap_err();
            assert!(gone.to_string().contains("No session a0000002"), "{gone}");
        }

        #[tokio::test]
        async fn a_binary_that_cannot_run_is_a_spawn_error() {
            let cli = SystemCli::new(PathBuf::from("/nonexistent/claude"), Arc::new(RunEnv::from_pairs([("PATH", "/usr/bin")])));
            assert!(matches!(cli.version().await, Err(CliError::Spawn(_))));
        }
    }
}
