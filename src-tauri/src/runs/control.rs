//! What the person can do to a run: stop it, stop a workstream's, stop everything, open it in Terminal.
//!
//! Only runs Gossamr started are touched: `stop_all` walks the runs whose sessions go on the harness.

use std::ffi::OsString;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::provider_env::ProviderEnv;
use super::service::RunService;
use crate::auth::Scope;
use crate::config::TerminalChoice;
use crate::connections::Driver;
use crate::domain::workstream::PauseReason;
use crate::domain::{Actor, Run, RunFailure, RunQuery, RunState};
use crate::error::{Error, Result};

const ATTACH_KEPT: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const ATTACH_DIR: &str = "attach";
/// Why Take over refuses a run whose Codex failed the protocol check before its session started.
pub const NEVER_STARTED: &str = "Its session never started, so there is nothing to take over. Update Codex to a version Gossamr supports, then ask Pip to start it again.";

/// Why a run stopped while it waited for a slot.
pub const NOT_STARTED: &str = "Stopped before it started";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StopAll {
    pub stopped: usize,
    /// Runs that couldn't be stopped, including ones that aren't working yet.
    pub failed: usize,
    /// Approved runs that were waiting for a slot, stopped before they started so none takes a freed one.
    pub waiting: usize,
}

/// A run queued only because the cap was full: it has no session, and it would start on its own.
fn waits_for_slot(run: &Run) -> bool {
    run.state == RunState::Queued && run.slot_wait_since.is_some() && run.harness_session.is_none()
}

/// A run that hasn't launched: queued with no session, whether it waits for a slot or not. Under the launch
/// lock nothing can launch it, so it is withdrawn (stopped before it started) without asking the harness anything.
fn withdrawable(run: &Run) -> bool {
    run.state == RunState::Queued && run.harness_session.is_none()
}

pub(crate) fn can_stop(state: RunState) -> bool {
    matches!(state, RunState::Working | RunState::NeedsAnswer | RunState::NeedsPermission | RunState::SystemBlocked)
}

fn refuse(message: impl Into<String>) -> Error {
    Error::Proposal(message.into())
}

/// What opens the `.command` file in Terminal.
pub trait Terminal: Send + Sync {
    fn open(&self, file: &Path, app: TerminalChoice) -> std::io::Result<()>;
}

/// `open -a <Terminal or iTerm> <file>`, with the file as its own argument: no shell, no Apple Events and so no
/// permission prompt.
pub fn open_args(file: &Path, app: TerminalChoice) -> Vec<OsString> {
    let name = match app {
        TerminalChoice::Terminal => "Terminal",
        TerminalChoice::ITerm => "iTerm",
    };
    vec!["-a".into(), name.into(), file.as_os_str().to_owned()]
}

pub struct MacTerminal;

impl Terminal for MacTerminal {
    fn open(&self, file: &Path, app: TerminalChoice) -> std::io::Result<()> {
        let status = std::process::Command::new("/usr/bin/open").args(open_args(file, app)).status()?;
        status.success().then_some(()).ok_or_else(|| std::io::Error::other(format!("open exited with {status}")))
    }
}

/// A path that can sit inside single quotes in a script: absolute, and no quote or control character (newline and NUL
/// included). One with a quote is refused rather than escaped, so there is no quoting to get wrong.
pub(super) fn quotable(path: &Path) -> Result<&str> {
    let text = path.to_str().ok_or_else(|| refuse("that path isn't valid text"))?;
    if !path.is_absolute() || text.chars().any(|c| c == '\'' || c.is_control()) {
        return Err(refuse(format!("Gossamr won't open Terminal in {}: the path has a quote or an unusual character in it", text.escape_debug())));
    }
    Ok(text)
}

/// The lines that make a script run as an instance with a folder: the other login variables removed and the folder
/// variable set, so what the shell exports can't pick another login (6.4). Nothing for an instance without a folder,
/// where Terminal's own environment picks the login.
fn login_lines(login: Option<&ProviderEnv>) -> Result<String> {
    let Some(login) = login.and_then(ProviderEnv::terminal_login) else { return Ok(String::new()) };
    let (name, folder) = login.export;
    let folder = quotable(Path::new(folder))?;
    let unset = if login.unset.is_empty() { String::new() } else { format!("unset {}\n", login.unset.join(" ")) };
    Ok(format!("{unset}export {name}='{folder}'\n"))
}

