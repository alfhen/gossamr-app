//! Starts queued runs and finds the ones a restart interrupted.
//!
//! Pip's start committed a `Queued` run (`Core::commit_pip_run`); everything here belongs to that run. A launch that
//! fails leaves the run `Failed` with the reason, and nothing is retried on its own. A run over the cap is not
//! a failure: it stays `Queued`, waiting for a slot, and `launch_waiting` starts it once one frees. A launch opens the
//! run's session on the harness, which binds the run to it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::redact::redact;
use super::failure::Failure;
use super::launcher::RunLauncher;
use super::consumer::is_wave;
use super::fresh::is_work_path;
use super::repo::{origin_matches, CommitIdentity, Git};
use super::toolchain::{Toolchain, ToolchainSource};
use self::choice::{Blocked, Target};
pub(super) use self::choice::waiting_words;
use super::control::{MacTerminal, Terminal};
use super::tracker::{Attention, NoNotices, RunNotifier};
use crate::config::{AgentSettings, AppConfig};
use crate::connections::Driver;
use crate::domain::{Actor, Run, RunEvent, RunQuery, RunState};
use crate::error::{Error, Result};
use crate::inbox::Core;

pub const MAX_CONCURRENT: usize = 3;

/// Why a queued run waits while another run's start holds the launch lock.
pub const BEHIND_A_START: &str = "Waits while another agent starts";
/// Why a queued run waits while something else holds the launch lock: an answer, a message, a stop or a clean-up.
pub const BEHIND_AN_ACTION: &str = "Waits for another agent's action";
/// Why a queued run waits behind runs approved before it, which take the next free slot.
pub const BEHIND_EARLIER: &str = "Waits for a slot: runs approved before it go first";
/// Why a queued run waits while its repository's clone is made or fetched into for another run.
pub const BEHIND_A_CLONE: &str = "Waits while its repository's clone is made";

/// Why a queued run waits when as many agents run as Settings allows, or more, after the limit was lowered.
pub fn at_the_cap(live: usize, cap: usize) -> String {
    let agents = |n: usize| if n == 1 { "1 agent is".to_owned() } else { format!("{n} agents are") };
    match live > cap {
        _ if cap == 0 => "Waits for a slot: Settings allows no agents to run".to_owned(),
        true => format!("Waits for a slot: {} running, and Settings allows {cap}", agents(live)),
        false => format!("Waits for a slot: {} running, as many as Settings allows", agents(live)),
    }
}

pub struct RunService {
    pub(super) core: Arc<Core>,
    pub(super) tools: Arc<dyn ToolchainSource>,
    /// Held from the cap check to the end of the launch, so two approvals can't both pass the cap. The tracker takes
    /// it while it writes runs, so a poll never overwrites a launch half-recorded. It is `Core`'s lock, which removing a
    /// provider instance also takes.
    pub(super) launching: Arc<tokio::sync::Mutex<()>>,
    /// Recovery runs at startup and again after sign-in; two passes must not act on the same run.
    pub(super) recovery: tokio::sync::Mutex<()>,
    /// Runs whose worktree is being removed, so two requests can't both remove one.
    pub(super) cleaning: Mutex<HashSet<String>>,
    /// One lock per repository (lower case), held while its clone in `~/Gossamr/agents` is made or fetched into.
    repo_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// When each repository was last fetched into, so launches close together fetch once.
    fetched: Mutex<HashMap<String, Instant>>,
    pub(super) changed: Arc<dyn Fn(&str) + Send + Sync>,
    pub(super) notifier: Arc<dyn RunNotifier>,
    /// Which workstreams already told the person they wait on them, and the finished runs not yet told.
    pub(super) notices: Mutex<super::notices::Board>,
    pub(super) terminal: Arc<dyn Terminal>,
    pub(super) home: Option<PathBuf>,
    pub(super) settings: Mutex<AgentSettings>,
    /// Wakes the tracker when the window gains focus.
    pub focus: tokio::sync::Notify,
    /// When this service was made, so recovery can tell a slot wait from before a restart from one of this session's.
    pub(super) started_at: DateTime<Utc>,
    /// Set once the app has a harness: Claude and Codex runs open sessions there from then on.
    pub(super) harness: Option<super::on_harness::OnHarness>,
    /// How long the carry on after a harness start waits for the app to catch up, once the harness answers.
    pub(super) catch_up: Duration,
    /// When this app last opened Terminal on each run's session, and how long a take back waits after that: Terminal
    /// may take seconds to start its `claude`, which no check sees before it has.
    pub(super) opened_terminal: Mutex<HashMap<String, Instant>>,
    /// Held by Open in Terminal and by a take back of the same run, so neither reads the session while the other
    /// changes it: Terminal never opens beside the agent a take back starts.
    pub(super) handing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(super) terminal_grace: Duration,
    /// The agent-pr-pipeline plugin a wave runs, when a test names it; otherwise the wave's login says where it is.
    pub(super) pipeline_root: Option<PathBuf>,
    /// While set, a wave's clean-up of its ended calls waits, as one git is slow to end does.
    #[cfg(test)]
    pub wave_cleanups_held: std::sync::atomic::AtomicBool,
}

