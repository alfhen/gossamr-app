//! A signed-in account with a clone, a scripted `claude`, a mock harness its runs open on and a recording notifier, for
//! the run service's tests.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;

use crate::config::TerminalChoice;
use super::cli::ShortId;
use super::control::Terminal;
use super::env::RunEnv;
use super::repo::testing::{clone_with_origin, install_fake_git};
use super::service::RunService;
use super::testing::FakeCli;
use super::toolchain::{FixedToolchain, Toolchain, ToolchainError, ToolchainSource};
use super::tracker::{Attention, RunNotifier};
use crate::domain::fixtures::run_spec;
use crate::domain::{Run, RunSpec, RunState};
use crate::auth::Scope;
use crate::domain::ItemRef;
use crate::inbox::testing::{fixture_watching, fixture_watching_two_jira, Fixture};

#[derive(Default)]
pub struct Notices(pub Mutex<Vec<(String, Attention, RunState)>>);

impl RunNotifier for Notices {
    fn notify(&self, run: &Run, why: Attention) {
        self.0.lock().unwrap().push((run.id.clone(), why, run.state));
    }
}

#[derive(Default)]
pub struct Opened(pub Mutex<Vec<PathBuf>>, pub Mutex<Vec<TerminalChoice>>);

impl Terminal for Opened {
    fn open(&self, file: &Path, app: TerminalChoice) -> std::io::Result<()> {
        self.0.lock().unwrap().push(file.to_path_buf());
        self.1.lock().unwrap().push(app);
        Ok(())
    }
}

pub struct Rig {
    pub fx: Fixture,
    pub svc: Arc<RunService>,
    /// The harness the service opens its runs on unless a test gives it another: its agents work until stopped.
    pub served: super::link::served::Served,
    pub cli: Arc<FakeCli>,
    pub clone: PathBuf,
    pub notices: Arc<Notices>,
    pub opened: Arc<Opened>,
    pub changes: Arc<Mutex<Vec<String>>>,
}

pub async fn ready() -> Rig {
    ready_with(|svc| svc).await
}

/// `ready`, with the service tuned before it is shared.
pub async fn ready_with(tune: impl FnOnce(RunService) -> RunService) -> Rig {
    ready_on(fixture_watching(&["acme/webshop"]).await, tune).await
}

/// `ready_with` on a fixture of the caller's, such as one with GitHub routes scripted.
pub async fn ready_on(fx: Fixture, tune: impl FnOnce(RunService) -> RunService) -> Rig {
    ready_in(fx, &[], tune).await
}

/// `ready_on`, with more variables in the environment the scripted `claude` runs in.
pub async fn ready_in(fx: Fixture, login: &[(&str, String)], tune: impl FnOnce(RunService) -> RunService) -> Rig {
    let clone = fx.home.join("Gossamr/agents/acme/webshop");
    clone_with_origin(&clone, "https://github.com/acme/webshop.git");
    let clone = clone.canonicalize().unwrap();
    let cli = Arc::new(FakeCli::new());
    cli.with(|s| s.config_dir = fx.dir.join("claude-config"));
    let bin = install_fake_git(&fx.dir);
    let mut env = RunEnv::from_pairs([("PATH", format!("{}:/usr/bin:/bin", bin.display())), ("FAKE_GIT_LOG", fx.dir.join("git.log").to_string_lossy().into_owned())]);
    login.iter().for_each(|(key, value)| env.set(key, value.as_str()));
    let tools = FixedToolchain(Ok(Toolchain::new(cli.clone(), Arc::new(env))));
    let (notices, opened, changes) = (Arc::new(Notices::default()), Arc::new(Opened::default()), Arc::new(Mutex::new(Vec::new())));
    let seen = changes.clone();
    let served = super::link::served::Served::new(WORKS_UNTIL_STOPPED, 8);
    let harness = mock_harness(&fx.core, &served);
    let svc = RunService::new(
        fx.core.clone(),
        Arc::new(tools),
        Arc::new(move |id| seen.lock().unwrap().push(id.to_string())),
    )
    .with_notifier(notices.clone())
    .with_terminal(opened.clone())
    .with_home(fx.home.canonicalize().unwrap())
    .with_harness(harness);
    Rig { fx, svc: Arc::new(tune(svc)), served, cli, clone, notices, opened, changes }
}

