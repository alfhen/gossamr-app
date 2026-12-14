//! Waves on the harness's workflow host. Start runs a prep call that reads the plan and the repo and answers
//! run-wave.js's arguments that need judgement; the app checks them and runs agent-pr-pipeline's own wave workflow
//! with them. The host is `harness workflow` beside the app, tied to it by its stdin: it stops when the app quits, and
//! its agents' sessions run on, unwatched, until Resume wave. Each session it opens is followed as a run of the wave,
//! so its questions and permission requests come to Needs you.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use harness::api::Op;
use harness::auth::Token;
use harness::env::RunEnv;
use serde_json::{json, Value};
use tokio::io::AsyncBufReadExt;
use tokio::sync::Notify;

use super::on_harness::{provider_for, MOCK};
use super::service::RunService;
use super::toolchain::Toolchain;
use crate::agent::AgentDriver;
use crate::auth::Scope;
use crate::config::AppConfig;
use crate::connections::Driver;
use crate::domain::wave::{HostEnd, Wave, WaveState};
use crate::domain::workstream::PauseReason;
use crate::domain::Actor;
use crate::domain::wave_host::{self, Call, PIPELINE, PREP_SCRIPT, RUN_WAVE};
use crate::error::{Error, Result};
use crate::model_choice::{AgentPermissions, ModelChoice, DEFAULT_MODEL};

/// How often a running host's journal is looked at, so a session is followed, and guarded, just after the host
/// writes it down, before its prompt is sent; and how often it is read whatever it looks like.
const WATCH_EVERY: Duration = Duration::from_millis(100);
const ADOPT_EVERY: Duration = Duration::from_secs(2);
/// How long an ended wave waits for its calls' runs to hear that their agents stopped, before it cleans up.
const CALLS_SETTLE: Duration = Duration::from_secs(10);
/// How long a Stop waits for the wave's host to let go before it goes on to stop the wave's runs.
const HOST_STOPS: Duration = if cfg!(test) { Duration::from_secs(4) } else { Duration::from_secs(30) };
/// How many of a host's last lines are kept to say why it stopped.
const SAID_LINES: usize = 40;

pub const WAVE_RUNS: &str = "This wave runs now.";
pub const WAVE_ENDED: &str = "This wave's workflow ended. Ask Pip for a new wave for what is left.";
pub const WAVE_CALL_CLEANUP: &str = "This agent is one of a wave's, and its call hasn't ended: Gossamr cleans up its worktree once it has, or once you stop the wave.";
pub const YOU_STOPPED: &str = "You stopped this wave. A script step it had started runs to its end.";
pub const WORKSTREAM_STOPPED: &str = "You stopped its workstream, so the wave stopped too. A script step it had started runs to its end.";
pub const WORKSTREAM_PAUSED: &str = "You paused its workstream, so the wave stopped. A script step it had started runs to its end.";
pub const ONE_AGENT_STOPPED: &str = "You stopped one of its agents, so the wave stopped: its workflow would ask that agent, or another, again. A script step it had started runs to its end.";
pub const WORKSTREAM_HELD: &str = "Gossamr paused its workstream, or couldn't read it, so the wave was cut. Resume it once the workstream runs again, or stop it.";
const NO_JOURNAL: &str = "Its workflow never started, so there is nothing to resume. Ask Pip for a new wave.";
pub const AGENTS_MOVED: &str = "Agents moved to your server meanwhile, and waves run on this Mac's harness only. Move them back in Settings > Harness, then try again.";

/// A host started for a wave: its end, `Err` with what it said last when it stopped before the workflow ended, what
/// stops it as a kill would, and the harness's data folder, which holds its journal.
pub struct Hosted {
    pub ended: tokio::task::JoinHandle<std::result::Result<(), String>>,
    pub stop: Arc<Notify>,
    pub data: PathBuf,
}

/// Starts `harness workflow <args>` in `cwd`.
pub trait Launch: Send + Sync {
    fn launch(&self, args: Vec<String>, cwd: &Path, env: &RunEnv) -> std::result::Result<Hosted, String>;
    /// Why no host may start now, as when agents moved since this was made.
    fn refused(&self) -> Option<String> {
        None
    }
}

/// The harness program beside the app, serving `dir`, given the client token on its stdin and nothing after it.
pub struct Spawned {
    pub program: PathBuf,
    pub dir: PathBuf,
    pub token: Token,
    /// The count of moves of agents, and what it was when this was made: a host started after a move would run its
    /// agents here and not where Settings sends them.
    pub moves: tokio::sync::watch::Receiver<u64>,
    pub moves_at: u64,
}

impl Launch for Spawned {
    fn refused(&self) -> Option<String> {
        (*self.moves.borrow() != self.moves_at).then(|| AGENTS_MOVED.to_owned())
    }