fn claude_error(why: Failure) -> Error {
    Error::Claude(why.to_string())
}

impl RunService {
    pub fn new(core: Arc<Core>, tools: Arc<dyn ToolchainSource>, changed: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        Self {
            launching: core.launching.clone(),
            core,
            tools,
            recovery: tokio::sync::Mutex::new(()),
            cleaning: Mutex::new(HashSet::new()),
            repo_locks: Mutex::new(HashMap::new()),
            fetched: Mutex::new(HashMap::new()),
            changed,
            notifier: Arc::new(NoNotices),
            notices: Mutex::new(Default::default()),
            terminal: Arc::new(MacTerminal),
            home: dirs::home_dir(),
            settings: Mutex::new(AgentSettings { max_runs: MAX_CONCURRENT, ..AgentSettings::default() }),
            focus: tokio::sync::Notify::new(),
            started_at: Utc::now(),
            harness: None,
            catch_up: super::on_harness::CATCH_UP_TAKES_UP_TO,
            opened_terminal: Mutex::new(HashMap::new()),
            handing: Mutex::new(HashMap::new()),
            terminal_grace: super::on_harness::TERMINAL_STARTS_WITHIN,
            pipeline_root: None,
            #[cfg(test)]
            wave_cleanups_held: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub fn with_pipeline_root(mut self, root: PathBuf) -> Self {
        self.pipeline_root = Some(root);
        self
    }

    #[cfg(test)]
    pub fn with_terminal(mut self, terminal: Arc<dyn Terminal>) -> Self {
        self.terminal = terminal;
        self
    }

    #[cfg(test)]
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = Some(home);
        self
    }

    /// The launch lock, for a test that holds it while something else runs.
    #[cfg(test)]
    pub(crate) fn launching_lock(&self) -> &tokio::sync::Mutex<()> {
        &self.launching
    }

    pub fn with_notifier(mut self, notifier: Arc<dyn RunNotifier>) -> Self {
        self.notifier = notifier;
        self
    }

    pub fn with_settings(self, settings: AgentSettings) -> Self {
        let settings = settings.clamped();
        *self.settings.lock().expect("settings lock poisoned") = settings;
        if let Some(on) = &self.harness {
            on.link.set_permissions(settings.permissions);
        }
        self
    }

    #[cfg(test)]
    pub fn with_cap(self, cap: usize) -> Self {
        self.settings.lock().expect("settings lock poisoned").max_runs = cap;
        self
    }

    #[cfg(test)]
    pub fn with_catch_up(mut self, catch_up: Duration) -> Self {
        self.catch_up = catch_up;
        self
    }

    #[cfg(test)]
    pub fn with_terminal_grace(mut self, grace: Duration) -> Self {
        self.terminal_grace = grace;
        self
    }

    /// Resolves when an agent has put up a question, so the tracker can look at its run at once.
    pub async fn question_asked(&self) {
        self.core.asks().opened().await;
    }

    /// Finds the default CLI and reads the shell environment now, so the first approval doesn't wait for it.
    pub async fn warm(&self) {
        let _ = self.tools.get().await;
    }

    pub(super) fn update_config(&self, change: impl FnOnce(&mut AppConfig)) -> Result<()> {
        AppConfig::update(&self.core.data_dir(), change)
    }

    pub(super) async fn load(&self, id: &str) -> Result<Run> {
        self.core.run(id).await?.ok_or_else(|| Error::Proposal("that run no longer exists".into()))
    }

    pub(super) async fn store(&self, run: &Run) -> Result<()> {
        self.core.save_run(run).await?;
        (self.changed)(&run.connection_id);
        Ok(())
    }

    pub(super) async fn fail(&self, run: &mut Run, why: &Failure) -> Result<()> {
        let now = Utc::now();
        run.state = RunState::Failed;
        run.error = Some(redact(&why.to_string()));
        run.failure = Some(why.into());
        run.ended_at = Some(now);
        run.last_progress_at = now;
        self.store(run).await?;
        self.notify_run(run, Attention::Failed);
        Ok(())
    }

    /// The runs going on the harness besides `run`.
    pub(super) async fn live_elsewhere(&self, run: &Run) -> usize {
        self.going().await.iter().filter(|r| r.id != run.id).count()
    }

    /// The runs whose sessions are going on the harness, in every account.
    pub(super) async fn going(&self) -> Vec<Run> {
        let going = RunQuery { states: Some(vec![RunState::Launching, RunState::Working, RunState::NeedsAnswer, RunState::NeedsPermission]), ..RunQuery::default() };
        self.core.runs_list(&going).await.map_or_else(|_| Vec::new(), |runs| runs.into_iter().filter(|r| r.harness_session.is_some()).collect())
    }

    /// Everything that can be known to be wrong before a session is spawned. Cheap checks first.
    async fn check(&self, run: &Run, tc: &Toolchain) -> std::result::Result<(), Failure> {
        let spec = &run.spec;
        spec.validate().map_err(|e| Failure::Invalid(e.to_string()))?;
        let home = self.fresh_home().ok_or_else(|| Failure::NoClone("Gossamr can't find your home folder.".into()))?;
        if !is_work_path(&home, &spec.repo, &spec.clone_path) {
            return Err(Failure::OutsideWorkFolder { path: spec.clone_path.clone() });
        }
        self.core.require_watched_repo(&spec.repo).map_err(|e| Failure::Invalid(e.to_string()))?;
        if spec.pr.is_some() {
            self.core.review_current(spec).await.map_err(|e| Failure::Invalid(e.to_string()))?;
        }
        let live = self.live_elsewhere(run).await;
        if live >= self.cap() {
            return Err(Failure::CapReached(live));
        }
        if let Some(host) = self.core.agents_server().filter(|_| self.harness.is_some()) {
            return self.ready_on_server(run, tc, &host).await;
        }
        let clone = &spec.clone_path;
        if !(clone.is_dir() && clone.join(".git").exists()) {
            return Err(Failure::NoClone(format!("{} isn't a git clone any more", clone.display())));
        }
        if clone.canonicalize().ok().as_ref() != Some(clone) {
            return Err(Failure::NoClone(format!("{} isn't its real path any more", clone.display())));
        }
        match super::toolchain::git(tc.env.clone()).origin_or_why(clone).await {
            Ok(url) if origin_matches(&url, &spec.repo) => {}
            Ok(_) => return Err(Failure::NoClone(format!("{} isn't a clone of {}: its origin is another repository", clone.display(), spec.repo))),
            Err(why) => return Err(Failure::NoClone(format!("Git couldn't read the origin of {} ({why})", clone.display()))),
        }
        tc.preflight().await
    }

    /// On your server the clone and the login are the server's: its harness makes the clone and says how the run's
    /// login stands there, and nothing of this Mac is checked.
    async fn ready_on_server(&self, run: &Run, tc: &Toolchain, host: &str) -> std::result::Result<(), Failure> {
        let config = crate::config::AppConfig::load(&self.core.data_dir());
        let login = config.providers.iter().find(|p| p.id == run.instance_id()).and_then(|p| p.config.config_dir.clone());
        let seen = self.core.server_standing(tc.driver, login.as_deref(), host).await;
        match seen.state {
            crate::probe::State::Ready => Ok(()),
            _ => Err(Failure::Harness(format!("the login {} isn't ready. {}", tc.instance_name, seen.message))),
        }
    }

    /// Runs the launch for a run that has been checked eligible. Returns with the run `Launching` or `Failed`, and no
    /// longer waiting for a slot either way.
    async fn spawn(&self, run: &mut Run) -> Result<bool> {
        let Target { tc, model } = match self.launch_target(run).await {
            Ok(target) => target,
            Err(Blocked::Waits(words)) => {
                self.wait_for_choice(run, words).await?;
                return Ok(false);
            }
            Err(Blocked::Fails(why)) => {
                self.fail(run, &why).await?;
                return Ok(true);
            }
        };
        run.slot_wait_since = None;
        run.wait_reason = None;
        run.queue_reason = None;
        if let Err(why) = self.check(run, &tc).await {
            self.fail(run, &why).await?;
            return Ok(true);
        }
        let now = Utc::now();
        run.state = RunState::Launching;
        run.launched_at = Some(now);
        run.last_progress_at = now;
        run.error = None;
        run.failure = None;
        run.ended_at = None;
        self.store(run).await?;
        // The harness keeps its own limit, and a session past it waits there in order.
        if let Err(why) = self.open_on_harness(run, model, tc.driver).await? {
            self.fail(run, &why).await?;
        }
        Ok(true)
    }

    /// Starts a queued run, or with `retry` a failed one that never got a session. Returns whether it launched: a queued
    /// run over the cap is left queued, waiting for a slot, and a retry over the cap fails for it as before.
    async fn start(&self, run_id: &str, retry: bool) -> Result<(Run, bool)> {
        let prepared = match self.load(run_id).await {
            Ok(listed) if Self::startable(&listed, retry) => self.prepare(&listed).await,
            _ => Ok(None),
        };
        let _turn = self.take_launch_lock(run_id).await;
        let mut run = self.load(run_id).await?;
        if !Self::startable(&run, retry) {
            return Ok((run, false));
        }
        let who = match prepared {
            Ok(who) => who,
            Err(why) => {
                self.fail(&mut run, &why).await?;
                return Ok((run, true));
            }
        };
        self.settle_clone_path(&mut run).await?;
        // Starting a run an earlier release queued on its own is the person's approval of it; without this, one sent to
        // wait for a slot would never pass `workstream_runs`.
        if run.unapproved_auto_start.take().is_some() {
            self.store(&run).await?;
        }
        // A free slot goes to the runs already waiting for one first, in approval order; `launch_waiting` starts them.
        if !retry {
            if let Some(why) = self.why_no_slot(&run).await {
                self.wait_for_slot(&mut run, why).await?;
                return Ok((run, false));
            }
        }
        self.record_identity(&mut run, who).await?;
        if !retry && self.held_for_clone(&mut run).await? {
            return Ok((run, false));
        }
        let launched = self.spawn(&mut run).await?;
        Ok((run, launched))
    }

    /// A queued run, or with `retry` a failed one that never got a session.
    fn startable(run: &Run, retry: bool) -> bool {
        if retry {
            // A run that opened a harness session keeps it: a second open would leave one no run can reach.
            run.state == RunState::Failed && run.short_id.is_none() && run.harness_session.is_none()
        } else {
            run.state == RunState::Queued
        }
    }

    /// Whether the run's clone doesn't exist yet and is being made right now, in which case the run stays queued and
    /// the next `launch_waiting` finds it, after the clone has ended.
    async fn held_for_clone(&self, run: &mut Run) -> Result<bool> {
        if run.spec.clone_path.symlink_metadata().is_ok() || !self.clone_busy(&run.spec.repo) {
            return Ok(false);
        }
        self.wait_for_slot(run, BEHIND_A_CLONE.into()).await?;
        Ok(true)
    }

    /// Whether a run approved before `run` is waiting for a slot and may start, so it has the next one. Called under
    /// the launch lock.
    async fn waits_behind(&self, run: &Run) -> bool {
        let Ok(queued) = self.core.runs_list(&RunQuery { states: Some(vec![RunState::Queued]), ..RunQuery::default() }).await else { return false };
        for other in queued.iter().filter(|r| r.id != run.id && r.slot_wait_since.is_some() && (r.queued_at, &r.id) < (run.queued_at, &run.id)) {
            if other.spec.workstream.is_none() || self.workstream_runs(other).await {
                return true;
            }
        }
        false
    }

    /// `start` for a freshly approved or queued run; one left waiting behind earlier runs gets its turn through
    /// `launch_waiting`, which starts them in approval order once the start has let go of the launch lock.
    async fn start_in_line(&self, run_id: &str) -> Result<(Run, bool)> {
        let (run, launched) = self.start(run_id, false).await?;
        if launched || run.state != RunState::Queued || run.slot_wait_since.is_none() {
            return Ok((run, launched));
        }
        let started = self.launch_waiting().await?;
        let launched = started.contains(&run.id);
        Ok((self.load(run_id).await?, launched))
    }

    /// Marks a freshly queued run as waiting for a slot when it will have to wait for one, before the launcher gets to
    /// it, so the approval can say so. The launch checks again under the lock. While another run's start holds the
    /// lock, the run is returned as it is: Pip's start never waits on another agent's.
    pub async fn note_slot_wait(&self, run_id: &str) -> Result<Run> {
        let Ok(_turn) = self.launching.try_lock() else {
            // Read only, since nothing writes the run without the lock: what to say now, kept when the launch gets it.
            let mut run = self.load(run_id).await?;
            if run.state == RunState::Queued && run.wait_reason.is_none() {
                let why = self.why_no_slot(&run).await;
                run.queue_reason = Some(why.unwrap_or_else(|| self.core.lock_holder_words().into()));
            }
            return Ok(run);
        };
        let mut run = self.load(run_id).await?;
        if run.state == RunState::Queued {
            if let Some(why) = self.why_no_slot(&run).await {
                self.wait_for_slot(&mut run, why).await?;
            }
        }
        Ok(run)
    }

    /// Why `run` can't have a slot now: as many agents run as Settings allows, or a run approved before it is waiting
    /// for the next one. Called under the launch lock.
    async fn why_no_slot(&self, run: &Run) -> Option<String> {
        let live = self.live_elsewhere(run).await;
        if live >= self.cap() {
            return Some(at_the_cap(live, self.cap()));
        }
        self.waits_behind(run).await.then(|| BEHIND_EARLIER.into())
    }

    /// Takes the launch lock for `run_id`'s start. While another start holds it, the run is shown as waiting for that
    /// one, so a start that takes long never leaves the queue with no reason.
    pub(super) async fn take_launch_lock(&self, run_id: &str) -> crate::inbox::StartTurn<'_> {
        if let Ok(turn) = self.launching.try_lock() {
            return self.core.as_start(turn);
        }
        let held = self.core.hold_back(run_id);
        if let Ok(run) = self.load(run_id).await {
            (self.changed)(&run.connection_id);
        }
        let turn = self.core.as_start(self.launching.lock().await);
        drop(held);
        if let Ok(run) = self.load(run_id).await {
            (self.changed)(&run.connection_id);
        }
        turn
    }