/// What `write_attach_file` runs, as one line to type in Terminal: each word quoted for the shell.
pub fn resume_line(login: Option<&ProviderEnv>, program: &Path, worktree: &Path, words: &[String]) -> Result<String> {
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| refuse(format!("{} isn't a path Terminal can be given", path.display())));
    let mut steps = vec![format!("cd {}", super::shell::quote(&text(worktree)?))];
    let mut command = String::new();
    if let Some(login) = login.and_then(ProviderEnv::terminal_login) {
        if !login.unset.is_empty() {
            steps.push(format!("unset {}", login.unset.join(" ")));
        }
        let (name, folder) = login.export;
        command.push_str(&format!("{name}={} ", super::shell::quote(&text(Path::new(folder))?)));
    }
    command.push_str(&super::shell::quote(&text(program)?));
    for word in words {
        command.push(' ');
        command.push_str(&super::shell::quote(word));
    }
    steps.push(command);
    Ok(steps.join(" && "))
}

fn digest_of(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Writes `<dir>/<name>-<digest of the script>.command` with the script, private to the user. `name` is made here
/// from a session id or a fixed word, never from outside text. The digest keeps scripts with different content, such
/// as the same clone opened as two instances, from sharing a path that Terminal may not have read yet.
fn write_script(dir: &Path, name: &str, script: &str) -> Result<PathBuf> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let file = dir.join(format!("{name}-{}.command", digest_of(script)));
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&file)?;
    std::io::Write::write_all(&mut out, script.as_bytes())?;
    Ok(file)
}

/// The words after the program in a script: each only letters, digits and `-`, so none can be quoting or a separator. A
/// provider's words are a session id or a fixed flag; this keeps it so.
fn plain_words(words: &[String]) -> Result<String> {
    if words.iter().any(|w| w.is_empty() || !w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
        return Err(refuse("Gossamr won't open Terminal with that: a word in it isn't plain letters, digits and dashes."));
    }
    Ok(words.iter().map(|w| format!(" {w}")).collect())
}

/// One Open in Terminal's files for a run: `<run>.<attempt>.open` while its script has not claimed it, then
/// `<run>.<attempt>.open.claimed.<pid>`, named by the process that `exec`s into `claude`, so a claim says who holds it.
#[derive(Debug, Default)]
pub struct Attempts {
    pub open: Vec<PathBuf>,
    pub claimed: Vec<(PathBuf, u32)>,
}

const CLAIMED: &str = ".claimed.";

/// What attempts to open run `id`'s session in Terminal left in `dir`.
pub fn attempts(dir: &Path, id: &str) -> Attempts {
    let prefix = format!("{id}.");
    let mut found = Attempts::default();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned).filter(|name| name.starts_with(&prefix)) else { continue };
        match name.split_once(CLAIMED) {
            Some((_, pid)) => {
                if let Ok(pid) = pid.parse() {
                    found.claimed.push((entry.path(), pid));
                }
            }
            None if name.ends_with(".open") => found.open.push(entry.path()),
            None => {}
        }
    }
    found
}

/// A marker for a new attempt to open run `id` in Terminal, unlike any earlier one, so an old script can't claim it.
pub fn new_marker(dir: &Path, id: &str) -> PathBuf {
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|since| since.as_nanos()).unwrap_or_default();
    dir.join(format!("{id}.{at}.open"))
}

/// What a take back says in a Terminal that had not yet started the session's `claude`.
pub const TAKEN_BACK_HERE: &str = "Gossamr took this session back, so it isn't opened here.";

/// Writes `<dir>/<last word>-<digest>.command`: `cd` into the worktree, then the program with the `words` that resume
/// the session. Nothing from a model or a ticket can be in it: the words are checked, and so are both paths. With a
/// `marker`, the script first checks that it still exists, and else exits with `TAKEN_BACK_HERE`: a take back removes
/// it, so a Terminal whose shell was slow to start never resumes a session Gossamr took back.
pub fn write_attach_guarded(dir: &Path, login: Option<&ProviderEnv>, program: &Path, worktree: &Path, words: &[String], marker: Option<&Path>) -> Result<PathBuf> {
    let name = words.last().ok_or_else(|| refuse("that isn't a session"))?;
    let (program, worktree, words_text) = (quotable(program)?, quotable(worktree)?, plain_words(words)?);
    let login = login_lines(login)?;
    let guard = match marker {
        // Claimed by renaming it to a name that holds this shell's pid, which `exec` keeps for `claude`: only one of this
        // and a take back's removal can win, and the claim says who holds the session while it lives.
        // In double quotes: the words hold an apostrophe, and no `$`, backquote or backslash.
        Some(marker) => {
            let marker = quotable(marker)?;
            format!("mv -f '{marker}' '{marker}{CLAIMED}'\"$$\" 2>/dev/null || {{ echo \"{TAKEN_BACK_HERE}\"; exit 0; }}\n")
        }
        None => String::new(),
    };
    // Right before `exec`, so nothing between the check and `claude` can pause.
    write_script(dir, name, &format!("#!/bin/zsh\n{login}cd '{worktree}'\n{guard}exec '{program}'{words_text}\n"))
}

