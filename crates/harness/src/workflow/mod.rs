//! The workflow host (`harness workflow run`): runs a workflow script in a small Node runner and gives it `args`,
//! `agent()`, `parallel()`, `log()` and `script()`. The host is a client of the harness serving the data folder, so
//! each `agent()` is a session there, under the harness's limit on turns at once. A run keeps its journal in
//! `<data>/workflows/<run>`. `harness workflow resume <run>` replays each call that finished, follows each agent call
//! that had started in its own session, and runs a script step that had started but not ended again only if the
//! workflow marked it safe to repeat (`safeToRepeat`), when it started and now, or the person says so (`--repeat`):
//! such a step may already have written to GitHub. With `--repo` every agent works in a worktree of the harness's own
//! clone, never in the run's folder, whether or not its call asks for one. `--login` is the run's own login, for a call
//! that names none. With `--roles-on` each role runs on the provider and login a file names, all checked before the
//! first call. With `--until-stdin-closes` the host stops, as a kill stops it, once its stdin closes: the app that
//! started it is gone. The workflow and its scripts are the person's own code, run with their credentials: `--scripts`
//! keeps the journal's script steps to known files and is no boundary.

pub mod journal;

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc};

use crate::api::Op;
use crate::auth::Token;
use crate::client::{Client, Push};
use crate::driver::Permissions;
use crate::error::{Error, Result};
use crate::event::{BackgroundKind, Body, ClosedBy, Event, FailKind, TurnEnd};
use crate::provider::Provider;
use crate::providers::{Asked, Standing};
use crate::repo::random_hex;
use journal::{Call, Header, Journal, Keys, Record, RoleOn};

const RUNNER: &str = include_str!("runner.mjs");
pub const FOLDER: &str = "workflows";
/// Agent calls that hold a connection to the harness at once; past it a call waits for one to end. The harness's own
/// limit on turns at once holds below it.
const AGENTS_AT_ONCE: usize = 32;
/// Connections the host proves at once: the harness turns away more than a few still proving a token.
const CONNECTING_AT_ONCE: usize = 4;
/// Connections kept for later calls; the harness takes 64 clients in all.
const IDLE_CONNECTIONS: usize = 8;
/// Set in every shell the host runs, so agent-pr-pipeline's `merge-pr.sh` never takes a call from it for the maintainer's.
pub const AGENT_MARKER: &str = "AGENT_PR_PIPELINE_AGENT";
const OUTPUT_MAX: u64 = 1 << 20;
const SCRIPT_TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
/// How long the runner has to exit once the workflow is over and its stdin is closed.
const RUNNER_EXIT: Duration = Duration::from_secs(10);
/// How long a finished call's agent may take to go before `workflow clean-up` gives up on its session.
const AGENT_GOES: Duration = Duration::from_secs(30);
pub const CARRY_ON: &str = "carry on";
/// What the journal and the person are told of a session whose provider cannot hold it to its role's tool limits.
pub const LIMITS_NOT_ENFORCED: &str = "limits not enforced";

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Run { script: PathBuf, args: Value, provider: String, login: Option<String>, permissions: Permissions, repo: Option<String>, roles: Option<PathBuf>, scripts: Option<PathBuf>, roles_on: Option<PathBuf>, tied: bool, name: Option<String> },
    Resume { run: String, repeat: Vec<String>, forget: Vec<String>, tied: bool },
    CleanUp { run: String },
}

/// What the harness says of a workflow run whose journal was never made: a client can't resume it.
pub const NO_RUN: &str = "no workflow run";

/// `workflow run <script> [--args <json>] [--provider <name>] [--login <folder>] [--permissions ask|auto] [--repo
/// <owner/name>] [--roles <folder>] [--scripts <folder>] [--roles-on <file>] [--run <name>]` or `workflow resume <run> [--repeat
/// <call>]... [--forget <call>]...`, each with `--data`, `--token-stdin` and `--until-stdin-closes`, which needs it, or
/// `workflow clean-up <run>` with `--data` and `--token-stdin`.
pub fn parse(words: &[&str]) -> Option<(Command, Option<PathBuf>, bool)> {
    let (mut data, mut token_stdin, mut tied, mut flags, mut rest) = (None, false, false, vec![], vec![]);
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        match word {
            "--token-stdin" => token_stdin = true,
            "--until-stdin-closes" => tied = true,
            "--data" => data = Some(words.next()?.into()),
            flag if flag.starts_with("--") => flags.push((flag, words.next()?)),
            word => rest.push(word),
        }
    }
    let known = |names: &[&str]| flags.iter().all(|(flag, _)| names.contains(flag));
    // Given at most once: the outer None refuses a second.
    let once = |name: &str| {
        let mut given = flags.iter().filter(|(flag, _)| *flag == name).map(|(_, value)| *value);
        let first = given.next();
        given.next().is_none().then_some(first)
    };
    let command = match rest.as_slice() {
        _ if tied && !token_stdin => return None,
        ["run", script] if known(&["--args", "--provider", "--login", "--permissions", "--repo", "--roles", "--scripts", "--roles-on", "--run"]) => Command::Run {
            script: script.into(),
            args: once("--args")?.map(serde_json::from_str).transpose().ok()?.unwrap_or(Value::Null),
            provider: once("--provider")?.unwrap_or("claude").to_owned(),
            login: once("--login")?.map(str::to_owned),
            permissions: match once("--permissions")? {
                None | Some("ask") => Permissions::Ask,
                Some("auto") => Permissions::Auto,
                Some(_) => return None,
            },
            repo: once("--repo")?.map(str::to_owned),
            roles: once("--roles")?.map(PathBuf::from),
            scripts: once("--scripts")?.map(PathBuf::from),
            roles_on: once("--roles-on")?.map(PathBuf::from),
            tied,
            name: once("--run")?.map(str::to_owned),
        },
        ["resume", run] if known(&["--repeat", "--forget"]) => {
            let named = |name: &str| flags.iter().filter(|(flag, _)| *flag == name).map(|(_, call)| (*call).to_owned()).collect();
            Command::Resume { run: (*run).to_owned(), repeat: named("--repeat"), forget: named("--forget"), tied }
        }
        ["clean-up", run] if flags.is_empty() && !tied => Command::CleanUp { run: (*run).to_owned() },
        _ => return None,
    };
    Some((command, data, token_stdin))
}

/// Whether `run` is a workflow run's name: wf- and 8 hex digits.
pub fn is_run_name(run: &str) -> bool {
    run.strip_prefix("wf-").is_some_and(|hex| hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Runs the workflow to its end and prints what it returned. False when it failed or stopped to ask.
pub async fn execute(command: Command, data: Option<PathBuf>, token_stdin: bool) -> Result<bool> {
    let dir = data.or_else(crate::store::default_dir).ok_or_else(|| Error::Refused("no data folder: set HARNESS_DATA".into()))?;
    let token = crate::cli::read_token(token_stdin)?;
    let gone = Arc::new(tokio::sync::Notify::new());
    if matches!(command, Command::Run { tied: true, .. } | Command::Resume { tied: true, .. }) {
        let gone = gone.clone();
        // The token's line is read: what follows is only waited on, till the end.
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
            gone.notify_one();
        });
    }
    execute_in(command, &dir, token, &std::env::current_dir()?, gone).await
}