    /// Keeps a queued run queued, marked as waiting for a slot from the first time it was, and says `why`.
    async fn wait_for_slot(&self, run: &mut Run, why: String) -> Result<()> {
        if run.slot_wait_since.is_none() || run.wait_reason.is_some() || run.queue_reason.as_deref() != Some(why.as_str()) {
            run.slot_wait_since.get_or_insert_with(Utc::now);
            run.wait_reason = None;
            run.queue_reason = Some(why);
            self.store(run).await?;
        }
        Ok(())
    }

    /// For a run that is queued, as after a restart. Over the cap it is left waiting for a slot and returned as it is;
    /// any state but queued is refused.
    pub async fn start_now(&self, run_id: &str) -> Result<Run> {
        match self.start_in_line(run_id).await? {
            (run, true) => Ok(run),
            (run, false) if run.state == RunState::Queued => Ok(run),
            (run, false) => Err(Error::Proposal(format!("This run is {}, so it can't be started.", run.state.as_str()))),
        }
    }

    /// Starts the runs that wait, in approval order (`queued_at`, then id), while fewer than the cap are live: queued
    /// runs in a workstream that is open and not paused, and runs in no workstream a person approved over the cap or whose choice can't run yet. The
    /// rest stay queued, never failed for the cap: one the cap keeps out is marked as waiting for a slot, and a paused
    /// workstream's is skipped.
    ///
    /// Each start takes the launch lock itself, and tokio's mutex isn't re-entrant, so this is only ever called with no
    /// lock held: from the supervisor's own task, after the tracker's poll returns, and after a stop has freed a slot.
    /// The cap is checked again under that lock, which also orders it against an answer: `answer` holds the lock from
    /// the stop through its settle to the wake, with the answered run marked terminal in the index in between, so a
    /// waiting run can't take that run's slot while it settles. Returns the ids it started.
    pub async fn launch_waiting(&self) -> Result<Vec<String>> {
        let mut queued = self.core.runs_list(&RunQuery { states: Some(vec![RunState::Queued]), ..RunQuery::default() }).await?;
        queued.retain(|r| r.spec.workstream.is_some() || r.slot_wait_since.is_some() || r.wait_reason.is_some());
        queued.sort_by(|a, b| (a.queued_at, &a.id).cmp(&(b.queued_at, &b.id)));
        let mut started = Vec::new();
        for run in queued {
            match self.start_waiting(&run.id).await {
                Ok(true) => started.push(run.id),
                Ok(false) => {}
                Err(e) => eprintln!("couldn't start waiting run {}: {e}", run.id),
            }
        }
        Ok(started)
    }