    fn launch(&self, args: Vec<String>, cwd: &Path, env: &RunEnv) -> std::result::Result<Hosted, String> {
        if let Some(why) = self.refused() {
            return Err(why);
        }
        let mut command = tokio::process::Command::new(&self.program);
        command.arg("workflow").args(&args).arg("--data").arg(&self.dir).args(["--token-stdin", "--until-stdin-closes"]);
        command.current_dir(cwd).env_clear().envs(env.clone().into_pairs()).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("the workflow host didn't start: {e}"))?;
        let (mut stdin, stderr) = (child.stdin.take(), child.stderr.take());
        let stop = Arc::new(Notify::new());
        let (token, told) = (self.token.hex(), stop.clone());
        let ended = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let said = tokio::spawn(last_said(stderr));
            if let Some(pipe) = stdin.as_mut() {
                let _ = pipe.write_all(format!("{token}\n").as_bytes()).await;
            }
            // The pipe stays open, and the host with it, until the app quits or `stop`.
            let waited = tokio::select! {
                status = child.wait() => Some(status),
                () = told.notified() => None,
            };
            let status = match waited {
                Some(status) => status,
                None => {
                    drop(stdin.take());
                    child.wait().await
                }
            };
            let said = said.await.unwrap_or_default();
            match status {
                Ok(status) if status.success() => Ok(()),
                Ok(_) => Err(said),
                Err(e) => Err(format!("Gossamr lost the workflow host: {e}")),
            }
        });
        Ok(Hosted { ended, stop, data: self.dir.clone() })
    }
}

/// What a host said last about why it stopped, in the person's words: its `stopped:` or `failed:` line, else its last.
async fn last_said(stderr: Option<tokio::process::ChildStderr>) -> String {
    let Some(stderr) = stderr else { return String::new() };
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    let mut kept = std::collections::VecDeque::new();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.starts_with("harness: ") && !line.starts_with("harness: log:") {
            if kept.len() == SAID_LINES {
                kept.pop_front();
            }
            kept.push_back(line);
        }
    }
    let why = kept.iter().rev().find(|line| line.contains(" stopped: ") || line.contains(" failed: ")).or(kept.back());
    why.map_or_else(String::new, |line| plain_said(line))
}

/// A host's line without its prefix or the harness's own commands, which are not the person's.
pub fn plain_said(line: &str) -> String {
    let line = line.strip_prefix("harness: ").unwrap_or(line);
    let line = [" stopped: ", " failed: "].iter().find_map(|mark| line.split_once(mark).map(|(_, why)| why)).unwrap_or(line);
    let line = match line.find("`harness ") {
        Some(at) => line[..at].rfind(['.', ';']).map_or(&line[..at], |end| &line[..=end]),
        None => line,
    };
    let line = line.trim_end_matches([';', ',', ' ']);
    let mut said = line.trim().to_owned();
    if said.ends_with(';') || !said.ends_with('.') {
        said = format!("{}.", said.trim_end_matches(';'));
    }
    said
}

/// Where a wave's host runs and as whom.
struct Place {
    launch: Arc<dyn Launch>,
    provider: String,
    login: Option<String>,
    permissions: AgentPermissions,
    env: RunEnv,
    /// The app's folder for the wave: the prep's script, the roles-on file and the pipeline's temp folder.
    folder: PathBuf,
    /// The app's clone of the repo, where the workflow's script steps run once the harness has made it.
    clone: PathBuf,
    default_branch: String,
    root: PathBuf,
    /// The repo's review bot from its landing settings, which the pipeline then waits for and counts.
    review_bot: Option<String>,
}

impl Place {
    /// What every start of the wave's host is given: who it runs as, and that each call works in a worktree of the repo.
    fn common(&self, repo: &str) -> Vec<String> {
        let mut words = vec!["--provider".into(), self.provider.clone()];
        if let Some(login) = &self.login {
            words.extend(["--login".into(), login.clone()]);
        }
        let permissions = match self.permissions {
            AgentPermissions::Auto => "auto",
            AgentPermissions::Ask => "ask",
        };
        words.extend(["--permissions".into(), permissions.into(), "--repo".into(), repo.into()]);
        words
    }

    fn roles_on(&self) -> PathBuf {
        self.folder.join("roles-on.json")
    }

    fn cwd(&self) -> &Path {
        if self.clone.join(".git").exists() {
            &self.clone
        } else {
            &self.folder
        }
    }
}