/// `clone` as a folder it is safe to open Terminal in: a real path (no symlink on the way) strictly inside `home`,
/// holding a git clone, and fit for single quotes.
fn checked_clone(clone: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let text = quotable(clone)?;
    let home = home.and_then(|h| h.canonicalize().ok()).ok_or_else(|| refuse("Gossamr can't tell where your home folder is."))?;
    let real = clone.canonicalize().map_err(|_| refuse(format!("{text} isn't a folder that exists")))?;
    if real != clone {
        return Err(refuse(format!("{text} isn't its real path: it goes through a link")));
    }
    if real == home || !real.starts_with(&home) {
        return Err(refuse(format!("{text} isn't inside your home folder")));
    }
    if !(real.is_dir() && real.join(".git").exists()) {
        return Err(refuse(format!("{text} isn't a git clone")));
    }
    Ok(real)
}

/// Writes `<dir>/signin-<digest>.command`: `cd` into the clone, then the program with the `words` that sign in, which
/// is interactive. Both paths and the words are checked, and the name is a digest, so no outside text reaches the
/// script or its name.
pub fn write_sign_in_file(dir: &Path, login: Option<&ProviderEnv>, program: &Path, words: &[String], clone: &Path, home: Option<&Path>) -> Result<PathBuf> {
    let clone = checked_clone(clone, home)?;
    let (program, clone_text, words_text) = (quotable(program)?, quotable(&clone)?, plain_words(words)?);
    let login_text = login_lines(login)?;
    write_script(dir, "signin", &format!("#!/bin/zsh\n{login_text}cd '{clone_text}'\nexec '{program}'{words_text}\n"))
}

/// Writes `<dir>/provider-signin-<digest>.command`: the instance's login lines, then its CLI's sign-in command. The
/// subcommand comes from the harness's provider table, and `login` can only come from `provider_env::states`, which has
/// already applied the folder rules, so nothing from the page or from a probe reaches the script. Without a folder the
/// script is the `exec` line alone and Terminal's own environment picks the login.
pub fn write_provider_signin(dir: &Path, driver: Driver, binary: &Path, login: Option<&ProviderEnv>) -> Result<PathBuf> {
    let subcommand = driver.sign_in().strip_prefix(driver.binary()).unwrap_or_default();
    let (binary, login) = (quotable(binary)?, login_lines(login)?);
    write_script(dir, "provider-signin", &format!("#!/bin/zsh\n{login}exec '{binary}'{subcommand}\n"))
}

/// Writes `<dir>/fix-<digest>.command` running `command`. The command comes from a probe's fixed
/// strings, but its host part is read from config.json, so only plain words, dots, dashes, colons and underscores
/// pass: nothing in it can be quoting, a separator or a substitution.
pub fn write_fix_file(dir: &Path, command: &str) -> Result<PathBuf> {
    let plain = !command.trim().is_empty() && command.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | ':'));
    if !plain {
        return Err(refuse("Gossamr won't run that command: it has a character in it that a fix never needs."));
    }
    write_script(dir, "fix", &format!("#!/bin/zsh\nunset GH_TOKEN GITHUB_TOKEN GH_HOST\n{command}\n"))
}