    /// Whether the workstream `run` belongs to is open and not paused, as the run's own connection has it, and the run
    /// isn't one no one approved.
    async fn workstream_runs(&self, run: &Run) -> bool {
        let Some(ws) = run.spec.workstream.as_deref().filter(|_| run.unapproved_auto_start.is_none()) else { return false };
        let Ok(scope) = self.core.scope_of(&run.connection_id).await else { return false };
        let Ok(Some(v)) = self.core.workstream(&scope, ws).await else { return false };
        v.workstream.closed_at.is_none() && v.workstream.paused_reason.is_none()
    }

    /// `start` for a waiting run: under the launch lock it is checked again that it is still queued, that its workstream
    /// isn't paused (or, in no workstream, that it is still waiting for a slot) and that there is room under the cap;
    /// otherwise it is left as it is, marked as waiting for a slot when the cap is all that keeps it. Returns whether it
    /// launched.
    async fn start_waiting(&self, run_id: &str) -> Result<bool> {
        let (prepared, may) = match self.load(run_id).await {
            Ok(listed) if listed.state == RunState::Queued && self.may_start(&listed).await => (self.prepare_if_free(&listed).await, true),
            _ => (Ok((true, None)), false),
        };
        // A run in a paused workstream waits for the person, not for another start.
        let _turn = match may {
            true => self.take_launch_lock(run_id).await,
            false => self.core.as_start(self.launching.lock().await),
        };
        let mut run = self.load(run_id).await?;
        if run.state != RunState::Queued || !self.may_start(&run).await {
            return Ok(false);
        }
        let (skipped, who) = match prepared {
            Ok((done, who)) => (!done, who),
            Err(why) => {
                self.fail(&mut run, &why).await?;
                return Ok(true);
            }
        };
        self.settle_clone_path(&mut run).await?;
        let live = self.live_elsewhere(&run).await;
        if live >= self.cap() {
            self.wait_for_slot(&mut run, at_the_cap(live, self.cap())).await?;
            return Ok(false);
        }
        // Not prepared because the cap was full or the clone busy when it looked: a slot that freed since is taken on
        // the next pass, and only a clone still being made is a reason to say.
        if skipped {
            if self.clone_busy(&run.spec.repo) {
                self.wait_for_slot(&mut run, BEHIND_A_CLONE.into()).await?;
            }
            return Ok(false);
        }
        if self.held_for_clone(&mut run).await? {
            return Ok(false);
        }
        self.record_identity(&mut run, who).await?;
        self.spawn(&mut run).await
    }