/// Two Jira accounts, the first the primary, and a run on the second one's ticket that is launched and working.
pub async fn working_on_the_second_account() -> (Rig, Run, Scope) {
    let (fx, second) = fixture_watching_two_jira(&["acme/webshop"], Vec::new()).await;
    fx.core.adopt_instances().await;
    fx.core.set_instance_enabled("jira", false).await.unwrap();
    let rig = ready_on(fx, |svc| svc).await;
    let on_second = ItemRef { connection_id: second.connection_id.clone(), external_id: "BETA-1".into(), key: "BETA-1".into() };
    let queued = rig.fx.core.queue_test_run(rig.spec(1), Some(on_second)).await.unwrap();
    rig.fx.core.set_instance_enabled("jira", true).await.unwrap();
    assert_eq!(rig.fx.core.primary().await.unwrap().scope, rig.fx.scope);
    let launched = rig.svc.start_now(&queued.id).await.unwrap();
    let run = rig.until(&launched, "worked", |r| r.state == RunState::Working).await;
    assert_eq!((run.connection_id.as_str(), run.state), (second.connection_id.as_str(), RunState::Working));
    (rig, run, second)
}

/// Two Jira accounts, the first the primary, and a queued run in a workstream (with no ticket) of the second.
pub async fn queued_in_a_workstream_of_the_second_account() -> (Rig, Run, String, Scope) {
    let (fx, second) = fixture_watching_two_jira(&["acme/webshop"], Vec::new()).await;
    fx.core.adopt_instances().await;
    fx.core.set_instance_enabled("jira", false).await.unwrap();
    let rig = ready_on(fx, |svc| svc).await;
    let ws = rig.fx.core.open_workstream(&second, None, Some("Beta work".into())).await.unwrap().id;
    let queued = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws.clone()), ..rig.spec(1) }, None).await.unwrap();
    rig.fx.core.set_instance_enabled("jira", true).await.unwrap();
    assert_eq!(rig.fx.core.primary().await.unwrap().scope, rig.fx.scope);
    assert_eq!(queued.connection_id, second.connection_id);
    (rig, queued, ws, second)
}

impl Rig {
    pub fn spec(&self, n: u32) -> RunSpec {
        RunSpec { clone_path: self.clone.clone(), name: format!("eng-1-fix-cart-{n:04x}"), ..run_spec() }
    }

    /// Queued and started: its session opens on the harness.
    pub async fn launched(&self, n: u32) -> Run {
        let queued = self.fx.core.queue_test_run(self.spec(n), Some(self.fx.item("CA-1"))).await.unwrap();
        self.svc.start_now(&queued.id).await.unwrap()
    }

    /// Queued with the report paragraph asked for and launched; the service must have been built with `reporting` to offer the tools.
    pub async fn launched_reporting(&self, n: u32, kind: &str) -> Run {
        let queued = self.fx.core.queue_test_run(RunSpec { role: crate::domain::Role::parse(kind).unwrap(), report: true, ..self.spec(n) }, Some(self.fx.item("CA-1"))).await.unwrap();
        self.svc.start_now(&queued.id).await.unwrap()
    }

    /// Like `launched`, for a run of another kind on the ticket.
    pub async fn launched_as(&self, n: u32, kind: &str) -> Run {
        let queued = self.fx.core.queue_test_run(RunSpec { role: crate::domain::Role::parse(kind).unwrap(), ..self.spec(n) }, Some(self.fx.item("CA-1"))).await.unwrap();
        self.svc.start_now(&queued.id).await.unwrap()
    }

    /// A run with no ticket, started as an earlier release did to end as a draft ticket in the fixture's first project.
    pub async fn launched_ticketless(&self, n: u32) -> Run {
        let project = self.fx.core.containers_in(&self.fx.scope).await.unwrap()[0].container_ref.clone();
        let spec = RunSpec { earlier: crate::domain::LegacySpec { project: Some(project), ..Default::default() }, ..self.spec(n) };
        let queued = self.fx.core.queue_test_run(spec, None).await.unwrap();
        self.svc.start_now(&queued.id).await.unwrap()
    }