fn run_name() -> Result<String> {
    Ok(format!("wf-{}", &crate::proposals::new_id()?[..8]))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl RunService {
    /// The person's Start: the wave's own login and each role's checked, then its prep started on the host. What
    /// refuses the start is kept on the wave too, so it says which role and why.
    pub async fn start_wave_on_host(self: &Arc<Self>, scope: &Scope, wave: &Wave) -> Result<()> {
        // Claimed first, so a second Start can't note its refusal over what the first one did.
        if !self.claim_host(&wave.id) {
            return Err(Error::Proposal(WAVE_RUNS.into()));
        }
        if !matches!(self.core.wave_by_id(&wave.id).await, Ok(Some(now)) if now.state == WaveState::Proposed) {
            self.let_go_of_host(&wave.id);
            return Err(Error::Proposal("This wave was already started or declined.".into()));
        }
        let place = match self.wave_place(scope, wave).await {
            Ok(place) => place,
            Err(why) => {
                self.let_go_of_host(&wave.id);
                let _ = self.core.note_wave_end(&wave.id, None, Some(&why), &[], &[]).await;
                return Err(Error::Proposal(why));
            }
        };
        if let Some(why) = place.launch.refused() {
            self.let_go_of_host(&wave.id);
            return Err(Error::Proposal(why));
        }
        let prep = run_name()?;
        let script = place.folder.join("prep.js");
        if let Err(e) = std::fs::write(&script, PREP_SCRIPT) {
            self.let_go_of_host(&wave.id);
            return Err(e.into());
        }
        if let Err(e) = self.core.start_wave_on_host(scope, wave, &prep, &place.default_branch).await {
            self.let_go_of_host(&wave.id);
            return Err(e);
        }
        let args = json!({ "prompt": wave_host::prep_prompt(&wave.repo, &wave.plan, &wave.entries), "schema": wave_host::prep_schema() });
        let mut words = vec!["run".into(), text(&script), "--args".into(), args.to_string(), "--run".into(), prep.clone()];
        words.extend(place.common(&wave.repo));
        match place.launch.launch(words, &place.folder, &place.env) {
            Ok(hosted) => drop(tokio::spawn(self.clone().host(wave.clone(), prep, hosted, place))),
            Err(why) => {
                self.let_go_of_host(&wave.id);
                let _ = self.core.note_wave_end(&wave.id, Some(HostEnd::Failed), Some(&why), &[], &[]).await;
            }
        }
        Ok(())
    }

    /// The person's Stop of a wave on the host, running, cut or failed: it ends for good, its host stops here, and each
    /// of its calls that still runs is stopped, so none is started again.
    pub async fn stop_wave_on_host(&self, wave: &Wave, said: &str) -> Result<()> {
        if !self.core.stop_hosted_wave(&wave.id, said).await? {
            return Err(Error::Proposal(WAVE_ENDED.into()));
        }
        // A host here stops its calls once it has let go; with none, they are stopped now, after what the journal says
        // ended since it was last read is noted.
        if !self.hosted_here(&wave.id) {
            if let Some(run) = wave.workflow.as_deref().or(wave.prep.as_deref()) {
                if let Ok(summary) = self.summary(run).await {
                    let calls = wave_host::calls(&summary);
                    let ended = calls.iter().filter(|call| call.ended).filter_map(|call| call.session.clone()).collect();
                    let _ = self.core.note_wave_calls_ended(ended).await;
                    self.stop_unfollowed(&wave.id, &calls).await;
                }
            }
            self.stop_wave_calls(&wave.id).await;
            self.clean_up_calls(&wave.id).await;
        } else {
            // Waited for, so a run stopped next is never one its workflow could still ask again.
            let let_go = async {
                while self.hosted_here(&wave.id) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            match tokio::time::timeout(HOST_STOPS, let_go).await {
                // A host stops its calls before it lets go; a Resume that let go on finding the wave stopped started
                // none and stopped none.
                Ok(()) => self.stop_wave_calls(&wave.id).await,
                Err(_) => eprintln!("the host of wave {} hasn't stopped yet; it stops the wave's calls once it has", wave.id),
            }
        }
        (self.changed)(&wave.connection_id);
        Ok(())
    }

    fn hosted_here(&self, wave: &str) -> bool {
        self.core.hosting.lock().unwrap_or_else(|e| e.into_inner()).contains_key(wave)
    }

    /// Whether the wave ended for good, by your Stop, the guard or its workstream. Read again and again rather than
    /// told once, so a Stop that came while one host gave way to the next, or before a resume's host started, still
    /// stops the host that runs now.
    async fn ended_for_good(&self, wave: &str) -> bool {
        self.core.wave_ended(wave).await.ok().flatten().is_some_and(HostEnd::is_final)
    }

    /// Stops each session of `calls` that has not ended and that no run follows: the app quit before it took it up, and
    /// its agent may run on.
    async fn stop_unfollowed(&self, wave_id: &str, calls: &[Call]) {
        let Some(on) = &self.harness else { return };
        let followed: std::collections::HashSet<String> = self.core.wave_call_runs(wave_id).await.unwrap_or_default().into_iter().map(|(session, _)| session).collect();
        for session in calls.iter().filter(|call| !call.ended).filter_map(|call| call.session.as_ref()).filter(|session| !followed.contains(*session)) {
            let _ = on.link.call(Op::Cancel { session: session.clone() }).await;
            if let Err(e) = on.link.call(Op::Close { session: session.clone() }).await {
                eprintln!("couldn't stop session {session} of wave {wave_id}, which no run follows: {e}");
            }
        }
    }

    /// Stops each call of the wave whose run can still be stopped.
    async fn stop_wave_calls(&self, wave_id: &str) {
        for (_, run_id) in self.core.wave_call_runs(wave_id).await.unwrap_or_default() {
            if matches!(self.load(&run_id).await, Ok(run) if super::control::can_stop(run.state)) {
                if let Err(e) = self.stop_as(&run_id, Actor::Person).await {
                    eprintln!("couldn't stop run {run_id} of wave {wave_id}: {e}");
                }
            }
        }
    }

    /// Removes the worktree of each call of the wave whose journal says it ended, as Clean up does: never by force, so
    /// one that holds work not pushed, or whose agent hasn't stopped, stays. `tried` keeps each one asked once.
    async fn clean_up_ended(&self, wave_id: &str, tried: &mut std::collections::HashSet<String>) {
        #[cfg(test)]
        while self.wave_cleanups_held.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for (_, run_id) in self.core.wave_call_runs(wave_id).await.unwrap_or_default() {
            if tried.contains(&run_id) || self.core.is_wave_call_unended(&run_id).await {
                continue;
            }
            let Ok(run) = self.load(&run_id).await else { continue };
            if run.worktree_removed_at.is_some() {
                tried.insert(run_id);
                continue;
            }
            // Its run hears its agent stop a moment after the journal says the call ended.
            if !super::cleanup::cleanable(&run) {
                continue;
            }
            tried.insert(run_id.clone());
            match self.cleanup(&run_id).await {
                Ok(super::cleanup::Cleanup::Removed) => {}
                Ok(super::cleanup::Cleanup::Refused { message }) => eprintln!("kept the worktree of run {run_id} of wave {wave_id}: {message}"),
                Err(e) => eprintln!("kept the worktree of run {run_id} of wave {wave_id}: {e}"),
            }
        }
    }

    /// At a wave's end: each ended call's worktree, waiting a moment for runs that haven't heard their agent stop.
    async fn clean_up_calls(&self, wave_id: &str) {
        let mut tried = std::collections::HashSet::new();
        let deadline = tokio::time::Instant::now() + CALLS_SETTLE;
        loop {
            self.clean_up_ended(wave_id, &mut tried).await;
            let calls = self.core.wave_call_runs(wave_id).await.unwrap_or_default();
            let mut left = false;
            for (_, run_id) in calls.iter().filter(|(_, run)| !tried.contains(run)) {
                left |= !self.core.is_wave_call_unended(run_id).await;
            }
            if !left || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// The person's Resume of a wave on the host that was cut: its prep's or its workflow's own resume, which follows
    /// the sessions it had open. The steps it left unfinished, which the wave listed for the person to check, run again;
    /// one safe to repeat the wave doesn't list, and the resume runs it again by itself.
    pub async fn resume_wave_on_host(self: &Arc<Self>, scope: &Scope, wave: &Wave) -> Result<()> {
        if self.core.wave_ended(&wave.id).await?.is_some_and(HostEnd::is_final) {
            return Err(Error::Proposal(WAVE_ENDED.into()));
        }
        let run = wave.workflow.clone().or_else(|| wave.prep.clone()).ok_or_else(|| Error::Proposal(WAVE_ENDED.into()))?;
        let place = self.wave_place(scope, wave).await.map_err(Error::Proposal)?;
        if !self.claim_host(&wave.id) {
            return Err(Error::Proposal(WAVE_RUNS.into()));
        }
        // A Stop while the place was found came before this claim, so it is read again here.
        if self.ended_for_good(&wave.id).await {
            self.let_go_of_host(&wave.id);
            return Err(Error::Proposal(WAVE_ENDED.into()));
        }
        let mut words = vec!["resume".into(), run.clone()];
        for key in &wave.unsure_keys {
            words.extend(["--repeat".into(), key.clone()]);
        }
        // The calls the workflow no longer asks, which the wave put to the person: Resume goes on without them.
        for key in &wave.forget_keys {
            words.extend(["--forget".into(), key.clone()]);
        }
        match place.launch.launch(words, place.cwd(), &place.env) {
            Ok(hosted) => {
                let _ = self.core.note_wave_end(&wave.id, None, None, &[], &[]).await;
                drop(tokio::spawn(self.clone().host(wave.clone(), run, hosted, place)));
                Ok(())
            }
            Err(why) => {
                self.let_go_of_host(&wave.id);
                Err(Error::Proposal(why))
            }
        }
    }

    /// Marks the wave hosted here; false when it already is.
    fn claim_host(&self, wave: &str) -> bool {
        let mut hosting = self.core.hosting.lock().unwrap_or_else(|e| e.into_inner());
        if hosting.contains_key(wave) {
            return false;
        }
        hosting.insert(wave.to_owned(), Arc::new(Notify::new()));
        true
    }

    fn let_go_of_host(&self, wave: &str) {
        self.core.hosting.lock().unwrap_or_else(|e| e.into_inner()).remove(wave);
    }

    /// Where the wave's host runs: on this Mac's harness, as the workstream's agents' Claude login, with the pipeline
    /// that login has. The roles-on file is written from Settings > Wave roles.
    async fn wave_place(&self, scope: &Scope, wave: &Wave) -> std::result::Result<Place, String> {
        let on = self.harness.as_ref().ok_or("Gossamr has no harness to run waves on.")?;
        let launch = on.link.host().await?;
        let stored = self.core.workstream_agents(scope, &wave.workstream).await.map_err(|e| e.to_string())?;
        let (choice, instance) = self.core.agents_target(stored.as_ref())?;
        if instance.driver != Driver::Claude {
            return Err(format!("Waves run on Claude, and this workstream's agents run on {}. Pick a Claude login for this workstream's agents, then start the wave.", instance.display_name));
        }
        let provider = provider_for(&on.provider, instance.driver);
        let tc = self.tools.for_instance(&choice.instance_id).await.map_err(|e| super::failure::Failure::from(e).to_string())?;
        if provider != MOCK {
            tc.preflight().await.map_err(|why| why.to_string())?;
        }
        let plan = self.plan(&wave.repo, "", "wave").await?;
        let folder = self.core.data_dir().join("waves").join(&wave.id);
        std::fs::DirBuilder::new().recursive(true).create(folder.join("tmp")).map_err(|e| format!("Gossamr couldn't make the wave's folder: {e}"))?;
        let root = self.pipeline_root(&tc, &folder).await?;
        let login = instance.config.config_dir.clone().filter(|_| provider != MOCK);
        // A workflow that started keeps the bot its arguments name, so a resume tells the host what the journal told
        // its agents, whatever the setting is now.
        let review_bot = match &wave.args {
            Some(args) => wave_host::review_bot_in(args),
            None => self.core.review_bot_of(&wave.repo).await,
        };
        let mut env = (*tc.env).clone();
        // The host's script steps, bot-status.sh among them, read it from the host's environment.
        if let Some(bot) = &review_bot {
            env.set(wave_host::BOT_LOGINS, bot);
        }
        let place = Place { launch, provider, login, permissions: on.link.permissions(), env, folder, clone: plan.path, default_branch: plan.base, root, review_bot };
        // On the mock every role runs on the mock, which has no logins.
        if place.provider != MOCK && wave.prep.is_none() {
            let roles = self.core.wave_roles_on(Driver::Claude)?;
            let file: serde_json::Map<String, Value> = roles
                .iter()
                .map(|r| (r.role.to_owned(), json!({ "provider": r.on.driver.name(), "login": r.on.config.config_dir, "model": r.choice.explicit_model(), "effort": r.choice.effort })))
                .collect();
            std::fs::write(place.roles_on(), Value::Object(file).to_string()).map_err(|e| format!("Gossamr couldn't write the wave's roles: {e}"))?;
        }
        Ok(place)
    }

    /// The folder of the agent-pr-pipeline plugin the login has on, which holds the wave workflow and its scripts.
    async fn pipeline_root(&self, tc: &Toolchain, cwd: &Path) -> std::result::Result<PathBuf, String> {
        let root = match &self.pipeline_root {
            Some(root) => root.clone(),
            None => {
                let claude = tc.binary().ok_or("Gossamr can't find this login's `claude`.")?;
                let env: Vec<_> = tc.login.as_ref().map_or_else(|| (*tc.env).clone(), |login| login.over(&tc.env)).into_pairs().collect();
                let cwd = cwd.to_owned();
                let found = tokio::task::spawn_blocking(move || harness::claude::role::plugin_folder(PIPELINE, &harness::claude::role::Places { claude: &claude, env: &env, cwd: &cwd }));
                found.await.map_err(|e| e.to_string())?.map_err(|why| format!("Waves run agent-pr-pipeline's wave workflow: {why}"))?
            }
        };
        if !root.join(RUN_WAVE).is_file() || !root.join("scripts/io.sh").is_file() || !root.join("agents").is_dir() {
            return Err(format!("The agent-pr-pipeline plugin at {} has no {RUN_WAVE}, scripts/io.sh or agents folder.", root.display()));
        }
        Ok(root)
    }

    /// Follows a host to its end, adopting each session it opens as soon as the journal says, then settles the wave:
    /// after the prep, its checked choice starts the wave workflow.
    async fn host(self: Arc<Self>, wave: Wave, mut run: String, mut hosted: Hosted, place: Place) {
        if let Some(stop) = self.core.hosting.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&wave.id) {
            *stop = hosted.stop.clone();
        }
        (self.changed)(&wave.connection_id);
        let mut tried = std::collections::HashSet::new();
        // Clean-ups run beside the watch, one at a time, so a slow one never keeps a session from being followed.
        let mut cleaning: Option<tokio::task::JoinHandle<std::collections::HashSet<String>>> = None;
        loop {
            if self.ended_for_good(&wave.id).await {
                hosted.stop.notify_one();
            }
            let mut cut = None;
            let journal = hosted.data.join(harness::workflow::FOLDER).join(&run).join("journal.jsonl");
            let (mut watch, mut seen, mut read_at) = (tokio::time::interval(WATCH_EVERY), None, tokio::time::Instant::now());
            let ended = loop {
                tokio::select! {
                    ended = &mut hosted.ended => break ended.unwrap_or_else(|e| Err(e.to_string())),
                    _ = watch.tick() => {
                        if self.ended_for_good(&wave.id).await {
                            hosted.stop.notify_one();
                        }
                        let now = std::fs::metadata(&journal).ok().map(|m| (m.len(), m.modified().ok()));
                        if now != seen || read_at.elapsed() >= ADOPT_EVERY {
                            (seen, read_at) = (now, tokio::time::Instant::now());
                            if let Some(why) = self.adopt_calls(&wave.id, &run, &place).await {
                                cut = Some(why);
                                hosted.stop.notify_one();
                            }
                            if cleaning.as_ref().is_none_or(|task| task.is_finished()) {
                                if let Some(task) = cleaning.take() {
                                    tried = task.await.unwrap_or_default();
                                }
                                let (me, id, mut asked) = (self.clone(), wave.id.clone(), std::mem::take(&mut tried));
                                cleaning = Some(tokio::spawn(async move {
                                    me.clean_up_ended(&id, &mut asked).await;
                                    asked
                                }));
                            }
                        }
                    }
                }
            };
            if let Some(why) = self.adopt_calls(&wave.id, &run, &place).await {
                cut.get_or_insert(why);
            }
            let ended = match cut {
                Some(why) => Err(why.to_owned()),
                None => ended,
            };
            match self.settle_host(&wave.id, &run, ended, cut.is_some(), &place).await {
                Some((next, next_hosted)) => {
                    if let Some(stop) = self.core.hosting.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&wave.id) {
                        *stop = next_hosted.stop.clone();
                    }
                    (run, hosted) = (next, next_hosted);
                }
                None => break,
            }
        }
        // Stopped here, by you or the guard, or ended: what still runs of it is stopped, and nothing starts it again. First,
        // so a clean-up that is slow to end never keeps a call running.
        let ended_for_good = self.ended_for_good(&wave.id).await;
        if ended_for_good {
            self.stop_wave_calls(&wave.id).await;
        }
        if let Some(task) = cleaning.take() {
            let _ = task.await;
        }
        self.let_go_of_host(&wave.id);
        // Read again: a Stop while it waited, as the guard's, found a host here and left the calls to it.
        if self.ended_for_good(&wave.id).await {
            if !ended_for_good {
                self.stop_wave_calls(&wave.id).await;
            }
            self.clean_up_calls(&wave.id).await;
        }
        self.land_wave(&wave.id, &run).await;
        (self.changed)(&wave.connection_id);
    }

    /// Follows again a call's session that the app no longer follows, as a harness that stopped leaves it, once the
    /// host has started it again: its questions come to Needs you and the guard watches it.
    async fn follow_again(&self, session: &str, listed: &mut Option<Value>) {
        let Some(on) = &self.harness else { return };
        let Ok(Some((_, follow))) = self.core.session_run(session).await else { return };
        if !follow.closed || follow.ended {
            return;
        }
        if listed.is_none() {
            *listed = on.link.call(Op::Sessions).await.ok();
        }
        let running = listed.as_ref().and_then(Value::as_array).into_iter().flatten().any(|row| row["id"] == session && row["running"] == true);
        if running {
            if let Err(e) = on.link.follow_again(session).await {
                eprintln!("couldn't follow session {session} again: {e}");
            }
        }
    }

    /// After a restart: lists on each wave on the host that no host here runs the calls its journals hold, so its card
    /// shows what ran before the app stopped. Reads the journals only: it follows and starts nothing.
    pub async fn list_unhosted_wave_calls(&self) {
        let Ok(waves) = self.core.all_waves().await else { return };
        let config = AppConfig::load(&self.core.data_dir());
        for wave in waves.iter().filter(|wave| wave.prep.is_some() && !self.hosted_here(&wave.id)) {
            let runs = self.core.wave_call_runs(&wave.id).await.unwrap_or_default();
            let mut changed = false;
            for run in [wave.prep.as_deref(), wave.workflow.as_deref()].into_iter().flatten() {
                let Ok(summary) = self.summary(run).await else { continue };
                let calls = wave_host::listed(run, &wave_host::calls(&summary), &config.providers, &runs);
                changed |= matches!(self.core.note_wave_calls(&wave.id, run, calls).await, Ok(true));
            }
            if changed {
                (self.changed)(&wave.connection_id);
            }
        }
    }

    async fn summary(&self, run: &str) -> std::result::Result<Value, String> {
        let on = self.harness.as_ref().ok_or("Gossamr has no harness.")?;
        on.link.call(Op::Workflow { run: run.to_owned(), answers: false }).await
    }

    /// Follows, as a run of the wave, each session the host opened that no run follows yet, lists the calls on the
    /// wave and notes the calls that ended. Stops the wave for good once you paused its workstream; any other pause, or
    /// a workstream it can't read, cuts it, and the answer says why.
    async fn adopt_calls(&self, wave_id: &str, run: &str, place: &Place) -> Option<&'static str> {
        let (Ok(summary), Ok(Some(wave))) = (self.summary(run).await, self.core.wave_by_id(wave_id).await) else { return None };
        let config = AppConfig::load(&self.core.data_dir());
        let calls = wave_host::calls(&summary);
        let mut listed = None;
        for mut call in calls.clone() {
            let Some(session) = call.session.clone() else { continue };
            call.runs_on = runs_on(&config, &summary, &call);
            match self.core.adopt_wave_call(&wave, &session, &call, place.clone.clone(), &place.default_branch).await {
                Ok(None) if !call.ended => self.follow_again(&session, &mut listed).await,
                Ok(Some(_)) => {
                    if let Some(on) = &self.harness {
                        if let Err(e) = on.link.follow(&session, 0).await {
                            eprintln!("couldn't follow session {session} of wave {wave_id}: {e}");
                        }
                    }
                    (self.changed)(&wave.connection_id);
                }
                Ok(None) => {}
                Err(e) => eprintln!("couldn't keep session {session} of wave {wave_id} as a run: {e}"),
            }
        }
        let ended: Vec<String> = calls.iter().filter(|call| call.ended).filter_map(|call| call.session.clone()).collect();
        if let Ok(true) = self.core.note_wave_calls_ended(ended).await {
            (self.changed)(&wave.connection_id);
        }
        let runs = self.core.wave_call_runs(wave_id).await.unwrap_or_default();
        if let Ok(true) = self.core.note_wave_calls(wave_id, run, wave_host::listed(run, &calls, &config.providers, &runs)).await {
            (self.changed)(&wave.connection_id);
        }
        // Adopted all the same, so what it already started is followed, then stopped with the rest.
        self.held(&wave).await
    }

    /// Stops the wave for good once you paused its workstream; any other pause, or a workstream it can't read, holds it,
    /// and the answer says why.
    async fn held(&self, wave: &Wave) -> Option<&'static str> {
        match self.core.workstream_pause(&wave.connection_id, &wave.workstream).await {
            Ok(None) => None,
            Ok(Some(PauseReason::Person)) => {
                let _ = self.core.stop_hosted_wave(&wave.id, WORKSTREAM_PAUSED).await;
                None
            }
            Ok(Some(_)) | Err(_) => Some(WORKSTREAM_HELD),
        }
    }

    /// What the end of `run` means for the wave: the next host to follow, after a prep whose choice passed, or none.
    async fn settle_host(&self, wave_id: &str, run: &str, ended: std::result::Result<(), String>, held: bool, place: &Place) -> Option<(String, Hosted)> {
        let wave = self.core.wave_by_id(wave_id).await.ok().flatten()?;
        if self.core.wave_ended(wave_id).await.ok().flatten().is_some_and(HostEnd::is_final) {
            return None;
        }
        let said = ended.err();
        let summary = match self.summary(run).await {
            Ok(summary) => summary,
            // Its host stopped before it made the run: no resume can find it.
            Err(why) if why.contains(harness::workflow::NO_RUN) => {
                let said = said.map_or_else(|| NO_JOURNAL.to_owned(), |said| format!("{said} {NO_JOURNAL}"));
                let _ = self.core.note_wave_end(wave_id, Some(HostEnd::Failed), Some(&said), &[], &[]).await;
                return None;
            }
            Err(why) => {
                let said = said.unwrap_or_else(|| format!("Gossamr couldn't read the workflow's journal: {why}"));
                let _ = self.core.note_wave_end(wave_id, None, Some(&said), &[], &[]).await;
                return None;
            }
        };
        let done = &summary["done"];
        if summary["finished"] != true {
            let calls = wave_host::calls(&summary);
            let stopped = &summary["stopped"];
            let why = stopped["why"].as_str().map(plain_said).or(said);
            let forget: Vec<(String, String)> = stopped["forget"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|key| (key.to_owned(), calls.iter().find(|call| call.key == key).and_then(|call| call.label.clone().or_else(|| call.role.clone())).unwrap_or_else(|| key.to_owned())))
                .collect();
            let end = (stopped["failed"] == true).then_some(HostEnd::HostFailed);
            // A call to forget is put to you as that, not as a step to run again.
            let unsure: Vec<_> = wave_host::unsure(&calls, stopped).into_iter().filter(|(key, _)| !forget.iter().any(|(gone, _)| gone == key)).collect();
            let _ = self.core.note_wave_end(wave_id, end, why.as_deref(), &unsure, &forget).await;
            return None;
        }
        if wave.prep.as_deref() == Some(run) && wave.workflow.is_none() {
            // The prep that finished is kept: Resume hands over from it.
            if held {
                let _ = self.core.note_wave_end(wave_id, None, said.as_deref(), &[], &[]).await;
                return None;
            }
            return match self.after_prep(&wave, done, place).await {
                Ok(next) => Some(next),
                Err(NoHandover::Refused(why)) => {
                    let _ = self.core.note_wave_end(wave_id, Some(HostEnd::Failed), Some(&format!("Gossamr refused the prep's choice: {why}")), &[], &[]).await;
                    None
                }
                Err(NoHandover::Later(why)) => {
                    let _ = self.core.note_wave_end(wave_id, None, Some(&why), &[], &[]).await;
                    None
                }
            };
        }
        let end = if wave_host::all_ready(done) { HostEnd::Done } else { HostEnd::Blocked };
        let _ = self.core.note_wave_end(wave_id, Some(end), None, &[], &[]).await;
        None
    }

    /// Checks the prep's choice, notes it on the wave, and starts the wave workflow with it.
    async fn after_prep(&self, wave: &Wave, done: &Value, place: &Place) -> std::result::Result<(String, Hosted), NoHandover> {
        let checked = wave_host::checked_args(done, &wave.entries, &[place.default_branch.as_str()]).map_err(NoHandover::Refused)?;
        // GitHub that couldn't answer refuses nothing: Resume asks again.
        let taken = self.core.branches_taken(&wave.repo, &wave_host::branches(&checked)).await.map_err(|e| NoHandover::Later(e.to_string()))?;
        if !taken.is_empty() {
            return Err(NoHandover::Refused(format!("{} is already a branch of {}", taken.join(", "), wave.repo)));
        }
        // Stopped or held while the branches were asked of GitHub: no workflow starts.
        if let Some(why) = self.held(wave).await {
            return Err(NoHandover::Later(why.into()));
        }
        if self.ended_for_good(&wave.id).await {
            return Err(NoHandover::Refused(YOU_STOPPED.into()));
        }
        if let Some(why) = place.launch.refused() {
            return Err(NoHandover::Later(why));
        }
        let mut args = wave_host::run_wave_args(&checked, &wave.repo, &wave.plan, &text(&place.root), &text(&place.folder.join("tmp")), place.review_bot.as_deref());
        // The pipeline files feedback about itself in its own repo, which is no part of this wave.
        args["feedback"] = false.into();
        let script = tokio::fs::read_to_string(place.root.join(RUN_WAVE)).await.map_err(|e| NoHandover::Refused(format!("Gossamr couldn't read {RUN_WAVE}: {e}")))?;
        wave_host::no_landing_step(&args, &script).map_err(NoHandover::Refused)?;
        let workflow = run_name().map_err(|e| NoHandover::Later(e.to_string()))?;
        // Noted only while it has not ended for good, so a Stop since the read above starts no workflow.
        if !self.core.note_wave_workflow(&wave.id, &workflow, &args).await.map_err(|e| NoHandover::Later(e.to_string()))? {
            return Err(NoHandover::Refused(YOU_STOPPED.into()));
        }
        let mut words = vec!["run".into(), text(&place.root.join(RUN_WAVE)), "--args".into(), args.to_string(), "--run".into(), workflow.clone()];
        // The pipeline's own role definitions, for a role on a provider that can't run one as Claude does.
        words.extend(["--scripts".into(), text(&place.root.join("scripts")), "--roles".into(), text(&place.root.join("agents"))]);
        if place.roles_on().is_file() {
            words.extend(["--roles-on".into(), text(&place.roles_on())]);
        }
        words.extend(place.common(&wave.repo));
        match place.launch.launch(words, place.cwd(), &place.env) {
            Ok(hosted) => Ok((workflow, hosted)),
            // Nothing of it started: the wave keeps no workflow, and Resume hands over from the prep again.
            Err(why) => {
                if let Err(e) = self.core.forget_wave_workflow(&wave.id, &workflow).await {
                    eprintln!("couldn't take back workflow {workflow} of wave {}: {e}", wave.id);
                }
                Err(NoHandover::Later(why))
            }
        }
    }
}