    /// `prepare` for a run that waits, unless it can't start anyway for want of a slot, or its repository's clone is
    /// being made or fetched into by someone else: that run stays queued, and the next pass finds the clone ready.
    /// This keeps a slow clone from holding up the runs on other repositories.
    async fn prepare_if_free(&self, run: &Run) -> std::result::Result<(bool, Option<CommitIdentity>), Failure> {
        if self.live_elsewhere(run).await >= self.cap() || self.clone_busy(&run.spec.repo) {
            return Ok((false, None));
        }
        self.prepare(run).await.map(|who| (true, who))
    }

    /// Whether a queued run is one `launch_waiting` may start: in an open workstream, or waiting for a slot or for its choice.
    async fn may_start(&self, run: &Run) -> bool {
        match run.spec.workstream {
            Some(_) => self.workstream_runs(run).await,
            None => run.slot_wait_since.is_some() || run.wait_reason.is_some(),
        }
    }

    /// Launches again a run whose launch failed before it got a session.
    pub async fn retry_launch(&self, run_id: &str) -> Result<Run> {
        match self.start(run_id, true).await? {
            (run, launched) if launched || (run.state == RunState::Queued && run.wait_reason.is_some()) => {
                self.note_person(&run, "run_retried", None).await;
                Ok(run)
            }
            (run, _) => Err(Error::Proposal(format!("This run is {} and has nothing to retry.", run.state.as_str()))),
        }
    }