    /// Like `launched`, for a run in a workstream opened on the ticket; with the workstream's id.
    pub async fn launched_in_workstream(&self, n: u32) -> (Run, String) {
        let ws = self.fx.core.open_workstream(&self.fx.scope, Some(self.fx.item("CA-1")), None).await.unwrap();
        let queued = self.fx.core.queue_test_run(RunSpec { workstream: Some(ws.id.clone()), ..self.spec(n) }, Some(self.fx.item("CA-1"))).await.unwrap();
        (self.svc.start_now(&queued.id).await.unwrap(), ws.id)
    }

    /// Like `launched_in_workstream`, for a run put working on a session as `as_working` does.
    pub async fn working_in_workstream(&self, n: u32) -> (Run, String) {
        let ws = self.fx.core.open_workstream(&self.fx.scope, Some(self.fx.item("CA-1")), None).await.unwrap();
        let queued = self.fx.core.queue_test_run(RunSpec { workstream: Some(ws.id.clone()), ..self.spec(n) }, Some(self.fx.item("CA-1"))).await.unwrap();
        (self.as_working(&queued).await, ws.id)
    }

    /// What the person did to runs, as workstream `ws`'s audit has it: action, run id and detail.
    pub async fn run_actions(&self, ws: &str) -> Vec<(String, Option<String>, Option<String>)> {
        let events = self.fx.core.workstream_events(&self.fx.scope, ws).await.unwrap();
        events.into_iter().filter(|e| e.action.starts_with("run_") && e.action != "agent_started").map(|e| (e.action, e.run_id, e.detail)).collect()
    }

    pub async fn queued(&self, n: u32) -> Run {
        self.fx.core.queue_test_run(self.spec(n), Some(self.fx.item("CA-1"))).await.unwrap()
    }

    pub async fn get(&self, run: &Run) -> Run {
        self.fx.core.run(&run.id).await.unwrap().unwrap()
    }

    pub async fn set(&self, run: &Run, f: impl FnOnce(&mut Run)) -> Run {
        let mut run = self.get(run).await;
        f(&mut run);
        self.fx.core.save_run(&run).await.unwrap();
        run
    }

    /// `run` bound to a harness session and working, as the event consumer leaves a run whose session started. No
    /// harness serves the session: for tests of what reads runs, not of what drives them.
    pub async fn as_working(&self, run: &Run) -> Run {
        self.set(run, |r| {
            r.state = RunState::Working;
            r.harness_session = Some(format!("hs-{}", r.id));
            r.launched_at.get_or_insert_with(Utc::now);
        })
        .await
    }

    /// `run` done with `answer` as its last message, as the event consumer leaves a run whose session finished.
    pub async fn as_done(&self, run: &Run, answer: &str) -> Run {
        let answer = super::tracker::cleaned_answer(answer);
        self.set(run, |r| {
            let now = Utc::now();
            r.state = RunState::Done;
            r.result_complete = answer.is_some();
            r.result = answer;
            (r.ended_at, r.last_progress_at) = (Some(now), now);
        })
        .await
    }

    pub fn noticed(&self) -> Vec<(Attention, RunState)> {
        self.notices.0.lock().unwrap().iter().map(|(_, why, state)| (*why, *state)).collect()
    }

    pub async fn poll(&self) {
        self.svc.poll_at(Utc::now()).await;
    }
}

/// A run set up before agents moved to the work folder: its clone is the person's own, in `~/Code`.
pub fn legacy_clone(fx: &Fixture) -> PathBuf {
    let clone = fx.home.join("Code/webshop");
    clone_with_origin(&clone, "https://github.com/acme/webshop.git");
    clone.canonicalize().unwrap()
}

impl Rig {
    /// Queued with the clone of a run an earlier release set up.
    pub async fn queued_legacy(&self, n: u32) -> Run {
        let legacy = legacy_clone(&self.fx);
        let run = self.queued(n).await;
        self.set(&run, |r| {
            r.spec.clone_path = legacy.clone();
            r.expected_worktree = r.spec.worktree();
        })
        .await
    }

    /// `launched`, then moved to a clone in `~/Code` as if an earlier release had set it up.
    pub async fn launched_legacy(&self, n: u32) -> Run {
        let legacy = legacy_clone(&self.fx);
        let run = self.launched(n).await;
        self.set(&run, |r| {
            r.spec.clone_path = legacy.clone();
            r.expected_worktree = r.spec.worktree();
        })
        .await
    }
}