/// Why the prep's choice started no workflow: for good, or until Resume hands over again.
enum NoHandover {
    Refused(String),
    Later(String),
}

/// The login a call runs on, as Settings names it, and its model when the roles-on file gave one.
fn runs_on(config: &AppConfig, summary: &Value, call: &Call) -> Option<ModelChoice> {
    let provider = call.provider.as_deref()?;
    let instance = config.providers.iter().find(|p| p.driver.name() == provider && p.config.config_dir == call.login)?;
    let roles = &summary["roles_on"];
    let on = call.role.as_deref().and_then(|role| roles.get(role).or_else(|| roles.get(role.rsplit(':').next()?)));
    let model = on.and_then(|on| on["model"].as_str()).unwrap_or(DEFAULT_MODEL);
    Some(ModelChoice { instance_id: instance.id.clone(), model: model.into(), effort: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_made_before_agents_moved_to_your_server_starts_nothing() {
        let (moves, moved) = tokio::sync::watch::channel(4);
        let spawned = Spawned { program: "/nowhere/harness".into(), dir: "/nowhere".into(), token: Token::random(), moves: moved, moves_at: 4 };
        let started = spawned.launch(vec![], Path::new("/"), &RunEnv::from_pairs(Vec::<(String, String)>::new()));
        assert!(started.is_err_and(|why| why.contains("didn't start")), "agents still here: it tries");
        moves.send_modify(|n| *n += 1);
        assert_eq!(spawned.refused().as_deref(), Some(AGENTS_MOVED));
        let refused = spawned.launch(vec![], Path::new("/"), &RunEnv::from_pairs(Vec::<(String, String)>::new())).err();
        assert_eq!(refused.as_deref(), Some(AGENTS_MOVED));
    }

    #[test]
    fn a_hosts_last_words_are_the_persons_without_the_harnesss_own_commands() {
        let unsure = "harness: workflow wf-0123abcd stopped: the step Open PR (script io.sh) started in an earlier start of this run and did not finish, so it may already have written to GitHub. Check what it did; to run it again, `harness workflow resume wf-0123abcd --repeat pipeline-1 --token-stdin`";
        assert_eq!(plain_said(unsure), "the step Open PR (script io.sh) started in an earlier start of this run and did not finish, so it may already have written to GitHub. Check what it did.");
        assert_eq!(plain_said("harness: workflow wf-0123abcd failed: Error: no prs"), "Error: no prs.");
        assert_eq!(plain_said("harness: the role reviewer's login is signed out"), "the role reviewer's login is signed out.");
    }
}