/// `execute` with what it would read from the process given: the data folder, the token, the folder a new run runs in,
/// and what tells it to stop as a kill would.
pub async fn execute_in(command: Command, dir: &Path, token: Token, cwd: &Path, gone: Arc<tokio::sync::Notify>) -> Result<bool> {
    let dir = dir.to_owned();
    // The harness must be there and know the token before anything is written down.
    let mut client = Client::connect(&dir, &token).await?;
    let runs = dir.join(FOLDER);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&runs)?;
    let tied = matches!(command, Command::Run { tied: true, .. } | Command::Resume { tied: true, .. });
    let (run, journal, repeat) = match command {
        Command::CleanUp { run } => return clean_up_run(&mut client, &runs, &run).await,
        Command::Run { script, args, provider, login, permissions, repo, roles, scripts, roles_on, name, .. } => {
            if name.as_deref().is_some_and(|name| !is_run_name(name)) {
                return Err(Error::Refused("--run must be wf- and 8 hex digits".into()));
            }
            let cwd = cwd.to_owned();
            let absolute = |path: PathBuf| cwd.join(path);
            let script = absolute(script).canonicalize().map_err(|e| Error::Refused(format!("the workflow script: {e}")))?;
            let roles_on = roles_on.map(|path| read_roles_on(&absolute(path))).transpose()?.unwrap_or_default();
            let header = Header { script, args, cwd: cwd.clone(), provider, login, permissions, repo, roles: roles.map(absolute), scripts: scripts.map(absolute), roles_on };
            if !unless_gone(&gone, check_logins(&mut client, &header)).await? {
                return Ok(false);
            }
            let run = name.unwrap_or_else(|| format!("wf-{}", random_hex(8)));
            std::fs::DirBuilder::new().mode(0o700).create(runs.join(&run)).map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => Error::Refused(format!("there is a workflow run {run} already")),
                _ => e.into(),
            })?;
            (run.clone(), Journal::create(&runs.join(&run), header)?, HashSet::new())
        }
        Command::Resume { run, repeat, forget, .. } => {
            if !is_run_name(&run) {
                return Err(Error::Refused(format!("{run} is not a workflow run's name, which is wf- and 8 hex digits")));
            }
            let mut journal = Journal::open(&runs.join(&run)).map_err(|e| Error::Refused(format!("no journal of {run}: {e}")))?;
            match unless_gone(&gone, check_logins(&mut client, &journal.header)).await {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(e) => return Err(journal.refused(e)),
            }
            // All checked before any is written, so a mistyped key forgets none.
            if let Some(key) = forget.iter().find(|key| !journal.calls.get(*key).is_some_and(|call| call.started && call.end.is_none())) {
                return Err(journal.refused(Error::Refused(format!("{key} is no call of {run} that started and did not end"))));
            }
            for key in forget.into_iter().collect::<std::collections::BTreeSet<_>>() {
                journal.write(&Record::Forget { key: key.clone() })?;
                journal.calls.remove(&key);
            }
            journal.write(&Record::Resumed)?;
            (run, journal, repeat.into_iter().collect())
        }
    };
    drop(client);
    eprintln!("harness: workflow {run}");
    if let Some(value) = &journal.done {
        println!("{value}");
        if !tied {
            eprintln!("{}", clean_up_line(&run, &dir, crate::store::default_dir().as_deref()));
        }
        return Ok(true);
    }
    let folder = runs.join(&run);
    let nonce = random_hex(16);
    let host = Arc::new(Host {
        dir,
        token,
        run,
        journal,
        repeat,
        nonce,
        agents: Semaphore::new(AGENTS_AT_ONCE),
        connecting: Semaphore::new(CONNECTING_AT_ONCE),
        clients: std::sync::Mutex::new(vec![]),
        holds_roles: std::sync::Mutex::new(BTreeMap::new()),
        replayed: AtomicUsize::new(0),
        gone,
        tied,
    });
    host.run(&folder).await
}

/// What a run that finished tells the person who started it by hand: with `--data` unless `data` is the folder the
/// command finds by itself, so it reaches the harness this run used.
fn clean_up_line(run: &str, data: &Path, default: Option<&Path>) -> String {
    let data = if default == Some(data) { String::new() } else { format!(" --data {}", crate::fresh::quoted(data)) };
    format!("harness: its calls' worktrees stay, so you can read their sessions; to remove them, `harness workflow clean-up {run}{data} --token-stdin`")
}

/// `workflow clean-up <run>`: cleans up every session the run's journal names, those of forgotten calls and of a
/// repeated call's earlier tries too, as `harness clean-up` does, which removes its worktree or role clone and drops its
/// events' payload. Nothing is forced: a worktree that holds a change or a commit nothing else has stays, and is named
/// with why. Refused for a run a host holds, or one that has not finished, whose resume may still need its calls'
/// worktrees. False when one stays.
async fn clean_up_run(client: &mut Client, runs: &Path, run: &str) -> Result<bool> {
    if !is_run_name(run) {
        return Err(Error::Refused(format!("{run} is not a workflow run's name, which is wf- and 8 hex digits")));
    }
    // Held while it cleans up, so no host starts the run meanwhile.
    let journal = Journal::open(&runs.join(run)).map_err(|e| match e {
        Error::Refused(why) => Error::Refused(format!("{run}: {why}")),
        e => Error::Refused(format!("no journal of {run}: {e}")),
    })?;
    if journal.done.is_none() {
        return Err(Error::Refused(format!("{run} has not finished, and a resume may still need its calls' worktrees: resume it to its end first")));
    }
    let mut kept = 0;
    for opened in &journal.opened {
        let session = opened.id.as_str();
        let (given, running, gone) = (tokio::time::Instant::now() + AGENT_GOES, Error::Running(session.to_owned()).to_string(), Error::CleanedUp(session.to_owned()).to_string());
        let cleaned = loop {
            match client.call(Op::CleanUp { session: session.to_owned() }).await {
                Err(Error::Said(why)) if why.ends_with(&running) && tokio::time::Instant::now() < given => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(Error::Said(why)) if why.ends_with(&gone) => break Ok(()),
                cleaned => break cleaned.map(drop),
            }
        };
        if let Err(e) = cleaned {
            kept += 1;
            let call = opened.label.as_deref().unwrap_or(&opened.key);
            eprintln!("harness: the call {call} keeps its worktree (session {session}): {e}");
        }
    }
    eprintln!("harness: workflow {run} cleaned up{}", if kept == 0 { String::new() } else { format!(", but for {kept} calls whose worktrees stay") });
    Ok(kept == 0)
}

/// Waits on the check of the logins, unless the stdin of a host tied to it closes first: then false, and the host stops
/// before it writes a journal or starts its runner, since the app that started it is gone.
async fn unless_gone(gone: &tokio::sync::Notify, check: impl std::future::Future<Output = Result<()>>) -> Result<bool> {
    tokio::select! {
        biased;
        () = gone.notified() => {
            eprintln!("harness: workflow stopped: its stdin closed before its logins were checked, so nothing of it started");
            Ok(false)
        }
        checked = check => checked.map(|()| true),
    }
}

struct Host {
    dir: PathBuf,
    token: Token,
    run: String,
    journal: Journal,
    repeat: HashSet<String>,
    /// On every line the runner writes, so a line a program the script started writes to the same stdout is never
    /// taken for the runner's.
    nonce: String,
    agents: Semaphore,
    connecting: Semaphore,
    /// Connections a finished agent call left, for the next: each new connection makes the harness read the shell's
    /// environment again.
    clients: std::sync::Mutex<Vec<Client>>,
    /// Whether each provider's driver can run a role as the person's own agent definition, as the harness said.
    holds_roles: std::sync::Mutex<BTreeMap<String, bool>>,
    replayed: AtomicUsize,
    /// Told once the stdin of a host started with `--until-stdin-closes` has closed.
    gone: Arc<tokio::sync::Notify>,
    /// Started by the app (`--until-stdin-closes`), which cleans up the sessions of a run's calls itself.
    tied: bool,
}

enum Answer {
    Value(Value),
    /// The workflow stops here and asks the person, for this reason: the call it can go on only without, or the step
    /// it can go on with only once the person says to run it again.
    Stop { why: String, forget: Option<String>, repeat: Option<String> },
}

/// Where an answered call's reply, a stop, and the end of each call go.
#[derive(Clone)]
struct Back {
    replies: mpsc::UnboundedSender<Value>,
    stops: mpsc::UnboundedSender<(String, Option<String>, Option<String>)>,
    finished: mpsc::UnboundedSender<()>,
}

