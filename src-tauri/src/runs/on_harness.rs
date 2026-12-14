//! A run opens a harness session: the session works in a new worktree of the clone, the first prompt is the brief, and
//! the run is what the session's events say from then on (`consumer`).

use std::sync::Arc;

use async_trait::async_trait;
use harness::api::Op;
use harness::client::Client;
use harness::event::{Decision, PermissionKind};

use super::failure::Failure;
use super::link::{Connect, Link};
use super::message::Delivery;
use super::service::RunService;
use crate::domain::{render_prompt_from, Run, RunEvent, RunFailure, RunState, Start};
use crate::error::{Error, Result};
use crate::connections::Driver;
use crate::model_choice::AgentPermissions;

/// The link to the harness, and the provider runs open on: `claude`, or the mock a debug build was started with.
pub struct OnHarness {
    pub link: Arc<Link>,
    pub provider: String,
}

/// The harness driver a run on a `driver` instance opens on, where runs open on `provider`: the driver's own, or the
/// mock, which stands in for each.
pub fn provider_for(provider: &str, driver: Driver) -> String {
    if provider == MOCK {
        MOCK.into()
    } else {
        driver.name().into()
    }
}

/// The provider's own words to resume `id` in Terminal, from the provider table; refused where its CLI has none.
fn resume_words(driver: Driver, id: &str) -> Result<Vec<String>> {
    driver.resume_in_terminal(id).ok_or_else(|| Error::Proposal(no_resume_in_terminal(driver)))
}

fn no_resume_in_terminal(driver: Driver) -> String {
    format!("{} has no command to resume a session in Terminal, so this run stays in Gossamr.", driver.binary())
}

/// How long an old-path agent stopped by its recorded process has after SIGINT before its group gets SIGKILL, as the old
/// Codex path gave it.
const OLD_AGENT_STOPS_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// Under the data folder, what the old path kept for its agents: each one's MCP config file and token, the app's MCP
/// server's port file, and each Codex run's folder. Removed once every old agent is stopped.
const OLD_AGENT_FILES: &str = "agents";

/// The `harness_move` row of the one-time stop of the sessions finished runs of the old path still hold, which came a
/// release after both moves.
const FINISHED_OLD_SESSIONS: &str = "claude-finished";

/// Under the data folder, where the report server before that kept each agent's config file and token.
const OLDER_REPORT_FILES: &str = "report";

/// A run id the old path named a file or folder by.
fn plain_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A file the old Codex path wrote in a run's folder.
fn old_codex_file(name: &str) -> bool {
    let turn = |rest: &str, suffix: &str| rest.strip_suffix(suffix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    matches!(name, "final.txt" | "short-id" | "terminal" | "terminal-seen")
        || name.strip_prefix("events-").is_some_and(|r| turn(r, ".jsonl"))
        || name.strip_prefix("process-").is_some_and(|r| turn(r, ".json"))
        || name.strip_prefix("stderr-").is_some_and(|r| turn(r, ".log"))
        || name.strip_prefix("exit-").is_some_and(|r| turn(r, ""))
        || name.strip_prefix("asked-").is_some_and(|r| turn(r, ""))
}

/// Removes the files the old paths wrote under the data folder, by name, and then each folder that is left empty.
/// Nothing else in those folders is touched, so a data folder that shares a name with the work folder loses nothing.
fn remove_old_agent_files(data_dir: &std::path::Path) {
    let regular = |path: &std::path::Path| path.symlink_metadata().is_ok_and(|m| m.is_file());
    let names = |dir: &std::path::Path| -> Vec<String> { std::fs::read_dir(dir).map(|it| it.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect()).unwrap_or_default() };
    let remove = |path: std::path::PathBuf| {
        if regular(&path) {
            let _ = std::fs::remove_file(path);
        }
    };
    let agents = data_dir.join(OLD_AGENT_FILES);
    let runs = agents.join("runs");
    for id in names(&runs).into_iter().filter(|id| plain_id(id)) {
        let folder = runs.join(&id);
        if folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            names(&folder).into_iter().filter(|name| old_codex_file(name)).for_each(|name| remove(folder.join(name)));
            let _ = std::fs::remove_dir(folder);
        }
    }
    let _ = std::fs::remove_dir(&runs);
    remove(agents.join("port"));
    let report = data_dir.join(OLDER_REPORT_FILES);
    for dir in [&agents, &report] {
        let configs = names(dir).into_iter().filter(|name| name.strip_suffix(".json").is_some_and(plain_id));
        configs.for_each(|name| remove(dir.join(name)));
        let _ = std::fs::remove_dir(dir);
    }
}

/// The name the old path gave a run's session with `--name`.
fn old_session_name(run: &Run) -> String {
    format!("Gossamr: {} {}", run.item.as_ref().map_or("Agent", |i| i.key.as_str()), run.spec.role.as_str())
}

/// The sessions Claude's listing still has going for an old-path run: its own, an earlier one, or one that works in
/// its worktree. Claude lists a session at its clone root until its worktree exists, so one there under the name the
/// old launch gave it is the run's too. Without `by_worktree`, a session in its worktree must have that name too, so one
/// you started there yourself is left alone. An interactive session is never a run's.
fn old_sessions_of(listed: &[super::cli::AgentEntry], run: &Run, by_worktree: bool) -> Vec<super::cli::ShortId> {
    let real = |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let (worktree, clone, name) = (real(&run.expected_worktree), real(&run.spec.clone_path), old_session_name(run));
    let ids = run.session_ids();
    let live = |e: &super::cli::AgentEntry| match e.state.as_deref() {
        Some("stopped") => false,
        Some("done") => e.pid.is_some(),
        _ => true,
    };
    listed
        .iter()
        .filter(|e| e.kind.as_deref() != Some("interactive") && live(e))
        .filter_map(|e| {
            let id = e.id.as_deref().and_then(super::cli::ShortId::parse)?;
            let at = e.cwd.as_deref().map(|cwd| real(std::path::Path::new(cwd)));
            let named = e.name.as_deref() == Some(name.as_str());
            let in_its_place = at.as_ref() == Some(&worktree) && (by_worktree || named) || at.as_ref() == Some(&clone) && named;
            (ids.contains(&id) || in_its_place).then_some(id)
        })
        .collect()
}

/// Stops each session Claude's listing on the run's login still has going for an old-path run. Whether it found any.
pub(super) async fn stop_old_sessions(claude: &dyn super::cli::ClaudeCli, run: &Run) -> std::result::Result<bool, String> {
    stop_listed(claude, &claude.agents(true).await.map_err(|e| e.to_string())?, run, true).await
}

/// As `stop_old_sessions`, from a listing already read.
async fn stop_listed(claude: &dyn super::cli::ClaudeCli, listed: &[super::cli::AgentEntry], run: &Run, by_worktree: bool) -> std::result::Result<bool, String> {
    let found = old_sessions_of(listed, run, by_worktree);
    for id in &found {
        stop_old_session(claude, id).await?;
    }
    Ok(!found.is_empty())
}

/// `claude stop` of an old-path session. One it no longer has is gone already.
async fn stop_old_session(claude: &dyn super::cli::ClaudeCli, id: &super::cli::ShortId) -> std::result::Result<(), String> {
    match claude.stop(id).await {
        Err(e) if e.to_string().contains("No job matching") => Ok(()),
        other => other.map_err(|e| e.to_string()),
    }
}

/// The process the newest turn of an old-path Codex run recorded in its folder, `<data dir>/agents/runs/<run id>`:
/// `process-<turn>.json` beside `events-<turn>.jsonl`. It needs no login, so the move stops a run whose instance was removed.
fn old_codex_process(data_dir: &std::path::Path, run_id: &str) -> Option<crate::domain::RunProcess> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    if !(1..=64).contains(&run_id.len()) || !run_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let folder = data_dir.join(OLD_AGENT_FILES).join("runs").join(run_id);
    let turn = std::fs::read_dir(&folder).ok()?.filter_map(|e| e.ok()?.file_name().to_str()?.strip_prefix("events-")?.strip_suffix(".jsonl")?.parse::<u32>().ok()).max()?;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(folder.join(format!("process-{turn}.json"))).ok()?;
    let mut text = String::new();
    file.take(4096).read_to_string(&mut text).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(crate::domain::RunProcess { pid: u32::try_from(value["pid"].as_u64()?).ok()?, started: value["started"].as_u64()? })
}

/// Stops an old-path agent by the pid and start time its run stored: SIGINT to its group, then SIGKILL once it went or
/// `within` passed. A pid that is no longer the run's process is sent nothing.
async fn stop_recorded(process: &crate::domain::RunProcess, within: std::time::Duration) -> std::io::Result<()> {
    use harness::process::{alive, kill_led_group, signal_group};
    match signal_group(process, libc::SIGINT) {
        Ok(false) => return Ok(()),
        Err(e) if e.raw_os_error() != Some(libc::ESRCH) => return Err(e),
        _ => {}
    }
    let deadline = std::time::Instant::now() + within;
    while alive(process) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    kill_led_group(process);
    Ok(())
}

/// The harness's reason when the provider failed its protocol check, from the refusal of an open or a resume.
pub(super) fn not_supported_reason(why: &str) -> Option<&str> {
    why.split_once("(VersionNotSupported): ").map(|(_, reason)| reason)
}