/// A service whose toolchains say their instance is on `driver`, so runs take that driver's path.
pub fn driven(driver: crate::connections::Driver) -> impl FnOnce(RunService) -> RunService {
    move |mut svc| {
        svc.tools = Arc::new(Driven { inner: svc.tools.clone(), driver });
        svc
    }
}

struct Driven {
    inner: Arc<dyn ToolchainSource>,
    driver: crate::connections::Driver,
}

#[async_trait::async_trait]
impl ToolchainSource for Driven {
    async fn get(&self) -> Result<Toolchain, ToolchainError> {
        self.inner.get().await.map(|tc| Toolchain { driver: self.driver, ..tc })
    }

    async fn for_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        self.inner.for_instance(id).await.map(|tc| Toolchain { driver: self.driver, ..tc })
    }

    async fn observe_instance(&self, id: &str) -> Result<Toolchain, ToolchainError> {
        self.inner.observe_instance(id).await.map(|tc| Toolchain { driver: self.driver, ..tc })
    }
}

/// The default Claude and a second login, each with its own scripted `claude`.
pub struct TwoLogins {
    pub default: Toolchain,
    pub second: Toolchain,
    /// The instance whose toolchain can't be built, if any.
    pub broken: Option<&'static str>,
    /// The instance that is turned off: it can be watched but not launched on.
    pub off: std::sync::Mutex<Option<&'static str>>,
}

impl TwoLogins {
    /// Turns the instance `off` on or off from now on.
    pub fn set_off(&self, off: Option<&'static str>) {
        *self.off.lock().unwrap() = off;
    }
}

#[async_trait::async_trait]
impl super::toolchain::ToolchainSource for TwoLogins {
    async fn get(&self) -> Result<Toolchain, super::toolchain::ToolchainError> {
        self.for_instance("claude").await
    }

    async fn for_instance(&self, id: &str) -> Result<Toolchain, super::toolchain::ToolchainError> {
        if *self.off.lock().unwrap() == Some(id) {
            return Err(super::toolchain::ToolchainError::Unusable { reason: crate::model_choice::Reason::Off, name: id.into() });
        }
        self.observe_instance(id).await
    }

    async fn observe_instance(&self, id: &str) -> Result<Toolchain, super::toolchain::ToolchainError> {
        if self.broken == Some(id) {
            return Err(super::toolchain::ToolchainError::UnknownInstance(id.into()));
        }
        match id {
            "claude" => Ok(self.default.clone()),
            "claude_2" => Ok(self.second.clone()),
            other => Err(super::toolchain::ToolchainError::UnknownInstance(other.into())),
        }
    }
}

/// A service over `fx`'s data that also knows a second login, `claude_2`, run by its own scripted `claude`.
pub fn with_second_login(fx: &Fixture, default_cli: &Arc<FakeCli>) -> (RunService, Arc<FakeCli>) {
    with_second_login_where(fx, default_cli, None)
}

/// Like `with_second_login`, but the toolchain of the instance `broken` fails as if it had been removed.
pub fn with_second_login_where(fx: &Fixture, default_cli: &Arc<FakeCli>, broken: Option<&'static str>) -> (RunService, Arc<FakeCli>) {
    let (svc, second, _) = with_logins(fx, default_cli, broken, None);
    (svc, second)
}

/// Like `with_second_login`, but the instance `off` is turned off.
pub fn with_login_off(fx: &Fixture, default_cli: &Arc<FakeCli>, off: &'static str) -> (RunService, Arc<FakeCli>) {
    let (svc, second, _) = with_logins(fx, default_cli, None, Some(off));
    (svc, second)
}

/// Like `with_login_off`, with the handle that turns the login back on.
pub fn with_login_switch(fx: &Fixture, default_cli: &Arc<FakeCli>, off: &'static str) -> (RunService, Arc<FakeCli>, Arc<TwoLogins>) {
    with_logins(fx, default_cli, None, Some(off))
}