impl Host {
    async fn run(self: Arc<Self>, folder: &Path) -> Result<bool> {
        let runner = folder.join("runner.mjs");
        std::fs::write(&runner, RUNNER)?;
        let mut child = tokio::process::Command::new("node")
            .arg(&runner)
            .arg(&self.journal.header.script)
            .current_dir(&self.journal.header.cwd)
            .env_remove(crate::cli::TOKEN_VARIABLE)
            .env_remove(crate::process::SESSION_VARIABLE)
            .env(AGENT_MARKER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Its own, copied through: Node makes a stderr it shares non-blocking, and the host's own writes would fail.
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Refused(format!("the workflow host runs scripts with Node.js, and `node` did not start: {e}")))?;
        let mut stderr = child.stderr.take().expect("piped");
        let copier = tokio::spawn(async move {
            let mut chunk = vec![0; 1 << 16];
            while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
                let _ = std::io::Write::write_all(&mut std::io::stderr(), &chunk[..read]);
            }
        });
        let mut stdin = child.stdin.take().expect("piped");
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let (replies, mut replied) = mpsc::unbounded_channel::<Value>();
        // Written apart from the reading, so a large reply never keeps the host from reading what the runner writes.
        tokio::spawn(async move {
            // Null closes its stdin, and the runner exits once it has written out what it still holds.
            while let Some(reply) = replied.recv().await.filter(|reply| !reply.is_null()) {
                let mut line = serde_json::to_vec(&reply).unwrap_or_default();
                line.push(b'\n');
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
            }
        });
        let (stops, mut stopped) = mpsc::unbounded_channel::<(String, Option<String>, Option<String>)>();
        let (finished, mut ended) = mpsc::unbounded_channel::<()>();
        let back = Back { replies, stops, finished };
        let _ = back.replies.send(json!({ "args": self.journal.header.args, "nonce": self.nonce }));
        let outcome = self.drive(&mut lines, &back, &mut stopped, &mut ended).await;
        // Once the workflow ends or stops, a call still waiting for its slot, or about to open, opens nothing.
        self.agents.close();
        if let Err(e) = &outcome {
            let _ = self.journal.write(&Record::Stopped { why: e.to_string(), failed: true, forget: vec![], repeat: vec![] });
        }
        let _ = back.replies.send(Value::Null);
        // Bounded, as a runner that hangs at its end still lets the host end; what it wrote last is not lost.
        if tokio::time::timeout(RUNNER_EXIT, child.wait()).await.is_ok() {
            let _ = tokio::time::timeout(RUNNER_EXIT, copier).await;
        }
        outcome
    }

    /// Answers the runner's calls until the workflow ends, fails or stops.
    async fn drive(
        self: &Arc<Self>,
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        back: &Back,
        stopped: &mut mpsc::UnboundedReceiver<(String, Option<String>, Option<String>)>,
        ended: &mut mpsc::UnboundedReceiver<()>,
    ) -> Result<bool> {
        let mut keys = Keys::default();
        // Calls an earlier start began and did not end, until the workflow asks each again. While one is left, a call
        // the journal has never seen waits: it may be that call, asked differently. A call named in --repeat is one of
        // them too, so it is run again only as it was asked.
        let mut unmatched: HashSet<String> = self.journal.calls.iter().filter(|(_, call)| call.started && call.end.is_none()).map(|(key, _)| key.clone()).collect();
        let (mut held, mut answering) = (vec![], 0usize);
        let mut quiet = tokio::time::Instant::now() + settle();
        loop {
            let waiting = !unmatched.is_empty() && !held.is_empty() && answering == 0;
            tokio::select! {
                // First: once its client let go, no line the runner wrote since starts another call.
                biased;
                // As a kill: each agent's session goes on in the harness, and a resume follows it.
                () = self.gone.notified() => {
                    eprintln!("harness: workflow {} stopped: its stdin closed; `harness workflow resume {}` goes on from here", self.run, self.run);
                    return Ok(false);
                }
                line = lines.next_line() => {
                    quiet = tokio::time::Instant::now() + settle();
                    let Some(line) = line? else { return Err(Error::Said("the workflow's runner stopped before the workflow ended".into())) };
                    let mut message = match serde_json::from_str::<Value>(&line) {
                        Ok(message) if message["nonce"] == self.nonce => message,
                        _ => {
                            eprintln!("{line}");
                            continue;
                        }
                    };
                    if let Some(text) = message["log"].as_str() {
                        eprintln!("harness: log: {text}");
                    } else if let Some(value) = message.get("done") {
                        if !unmatched.is_empty() {
                            return Ok(self.unasked(&unmatched));
                        }
                        self.journal.write(&Record::Done { value: value.clone() })?;
                        eprintln!("harness: workflow {} done, {} calls replayed from its journal", self.run, self.replayed.load(Ordering::Relaxed));
                        println!("{value}");
                        if !self.tied {
                            eprintln!("{}", clean_up_line(&self.run, &self.dir, crate::store::default_dir().as_deref()));
                        }
                        return Ok(true);
                    } else if let Some(why) = message["failed"].as_str() {
                        self.journal.write(&Record::Stopped { why: why.to_owned(), failed: true, forget: vec![], repeat: vec![] })?;
                        eprintln!("harness: workflow {} failed: {why}\nharness: what finished is kept; `harness workflow resume {}` runs it again from there", self.run, self.run);
                        return Ok(false);
                    } else if let Some(id) = message.as_object_mut().and_then(|fields| fields.remove("call")) {
                        let key = keys.next(&what_it_does(&message));
                        let seen = self.journal.calls.get(&key).is_some_and(|call| call.started);
                        unmatched.remove(&key);
                        if !seen && !unmatched.is_empty() {
                            held.push((id, key, message));
                            continue;
                        }
                        for (id, key, message) in std::iter::once((id, key, message)).chain(unmatched.is_empty().then(|| std::mem::take(&mut held)).into_iter().flatten()) {
                            answering += 1;
                            let (host, back) = (self.clone(), back.clone());
                            tokio::spawn(async move {
                                host.answer(id, key, message, &back).await;
                                let _ = back.finished.send(());
                            });
                        }
                    }
                }
                Some(()) = ended.recv() => {
                    answering -= 1;
                    quiet = tokio::time::Instant::now() + settle();
                }
                Some((why, forget, repeat)) = stopped.recv() => {
                    self.journal.write(&Record::Stopped { why: why.clone(), failed: false, forget: forget.into_iter().collect(), repeat: repeat.into_iter().collect() })?;
                    eprintln!("harness: workflow {} stopped: {why}", self.run);
                    return Ok(false);
                }
                // Nothing is being answered and the runner has said nothing for a while: it waits on a call that waits.
                () = tokio::time::sleep_until(quiet), if waiting => return Ok(self.unasked(&unmatched)),
            }
        }
    }

    /// Stops the workflow over calls an earlier start began and it no longer asks.
    fn unasked(&self, unmatched: &HashSet<String>) -> bool {
        let mut calls: Vec<String> = unmatched.iter().map(|key| self.journal.calls[key].label.as_ref().map_or_else(|| key.clone(), |label| format!("{label} ({key})"))).collect();
        calls.sort();
        let run = &self.run;
        let mut forget: Vec<String> = unmatched.iter().cloned().collect();
        forget.sort();
        let why = format!("it no longer asks {}, which started in an earlier start of this run and did not end", calls.join(", "));
        let _ = self.journal.write(&Record::Stopped { why, failed: false, forget, repeat: vec![] });
        eprintln!(
            "harness: workflow {run} stopped: it no longer asks {}, which started in an earlier start of this run and did not end. \
             An agent's session may still run, and a script step may already have written to GitHub. Check what each did; to go on \
             without it, `harness workflow resume {run} --forget <call> --token-stdin`",
            calls.join(", ")
        );
        false
    }

    async fn answer(self: Arc<Self>, id: Value, key: String, request: Value, back: &Back) {
        let reply = match self.call(&key, &request).await {
            Ok(Answer::Value(value)) => json!({ "reply": id, "value": value }),
            Ok(Answer::Stop { why, forget, repeat }) => {
                let _ = back.stops.send((why, forget, repeat));
                return;
            }
            Err(e) => {
                // Said here too: in a `parallel()` the script sees only null.
                let call = request["opts"]["label"].as_str().or(request["opts"]["agentType"].as_str()).unwrap_or(&key);
                eprintln!("harness: the call {call} did not run: {e}");
                json!({ "reply": id, "error": e.to_string() })
            }
        };
        let _ = back.replies.send(reply);
    }

    async fn call(&self, key: &str, request: &Value) -> Result<Answer> {
        let known = self.journal.calls.get(key).cloned().unwrap_or_default();
        if let Some(value) = known.end {
            self.replayed.fetch_add(1, Ordering::Relaxed);
            return Ok(Answer::Value(value));
        }
        let opts = &request["opts"];
        let label = opts["label"].as_str().map(str::to_owned);
        let role = (request["kind"] == "agent").then(|| opts["agentType"].as_str().map(str::to_owned)).flatten();
        let start = |kind: &str, digest: Option<String>, place: Option<String>, safe: Option<bool>| {
            self.journal.write(&Record::Start { key: key.to_owned(), kind: kind.to_owned(), label: label.clone(), digest, place, role: role.clone(), safe })
        };
        match request["kind"].as_str() {
            Some("agent") => {
                self.agent(key, request, known, |place| start("agent", None, Some(place.to_owned()), None)).await
            }
            kind @ (Some("script") | Some("pipeline")) => {
                let pipeline = kind == Some("pipeline");
                let (run, shown) = (&self.run, if pipeline { "io.sh" } else { request["path"].as_str().unwrap_or_default() });
                let step = label.clone().map_or_else(|| format!("script {shown}"), |label| format!("{label} (script {shown})"));
                let safe = opts["safeToRepeat"] == true;
                // Safe to repeat only while both the start that ran it and the workflow now say so. A journal from
                // before that was written down doesn't say, and the workflow's word alone holds, as it did then.
                if known.started && !(safe && known.safe_to_repeat != Some(false)) && !self.repeat.contains(key) {
                    return Ok(Answer::Stop {
                        why: format!(
                            "the step {step} started in an earlier start of this run and did not finish, so it may already have written to GitHub. \
                             Check what it did; to run it again, `harness workflow resume {run} --repeat {key} --token-stdin`"
                        ),
                        forget: None,
                        repeat: Some(key.to_owned()),
                    });
                }
                let path = if pipeline { self.pipeline_io(request)? } else { self.pinned(request)? };
                let digest = Sha256::digest(std::fs::read(&path)?).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
                if known.started && known.digest.as_ref().is_some_and(|was| *was != digest) {
                    return Ok(Answer::Stop {
                        why: format!(
                            "the file of the step {step} changed since it started in an earlier start of this run, so running it again would not \
                             repeat that step. Put it back, or run the changed one as a new step with `harness workflow resume {run} --forget {key} --token-stdin`"
                        ),
                        forget: Some(key.to_owned()),
                        repeat: None,
                    });
                }
                start(if pipeline { "pipeline" } else { "script" }, Some(digest), None, Some(safe))?;
                let value = if pipeline { self.pipeline(request).await? } else { self.script(&path, request).await? };
                self.journal.write(&Record::End { key: key.to_owned(), value: value.clone() })?;
                Ok(Answer::Value(value))
            }
            _ => Err(Error::Refused("not a call the workflow host knows".into())),
        }
    }

    /// Opens the call's session, or follows the one it opened in an earlier start, until its turn ends with no question
    /// open, and answers the last `result` the agent gave, or null. Once the session is written down, what keeps the
    /// call from its end stops the workflow rather than reach the script, which could catch it and end with no answer:
    /// a resume follows that session again.
    async fn agent(&self, key: &str, request: &Value, known: Call, start: impl FnOnce(&str) -> Result<()>) -> Result<Answer> {
        let _slot = self.agents.acquire().await.map_err(|_| Error::ShutDown)?;
        let pooled = self.clients.lock().unwrap_or_else(|p| p.into_inner()).pop();
        let mut client = match pooled {
            Some(client) => client,
            None => {
                let _proving = self.connecting.acquire().await.map_err(|_| Error::ShutDown)?;
                Client::connect(&self.dir, &self.token).await?
            }
        };
        let place = match known.place {
            Some(place) => place,
            None => {
                let place = format!("{}-{}", self.run, random_hex(8));
                start(&place)?;
                place
            }
        };
        let (mut session, mut held, mut fresh) = match known.session {
            Some(session) => {
                if known.limits_not_enforced {
                    limits_not_enforced(&session);
                }
                let held = request["opts"]["agentType"].is_string() && !known.limits_not_enforced;
                (session, held, false)
            }
            None => self.open(&mut client, key, request, &place).await?,
        };
        let carried = loop {
            match self.carry(&mut client, &session, request, fresh, held).await {
                Ok(Some(value)) => break Ok(value),
                // It never got its prompt and no longer runs, so it never ran: a new session does the call, in the same
                // place once the old one's clean-up has freed it.
                Ok(None) => {
                    if self.in_place(&mut client, &place, false).await?.is_some()
                        && let Err(e) = client.call(Op::CleanUp { session: session.clone() }).await
                    {
                        break Err(e);
                    }
                    (session, held, fresh) = self.open(&mut client, key, request, &place).await?;
                }
                Err(e) => break Err(e),
            }
        };
        match carried {
            Ok(value) => {
                self.journal.write(&Record::End { key: key.to_owned(), value: value.clone() })?;
                // A session whose agent already went is refused a close, and the connection is still good; one that
                // failed under the call is not kept.
                if matches!(client.call(Op::Close { session }).await, Ok(_) | Err(Error::Said(_))) {
                    let mut idle = self.clients.lock().unwrap_or_else(|p| p.into_inner());
                    if idle.len() < IDLE_CONNECTIONS {
                        idle.push(client);
                    }
                }
                Ok(Answer::Value(value))
            }
            Err(e) => Ok(Answer::Stop { why: format!("{e}; `harness workflow resume {} --token-stdin` goes on with this call, of session {session}", self.run), forget: None, repeat: None }),
        }
    }

    /// Opens the call's session and writes it down, before its prompt is sent, so a later start follows this session
    /// rather than open a second agent beside it. One already in the call's place is that session: the host that
    /// opened it was killed before it wrote it down. Answers too whether it runs as the role's agent definition, and
    /// whether it is new.
    async fn open(&self, client: &mut Client, key: &str, request: &Value, place: &str) -> Result<(String, bool, bool)> {
        let (open, held) = self.open_op(client, request, place).await?;
        if self.agents.is_closed() {
            return Err(Error::ShutDown);
        }
        let asked = match &open {
            Op::Open { provider, login, .. } => (Some(provider.clone()), login.clone()),
            _ => (None, None),
        };
        // A session found in the call's place is written down as it was opened, which a changed script may not ask now.
        let (session, fresh, (provider, login)) = match self.in_place(client, place, false).await? {
            Some(found) => (found.id, false, (Some(found.provider), found.login)),
            None => match client.call(open).await {
                Ok(opened) => (opened["session"].as_str().ok_or_else(|| Error::Protocol("`open` named no session".into()))?.to_owned(), true, asked),
                // The killed host's open may have ended just before this one: its session runs and waits for a prompt.
                Err(e) => match self.in_place(client, place, true).await? {
                    Some(found) => (found.id, false, (Some(found.provider), found.login)),
                    None => {
                        // Refused, so it never began, and nothing needs its place.
                        if matches!(e, Error::Said(_)) {
                            self.journal.write(&Record::Forget { key: key.to_owned() })?;
                        }
                        return Err(e);
                    }
                },
            },
        };
        let limits = request["opts"]["agentType"].is_string() && !held;
        self.journal.write(&Record::Session { key: key.to_owned(), id: session.clone(), limits_not_enforced: limits, provider, login })?;
        if limits {
            limits_not_enforced(&session);
        }
        Ok((session, held, fresh))
    }

    /// The session opened in the worktree or role clone named `place` and not cleaned up, and with `running` only one
    /// whose agent runs.
    async fn in_place(&self, client: &mut Client, place: &str, running: bool) -> Result<Option<InPlace>> {
        let sessions = client.call(Op::Sessions).await?;
        let here = |row: &&Value| row["cleaned"] != true && (!running || row["running"] == true) && row["cwd"].as_str().is_some_and(|cwd| Path::new(cwd).file_name() == Some(place.as_ref()));
        let text = |row: &Value, field: &str| row[field].as_str().map(str::to_owned);
        Ok(sessions.as_array().into_iter().flatten().find(here).and_then(|row| Some(InPlace { id: text(row, "id")?, provider: text(row, "provider")?, login: text(row, "login") })))
    }

    /// Sends a fresh session its prompt and follows it. A session an earlier start opened is read from its first event:
    /// one that never got its prompt gets it now, and one whose last turn failed carries on, resumed if it no longer runs.
    /// None: it never began and no longer runs, as when the harness restarted before the prompt went out.
    /// `held`: the session runs as the role's agent definition, which gives it the role's words.
    async fn carry(&self, client: &mut Client, session: &str, request: &Value, fresh: bool, held: bool) -> Result<Option<Value>> {
        let send = |text: String| Op::Send { session: session.to_owned(), text, permissions: None };
        if fresh {
            if let Err(e) = client.call(send(self.prompt(request, held)?)).await {
                // An agent that failed before its prompt came, as a role Claude could not load, said why.
                let (mut followed, gone) = (Followed::default(), e.to_string().ends_with(&Error::NotRunning(session.to_owned()).to_string()));
                if gone {
                    client.events(session, 0, |event| followed.see(session, event, false)).await?;
                }
                return Err(followed.failed.map_or(e, |why| Error::Said(format!("session {session} failed before its prompt: {why}"))));
            }
            return follow(client, session, Followed::default(), false).await.map(Some);
        }
        // Asked before its events are read: one that ran then and waited for a turn slot still holds its prompt.
        let sessions = client.call(Op::Sessions).await?;
        let running = sessions.as_array().is_some_and(|rows| rows.iter().any(|row| row["id"] == session && row["running"] == true));
        let (mut followed, mut prompted, mut started) = (Followed::default(), false, false);
        client
            .events(session, 0, |event| {
                // A session that waited for a turn slot and no longer runs lost its prompt, which was only queued.
                started |= matches!(event.body, Body::Started { .. });
                prompted |= matches!(event.body, Body::Prompted { .. } | Body::TurnStarted) || (running && event.body == Body::Waiting);
                followed.see(session, event, false);
            })
            .await?;
        // Neither carried on nor asked again in a new session, even when it was stopped before its prompt came.
        if followed.stopped {
            return Err(Error::Said(format!("session {session} was stopped before its work ended, so it is not carried on")));
        }
        // An agent that never named its session did nothing and cannot be resumed, as a role stopped for its definition.
        if !running && !started {
            return Ok(None);
        }
        followed.asks.values().for_each(|(_, line)| eprintln!("{line}"));
        client.call(Op::Watch { session: session.to_owned(), after: followed.seen }).await?;
        if !prompted {
            match client.call(send(self.prompt(request, held)?)).await {
                Err(e) if e.to_string().ends_with(&Error::NotRunning(session.to_owned()).to_string()) => return Ok(None),
                sent => drop(sent?),
            }
        } else if followed.failed.take().is_some() && client.call(send(CARRY_ON.into())).await.is_ok() {
            return follow(client, session, followed, false).await.map(Some);
        }
        follow(client, session, followed, prompted).await.map(Some)
    }

    /// The call's first prompt: its role's text, if it names one its session does not run as, then its task.
    fn prompt(&self, request: &Value, held: bool) -> Result<String> {
        let task = request["prompt"].as_str().unwrap_or_default();
        Ok(match request["opts"]["agentType"].as_str().filter(|_| !held) {
            Some(role) => format!("{}\n\n---\n\n{task}", self.role(role)?),
            None => task.to_owned(),
        })
    }

    /// Whether `provider` runs a role as the person's own agent definition, asked of the harness once per run.
    async fn holds_roles(&self, client: &mut Client, provider: &str) -> Result<bool> {
        if let Some(holds) = self.holds_roles.lock().unwrap_or_else(|p| p.into_inner()).get(provider) {
            return Ok(*holds);
        }
        let capabilities = client.call(Op::Capabilities { provider: provider.to_owned() }).await?;
        let holds = capabilities["holds_roles"] == true;
        self.holds_roles.lock().unwrap_or_else(|p| p.into_inner()).insert(provider.to_owned(), holds);
        Ok(holds)
    }

    /// The session an agent call opens, and whether it runs as its role's agent definition. With the run's --repo it
    /// works in a worktree of the harness's own clone, named `place`.
    async fn open_op(&self, client: &mut Client, request: &Value, place: &str) -> Result<(Op, bool)> {
        let (opts, header) = (&request["opts"], &self.journal.header);
        let text = |name: &str| opts[name].as_str().map(str::to_owned);
        let (role, isolated) = (text("agentType"), isolated(request));
        // The person's choice for the role wins over the script's: agent-pr-pipeline names no provider or login, and
        // names its models and efforts for the provider the run started on, so those go with a role moved to another
        // provider only when the file names none.
        let on = role.as_deref().and_then(|role| header.role_on(role));
        let provider = on.map_or_else(|| text("provider").unwrap_or_else(|| header.provider.clone()), |on| on.provider.clone());
        let scripts = |name: &str| text(name).filter(|_| provider == header.provider);
        let (login, model, effort) = match on {
            Some(on) => (on.login.clone(), on.model.clone().or_else(|| scripts("model")), on.effort.clone().or_else(|| scripts("effort"))),
            None => (text("login").or_else(|| header.login.clone().filter(|_| provider == header.provider)), text("model"), text("effort")),
        };
        let held = match &role {
            // The definition holds the session to the role's tools, so it works where a call with no role would.
            Some(_) => self.holds_roles(client, &provider).await?,
            None => false,
        };
        if role.is_some() && !held {
            self.prompt(request, false)?;
        }
        let repo = header.repo.clone();
        let cwd = match &repo {
            Some(_) => None,
            // A role its provider cannot hold to its tools works in a clone of its own, where what it writes touches
            // neither the run's folder nor another call's work; so does a held one that asks for a worktree.
            None if role.is_some() && (!held || isolated) => {
                let made = client.call(Op::RoleClone { from: header.cwd.clone(), name: place.to_owned() }).await?;
                Some(made["cwd"].as_str().ok_or_else(|| Error::Protocol("`role_clone` named no folder".into()))?.into())
            }
            None if isolated => return Err(Error::Refused("`isolation: 'worktree'` needs the run's --repo".into())),
            None => Some(header.cwd.clone()),
        };
        let agent = role.filter(|_| held);
        let open = Op::Open {
            provider,
            cwd,
            branch: repo.as_ref().map(|_| place.to_owned()),
            repo,
            base: None,
            locked: false,
            model,
            login,
            effort,
            permissions: header.permissions,
            ends_with_client: false,
            tools: vec![],
            result_schema: Some(opts["schema"].clone()).filter(|schema| !schema.is_null()),
            agent,
        };
        Ok((open, held))
    }

    /// The role file's text without its front matter: `<roles>/<name>.md`, where `name` is what follows the agent
    /// type's last `:`.
    fn role(&self, agent_type: &str) -> Result<String> {
        let roles = self.journal.header.roles.as_ref().ok_or_else(|| Error::Refused(format!("the role {agent_type} needs the run's --roles folder")))?;
        let name = agent_type.rsplit(':').next().unwrap_or_default();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(Error::Refused(format!("{agent_type} is not a role name")));
        }
        let path = roles.join(format!("{name}.md"));
        let text = std::fs::read_to_string(&path).map_err(|e| Error::Refused(format!("the role file {}: {e}", path.display())))?;
        let body = text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---\n")).map_or(text.as_str(), |(_, body)| body);
        Ok(body.trim().to_owned())
    }

    /// The script's file, which must be a program inside the run's --scripts folder, checked before the step is written
    /// down.
    fn pinned(&self, request: &Value) -> Result<PathBuf> {
        let refused = || Error::Refused("script() runs only a program inside the run's --scripts folder".into());
        let root = self.journal.header.scripts.as_ref().ok_or_else(refused)?.canonicalize().map_err(|_| refused())?;
        let path = root.join(request["path"].as_str().unwrap_or_default()).canonicalize().map_err(|_| refused())?;
        let runnable = path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        if !path.starts_with(&root) || !runnable {
            return Err(refused());
        }
        Ok(path)
    }

    /// The `io.sh` an `agentPrPipelineScript()` step's command runs, which must be the one in the run's --scripts
    /// folder: the command is `PIPELINE_IO_TMP=<folder> bash <scripts>/io.sh <name>.sh <args>`, or its batch form
    /// `... io.sh --batch <name>.sh <args> ';;' <name>.sh <args> ...`, as agent-pr-pipeline's `run-wave.js` writes it.
    /// Its arguments are shell words, so this keeps the journal's steps to that file and is no boundary: the workflow
    /// is the person's own code.
    fn pipeline_io(&self, request: &Value) -> Result<PathBuf> {
        let refused = || Error::Refused("agentPrPipelineScript() runs only `PIPELINE_IO_TMP=<folder> bash <scripts>/io.sh <name>.sh ...` or its `--batch` form, with the run's --scripts folder as <scripts>".into());
        let mut rest = request["command"].as_str().unwrap_or_default();
        let mut words = vec![];
        while words.len() < 4 {
            let (word, after) = shell_word(rest).ok_or_else(refused)?;
            words.push(word);
            rest = after;
        }
        let named = |word: &str| word.ends_with(".sh") && word.len() > 3 && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        let tmp = words[0].strip_prefix("PIPELINE_IO_TMP=");
        let scripts_named = if words[3] == "--batch" {
            let mut batch = vec![];
            while !rest.is_empty() {
                let (word, after) = shell_word(rest).ok_or_else(refused)?;
                batch.push(word);
                rest = after;
            }
            // Each script of the batch, between its `;;` words: none empty, none at the end.
            batch.split(|word| word == ";;").all(|segment| segment.first().is_some_and(|script| named(script)))
        } else {
            named(&words[3])
        };
        if !tmp.is_some_and(|folder| folder.starts_with('/')) || words[1] != "bash" || !scripts_named {
            return Err(refused());
        }
        let root = self.journal.header.scripts.as_ref().ok_or_else(refused)?.canonicalize().map_err(|_| refused())?;
        let io = PathBuf::from(&words[2]).canonicalize().map_err(|_| refused())?;
        if io != root.join("io.sh") || !io.is_file() {
            return Err(refused());
        }
        Ok(io)
    }

    /// Runs an `agentPrPipelineScript()` step's command with bash, in the run's folder, after writing its file, if it
    /// has one, where it says. Answers what the command printed, stdout then stderr, whatever its exit code: io.sh
    /// prints that itself. Null when the file could not be written, and then the command does not run, or when a
    /// signal or the time limit ended it, as agent-pr-pipeline's hook contract has it.
    async fn pipeline(&self, request: &Value) -> Result<Value> {
        if let Some(write) = request["write"].as_object() {
            let (path, text) = (Path::new(write.get("path").and_then(Value::as_str).unwrap_or_default()), write.get("text").and_then(Value::as_str).unwrap_or_default());
            let written = path.is_absolute() && path.parent().is_some_and(|parent| std::fs::create_dir_all(parent).is_ok()) && std::fs::write(path, text).is_ok();
            if !written {
                return Ok(Value::Null);
            }
        }
        let mut command = tokio::process::Command::new("bash");
        command.arg("-c").arg(request["command"].as_str().unwrap_or_default());
        Ok(match self.spawn(command, SCRIPT_TIME_LIMIT).await? {
            Some((Some(_), output)) => Value::String(output),
            _ => Value::Null,
        })
    }

    /// Runs a file of the run's --scripts folder with its arguments, in the run's folder, with no model. Answers its
    /// exit code (null when a signal ended it) and its output, stdout then stderr, each cut at 1 MiB, with token shapes
    /// masked: the journal keeps it, and every start must answer the same.
    async fn script(&self, path: &Path, request: &Value) -> Result<Value> {
        let args: Vec<&str> = request["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let limit = request["opts"]["timeoutMs"].as_u64().map_or(SCRIPT_TIME_LIMIT, Duration::from_millis);
        let mut command = tokio::process::Command::new(path);
        command.args(&args);
        Ok(match self.spawn(command, limit).await? {
            Some((code, output)) => json!({ "exitCode": code, "output": output }),
            None => json!({ "exitCode": null, "output": "", "timedOut": true }),
        })
    }

    /// Runs a step's program in the run's folder, with the agent marker and without the harness's token, until it ends
    /// or `limit` passes. Answers its exit code (None when a signal ended it) and its output with token shapes masked,
    /// or None when the time limit ended it.
    async fn spawn(&self, mut command: tokio::process::Command, limit: Duration) -> Result<Option<(Option<i32>, String)>> {
        // A group of its own, so a time limit stops what it started too, and so the host's end does not stop it
        // halfway through an effect.
        let mut child = command
            .current_dir(&self.journal.header.cwd)
            .env_remove(crate::cli::TOKEN_VARIABLE)
            .env_remove(crate::process::SESSION_VARIABLE)
            .env(AGENT_MARKER, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let (stdout, stderr) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
        let ran = tokio::time::timeout(limit, async {
            let (out, err) = tokio::join!(capped(stdout), capped(stderr));
            (child.wait().await, out + &err)
        })
        .await;
        Ok(match ran {
            Ok((status, output)) => Some((status?.code(), crate::redact::text(&output, &[]))),
            Err(_) => {
                if let Some(pid) = child.id() {
                    // SAFETY: kill has no memory preconditions; the group is the child's own.
                    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                }
                let _ = child.wait().await;
                None
            }
        })
    }
}

/// The first shell word of `text` and what follows its space, as bash reads a word of plain characters, `'...'` and
/// `\x`, as agent-pr-pipeline's `shq` quotes one. `!` and a `#` inside a word are plain to a non-interactive bash, and
/// a branch name it writes unquoted may hold them. None for a word with any other shell syntax in it, or none at all.
fn shell_word(text: &str) -> Option<(String, &str)> {
    let (mut word, mut chars) = (String::new(), text.char_indices());
    while let Some((at, c)) = chars.next() {
        match c {
            ' ' if !word.is_empty() => return Some((word, &text[at + 1..])),
            '\'' => loop {
                match chars.next()?.1 {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '\\' => word.push(chars.next()?.1),
            c if c.is_ascii_alphanumeric() || "/._-=+,:@%!".contains(c) => word.push(c),
            // At a word's start it begins a comment.
            '#' if at > 0 => word.push(c),
            _ => return None,
        }
    }
    (!word.is_empty()).then_some((word, ""))
}

/// Up to `OUTPUT_MAX` bytes of a stream, the rest read and dropped so the writer never waits on a full pipe.
async fn capped(stream: impl AsyncRead + Unpin) -> String {
    let mut kept = vec![];
    let mut stream = stream;
    let _ = (&mut stream).take(OUTPUT_MAX).read_to_end(&mut kept).await;
    if tokio::io::copy(&mut stream, &mut tokio::io::sink()).await.is_ok_and(|more| more > 0) {
        // What the cut leaves of a token can be too short for its shape, so it would not be masked: the cut word goes.
        kept.truncate(kept.iter().rposition(u8::is_ascii_whitespace).map_or(0, |at| at + 1));
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// What keys a call: what it does, and the `parallel()` branch it is in. Its label, schema and limits are left out,
/// so editing them between a crash and its resume makes no new call of one that started.
/// The `--roles-on` file: a JSON object of each role, by its agent type or its name, to what it runs on.
fn read_roles_on(path: &Path) -> Result<BTreeMap<String, RoleOn>> {
    let refused = |why: String| Error::Refused(format!("the --roles-on file: {why}"));
    let text = std::fs::read(path).map_err(|e| refused(e.to_string()))?;
    let roles: BTreeMap<String, RoleOn> = serde_json::from_slice(&text).map_err(|e| refused(e.to_string()))?;
    for (role, on) in &roles {
        if role.is_empty() || !role.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':')) {
            return Err(refused(format!("{role} is not a role's name")));
        }
        if on.model.as_deref().is_some_and(|model| !crate::provider::valid_model_id(model)) {
            return Err(refused(format!("the model of {role} is not a model id")));
        }
        if on.effort.as_deref().is_some_and(|effort| !crate::work::valid_effort(effort)) {
            return Err(refused(format!("the effort of {role} is not a lowercase word of at most 16 letters")));
        }
    }
    Ok(roles)
}

/// Refuses the run before anything of it starts when a role's provider has no driver here, or its login, or the run's
/// own `--login`, is not one its CLI's own status command says is signed in. A provider outside the table, as the
/// mock, has no logins.
async fn check_logins(client: &mut Client, header: &Header) -> Result<()> {
    let own = header.login.as_ref().map(|login| ("the run's own login".to_owned(), RoleOn { provider: header.provider.clone(), login: Some(login.clone()), model: None, effort: None }));
    let roles: Vec<(String, RoleOn)> = own.into_iter().chain(header.roles_on.iter().map(|(role, on)| (format!("the role {role}"), on.clone()))).collect();
    if roles.is_empty() {
        return Ok(());
    }
    let mut asked: Vec<Asked> = vec![];
    for (_, on) in roles.iter().filter(|(_, on)| Provider::named(&on.provider).is_some()) {
        let login = Asked { provider: on.provider.clone(), folder: on.login.clone() };
        if !asked.contains(&login) {
            asked.push(login);
        }
    }
    if asked.len() > crate::server::MAX_LOGINS_ASKED {
        return Err(Error::Refused(format!("the --roles-on file names more than {} logins", crate::server::MAX_LOGINS_ASKED)));
    }
    let answer = client.call(Op::Providers { logins: asked, only_asked: true }).await?;
    let drivers: Vec<&str> = answer["drivers"].as_array().into_iter().flatten().filter_map(|driver| driver["name"].as_str()).collect();
    let logins: Vec<Standing> = serde_json::from_value(answer["logins"].clone())?;
    for (role, on) in &roles {
        let at = format!("{} ({})", on.provider, on.login.as_deref().unwrap_or("its usual login"));
        let refused = |why: &str| {
            let why = why.trim_start_matches("refused: ").trim_end_matches('.');
            Err(Error::Refused(format!("{role} can't run on {at}: {why}. This attempt started no new call")))
        };
        if !drivers.contains(&on.provider.as_str()) {
            return refused("this harness has no such provider");
        }
        if Provider::named(&on.provider).is_none() {
            if on.login.is_some() {
                return refused("that provider has no logins");
            }
            continue;
        }
        match logins.iter().find(|standing| standing.provider == on.provider && standing.folder == on.login) {
            Some(standing) if standing.state == "ready" => {}
            Some(standing) => return refused(&standing.message),
            None => return refused("the harness did not say how that login stands"),
        }
    }
    Ok(())
}

/// A session found in a call's place, with the provider and login it was opened on.
struct InPlace {
    id: String,
    provider: String,
    login: Option<String>,
}

fn what_it_does(request: &Value) -> Value {
    let opts = &request["opts"];
    match request["kind"].as_str() {
        Some("script") => json!(["script", request["path"], request["args"], request["branch"]]),
        Some("pipeline") => json!(["pipeline", request["command"], request["write"], request["branch"]]),
        kind => json!([kind, request["prompt"], opts["agentType"], opts["provider"], opts["isolation"], request["branch"]]),
    }
}

fn isolated(request: &Value) -> bool {
    request["opts"]["isolation"] == "worktree"
}

fn limits_not_enforced(session: &str) {
    eprintln!("harness: session {session}: {LIMITS_NOT_ENFORCED}: its provider cannot hold it to its role's tools, so it works in a clone or a worktree of its own");
}

/// How long the end of a turn waits for what may still follow it: a background task a driver reports on a later tick,
/// or a turn the agent starts by itself. Also how long a call held for one an earlier start began waits once nothing
/// else is answered and the runner says nothing.
const SETTLE: Duration = Duration::from_secs(2);

/// `SETTLE`, or in a debug build `HARNESS_WORKFLOW_SETTLE_MS`, so a test of thousands of mock calls need not wait it
/// after each.
fn settle() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var(SETTLE_VARIABLE).ok().and_then(|ms| ms.parse().ok()) {
        return Duration::from_millis(ms);
    }
    SETTLE
}

#[cfg(debug_assertions)]
pub const SETTLE_VARIABLE: &str = "HARNESS_WORKFLOW_SETTLE_MS";

/// What a session's events have said, as `follow` reads them.
#[derive(Default)]
struct Followed {
    value: Value,
    /// Open questions and permission requests, by id: whether it is a question, and what the person is told of it.
    asks: BTreeMap<String, (bool, String)>,
    /// A background workflow runs: the turn's end is no end of the step's work while it does. A background command
    /// (a dev server) may never end, so it holds no step.
    background: bool,
    /// The agent ended its turn: a stop or a shutdown cancels a turn or cuts it with a failure of its own kind instead.
    ended: bool,
    /// The provider failed the turn, by a usage limit or a sign-out say: no answer, and the call goes on once it is fixed.
    failed: Option<String>,
    /// Someone cancelled the turn: no answer, and no "carry on", which would undo the cancel.
    cancelled: bool,
    /// Someone stopped the session or took it to Terminal: it is never resumed, which would undo that.
    stopped: bool,
    seen: u64,
}

impl Followed {
    /// `say`: tell the person of a question or permission request as it comes; a session's past events say nothing.
    fn see(&mut self, session: &str, event: Event, say: bool) {
        self.seen = self.seen.max(event.seq);
        let mut ask = |id: String, question: bool, line: String| {
            if say {
                eprintln!("{line}");
            }
            self.asks.insert(id, (question, line));
        };
        match event.body {
            Body::Result { data } => self.value = data,
            Body::Question { id, text } => {
                let line = format!("harness: session {session} asks: {text}\nharness: answer with `harness answer {session} {id} --text <answer> --token-stdin`");
                ask(id, true, line);
            }
            Body::Permission { id, tool, .. } => {
                let line = format!("harness: session {session} asks to use {tool}: `harness answer {session} {id} allow|deny --token-stdin`");
                ask(id, false, line);
            }
            // An answer comes as the next prompt, and any other close ends this start of the session.
            Body::QuestionClosed { id, .. } => {
                self.asks.remove(&id);
                self.ended = false;
            }
            Body::PermissionClosed { id } | Body::Answered { id, .. } => drop(self.asks.remove(&id)),
            Body::Background { running, kind: BackgroundKind::Workflow } => self.background = running,
            Body::TurnEnded { how } => (self.ended, self.cancelled) = (how != TurnEnd::Cancelled, how == TurnEnd::Cancelled),
            Body::Failed { kind, reason, .. } => {
                self.ended = false;
                if !matches!(kind, FailKind::AgentStopped | FailKind::Stuck | FailKind::Harness) {
                    self.failed = Some(format!("{reason} ({kind:?})"));
                }
            }
            Body::Closed { by: ClosedBy::Stop | ClosedBy::HandOver } => self.stopped = true,
            Body::Started { .. } => (self.ended, self.failed, self.cancelled, self.stopped) = (false, None, false, false),
            Body::Prompted { .. } | Body::TurnStarted => (self.ended, self.failed, self.cancelled) = (false, None, false),
            _ => {}
        }
    }
}

/// Follows the session's events until a turn the agent ended has settled with no question open and no background task
/// running, and answers the last `result`, or null. A turn the provider failed or the harness cut (a stop, a shutdown,
/// a killed agent) is no end: the call fails unanswered. `resumable`: the session was prompted in an earlier start; if
/// it no longer runs and has not ended, it is resumed once with "carry on", unless someone stopped it.
async fn follow(client: &mut Client, session: &str, mut followed: Followed, mut resumable: bool) -> Result<Value> {
    let mut refused = String::new();
    loop {
        if let Some(why) = &followed.failed {
            return Err(Error::Said(format!("the turn of session {session} failed: {why}")));
        }
        if followed.cancelled {
            return Err(Error::Said(format!("the turn of session {session} was cancelled; to go on, send it what to do with `harness send {session} <text> --token-stdin`")));
        }
        if followed.stopped {
            return Err(Error::Said(format!("session {session} was stopped before its work ended, so it is not carried on")));
        }
        let settled = followed.ended && !followed.asks.values().any(|(question, _)| *question) && !followed.background;
        let push = if settled {
            match tokio::time::timeout(settle(), client.push()).await {
                Ok(push) => push?,
                Err(_) => return Ok(followed.value),
            }
        } else {
            client.push().await?
        };
        let event = match push {
            Some(Push::Event { session: of, event }) if of == session => event,
            Some(Push::Event { .. }) => continue,
            Some(Push::End { session: of } | Push::Lost { session: of, .. }) if of != session => continue,
            Some(Push::Lost { reason, .. }) => return Err(Error::Said(format!("the events of session {session} were lost ({reason})"))),
            Some(Push::End { .. }) | None if settled => return Ok(followed.value),
            Some(Push::End { .. }) | None if resumable => {
                resumable = false;
                // The harness may have resumed it itself since: then it is watched again from where it was left.
                let resumed = client.call(Op::Resume { session: session.to_owned(), carry_on: Some(CARRY_ON.into()), permissions: None }).await;
                if let Err(e) = resumed {
                    refused = format!(", and it could not be resumed: {e}");
                    client.call(Op::Watch { session: session.to_owned(), after: followed.seen }).await?;
                }
                continue;
            }
            Some(Push::End { .. }) | None => return Err(Error::Said(format!("session {session} stopped before its work ended{refused}"))),
        };
        followed.see(session, event, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clean_up_line_names_the_data_folder_unless_the_command_would_find_it_by_itself() {
        let (data, other) = (Path::new("/srv/harness data"), Path::new("/srv/default"));
        assert!(clean_up_line("wf-0123abcd", data, Some(data)).ends_with("`harness workflow clean-up wf-0123abcd --token-stdin`"));
        for default in [Some(other), None] {
            assert!(clean_up_line("wf-0123abcd", data, default).ends_with("`harness workflow clean-up wf-0123abcd --data '/srv/harness data' --token-stdin`"));
        }
    }

    #[test]
    fn a_shell_word_is_read_as_bash_reads_one_quoted_as_agent_pr_pipelines_shq_quotes_it() {
        assert_eq!(shell_word("PIPELINE_IO_TMP='/tmp/a b'\\''c' bash x"), Some(("PIPELINE_IO_TMP=/tmp/a b'c".to_owned(), "bash x")));
        assert_eq!(shell_word("bash"), Some(("bash".to_owned(), "")));
        assert_eq!(shell_word("/p/io.sh quick-brief.sh 'o/r' 41"), Some(("/p/io.sh".to_owned(), "quick-brief.sh 'o/r' 41")));
        assert_eq!(shell_word("--head fix/issue!1#2 ';;'"), Some(("--head".to_owned(), "fix/issue!1#2 ';;'")));
        assert_eq!(shell_word("fix/issue!1#2 x"), Some(("fix/issue!1#2".to_owned(), "x")), "a branch name as bash reads it unquoted");
        for refused in ["", " bash", "a;b c", "$(x) c", "'open", "a\\", "\"a\" b", "a`b`", "#x", "a&b", "a|b", "a{b,c}", "a*"] {
            assert_eq!(shell_word(refused), None, "{refused}");
        }
    }

    #[test]
    fn run_and_resume_take_their_flags_once_and_anything_else_is_refused() {
        let (command, data, token) = parse(&["run", "w.js", "--args", "{\"a\":1}", "--provider", "mock", "--login", "/l", "--scripts", "s", "--data", "d", "--token-stdin"]).unwrap();
        let expected = Command::Run { script: "w.js".into(), args: json!({"a": 1}), provider: "mock".into(), login: Some("/l".into()), permissions: Permissions::Ask, repo: None, roles: None, scripts: Some("s".into()), roles_on: None, tied: false, name: None };
        assert_eq!((command, data, token), (expected, Some("d".into()), true));
        let (command, ..) = parse(&["resume", "wf-0123abcd", "--repeat", "k-1", "--forget", "k-3", "--repeat", "k-2"]).unwrap();
        assert_eq!(command, Command::Resume { run: "wf-0123abcd".into(), repeat: vec!["k-1".into(), "k-2".into()], forget: vec!["k-3".into()], tied: false });
        assert!(matches!(parse(&["run", "w.js", "--until-stdin-closes", "--token-stdin"]), Some((Command::Run { tied: true, .. }, None, true))));
        assert!(matches!(parse(&["resume", "wf-0123abcd", "--token-stdin", "--until-stdin-closes"]), Some((Command::Resume { tied: true, .. }, None, true))));
        assert_eq!(parse(&["clean-up", "wf-0123abcd", "--token-stdin"]), Some((Command::CleanUp { run: "wf-0123abcd".into() }, None, true)));
        let (command, ..) = parse(&["run", "w.js"]).unwrap();
        assert!(matches!(command, Command::Run { provider, args: Value::Null, .. } if provider == "claude"));
        assert!(matches!(parse(&["run", "w.js", "--permissions", "auto"]), Some((Command::Run { permissions: Permissions::Auto, .. }, ..))));
        for wrong in [&["run"][..], &["run", "w.js", "--args", "{"], &["run", "w.js", "--provider", "a", "--provider", "b"], &["run", "w.js", "--repeat", "k"], &["resume", "r", "--args", "1"], &["walk", "w.js"], &["run", "w.js", "--data"], &["run", "w.js", "--permissions", "always"], &["resume", "r", "--roles-on", "f"], &["run", "w.js", "--roles-on", "a", "--roles-on", "b"], &["run", "w.js", "--until-stdin-closes"], &["run", "w.js", "--login", "a", "--login", "b"], &["resume", "wf-0123abcd", "--run", "wf-00000000"], &["clean-up", "wf-0123abcd", "--forget", "k"], &["clean-up", "wf-0123abcd", "--token-stdin", "--until-stdin-closes"]] {
            assert_eq!(parse(wrong), None, "{wrong:?}");
        }
    }
}