/// Connects through the app's harness manager, which keeps the client token.
pub struct ViaSidecar(pub Arc<Option<crate::sidecar::Sidecar>>);

#[async_trait]
impl Connect for ViaSidecar {
    async fn connect(&self) -> std::result::Result<Client, String> {
        match self.0.as_ref() {
            Some(sidecar) => sidecar.client().await,
            None => Err("Gossamr has no folder for the harness.".into()),
        }
    }

    fn moved(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.0.as_ref().as_ref().map(|sidecar| sidecar.moved())
    }

    fn server(&self) -> Option<String> {
        self.0.as_ref().as_ref().and_then(|sidecar| sidecar.status().server).map(|server| server.host)
    }

    fn left(&self) {
        if let Some(sidecar) = self.0.as_ref() {
            sidecar.left();
        }
    }

    async fn host(&self) -> std::result::Result<Arc<dyn super::wave_host::Launch>, String> {
        let sidecar = self.0.as_ref().as_ref().ok_or("Gossamr has no folder for the harness.")?;
        let (program, dir, token, moves, moves_at) = sidecar.local_host().await?;
        Ok(Arc::new(super::wave_host::Spawned { program, dir, token, moves, moves_at }))
    }
}

/// The provider of a debug build's mock switch.
pub const MOCK: &str = "mock";

/// Why a run on your server isn't opened in Terminal: its worktree and its provider's session are on the server.
pub const ONLY_THIS_MAC: &str = "Taking over in Terminal works only on this Mac's harness. Move agents back to this Mac in Settings > Harness first.";

/// How long after a run launched the harness can create its session: an open waits for the shell and makes a clone.
const OPEN_TAKES_UP_TO_MS: i64 = 10 * 60 * 1000;

pub const HANDED_OVER_PERMISSION: &str = "It was handed over to Terminal, so answer it there.";
pub const ONLY_DENY_CUT: &str = "This request was too large to show whole, so it can only be denied.";
/// For a kind this build can't read, and a request Gossamr no longer has whole.
pub const ONLY_DENY_KIND: &str = "Gossamr can't show all of this request, so it can only be denied.";
pub const ONLY_DENY_MASKED: &str = "Part of this is hidden; run it yourself in Terminal if you trust it.";
pub const ONLY_DENY_INEXACT: &str = "Gossamr can't show this request exactly, so it can only be denied.";
pub const ONLY_DENY_MARKS: &str = "Part of this is a stack of marks Gossamr shows only as a count, so it can only be denied.";

/// How long clean-up waits for a session it closed to say so.
const CLOSE_TAKES_UP_TO: std::time::Duration = std::time::Duration::from_secs(30);

const INTERRUPTED_ROW: &str = "Stopped when Gossamr moved agents to the harness. Ask Pip to start it again.";
const INTERRUPTED_ASKING: &str = "Stopped when Gossamr moved agents to the harness, before you answered its question. Ask Pip to start it again.";

/// Why Clean up leaves a run whose session did something after git was asked, as a turn a message started.
const WORKING_AGAIN: &str = "It started working again, so it is not cleaned up. Clean it up once it is done.";

/// Why Clean up leaves a session running: it could not first ask what git would keep.
const UNCHECKED: &str = "Gossamr couldn't check this run's work before stopping its agent, so it left it running";

/// Why Attach refuses a run that waits on you in the middle of its turn.
pub const HAND_OVER_WAITING: &str = "It is waiting on you; answer or stop it first.";

/// Why Take over refuses a run with no request Gossamr can only deny: the others are answered here.
pub const TAKE_OVER_ONLY_DENY: &str = "Take over is for a request Gossamr can only deny. Answer this one here.";

/// Why Open in Terminal waits after it opened one for the run a moment ago.
pub const TERMINAL_OPENING_AGAIN: &str = "Terminal is still opening it. Use that window once it opens.";

/// Why Open in Terminal opened none: Resume here took the run back while it waited for its agent to go.
pub const TAKEN_BACK_FIRST: &str = "It was taken back before Terminal opened, so Terminal didn't open.";

/// Why Take over opened no Terminal: the harness's agent had not gone yet, or may still run.
pub const HANDED_OVER_NOT_GONE: &str = "It is handed over, but its agent hasn't stopped yet, so Terminal didn't open. Open in Terminal again once it has.";
pub const HANDED_OVER_MAY_RUN: &str = "It is handed over, but its agent may still run:";

/// How long Terminal may take to start the `claude` the app opened it on.
pub(super) const TERMINAL_STARTS_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

/// Why Resume here waits just after the app opened Terminal on the run.
pub const TERMINAL_OPENING: &str = "Terminal is still opening it. Quit it there once it opens, then Resume here.";

/// Why the resume command waits: the harness's agent has not gone yet, or may still run.
pub const AGENT_STOPPING: &str = "Its agent is still stopping.";

/// Why Resume here and the resume command refuse a run.
pub const NOT_HANDED_OVER: &str = "It isn't handed over to Terminal.";
pub const HARNESS_UNREACHABLE: &str = "Gossamr can't reach the harness, so it can't tell whether its agent has stopped. Try again in a moment.";
pub const TAKEN_BACK_ALREADY: &str = "Gossamr has taken this session back already. Resume here to go on with it.";

/// Why Attach refuses a run in a turn.
pub const HAND_OVER_IN_TURN: &str = "Its agent is in the middle of a turn, and opening it in Terminal would cut that turn short. Wait for the turn to end, or stop it first.";

/// A clean-up refusal, with how to remove the clone's settings when they are why: the clone note says the same.
fn with_way_out(refusal: &str, run: &Run) -> String {
    super::service::fresh::with_clone_way_out(refusal, &run.spec.clone_path)
}

/// Whether the shell that claimed a Terminal's marker in the file `claim`, pid `pid`, still holds the session
/// `resumed_by`. The rename that claimed it set the file's change time.
fn claim_holds(claim: &std::path::Path, pid: u32, resumed_by: Option<&str>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let claimed_at = std::fs::symlink_metadata(claim).ok().and_then(|meta| u64::try_from(meta.ctime()).ok());
    claimed_by(pid, claimed_at, resumed_by)
}

/// Whether pid `pid` is still the shell that claimed a marker at `claimed_at`, or the `claude --resume` it became:
/// yours, started no later than the claim, and naming the session `resumed_by`. A process that took its pid since
/// started after the claim, and one that isn't yours never ran Gossamr's script.
fn claimed_by(pid: u32, claimed_at: Option<u64>, resumed_by: Option<&str>) -> bool {
    yours(pid) && claimed_at.zip(harness::process::started_at(pid)).is_some_and(|(at, started)| started <= at) && resumed_by.is_none_or(|id| harness::process::may_name_id(pid, id))
}

/// A process other than the harness's agents that holds the provider session `resumed_by` of `run`: one that names
/// its id, or a provider's program in its worktree but for Claude's own worktrees inside it.
fn holder_of(run: &Run, resumed_by: &str) -> Option<u32> {
    let markers: Vec<&str> = harness::provider::Provider::ALL.iter().flat_map(|provider| provider.markers().iter().copied()).collect();
    let folder = session_folder(run);
    harness::process::holding(resumed_by, &folder, &markers, &[], &[folder.join(".claude").join("worktrees")])
}

fn already_in_terminal(pid: u32) -> String {
    format!("Its agent already runs in Terminal (pid {pid}). Use that window, or quit it there first.")
}

/// Whether pid `pid` runs and is yours to signal: another user's process answers that it may not be.
fn yours(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing; it only asks whether the process exists and may be signalled.
    libc::pid_t::try_from(pid).is_ok_and(|pid| unsafe { libc::kill(pid, 0) } == 0)
}

/// Whether the harness says it no longer holds `session` handed over, as after a take back the app missed. A harness
/// that doesn't say, or a listing that fails, counts as not.
async fn taken_elsewhere(link: &Link, session: &str) -> bool {
    link.listed(session).await.is_some_and(|row| row["handed_over"] == false)
}