fn with_logins(fx: &Fixture, default_cli: &Arc<FakeCli>, broken: Option<&'static str>, off: Option<&'static str>) -> (RunService, Arc<FakeCli>, Arc<TwoLogins>) {
    let second_cli = Arc::new(FakeCli::new());
    second_cli.with(|s| s.config_dir = fx.dir.join("claude-config-2"));
    let bin = install_fake_git(&fx.dir);
    let env = Arc::new(RunEnv::from_pairs([("PATH", format!("{}:/usr/bin:/bin", bin.display())), ("FAKE_GIT_LOG", fx.dir.join("git.log").to_string_lossy().into_owned())]));
    let second = Toolchain::for_login(second_cli.clone(), env.clone(), "claude_2", "Claude personal", None);
    let tools = Arc::new(TwoLogins { default: Toolchain::new(default_cli.clone(), env), second, broken, off: std::sync::Mutex::new(off) });
    let svc = RunService::new(fx.core.clone(), tools.clone(), Arc::new(|_| {})).with_home(fx.home.canonicalize().unwrap());
    (svc, second_cli, tools)
}

/// A run working on `claude_2` as session `abc12345`, listed only by that login's `claude`, and a service over both logins that tracks it. With `off`, `claude_2` is turned off.
pub async fn working_on_second_login(rig: &Rig, off: bool) -> (RunService, Arc<FakeCli>, Run) {
    let (svc, second) = if off { with_login_off(&rig.fx, &rig.cli, "claude_2") } else { with_second_login(&rig.fx, &rig.cli) };
    let run = start_on_second_login(rig, &svc, &second).await;
    (svc, second, run)
}

/// Puts a run working on `claude_2` as session `abc12345` into `second`'s list, tracked by `svc`.
pub async fn start_on_second_login(rig: &Rig, svc: &RunService, second: &Arc<FakeCli>) -> Run {
    let queued = rig.queued(1).await;
    let session = FakeCli::session("abc12345", &queued.expected_worktree);
    let run = rig
        .set(&queued, |r| {
            r.runs_on = Some(crate::model_choice::ModelChoice { instance_id: "claude_2".into(), model: "default".into(), effort: None });
            r.state = RunState::Working;
            r.short_id = ShortId::parse("abc12345");
            r.session_id = session.session_id.clone();
        })
        .await;
    second.with(|s| s.sessions.push(session));
    let _ = svc;
    run
}

/// A mock agent that takes its brief and works until it is stopped.
pub const WORKS_UNTIL_STOPPED: &str = r#"{"prompt": null}
{"say": "Working."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

/// The link to `served`, the mock harness in the test's own process, for a service over `core` to open its runs on.
pub fn mock_harness(core: &Arc<crate::inbox::Core>, served: &super::link::served::Served) -> super::on_harness::OnHarness {
    let direct = Arc::new(super::link::served::Direct { dir: served.dir.clone(), token: served.token.clone() });
    let link = super::link::Link::start(core.clone(), direct, Arc::new(super::link::NoTools), Arc::new(super::tracker::NoNotices), Arc::new(|_| {}));
    super::on_harness::OnHarness { link: Arc::new(link), provider: super::on_harness::MOCK.into() }
}

/// How many sessions `served` has opened.
pub async fn sessions_on(served: &super::link::served::Served) -> usize {
    served.client().await.call(harness::api::Op::Sessions).await.unwrap().as_array().map_or(0, Vec::len)
}

impl Rig {
    /// How many sessions the rig's own harness opened.
    pub async fn launches(&self) -> usize {
        sessions_on(&self.served).await
    }

    /// The model the newest session on the rig's own harness was opened with.
    pub async fn last_model(&self) -> Option<String> {
        let listed = self.served.client().await.call(harness::api::Op::Sessions).await.unwrap();
        let newest = listed.as_array().unwrap().iter().max_by_key(|row| row["created_ms"].as_i64()).cloned().expect("a session");
        newest["model"].as_str().map(str::to_owned)
    }

    /// `run` once `ok` holds of it, as the harness's events move it.
    pub async fn until(&self, run: &Run, what: &str, ok: impl Fn(&Run) -> bool) -> Run {
        let deadline = std::time::Instant::now() + super::link::served::WAIT;
        loop {
            let now = self.get(run).await;
            if ok(&now) {
                return now;
            }
            assert!(std::time::Instant::now() < deadline, "run {} never {what}: {:?}", run.id, now.state);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}