    /// Records what the person did to a run (`run_stopped`, `run_answered`, `run_retried`) in its workstream's audit.
    /// The action itself already happened, so a failure to record it is logged rather than reported as the action
    /// failing.
    pub(super) async fn note_person(&self, run: &Run, action: &str, detail: Option<String>) {
        self.note_by(run, Actor::Person, action, detail).await;
    }

    /// `note_person` for something `by` did, which is Pip when it drove the run.
    pub(super) async fn note_by(&self, run: &Run, by: Actor, action: &str, detail: Option<String>) {
        if let Err(e) = self.core.record_run_action_by(run, by, action, detail.clone()).await {
            eprintln!("couldn't record {action} for run {} in its workstream: {e}", run.id);
        }
        if by == Actor::Pip && run.spec.workstream.is_none() && matches!(action, "run_stopped" | "agent_message_queued") {
            let event = RunEvent { run_id: run.id.clone(), seq: 0, at: Utc::now(), kind: action.into(), text: format!("Pip: {}", action.replace('_', " ")), detail };
            if let Err(e) = self.core.append_run_events(&run.id, &[event]).await {
                eprintln!("couldn't record {action} on run {}: {e}", run.id);
            }
        }
    }

    /// After a restart, and again on sign-in: a queued run in no workstream that was waiting for a slot before the
    /// restart stops waiting, so it is the person's to start again (a workstream's keeps waiting, and so does a run
    /// waiting for its choice). A wait from this session is kept, so a queued run still starts when a slot frees. A run
    /// the restart left launching is the harness pass's (`sweep_harness`).
    pub async fn recover(&self) {
        let _only_pass = self.recovery.lock().await;
        self.forget_slot_waits().await;
    }