/// The harness's refusal as a sentence for the person: its words without the kind it starts with, and `session`, an id
/// that means nothing to the person, said as "it".
fn plain_refusal(why: &str, session: &str) -> String {
    let said = why.strip_prefix("refused: ").unwrap_or(why);
    let said = said.replace(&format!("session {session}'s "), "its ").replace(&format!("session {session} "), "it ");
    let mut chars = said.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A session a cut nobody chose closed, which a message may resume: not one the person stopped, handed over or cleaned
/// up, and not one whose question waits for its answer.
fn resumable(follow: &crate::domain::SessionFollow) -> bool {
    follow.closed && !follow.ended && follow.cut.is_some() && follow.question.is_none()
}

/// A finished run whose session a restart closed, or the app closed at rest, which a message wakes, as on the old
/// path: not one you stopped, handed over or cleaned up, and not one whose question waits for its answer. A failed run
/// wakes only from a close at rest: it took a message while its session ran.
fn wakes(run: &Run, follow: &crate::domain::SessionFollow) -> bool {
    let over = run.state == RunState::Done || run.state == RunState::Failed && follow.rested;
    over && follow.closed && !follow.ended && !run.handed_over && run.worktree_removed_at.is_none() && follow.question.is_none()
}

/// A run a usage limit failed whose session closed while it waited for the reset (a restart, Claude exiting), which a
/// message resumes: not one you stopped, handed over or cleaned up, and not one whose question waits for its answer.
fn limit_resumes(run: &Run, follow: &crate::domain::SessionFollow) -> bool {
    run.state == RunState::Failed
        && matches!(run.failure, Some(RunFailure::UsageLimit { .. }))
        && follow.closed
        && !follow.ended
        && !run.handed_over
        && run.worktree_removed_at.is_none()
        && follow.question.is_none()
}

/// What an agent of the old path reads when the move to the harness stopped it.
pub const INTERRUPTED: &str = "Gossamr stopped this agent when it moved agents to the harness, and it can't pick up where it stopped. Its worktree is kept; Clean up removes it. Ask Pip to start it again.";
pub const INTERRUPTED_BEFORE_ANSWER: &str = "Gossamr stopped this agent when it moved agents to the harness, before you answered its question, and it can't pick up where it stopped. Its worktree is kept; Clean up removes it. Ask Pip to start it again.";
/// The same for a run that never stored its session, which Clean up can't remove.
const INTERRUPTED_UNCLEANABLE: &str = "Gossamr stopped this agent when it moved agents to the harness, and it can't pick up where it stopped. Its worktree is kept; remove it yourself once you no longer need it. Ask Pip to start it again.";
const INTERRUPTED_BEFORE_ANSWER_UNCLEANABLE: &str = "Gossamr stopped this agent when it moved agents to the harness, before you answered its question, and it can't pick up where it stopped. Its worktree is kept; remove it yourself once you no longer need it. Ask Pip to start it again.";

pub use super::consumer::CARRY_ONS;

/// How long the carry on after a restart waits for the app to catch up with the harness's sessions.
pub(super) const CATCH_UP_TAKES_UP_TO: std::time::Duration = std::time::Duration::from_secs(30);

/// Why a message did not reach an agent that its resume started again.
pub const RESUMED_NOT_SENT: &str = "It started again, but your message didn't reach it, so send it again:";

/// The way on from a carry on the harness's rules refused: a message, which the rules do not govern.
pub const CARRY_ON_BY_MESSAGE: &str = "Message the agent to go on.";

/// The prompt that takes up a turn a restart cut.
pub const CARRY_ON: &str = "The harness restarted while you were working, so your last turn was cut short. Carry on where you left off.";

const NO_BRIEF: &str = "Gossamr stopped before it sent the agent its brief, so the session was closed. Ask Pip to start it again.";

/// What runs open on: the harness's own driver for each provider (`claude` stands for that), or the mock a debug build
/// was started with.
pub fn provider(mock: bool) -> &'static str {
    if mock {
        MOCK
    } else {
        "claude"
    }
}

/// The run sheet says it, so a mock run is never taken for a real one.
pub const ON_THE_MOCK: &str = "This run is on a mock script, not on Claude. Nothing it says is real.";

/// The mock works in the clone as it is; every other provider in a new worktree on the run's branch, on the login
/// folder of the run's instance as the person typed it (`None`: their usual setup). Effort is the provider's own, since
/// no agent chooses one yet. `permissions` is the Settings choice when the run starts; the harness keeps it for every
/// resume of the session.
pub fn open_op(run: &Run, provider: &str, model: Option<String>, login: Option<String>, permissions: AgentPermissions) -> Op {
    let spec = &run.spec;
    let mock = provider == MOCK;
    Op::Open {
        provider: provider.to_owned(),
        cwd: mock.then(|| spec.clone_path.clone()),
        repo: (!mock).then(|| spec.repo.clone()),
        base: (!mock).then(|| spec.base.clone()),
        branch: (!mock).then(|| spec.name.clone()),
        locked: false,
        model,
        login: login.filter(|_| !mock),
        effort: None,
        permissions,
        ends_with_client: false,
        tools: crate::agent::agent_tools::client_tools(),
        result_schema: Some(super::report::result_schema()),
        agent: None,
    }
}

/// Why the harness opened no session, in the app's words where the cause is known.
fn no_session(why: &str, provider: &str) -> String {
    if !why.contains(&format!("no provider {provider}")) {
        return why.to_owned();
    }
    if provider == MOCK {
        // No switch is named: this text is in a release build too, and the release build holds none of their names.
        "the harness serves no mock script, since it was started without one. Stop it in Settings > Harness, or give it a data folder of its own, and start Gossamr again.".into()
    } else {
        format!("the harness has no {provider} driver: it found no {provider} CLI when it started. Install it, then restart the harness in Settings > Harness.")
    }
}

/// The folder a run's session works in: the clone for the mock, else the worktree the harness makes beside the clone,
/// `<clone>+worktrees/<branch>`, as `harness::work` names it.
fn session_folder(run: &Run) -> std::path::PathBuf {
    // The worktree the harness reported, kept with the branch it made; a session with no branch works in the clone.
    match run.branch {
        Some(_) => run.expected_worktree.clone(),
        None => run.spec.clone_path.clone(),
    }
}

/// The first prompt: the brief the person approved. The harness adds its own guard as system text.
pub fn first_prompt(run: &Run) -> String {
    render_prompt_from(&run.spec, Start::HarnessWorktree)
}

impl RunService {
    pub fn with_harness(mut self, on: OnHarness) -> Self {
        on.link.set_permissions(self.settings().permissions);
        self.harness = Some(on);
        self
    }

    /// Opens `run`'s session and sends it the brief. The run is read again after, since the link stores what the
    /// session's first events said as they come.
    pub(super) async fn open_on_harness(&self, run: &mut Run, model: Option<String>, driver: Driver) -> Result<std::result::Result<(), Failure>> {
        let Some(on) = &self.harness else { return Ok(Err(Failure::Harness("Gossamr has no harness to run agents on.".into()))) };
        let provider = provider_for(&on.provider, driver);
        if provider == MOCK {
            let row = RunEvent { run_id: run.id.clone(), seq: 0, at: chrono::Utc::now(), kind: "update".into(), text: ON_THE_MOCK.into(), detail: None };
            self.core.append_run_events(&run.id, &[row]).await?;
        }
        let config = crate::config::AppConfig::load(&self.core.data_dir());
        let login = config.providers.iter().find(|p| p.id == run.instance_id()).and_then(|p| p.config.config_dir.clone());
        let opened = on.link.open(&run.id, open_op(run, &provider, model, login, on.link.permissions())).await;
        // The link may have bound the session, and applied its first events, before a later step failed.
        *run = self.load(&run.id).await?;
        let session = match opened {
            Ok(session) => session,
            Err(why) => return Ok(Err(self.not_opened(run, &why, &provider))),
        };
        // `call` in two steps, so a slow answer to the brief gives up too, under the launch lock, and each step says its own why.
        let limit = on.link.follow_limit() * 2;
        let briefed = match tokio::time::timeout(limit, on.link.ask(Op::Send { permissions: None, session: session.clone(), text: first_prompt(run) })).await {
            Ok(Ok(_)) => on.link.follow_taken(&session).await.map_err(|why| format!("it took the brief, but Gossamr couldn't watch it: {why}")),
            Ok(Err(why)) => Err(format!("it didn't take the brief: {why}")),
            Err(_) => Err(format!("the harness didn't answer when it was sent the brief, within {} seconds", limit.as_secs())),
        };
        if let Err(why) = briefed {
            let mut applied = on.link.applied();
            let _ = on.link.stop(&session).await;
            // A session that failed before it took the brief says why in its own events, up to its close: a Codex that
            // failed the protocol check keeps that as the run's reason.
            let closed = async {
                while !matches!(self.core.session_run(&session).await, Ok(Some((_, follow))) if follow.closed) {
                    if applied.changed().await.is_err() {
                        return;
                    }
                }
            };
            let _ = tokio::time::timeout(CLOSE_TAKES_UP_TO, closed).await;
            *run = self.load(&run.id).await?;
            if matches!(run.failure, Some(crate::domain::RunFailure::VersionNotSupported { .. })) {
                return Ok(Ok(()));
            }
            return Ok(Err(Failure::Harness(why)));
        }
        // Kept so the start-up pass never takes a run whose brief waits for a slot for one that never got it.
        let kept = self.core.apply_session(&session, |_, follow| {
            follow.briefed = true;
            Vec::new()
        });
        if let Err(e) = kept.await {
            let _ = on.link.stop(&session).await;
            *run = self.load(&run.id).await?;
            return Ok(Err(Failure::Harness(format!("it took the brief, but Gossamr couldn't keep that it did: {e}"))));
        }
        // A first turn that ended before the brief was kept found its run not briefed, so nothing asked for its close.
        on.link.rest_again(&session).await;
        // The branch and worktree are the harness's: the run's pull request and its clean-up are found by them.
        match on.link.listed(&session).await {
            Some(row) => {
                let (branch, worktree) = (row["branch"].as_str().map(str::to_owned), row["cwd"].as_str().map(std::path::PathBuf::from));
                if let (Some(branch), Some(worktree)) = (branch, worktree) {
                    let kept = self.core.apply_session(&session, move |run, _| {
                        run.branch = Some(branch);
                        run.expected_worktree = worktree;
                        Vec::new()
                    });
                    if let Err(e) = kept.await {
                        let _ = on.link.stop(&session).await;
                        *run = self.load(&run.id).await?;
                        return Ok(Err(Failure::Harness(format!("it opened a session, but Gossamr couldn't keep its branch: {e}"))));
                    }
                }
            }
            None => eprintln!("the harness didn't list session {session}, so run {} has no branch yet", run.id),
        }
        *run = self.load(&run.id).await?;
        Ok(Ok(()))
    }