/// Deletes Terminal scripts older than a day.
pub fn clean_attach_dir(dir: &Path, older_than: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > older_than);
        if old && path.extension().is_some_and(|e| e == "command") {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl RunService {
    pub(super) fn stopped(run: &mut Run) {
        let now = Utc::now();
        run.state = RunState::Stopped;
        run.needs = None;
        run.error = None;
        run.failure = None;
        run.ended_at = Some(now);
        run.last_progress_at = now;
    }

    /// Stops a run that is working or waiting on the person. Its conversation and worktree are kept. A queued run that
    /// hasn't launched, waiting for a slot or not, has no session yet, so it is withdrawn: marked stopped before it
    /// started, without asking the harness anything (the person's Cancel).
    pub async fn stop(&self, run_id: &str) -> Result<Run> {
        // A call of a wave on the host is stopped with its wave: alone, its workflow would ask it, or another, again.
        if let Some(wave) = self.core.live_wave_of_call(run_id).await {
            if let Err(e) = self.stop_wave_on_host(&wave, super::wave_host::ONE_AGENT_STOPPED).await {
                eprintln!("couldn't stop wave {} of run {run_id}: {e}", wave.id);
            }
            let run = self.load(run_id).await?;
            if !can_stop(run.state) {
                return Ok(run);
            }
        }
        self.stop_as(run_id, Actor::Person).await
    }

    /// `stop`, recorded as `by`'s. Whoever it is, the supervisor takes the stop for a deliberate one and wakes nobody.
    pub async fn stop_as(&self, run_id: &str, by: Actor) -> Result<Run> {
        let _turn = self.launching.lock().await;
        let mut run = self.load(run_id).await?;
        if withdrawable(&run) {
            self.withdraw(&mut run, by).await?;
            return Ok(run);
        }
        if !can_stop(run.state) {
            return Err(refuse(match run.state {
                RunState::Queued | RunState::Launching => "It can be stopped once it is working.".to_owned(),
                other => format!("This run is {}, so there is nothing to stop.", other.as_str()),
            }));
        }
        let run = self.stop_on_harness(&run).await.unwrap_or_else(|| Err(refuse("This run has no session to stop.")))?;
        self.note_by(&run, by, "run_stopped", None).await;
        Ok(run)
    }

    /// The person's Stop for one of `scope`'s workstreams: pauses it, so nothing wakes Pip, then stops each of its runs
    /// that can be stopped, as `stop` does one. Runs not yet working are left queued, and the pause keeps anything from
    /// starting them on its own.
    pub async fn stop_workstream(&self, scope: &Scope, id: &str) -> Result<StopAll> {
        let ws = self.core.pause_workstream(scope, id, PauseReason::Person, Actor::Person).await?;
        // Its waves' hosts first, so no call of theirs is started again once its run is stopped.
        for wave in self.core.live_host_waves(scope, &ws.id).await? {
            if let Err(e) = self.stop_wave_on_host(&wave, super::wave_host::WORKSTREAM_STOPPED).await {
                eprintln!("couldn't stop wave {} of workstream {}: {e}", wave.id, ws.id);
            }
        }
        let runs = self.core.runs_in(scope, &RunQuery { workstream: Some(ws.id.clone()), ..Default::default() }).await?;
        let mut tally = StopAll::default();
        for run in runs.iter().filter(|r| can_stop(r.state)) {
            match self.stop(&run.id).await {
                Ok(_) => tally.stopped += 1,
                Err(e) => {
                    eprintln!("couldn't stop run {} of workstream {}: {e}", run.id, ws.id);
                    tally.failed += 1;
                }
            }
        }
        Ok(tally)
    }

    /// Marks a run waiting for a slot stopped before it started; there is no session, so the harness isn't asked. Called with
    /// the launch lock held, so nothing launches it in between.
    async fn withdraw(&self, run: &mut Run, by: Actor) -> Result<()> {
        Self::stopped(run);
        run.slot_wait_since = None;
        run.queue_reason = None;
        run.error = Some(NOT_STARTED.into());
        self.note_by(run, by, "run_stopped", None).await;
        self.store(run).await?;
        Ok(())
    }

    /// Stops the runs Gossamr started, in any account, and the queued runs waiting for a slot, all under one hold of
    /// the launch lock: the slots it frees are never taken by a waiting run. Only a run's own harness session is
    /// stopped.
    pub async fn stop_all(&self) -> Result<StopAll> {
        let _turn = self.launching.lock().await;
        let mut tally = StopAll::default();
        for run in &self.live_on_harness().await? {
            match self.stop_on_harness(run).await {
                Some(Ok(run)) => {
                    tally.stopped += 1;
                    self.note_person(&run, "run_stopped", None).await;
                }
                _ => tally.failed += 1,
            }
        }
        let queued = self.core.runs_list(&RunQuery { states: Some(vec![RunState::Queued]), ..RunQuery::default() }).await?;
        for listed in queued.iter().filter(|r| waits_for_slot(r)) {
            let Ok(mut run) = self.load(&listed.id).await else { continue };
            if !waits_for_slot(&run) {
                continue;
            }
            match self.withdraw(&mut run, Actor::Person).await {
                Ok(()) => tally.waiting += 1,
                Err(e) => {
                    eprintln!("couldn't stop waiting run {}: {e}", run.id);
                    tally.failed += 1;
                }
            }
        }
        Ok(tally)
    }

    /// Hands the run's session to Terminal, which opens the provider's resume of it in its worktree.
    pub async fn attach(&self, run_id: &str) -> Result<()> {
        self.attach_as(run_id, false).await
    }

    /// Take over in Terminal, from a permission request Gossamr can only deny: `attach`, cutting the turn that waits
    /// on it, so you can run it yourself there.
    pub async fn take_over(&self, run_id: &str) -> Result<()> {
        self.attach_as(run_id, true).await
    }

    async fn attach_as(&self, run_id: &str, take_over: bool) -> Result<()> {
        let run = self.load(run_id).await?;
        if let Some(handed) = self.hand_over_on_harness(&run, take_over).await {
            return handed;
        }
        if take_over {
            // No session started, and the clone is shared by every run of the repository: there is nothing of its own
            // to open.
            if matches!(run.failure, Some(RunFailure::VersionNotSupported { .. })) {
                return Err(refuse(NEVER_STARTED));
            }
        }
        Err(refuse("This run has no session to open in Terminal."))
    }

    /// Opens Terminal running `command`, in the Terminal or iTerm the person chose. The caller takes `command` from
    /// Rust's own state, never from the page.
    pub fn open_fix(&self, command: &str) -> Result<()> {
        let file = write_fix_file(&self.core.data_dir().join(ATTACH_DIR), command)?;
        self.terminal.open(&file, self.settings().terminal).map_err(|e| Error::Claude(format!("Couldn't open Terminal: {e}")))
    }

    /// Opens Terminal on the sign-in command of provider instance `instance_id`, built from the instance as it is now.
    pub async fn open_provider_signin(&self, instance_id: &str) -> Result<()> {
        let target = self.core.provider_signin(instance_id).await?;
        let file = write_provider_signin(&self.core.data_dir().join(ATTACH_DIR), target.driver, &target.binary, Some(&target.login))?;
        self.terminal.open(&file, self.settings().terminal).map_err(|e| Error::Claude(format!("Couldn't open Terminal: {e}")))
    }

    /// Opens Terminal in the run's clone running its CLI, so the person can sign in. Only for a failed run whose
    /// reason is that its login isn't signed in, and only for the clone in its stored spec.
    pub async fn open_sign_in(&self, run_id: &str) -> Result<()> {
        let run = self.load(run_id).await?;
        if run.state != RunState::Failed || run.failure != Some(RunFailure::NotSignedIn) {
            return Err(refuse("Terminal can be opened to sign in only for a run that failed because its login isn't signed in."));
        }
        let tc = self.acting_toolchain(&run).await?;
        let program = tc.binary().ok_or_else(|| Error::Claude("Gossamr can't tell which program to open.".into()))?;
        let words = tc.sign_in_words().ok_or_else(|| refuse("There is nothing to open Terminal for here."))?;
        let dir = self.core.data_dir().join(ATTACH_DIR);
        let file = write_sign_in_file(&dir, tc.login.as_ref(), &program, &words, &run.spec.clone_path, self.home.as_deref())?;
        self.terminal.open(&file, self.settings().terminal).map_err(|e| Error::Claude(format!("Couldn't open Terminal: {e}")))
    }

    /// How many agents are still running, in any account, for the sign-out and quit messages: the ones Stop all stops.
    pub async fn keep_running(&self) -> usize {
        self.live_on_harness().await.map_or(0, |runs| runs.len())
    }

    /// The runs whose sessions on the harness are open, in every account: one launching has its session once it opened.
    async fn live_on_harness(&self) -> Result<Vec<Run>> {
        let live = RunQuery { states: Some(vec![RunState::Launching, RunState::Working, RunState::NeedsAnswer, RunState::NeedsPermission, RunState::SystemBlocked]), ..RunQuery::default() };
        Ok(self.core.runs_list(&live).await?.into_iter().filter(|r| r.harness_session.is_some()).collect())
    }

    /// Removes attach scripts left from earlier days.
    pub fn clean_attach_files(&self) {
        clean_attach_dir(&self.core.data_dir().join(ATTACH_DIR), ATTACH_KEPT);
    }
}

#[cfg(test)]
mod tests;