    /// Queued runs in no workstream that were waiting for a slot when the app stopped wait no longer. A wait that began
    /// after this service started is this session's, and is kept.
    async fn forget_slot_waits(&self) {
        let before_restart = |r: &Run| r.spec.workstream.is_none() && r.slot_wait_since.is_some_and(|t| t < self.started_at);
        let Ok(queued) = self.core.runs_list(&RunQuery { states: Some(vec![RunState::Queued]), ..RunQuery::default() }).await else { return };
        for listed in queued.iter().filter(|r| before_restart(r)) {
            let _turn = self.launching.lock().await;
            let Ok(mut run) = self.load(&listed.id).await else { continue };
            if run.state != RunState::Queued || !before_restart(&run) {
                continue;
            }
            run.slot_wait_since = None;
            run.queue_reason = None;
            if let Err(e) = self.store(&run).await {
                eprintln!("couldn't clear the slot wait of run {}: {e}", run.id);
            }
        }
    }

    pub(super) async fn git(&self) -> Result<Git> {
        Ok(super::toolchain::git(self.tools.get().await.map_err(|e| claude_error(e.into()))?.env))
    }
}

#[async_trait]
impl RunLauncher for RunService {
    /// Starts a freshly queued run. A run that isn't queued is left alone, so calling this twice never starts two; one in a
    /// workstream that has been paused or closed stays queued until `launch_waiting` finds it open.
    async fn launch(&self, run_id: &str) -> Result<()> {
        let held = self.load(run_id).await.ok().filter(|r| r.state == RunState::Queued && r.spec.workstream.is_some());
        if let Some(run) = held {
            if !self.workstream_runs(&run).await {
                return Ok(());
            }
        }
        self.start_in_line(run_id).await.map(drop)
    }
}

mod choice;
pub(super) mod fresh;

#[cfg(test)]
mod tests;