    /// Why a run's session did not open: its provider failed the protocol check, naming the version Gossamr last saw,
    /// or the harness's words.
    fn not_opened(&self, run: &Run, why: &str, provider: &str) -> Failure {
        match not_supported_reason(why) {
            Some(reason) => Failure::VersionNotSupported { version: self.core.provider_version(run.instance_id()), reason: reason.to_owned() },
            None => Failure::Harness(no_session(why, provider)),
        }
    }

    /// Fails `run` when the harness refused to resume it because its provider failed the protocol check, so it reads
    /// as not supported, as at a start; the refusal is said as the run's reason. `None` for any other refusal.
    pub(super) async fn failed_check(&self, run: &Run, why: &str) -> Option<Result<String>> {
        let reason = not_supported_reason(why)?;
        let failure = Failure::VersionNotSupported { version: self.core.provider_version(run.instance_id()), reason: reason.to_owned() };
        Some(async {
            let mut run = self.load(&run.id).await?;
            self.fail(&mut run, &failure).await?;
            Ok(failure.to_string())
        }.await)
    }

    /// After the harness restarted: resumes each run whose turn an end nobody asked for cut, with "carry on", unless it is
    /// a wave's agent, its session waits on the person (a question), the app stopped it, or it was carried on `CARRY_ONS` times in a row
    /// with no turn ending by itself between. What the harness refuses, and why, goes on the run's timeline.
    pub async fn carry_on_after_restart(&self) {
        let Some(on) = &self.harness else { return };
        // The old harness's end of each turn it cut reaches the app only once the link has reconnected and caught up.
        if !on.link.caught_up(self.catch_up).await {
            eprintln!("the app had not caught up with the harness's sessions within {:?} of the harness answering, so only the runs it had read as cut are carried on", self.catch_up);
        }
        let stopped = crate::domain::RunQuery { states: Some(vec![RunState::Stopped]), ..Default::default() };
        let Ok(runs) = self.core.runs_list(&stopped).await else { return };
        for run in runs {
            let Some(session) = run.harness_session.clone() else { continue };
            // A wave waits, interrupted, for the person's "Resume wave", which uses the pipeline's own resume.
            if self.core.is_wave_run(&run.id).await {
                continue;
            }
            // As a message holds it for its resume, and read again under it: a message, or another pass, that resumed
            // the session meanwhile has taken its cut, so only one of them sends.
            let _turn = self.launching.lock().await;
            let Ok(Some((_, follow))) = self.core.session_run(&session).await else { continue };
            // Terminal has it: only Resume here takes it back.
            let handed_over = self.load(&run.id).await.map_or(true, |run| run.handed_over);
            if handed_over || follow.cut.is_none() || !follow.closed || follow.ended || follow.question.is_some() || follow.carry_ons >= CARRY_ONS {
                continue;
            }
            let said = match on.link.carry_on(&session, CARRY_ON).await {
                Ok(()) => "Carried on after the harness restarted".to_owned(),
                Err(why) if not_supported_reason(&why).is_some() => match self.failed_check(&run, &why).await {
                    Some(Ok(_)) => continue,
                    _ => format!("Not carried on after the harness restarted: {}", plain_refusal(&why, &session)),
                },
                // Only the harness's rule for a carry on keeps it, and a message is no carry on: say so. A session the
                // harness keeps takes no message either, so its reason stands alone.
                Err(why) if why.contains("may not carry on") => format!("Not carried on after the harness restarted: {}. {CARRY_ON_BY_MESSAGE}", plain_refusal(&why, &session).trim_end_matches('.')),
                Err(why) => format!("Not carried on after the harness restarted: {}", plain_refusal(&why, &session)),
            };
            let row = RunEvent { run_id: run.id.clone(), seq: 0, at: chrono::Utc::now(), kind: "follow_up".into(), text: said, detail: None };
            if let Err(e) = self.core.append_run_events(&run.id, &[row]).await {
                eprintln!("couldn't record the carry on of run {}: {e}", run.id);
            }
        }
    }

    /// From the app's start: carries on once the harness answers, then again after each harness `starts` counts, from
    /// Settings too. A start is counted before its harness can answer, so the pass that waited for the answer covers
    /// it, and no start is carried on twice.
    pub async fn carry_on_at_each_start(&self, mut starts: tokio::sync::watch::Receiver<u64>) {
        let Some(on) = &self.harness else { return };
        loop {
            on.link.answers().await;
            starts.mark_unchanged();
            self.carry_on_after_restart().await;
            if starts.changed().await.is_err() {
                return;
            }
        }
    }

    /// Once, when Claude's runs first go to the harness: stops each agent the old `claude --bg` path still has going,
    /// by the session the app's own database names for its run (or, for a launch a quit cut before it named one, the
    /// session working in its worktree), and marks the run interrupted. A launch a quit cut with no old agent found is
    /// failed as interrupted. Its worktree stays; Clean up removes it with git. A queued run is left alone, and starts
    /// on the harness; a finished one keeps its state, and the session it may still hold open is stopped once. A stop
    /// that fails, or a login that can't be read, leaves its step to be tried again at the next start. Once both moves
    /// are done, the files the old paths kept for their agents go.
    pub async fn move_to_harness(&self) {
        for driver in [Driver::Claude, Driver::Codex] {
            self.move_runs_of(driver).await;
        }
        if self.harness.is_some() && matches!(self.core.harness_moved(FINISHED_OLD_SESSIONS).await, Ok(false)) && self.stop_finished_old_sessions().await {
            if let Err(e) = self.core.mark_harness_moved(FINISHED_OLD_SESSIONS).await {
                eprintln!("couldn't note that finished runs' old sessions were stopped; it runs again at the next start: {e}");
            }
        }
        let mut moved = true;
        for driver in [Driver::Claude, Driver::Codex] {
            moved &= matches!(self.core.harness_moved(driver.name()).await, Ok(true));
        }
        if moved {
            remove_old_agent_files(&self.core.data_dir());
        }
    }

    /// The move of the runs on `driver` instances, once for each driver: Codex's runs moved a release after Claude's.
    /// A Codex agent of the old path is its `codex exec` process, stopped by the pid and start time its run stored.
    async fn move_runs_of(&self, driver: Driver) {
        let name = driver.name();
        if self.harness.is_none() || !matches!(self.core.harness_moved(name).await, Ok(false)) {
            return;
        }
        let going = vec![RunState::Launching, RunState::Working, RunState::NeedsAnswer, RunState::NeedsPermission, RunState::SystemBlocked, RunState::Unknown];
        // Listed and read under the lock, so a run that ended while a launch held it is not marked interrupted.
        let _turn = self.launching.lock().await;
        let Ok(runs) = self.core.runs_list(&crate::domain::RunQuery { states: Some(going.clone()), ..Default::default() }).await else { return };
        // Every run passed over is left for the next start, so the move is marked done only once none is.
        let mut all_stopped = true;
        let left = |run: &Run, why: &str| eprintln!("the move to the harness left run {} for the next start: {why}", run.id);
        // Launches a quit cut with no old agent found: an open on the harness, or one of the old path that never started.
        let mut cut = vec![];
        for run in runs.iter().filter(|run| run.harness_session.is_none()) {
            // As the old Codex path's own stop read it: the newest turn's record in the run's folder, else the run's row.
            // It needs no login, so it is stopped whatever the login says.
            let recorded = old_codex_process(&self.core.data_dir(), &run.id).or_else(|| run.process.clone());
            // Only a removed instance, or a process on record, goes on without a toolchain: its run is still marked
            // interrupted, so the move can finish, and its clean-up goes by git alone. Its driver is then what the run
            // recorded: only the old Codex path stored its agent's process. A login that can't be read now may be read
            // at the next start.
            let tc = match self.observing_toolchain_of(run).await {
                Ok(tc) => Some(tc),
                Err(super::toolchain::ToolchainError::UnknownInstance(_)) => None,
                Err(_) if recorded.is_some() => None,
                Err(e) => {
                    left(run, &format!("its login can't be read: {}", Failure::from(e)));
                    all_stopped = false;
                    continue;
                }
            };
            let of = tc.as_ref().map_or(if recorded.is_some() { Driver::Codex } else { Driver::Claude }, |tc| tc.driver);
            if of != driver {
                continue;
            }
            let claude = tc.as_ref().and_then(super::toolchain::Toolchain::claude).filter(|_| driver == Driver::Claude);
            // Whether an agent of the old path was there to stop. A launch a quit cut before it stored its session is
            // found by its worktree in Claude's listing, or by the process its Codex run folder recorded.
            let stopped = match (claude, &recorded, &run.short_id) {
                (Some(claude), _, Some(short_id)) => stop_old_session(claude.as_ref(), short_id).await.map(|()| true),
                (Some(claude), _, None) => stop_old_sessions(claude.as_ref(), run).await,
                (None, Some(process), _) => stop_recorded(process, OLD_AGENT_STOPS_WITHIN).await.map(|()| true).map_err(|e| e.to_string()),
                (None, None, short_id) => Ok(short_id.is_some()),
            };
            match stopped {
                Ok(true) => {}
                // No old agent ever started for it, or this is an open on the harness a quit cut. Failed below, once
                // the session the harness may have opened for it is closed.
                Ok(false) if run.state == RunState::Launching => {
                    cut.push(run);
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    left(run, &format!("its agent couldn't be stopped: {e}"));
                    all_stopped = false;
                    continue;
                }
            }
            let mut run = match self.load(&run.id).await {
                Ok(run) => run,
                Err(e) => {
                    left(&run.clone(), &format!("it couldn't be read again: {e}"));
                    all_stopped = false;
                    continue;
                }
            };
            if !going.contains(&run.state) {
                continue;
            }
            // A question it waited on goes with it, as at a Stop: nothing can answer it now.
            let asked = run.needs.is_some() && run.state == RunState::NeedsAnswer;
            self.core.asks().cancel(&run.id);
            run.needs = None;
            run.asking = false;
            let said = if asked { INTERRUPTED_ASKING } else { INTERRUPTED_ROW };
            let row = RunEvent { run_id: run.id.clone(), seq: 0, at: chrono::Utc::now(), kind: "stop".into(), text: said.into(), detail: None };
            if let Err(e) = self.core.append_run_events(&run.id, &[row]).await {
                eprintln!("couldn't record that run {} was interrupted: {e}", run.id);
            }
            run.state = RunState::Failed;
            run.error = Some(match (asked, run.short_id.is_some()) {
                (true, true) => INTERRUPTED_BEFORE_ANSWER,
                (false, true) => INTERRUPTED,
                // Clean up needs the session the run never stored.
                (true, false) => INTERRUPTED_BEFORE_ANSWER_UNCLEANABLE,
                (false, false) => INTERRUPTED_UNCLEANABLE,
            }.into());
            run.failure = Some(crate::domain::RunFailure::Interrupted);
            run.ended_at = Some(chrono::Utc::now());
            if let Err(e) = self.store(&run).await {
                eprintln!("couldn't mark run {} interrupted: {e}", run.id);
                all_stopped = false;
            }
            // It waited on you: Pip hears that it can't be answered now.
            if asked {
                self.notifier.notify(&run, super::tracker::Attention::Failed);
            }
        }
        if let Some(on) = self.harness.as_ref().filter(|_| !cut.is_empty()) {
            if self.close_cut_opens(on, &cut).await {
                for run in cut {
                    self.fail_cut(run).await;
                }
            }
        }
        if all_stopped {
            if let Err(e) = self.core.mark_harness_moved(name).await {
                eprintln!("couldn't note that the old path's agents were stopped; it runs again at the next start: {e}");
            }
        }
    }

    /// At start, under the launch lock, so no open runs meanwhile. It closes a session the harness runs for an open
    /// the app quit in the middle of: on the repo and branch of a run still Launching with no session, created just
    /// after that run launched, and bound to no run; that run is interrupted. And it closes the session of a run whose
    /// brief the harness never took, failing the run if it still launches. Either would be an agent no run can stop or
    /// clean up.
    pub async fn sweep_harness(&self) {
        let Some(on) = &self.harness else { return };
        let _turn = self.launching.lock().await;
        let Ok(runs) = self.core.runs_list(&crate::domain::RunQuery::default()).await else { return };
        if !self.close_cut_opens(on, &runs.iter().collect::<Vec<_>>()).await {
            return;
        }
        // An open the app quit in the middle of never binds its run now. A run of the old path is the move's, and one
        // whose launch a quit cut looks the same, so none is failed here until the move of its own driver is done:
        // until then that move fails those it found no old agent for.
        let moved = [matches!(self.core.harness_moved(Driver::Claude.name()).await, Ok(true)), matches!(self.core.harness_moved(Driver::Codex.name()).await, Ok(true))];
        let cut = |run: &&Run| run.state == RunState::Launching && run.harness_session.is_none() && run.short_id.is_none();
        for run in runs.iter().filter(cut) {
            let driver = match self.observing_toolchain_of(run).await {
                Ok(tc) => Some(tc.driver),
                Err(super::toolchain::ToolchainError::UnknownInstance(_)) if old_codex_process(&self.core.data_dir(), &run.id).or_else(|| run.process.clone()).is_some() => Some(Driver::Codex),
                Err(super::toolchain::ToolchainError::UnknownInstance(_)) => Some(Driver::Claude),
                Err(_) => None,
            };
            let its_move_done = match driver {
                Some(Driver::Claude) => moved[0],
                Some(Driver::Codex) => moved[1],
                Some(_) => true,
                None => moved[0] && moved[1],
            };
            if its_move_done {
                self.fail_cut(run).await;
            }
        }
        for run in runs.iter().filter(|run| matches!(run.state, RunState::Launching | RunState::Failed)) {
            let Some(session) = &run.harness_session else { continue };
            let Ok(Some((_, follow))) = self.core.session_run(session).await else { continue };
            if follow.briefed || follow.closed {
                continue;
            }
            let _ = on.link.stop(session).await;
            if run.state == RunState::Launching {
                if let Ok(mut run) = self.load(&run.id).await {
                    // A failed write is tried again at the next start, which finds the run as it was.
                    if let Err(e) = self.fail(&mut run, &Failure::Harness(NO_BRIEF.into())).await {
                        eprintln!("couldn't fail run {} that never got its brief: {e}", run.id);
                    }
                }
            }
        }
    }

    /// Closes each session the harness runs for an open the app quit in the middle of: on the repo and branch of one of
    /// `runs` still Launching with no session, created just after that run launched, and bound to no run. Whether the
    /// harness's sessions could be listed.
    async fn close_cut_opens(&self, on: &OnHarness, runs: &[&Run]) -> bool {
        let Ok(listed) = on.link.call(Op::Sessions).await else { return false };
        for row in listed.as_array().into_iter().flatten().filter(|row| row["running"] == true) {
            let (Some(id), Some(repo), Some(branch), Some(created)) = (row["id"].as_str(), row["repo"].as_str(), row["branch"].as_str(), row["created_ms"].as_i64()) else { continue };
            let opened_for = |run: &&&Run| {
                run.state == RunState::Launching
                    && run.harness_session.is_none()
                    && run.spec.repo == repo
                    && run.spec.name == branch
                    && run.launched_at.is_some_and(|at| (0..=OPEN_TAKES_UP_TO_MS).contains(&(created - at.timestamp_millis())))
            };
            if runs.iter().any(|run| opened_for(&run)) && matches!(self.core.session_run(id).await, Ok(None)) {
                let _ = on.link.call(Op::Close { session: id.to_owned() }).await;
            }
        }
        true
    }

    /// Fails a run a quit left launching with no session, as interrupted, if it still is.
    async fn fail_cut(&self, run: &Run) {
        if let Ok(mut run) = self.load(&run.id).await {
            if run.state == RunState::Launching && run.harness_session.is_none() {
                if let Err(e) = self.fail(&mut run, &Failure::Interrupted).await {
                    eprintln!("couldn't fail run {} that a restart left launching: {e}", run.id);
                }
            }
        }
    }

    /// A finished run of the old path can still hold its `--bg` session open, and once its login is removed nothing
    /// reaches it, so the move stops each while its worktree is there and its login is known. Clean up stops them too.
    /// Whether none was passed over.
    async fn stop_finished_old_sessions(&self) -> bool {
        let over = vec![RunState::Done, RunState::Stopped, RunState::Failed];
        let Ok(runs) = self.core.runs_list(&crate::domain::RunQuery { states: Some(over), ..Default::default() }).await else { return false };
        let old = |run: &&Run| {
            let kept = run.worktree_removed_at.is_none() && (run.short_id.is_some() || run.expected_worktree.symlink_metadata().is_ok());
            run.harness_session.is_none() && (kept || !run.leftover_sessions().is_empty())
        };
        let mut listings: std::collections::HashMap<String, Vec<super::cli::AgentEntry>> = Default::default();
        let mut all_stopped = true;
        for run in runs.iter().filter(old) {
            let tc = match self.observing_toolchain_of(run).await {
                Ok(tc) => tc,
                Err(super::toolchain::ToolchainError::UnknownInstance(_)) => continue,
                Err(e) => {
                    eprintln!("the move to the harness left run {} for the next start: its login can't be read: {}", run.id, Failure::from(e));
                    all_stopped = false;
                    continue;
                }
            };
            let Some(claude) = tc.claude() else { continue };
            if !listings.contains_key(&tc.instance_id) {
                match claude.agents(true).await {
                    Ok(listed) => listings.insert(tc.instance_id.clone(), listed),
                    Err(e) => {
                        eprintln!("the move to the harness left run {} for the next start: its sessions couldn't be listed: {e}", run.id);
                        all_stopped = false;
                        continue;
                    }
                };
            }
            // A finished run's worktree may be where you went on with its work in a session of your own.
            if let Err(e) = stop_listed(claude.as_ref(), &listings[&tc.instance_id], run, false).await {
                eprintln!("the move to the harness left run {} for the next start: its session couldn't be stopped: {e}", run.id);
                all_stopped = false;
            }
        }
        all_stopped
    }

    /// The link of a run that is a harness session, and its session.
    fn on_harness_of<'a>(&'a self, run: &'a Run) -> Option<(&'a Link, &'a str)> {
        Some((&self.harness.as_ref()?.link, run.harness_session.as_deref()?))
    }

    /// Sends the person's or Pip's text to a run on the harness: the answer to its open question, else a message.
    /// `None` for a run that is not on the harness.
    pub(super) async fn send_on_harness(&self, run: &Run, text: &str) -> Option<Result<(Run, Delivery)>> {
        let (link, session) = self.on_harness_of(run)?;
        let follow = self.core.session_run(session).await.ok().flatten().map(|(_, follow)| follow).unwrap_or_default();
        // A session just taken back or resumed is starting again: its run reads stopped until its `started` comes.
        let starting = follow.taken_back || follow.resuming;
        // A turn failed and its session still runs (a refused signature, a provider error): the message is its next
        // prompt, and the turn it starts takes the run out of Failed.
        let runs_on = run.state == RunState::Failed && follow.briefed && !follow.closed;
        // Only a run Resume here took back: a Stopped run whose turn a cancel or a deny ended takes no message, as before.
        // So does one whose first prompt was dropped while Terminal held it: a message tries again once it lets go.
        let runs_on = runs_on || run.state == RunState::Stopped && (follow.resumed_here || follow.waits_for_terminal) && !follow.closed;
        if !starting && !runs_on && (matches!(run.state, RunState::Stopped | RunState::Failed) && resumable(&follow) || wakes(run, &follow) || limit_resumes(run, &follow)) {
            return Some(self.resume_on_harness(link, session, run, text).await);
        }
        if !starting && !runs_on && matches!(run.state, RunState::Queued | RunState::Launching | RunState::Failed | RunState::Stopped) {
            return Some(Err(Error::Proposal(format!("This run is {}, so it takes no message.", run.state.as_str()))));
        }
        Some(match link.send(session, text).await {
            Ok(answered) => self.load(&run.id).await.map(|run| (run, if answered { Delivery::Answered } else { Delivery::Queued })),
            // It found the session closing at rest: once it has closed, the message resumes it.
            Err(why) if why == super::link::NOT_RUNNING && self.closed_at_rest(link, session).await => self.resume_on_harness(link, session, run, text).await,
            Err(why) if why == super::link::ANSWER_ON_ITS_WAY || why == super::link::NOT_RUNNING => Err(Error::Proposal(why)),
            // The message found the agent lost: it starts it again, as the run now says to.
            Err(why) if why == super::consumer::AGENT_LOST => self.resume_on_harness(link, session, run, text).await,
            Err(why) => Err(Error::Proposal(format!("The harness didn't take it: {why}"))),
        })
    }

    /// Whether `session` is one the app closed at rest, once its close has come, which waits up to `CLOSE_TAKES_UP_TO`.
    async fn closed_at_rest(&self, link: &Link, session: &str) -> bool {
        let mut applied = link.applied();
        let closed = tokio::time::timeout(CLOSE_TAKES_UP_TO, async {
            loop {
                match self.core.session_run(session).await {
                    Ok(Some((_, follow))) if !follow.rested => return false,
                    Ok(Some((_, follow))) if follow.closed => return true,
                    Ok(Some(_)) => {}
                    _ => return false,
                }
                // Read again on each event applied, or after a moment: the close is written in its own transaction.
                if let Ok(Err(_)) = tokio::time::timeout(std::time::Duration::from_millis(100), applied.changed()).await {
                    return false;
                }
            }
        });
        closed.await.unwrap_or(false)
    }

    async fn resume_on_harness(&self, link: &Link, session: &str, run: &Run, text: &str) -> Result<(Run, Delivery)> {
        match link.resume_with(session, text).await {
            Ok(()) => self.load(&run.id).await.map(|run| (run, Delivery::Resumed)),
            Err(super::link::NotResumed::Refused(why)) if not_supported_reason(&why).is_some() => {
                let said = self.failed_check(run, &why).await.expect("checked above")?;
                Err(Error::Proposal(said))
            }
            Err(super::link::NotResumed::Refused(why)) => Err(Error::Proposal(format!("The harness didn't resume it: {}", plain_refusal(&why, session)))),
            Err(super::link::NotResumed::NotSent(why)) => Err(Error::Proposal(format!("{RESUMED_NOT_SENT} {}", plain_refusal(&why, session)))),
        }
    }

    /// Allows or denies one open permission request of `run_id`, once, for that request alone. Only the person's page
    /// calls this: an allow is theirs to give, never Pip's or an agent's.
    pub async fn answer_permission(&self, run_id: &str, request: &str, decision: Decision) -> Result<Run> {
        let refuse = |why: &str| Err(Error::Proposal(why.to_owned()));
        if decision == Decision::Other {
            return refuse("An answer is allow or deny.");
        }
        // Judged on what the page shows: the harness's own copy where the app holds it, else the app-masked one.
        let run = self.core.shown(self.load(run_id).await?);
        let Some((link, session)) = self.on_harness_of(&run) else { return refuse("This run isn't on the harness: answer it in Terminal.") };
        if run.handed_over {
            return refuse(HANDED_OVER_PERMISSION);
        }
        if matches!(run.state, RunState::Queued | RunState::Launching | RunState::Done | RunState::Failed | RunState::Stopped) {
            return refuse(&format!("This run is {}, so it has no request to answer.", run.state.as_str()));
        }
        let Some(open) = run.permissions.iter().find(|open| open.id == request) else { return refuse(super::link::NOT_OPEN) };
        // The command is the gate: the flag is what the page reads, and a masked request or one with no whole input
        // is refused whatever it says.
        let exact = super::consumer::shows_exactly(&open.input);
        let stacked = super::consumer::stacks_marks(&open.input);
        let unread = open.kind == PermissionKind::Other;
        if (open.deny_only || open.masked || !open.input.is_object() || !exact || stacked || unread) && decision == Decision::Allow {
            // The input of a request the harness cut is text.
            let why = if open.masked {
                ONLY_DENY_MASKED
            } else if open.input.is_string() {
                ONLY_DENY_CUT
            } else if !exact {
                ONLY_DENY_INEXACT
            } else if stacked {
                ONLY_DENY_MARKS
            } else {
                ONLY_DENY_KIND
            };
            return refuse(why);
        }
        match link.permit(session, request, decision).await {
            Ok(()) => self.load(run_id).await.map(|run| self.core.shown(run)),
            Err(why) if why == super::link::NOT_OPEN || why == super::link::NOT_RUNNING_TO_ANSWER => refuse(&why),
            Err(why) => refuse(&format!("The harness didn't take your answer: {why}")),
        }
    }

    /// Cleans up a run's session through the harness: its worktree and branch, never forced, so unpushed work stays and
    /// the harness says why. A session at rest is closed first, since a session that runs is not cleaned up. `None` for
    /// a run not on the harness; `Some(Ok(Some(why)))` for a refusal.
    pub(super) async fn cleanup_on_harness(&self, run: &Run) -> Option<Result<Option<String>>> {
        let (link, session) = self.on_harness_of(run)?;
        let closed = |follow: &crate::domain::SessionFollow| follow.closed;
        let follow = self.core.session_run(session).await.ok().flatten().map(|(_, follow)| follow);
        let open = follow.as_ref().is_some_and(|follow| !closed(follow));
        // Asked before the close: a refusal after it would have stopped the agent for nothing. A run whose branch the app
        // doesn't know yet asks the harness's listing for it; one whose session names no repo has no worktree to keep.
        // Not under the launch lock, since git may fetch for up to 30 s and every launch, message and answer waits on it.
        if open {
            let work = match run.branch.clone() {
                Some(branch) => Some((branch, run.expected_worktree.clone())),
                None => match link.listed(session).await {
                    Some(row) => row["branch"].as_str().map(|branch| (branch.to_owned(), std::path::PathBuf::from(row["cwd"].as_str().unwrap_or_default()))),
                    None => return Some(Ok(Some(format!("{UNCHECKED}: the harness didn't say which branch it is on. Try again in a moment.")))),
                },
            };
            // A worktree on your server is not this Mac's to ask: the harness's own clean up refuses what git would keep.
            if let Some((branch, worktree)) = work.filter(|_| self.core.agents_server().is_none()) {
                match self.kept_on_harness(run, &branch, &worktree).await {
                    Ok(None) => {}
                    Ok(Some(kept)) => return Some(Ok(Some(with_way_out(&plain_refusal(&kept, session), run)))),
                    Err(why) => return Some(Ok(Some(format!("{UNCHECKED}: {}. Try again in a moment.", why.trim_end_matches('.'))))),
                }
            }
        }
        if open {
            // As a message holds it for its send: no turn a message starts can be cut by the stop below.
            let _turn = self.launching.lock().await;
            let now = self.core.session_run(session).await.ok().flatten().map(|(_, follow)| follow);
            if let Some(now) = now.filter(|now| !closed(now)) {
                // Anything the session did since git was asked, as a turn a message started while Clean up waited for
                // the lock, shows in the follow, or only in the harness's events the app has not read yet.
                let seen = follow.as_ref().map_or(0, |follow| follow.seq);
                let unread = link.listed(session).await.is_some_and(|row| row["last_seq"].as_u64().unwrap_or(0) > now.seq);
                if now.in_turn || now.seq > seen || unread {
                    return Some(Ok(Some(WORKING_AGAIN.into())));
                }
                let mut applied = link.applied();
                if let Err(why) = link.stop(session).await {
                    return Some(Ok(Some(format!("The harness didn't close the session first: {why}"))));
                }
                let waited = tokio::time::timeout(CLOSE_TAKES_UP_TO, async {
                    while !matches!(self.core.session_run(session).await, Ok(Some((_, follow))) if closed(&follow)) {
                        if applied.changed().await.is_err() {
                            return;
                        }
                    }
                });
                if waited.await.is_err() {
                    return Some(Ok(Some("The session hasn't closed yet, so it can't be cleaned up. Try again in a moment.".into())));
                }
            }
        }
        Some(Ok(link.call(Op::CleanUp { session: session.to_owned() }).await.err().map(|why| with_way_out(&plain_refusal(&why, session), run))))
    }

    /// Why git would keep a harness run's worktree and branch, asked with the app's own git as the harness would remove
    /// them: None when it would remove them, an error when git can't be asked, so the session is left running.
    async fn kept_on_harness(&self, run: &Run, branch: &str, worktree: &std::path::Path) -> std::result::Result<Option<String>, String> {
        let git = self.git().await.map_err(|e| e.to_string())?;
        let home = self.home.as_deref();
        let _lock = match home {
            Some(home) => Some(super::fresh::lock_repo(home, &run.spec.repo).await.map_err(|e| e.to_string())?),
            None => None,
        };
        let at = super::repo::Worktree { repo: &run.spec.repo, clone: &run.spec.clone_path, path: worktree, branch, base: &run.spec.base };
        super::repo::kept_by_git(&git, home, at).await
    }

    /// Takes a session handed over to Terminal back, on the person's word that they took it back there, so it can be
    /// resumed. The run no longer reads handed over, and the app follows the session again. `None` for a run not on the
    /// harness.
    pub(super) async fn take_back_on_harness(&self, run: &Run) -> Option<Result<Run>> {
        let (link, session) = self.on_harness_of(run)?;
        let handing = self.handing_of(&run.id);
        let _handing = handing.lock().await;
        let opened = self.opened_terminal.lock().unwrap_or_else(|e| e.into_inner()).get(&run.id).copied();
        if opened.is_some_and(|at| at.elapsed() < self.terminal_grace) {
            return Some(Err(Error::Proposal(TERMINAL_OPENING.into())));
        }
        // Before the checks, so a Terminal whose shell has not started its `claude` yet never does; after the wait for
        // Terminal, so a take back refused for it leaves Terminal free to open the session.
        let dir = self.terminal_dir();
        let mut removed = Vec::new();
        for marker in super::control::attempts(&dir, &run.id).open {
            match std::fs::remove_file(&marker) {
                Ok(()) => removed.push(marker),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Some(Err(e.into())),
            }
        }
        // Read after the removals: a script either lost to them, or claimed first and is named here. While the process
        // a claim names runs, it is Terminal's `claude`, or about to be, whether a scan can read it yet or not.
        let resumed_by = match self.core.session_run(session).await {
            Ok(found) => found.and_then(|(_, follow)| follow.provider_session),
            Err(e) => return Some(Err(e)),
        };
        for (claim, pid) in super::control::attempts(&dir, &run.id).claimed {
            if claim_holds(&claim, pid, resumed_by.as_deref()) {
                for marker in &removed {
                    let _ = std::fs::write(marker, b"");
                }
                return Some(Err(Error::Proposal(super::terminal_open::still_open(pid))));
            }
            let _ = std::fs::remove_file(claim);
        }
        // Put back when the harness refused for its own agent, which nothing resumed: Terminal may still open it. Not
        // for a holder, which is past the guard already, nor for an error on the way, after which the harness may
        // have taken it.
        let refused_for_its_agent = |why: &str| why.starts_with("refused:") && !why.contains(harness::session::STILL_IN_TERMINAL);
        if let Err(why) = self.left_terminal(run, session).await {
            return Some(Err(why));
        }
        Some(match link.take_back(session).await {
            Ok(()) => self.load(&run.id).await,
            // Already in plain words, and the way on is yours.
            Err(why) if why.contains(harness::session::STILL_IN_TERMINAL) || why.contains(harness::session::WORKS_IN_WORKTREE) || why.contains(harness::session::OPENS_SESSION) => Err(Error::Proposal(plain_refusal(&why, session))),
            // Taken back already, as by a take back whose answer the app lost: the app follows it again.
            Err(_) if taken_elsewhere(link, session).await => match link.adopt(session).await {
                Ok(()) => self.load(&run.id).await,
                Err(why) => Err(Error::Proposal(format!("The harness has taken the session back, but Gossamr couldn't follow it: {why}"))),
            },
            // A Codex that fails the check as Resume here starts it can't go on here: the run fails, as at a message's resume.
            Err(why) if not_supported_reason(&why).is_some() => match self.failed_check(run, &why).await.expect("checked above") {
                Ok(said) => Err(Error::Proposal(said)),
                Err(e) => Err(e),
            },
            Err(why) => {
                if refused_for_its_agent(&why) {
                    for marker in &removed {
                        let _ = std::fs::write(marker, b"");
                    }
                }
                Err(Error::Proposal(format!("The harness didn't take the session back: {}", plain_refusal(&why, session))))
            }
        })
    }

    /// The lock Open in Terminal and a take back of run `id` both hold.
    pub(super) fn handing_of(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.handing.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_owned()).or_default().clone()
    }

    /// Where Open in Terminal keeps each attempt's marker, beside its scripts.
    pub(super) fn terminal_dir(&self) -> std::path::PathBuf {
        self.core.data_dir().join(super::control::ATTACH_DIR)
    }

    /// The marker the latest Terminal opened on run `run` checks for before it starts `claude`, while unclaimed.
    pub(super) fn terminal_marker(&self, run: &Run) -> Option<std::path::PathBuf> {
        super::control::attempts(&self.terminal_dir(), &run.id).open.into_iter().max()
    }

    /// Refuses a take back while Claude's own listing on the run's login shows it still runs the session in Terminal.
    /// The harness refuses one while any process holds it.
    async fn left_terminal(&self, run: &Run, session: &str) -> Result<()> {
        use super::terminal_open::{alive, listed_open, still_open};
        let follow = self.core.session_run(session).await?.map(|(_, follow)| follow).unwrap_or_default();
        let Some(resumed_by) = follow.provider_session else { return Ok(()) };
        let listed = match self.observing_toolchain(run).await {
            Ok(tc) => match tc.claude() {
                Some(claude) => claude.agents(true).await.map_err(|e| e.to_string()),
                None => Ok(Vec::new()),
            },
            Err(e) => Err(e.to_string()),
        };
        match listed {
            Ok(rows) => match listed_open(&rows, &resumed_by, alive) {
                Some(pid) => Err(Error::Proposal(still_open(pid))),
                None => Ok(()),
            },
            // The harness still looks at every process.
            Err(why) => {
                eprintln!("couldn't ask Claude whether Terminal still runs session {session}; the harness's own check stands: {why}");
                Ok(())
            }
        }
    }

    /// Hands a run's session to Terminal: the harness closes it as handed over, so nothing resumes it until you take it
    /// back, and Terminal opens the provider's resume of it in its worktree, on the run's login. With `take_over`, as
    /// a request it can only deny offers, a turn waiting on a permission is cut so you can run it yourself there.
    /// `None` for a run not on the harness.
    pub(super) async fn hand_over_on_harness(&self, run: &Run, take_over: bool) -> Option<Result<()>> {
        let (link, session) = self.on_harness_of(run)?;
        // Before anything stops: the server's agent would stop, and Terminal here has nothing to open.
        if self.core.agents_server().is_some() {
            return Some(Err(Error::Proposal(ONLY_THIS_MAC.into())));
        }
        Some(async {
            let handing = self.handing_of(&run.id);
            let _handing = handing.lock().await;
            // Read again under it: a take back that came first has started the session again.
            let mut run = self.load(&run.id).await?;
            // One the harness took back while the app lost the answer is its own again, and is handed over as such.
            if run.handed_over && taken_elsewhere(link, session).await {
                link.adopt(session).await.map_err(|why| Error::Proposal(format!("The harness has taken the session back, but Gossamr couldn't follow it: {why}")))?;
                run = self.load(&run.id).await?;
            }
            let run = &run;
            let follow = self.core.session_run(session).await?.map(|(_, follow)| follow).unwrap_or_default();
            let unsupported = matches!(run.failure, Some(crate::domain::RunFailure::VersionNotSupported { .. }));
            // A Codex that failed the check before its thread started has nothing of its own to open.
            if unsupported && follow.provider_session.is_none() {
                return Err(Error::Proposal(super::control::NEVER_STARTED.into()));
            }
            let resumed_by = follow.provider_session.clone().ok_or_else(|| Error::Proposal("Its session hasn't started yet, so there is nothing to open.".into()))?;
            // Before anything stops: a CLI with no resume in Terminal must not have its session handed over.
            resume_words(self.observing_toolchain(run).await?.driver, &resumed_by)?;
            if take_over && !unsupported && !self.core.shown(run.clone()).permissions.iter().any(|request| request.deny_only) {
                return Err(Error::Proposal(TAKE_OVER_ONLY_DENY.into()));
            }
            // A hand-over cuts a running turn and drops the messages queued for it: Terminal takes a session at rest,
            // but for a permission you chose to answer there yourself.
            if follow.in_turn && !follow.closed && !(take_over && run.state == RunState::NeedsPermission) {
                let waits = matches!(run.state, RunState::NeedsAnswer | RunState::NeedsPermission);
                return Err(Error::Proposal(if waits { HAND_OVER_WAITING } else { HAND_OVER_IN_TURN }.into()));
            }
            // Opened in Terminal again: not while the Terminal opened before may still run it, or is still opening.
            if run.handed_over {
                let opened = self.opened_terminal.lock().unwrap_or_else(|e| e.into_inner()).get(&run.id).copied();
                if opened.is_some_and(|at| at.elapsed() < self.terminal_grace) {
                    return Err(Error::Proposal(TERMINAL_OPENING_AGAIN.into()));
                }
                if let Some(pid) = holder_of(run, &resumed_by) {
                    return Err(Error::Proposal(already_in_terminal(pid)));
                }
            }
            if follow.closed {
                // The harness marks a closed session handed over as it is; the app no longer follows it, so it reads
                // the mark here.
                link.call(Op::HandOver { session: session.to_owned() }).await.map_err(|why| Error::Proposal(format!("The harness didn't hand the session over: {}", plain_refusal(&why, session))))?;
                self.core.apply_session(session, |run, _| {
                    run.handed_over = true;
                    run.last_detail = Some(super::consumer::HANDED_OVER.into());
                    Vec::new()
                }).await?;
                // The app may read it closed while the harness runs it, as after a take back whose answer was lost:
                // Terminal opens once the harness's listing says its agent has gone.
                let gone = tokio::time::timeout(CLOSE_TAKES_UP_TO, async {
                    loop {
                        match link.listed(session).await {
                            Some(row) if row["running"] != true => return true,
                            Some(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                            None => return false,
                        }
                    }
                });
                if !matches!(gone.await, Ok(true)) {
                    return Err(Error::Proposal(HANDED_OVER_NOT_GONE.into()));
                }
                if let Some(why) = link.kept(session).await {
                    return Err(Error::Proposal(format!("{HANDED_OVER_MAY_RUN} {}. Terminal didn't open.", plain_refusal(&why, session).trim_end_matches('.'))));
                }
            } else {
                // The app's own end of the turn, so it is not a cut that "carry on" would take up.
                let asked = |asked: bool| {
                    self.core.apply_session(session, move |_, follow| {
                        follow.stop_asked = asked;
                        Vec::new()
                    })
                };
                asked(true).await?;
                let mut applied = link.applied();
                if let Err(why) = link.call(Op::HandOver { session: session.to_owned() }).await {
                    asked(false).await?;
                    return Err(Error::Proposal(format!("The harness didn't hand the session over: {}", plain_refusal(&why, session))));
                }
                // The harness takes the hand-over before its agent has gone: Terminal opens once it has, so two never
                // run on the session at once.
                let gone = tokio::time::timeout(CLOSE_TAKES_UP_TO, async {
                    while !matches!(self.core.session_run(session).await, Ok(Some((_, follow))) if follow.closed) {
                        // A link going away has not seen it close.
                        if applied.changed().await.is_err() {
                            return false;
                        }
                    }
                    true
                });
                if !matches!(gone.await, Ok(true)) {
                    return Err(Error::Proposal(HANDED_OVER_NOT_GONE.into()));
                }
                if let Some(why) = link.kept(session).await {
                    return Err(Error::Proposal(format!("{HANDED_OVER_MAY_RUN} {}. Terminal didn't open.", plain_refusal(&why, session).trim_end_matches('.'))));
                }
            }
            // Once the harness's agent has gone, nothing else may hold it: a `claude` you started from a copied command
            // has no claim, and two would write the session.
            if let Some(pid) = holder_of(run, &resumed_by) {
                return Err(Error::Proposal(already_in_terminal(pid)));
            }
            let tc = self.observing_toolchain(run).await?;
            let program = tc.binary().ok_or_else(|| Error::Claude("Gossamr can't tell which program to open.".into()))?;
            let dir = self.core.data_dir().join(super::control::ATTACH_DIR);
            let words = resume_words(tc.driver, &resumed_by)?;
            // Only while it is still handed over: the run's lock keeps a take back out, and this checks it held.
            if !self.load(&run.id).await?.handed_over {
                return Err(Error::Proposal(TAKEN_BACK_FIRST.into()));
            }
            // An earlier Terminal is retired first: its marker goes, so its script can't start later beside this one,
            // and one that has claimed the session still runs it, or is about to.
            std::fs::DirBuilder::new().recursive(true).create(&dir)?;
            for marker in super::control::attempts(&dir, &run.id).open {
                let _ = std::fs::remove_file(marker);
            }
            for (claim, pid) in super::control::attempts(&dir, &run.id).claimed {
                if claim_holds(&claim, pid, Some(&resumed_by)) {
                    return Err(Error::Proposal(already_in_terminal(pid)));
                }
                let _ = std::fs::remove_file(claim);
            }
            // The script runs `claude` only while this exists, and a take back removes it first.
            let marker = super::control::new_marker(&dir, &run.id);
            std::fs::write(&marker, b"")?;
            let file = super::control::write_attach_guarded(&dir, tc.login.as_ref(), &program, &session_folder(run), &words, Some(&marker))?;
            self.terminal.open(&file, self.settings().terminal).map_err(|e| Error::Claude(format!("Couldn't open Terminal: {e}")))?;
            self.opened_terminal.lock().unwrap_or_else(|e| e.into_inner()).insert(run.id.clone(), std::time::Instant::now());
            Ok(())
        }.await)
    }

    /// The provider's own resume of a run handed over to Terminal, as you would type it there: in its worktree, on its
    /// login, with no guard and none of Gossamr's tools.
    pub async fn resume_command(&self, run_id: &str) -> Result<String> {
        if self.core.agents_server().is_some() {
            return Err(Error::Proposal(ONLY_THIS_MAC.into()));
        }
        let run = self.load(run_id).await?;
        let (_, session) = self.on_harness_of(&run).filter(|_| run.handed_over).ok_or_else(|| Error::Proposal(NOT_HANDED_OVER.into()))?;
        let follow = self.core.session_run(session).await?.map(|(_, follow)| follow).unwrap_or_default();
        let resumed_by = follow.provider_session.clone().ok_or_else(|| Error::Proposal("Its session hasn't started yet, so there is nothing to resume.".into()))?;
        // Not while the harness's own agent may still run: two would write the session.
        let (link, _) = self.on_harness_of(&run).expect("checked above");
        if !follow.closed {
            return Err(Error::Proposal(AGENT_STOPPING.into()));
        }
        // The harness's own word, as the app may read it closed while its agent still runs; with no listing, no command.
        let Some(listed) = link.listed(session).await else { return Err(Error::Proposal(HARNESS_UNREACHABLE.into())) };
        if listed["handed_over"] == false {
            return Err(Error::Proposal(TAKEN_BACK_ALREADY.into()));
        }
        if listed["running"] == true {
            return Err(Error::Proposal(AGENT_STOPPING.into()));
        }
        if let Some(why) = link.kept(session).await {
            return Err(Error::Proposal(format!("{HANDED_OVER_MAY_RUN} {}", plain_refusal(&why, session))));
        }
        let tc = self.observing_toolchain(&run).await?;
        let program = tc.binary().ok_or_else(|| Error::Claude("Gossamr can't tell which program to open.".into()))?;
        super::control::resume_line(tc.login.as_ref(), &program, &session_folder(&run), &resume_words(tc.driver, &resumed_by)?)
    }

    /// Resume here: on your word that you took a run handed over to Terminal back, the harness takes its session back
    /// and starts it again by id, and it takes messages from then on.
    pub async fn take_back(&self, run_id: &str) -> Result<Run> {
        let _turn = self.launching.lock().await;
        let run = self.load(run_id).await?;
        if !run.handed_over {
            return Err(Error::Proposal(NOT_HANDED_OVER.into()));
        }
        self.take_back_on_harness(&run).await.unwrap_or_else(|| Err(Error::Proposal(NOT_HANDED_OVER.into())))
    }

    /// Asks the harness to stop a run's session; the run reads stopped once it closed. `None` for a run not on it.
    pub(super) async fn stop_on_harness(&self, run: &Run) -> Option<Result<Run>> {
        let (link, session) = self.on_harness_of(run)?;
        Some(match link.stop(session).await {
            Ok(()) => self.load(&run.id).await,
            Err(why) => Err(Error::Proposal(format!("The harness didn't stop it: {why}"))),
        })
    }
}

#[cfg(test)]
mod tests;
