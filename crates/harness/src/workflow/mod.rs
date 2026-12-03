//! The workflow host (`harness workflow run`): runs a workflow script in a small Node runner and gives it `args`,
//! `agent()`, `parallel()`, `log()` and `script()`. The host is a client of the harness serving the data folder, so
//! each `agent()` is a session there, under the harness's limit on turns at once. A run keeps its journal in
//! `<data>/workflows/<run>`. `harness workflow resume <run>` replays each call that finished, follows each agent call
//! that had started in its own session, and runs a script step that had started but not ended again only if the
//! workflow marked it safe to repeat (`safeToRepeat`) or the person says so (`--repeat`): such a step may already have
//! written to GitHub.

pub mod journal;

use std::collections::HashSet;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc};

use crate::api::Op;
use crate::auth::Token;
use crate::client::{Client, Push};
use crate::driver::Permissions;
use crate::error::{Error, Result};
use crate::event::{Body, FailKind, TurnEnd};
use crate::repo::{PINNED, random_hex};
use journal::{Call, Header, Journal, Keys, Record};

const RUNNER: &str = include_str!("runner.mjs");
pub const FOLDER: &str = "workflows";
/// Agent calls that hold a connection to the harness at once; past it a call waits for one to end. The harness's own
/// limit on turns at once holds below it.
const AGENTS_AT_ONCE: usize = 32;
const OUTPUT_MAX: u64 = 1 << 20;
const SCRIPT_TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
pub const CARRY_ON: &str = "carry on";
/// What the journal and the person are told of a session whose provider cannot hold it to its role's tool limits.
pub const LIMITS_NOT_ENFORCED: &str = "limits not enforced";

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Run { script: PathBuf, args: Value, provider: String, permissions: Permissions, repo: Option<String>, roles: Option<PathBuf>, scripts: Option<PathBuf> },
    Resume { run: String, repeat: Vec<String> },
}

/// `workflow run <script> [--args <json>] [--provider <name>] [--permissions ask|auto] [--repo <owner/name>] [--roles
/// <folder>] [--scripts <folder>]` or `workflow resume <run> [--repeat <call>]...`, each with `--data` and `--token-stdin`.
pub fn parse(words: &[&str]) -> Option<(Command, Option<PathBuf>, bool)> {
    let (mut data, mut token_stdin, mut flags, mut rest) = (None, false, vec![], vec![]);
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        match word {
            "--token-stdin" => token_stdin = true,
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
        ["run", script] if known(&["--args", "--provider", "--permissions", "--repo", "--roles", "--scripts"]) => Command::Run {
            script: script.into(),
            args: once("--args")?.map(serde_json::from_str).transpose().ok()?.unwrap_or(Value::Null),
            provider: once("--provider")?.unwrap_or("claude").to_owned(),
            permissions: match once("--permissions")? {
                None | Some("ask") => Permissions::Ask,
                Some("auto") => Permissions::Auto,
                Some(_) => return None,
            },
            repo: once("--repo")?.map(str::to_owned),
            roles: once("--roles")?.map(PathBuf::from),
            scripts: once("--scripts")?.map(PathBuf::from),
        },
        ["resume", run] if known(&["--repeat"]) => Command::Resume { run: (*run).to_owned(), repeat: flags.iter().map(|(_, call)| (*call).to_owned()).collect() },
        _ => return None,
    };
    Some((command, data, token_stdin))
}

/// Runs the workflow to its end and prints what it returned. False when it failed or stopped to ask.
pub async fn execute(command: Command, data: Option<PathBuf>, token_stdin: bool) -> Result<bool> {
    let dir = data.or_else(crate::store::default_dir).ok_or_else(|| Error::Refused("no data folder: set HARNESS_DATA".into()))?;
    let token = crate::cli::read_token(token_stdin)?;
    // The harness must be there and know the token before anything is written down.
    drop(Client::connect(&dir, &token).await?);
    let runs = dir.join(FOLDER);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&runs)?;
    let (run, journal, repeat) = match command {
        Command::Run { script, args, provider, permissions, repo, roles, scripts } => {
            let cwd = std::env::current_dir()?;
            let absolute = |path: PathBuf| cwd.join(path);
            let script = absolute(script).canonicalize().map_err(|e| Error::Refused(format!("the workflow script: {e}")))?;
            let header = Header { script, args, cwd: cwd.clone(), provider, permissions, repo, roles: roles.map(absolute), scripts: scripts.map(absolute) };
            let run = format!("wf-{}", random_hex(8));
            std::fs::DirBuilder::new().mode(0o700).create(runs.join(&run))?;
            (run.clone(), Journal::create(&runs.join(&run), header)?, HashSet::new())
        }
        Command::Resume { run, repeat } => {
            if !run.strip_prefix("wf-").is_some_and(|hex| hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit())) {
                return Err(Error::Refused(format!("{run} is not a workflow run's name, which is wf- and 8 hex digits")));
            }
            let journal = Journal::open(&runs.join(&run)).map_err(|e| Error::Refused(format!("no journal of {run}: {e}")))?;
            (run, journal, repeat.into_iter().collect())
        }
    };
    eprintln!("harness: workflow {run}");
    if let Some(value) = &journal.done {
        println!("{value}");
        return Ok(true);
    }
    let folder = runs.join(&run);
    let host = Arc::new(Host { dir, token, run, journal, repeat, agents: Semaphore::new(AGENTS_AT_ONCE), replayed: AtomicUsize::new(0) });
    host.run(&folder).await
}

struct Host {
    dir: PathBuf,
    token: Token,
    run: String,
    journal: Journal,
    repeat: HashSet<String>,
    agents: Semaphore,
    replayed: AtomicUsize,
}

enum Answer {
    Value(Value),
    /// The workflow stops here and asks the person, for this reason.
    Stop(String),
}

impl Host {
    async fn run(self: Arc<Self>, folder: &Path) -> Result<bool> {
        let runner = folder.join("runner.mjs");
        std::fs::write(&runner, RUNNER)?;
        let mut child = tokio::process::Command::new("node")
            .arg(&runner)
            .arg(&self.journal.header.script)
            .current_dir(&self.journal.header.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Refused(format!("the workflow host runs scripts with Node.js, and `node` did not start: {e}")))?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        let (replies, mut replied) = mpsc::unbounded_channel::<Value>();
        let (stops, mut stopped) = mpsc::unbounded_channel::<String>();
        let _ = replies.send(json!({ "args": self.journal.header.args }));
        let mut keys = Keys::default();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let Some(line) = line? else { return Err(Error::Said("the workflow's runner stopped before the workflow ended".into())) };
                    // A program the script started may write to the runner's stdout too: what is not the runner's is shown.
                    let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                        eprintln!("{line}");
                        continue;
                    };
                    if let Some(text) = message["log"].as_str() {
                        eprintln!("harness: log: {text}");
                    } else if let Some(value) = message.get("done") {
                        self.journal.write(&Record::Done { value: value.clone() })?;
                        eprintln!("harness: workflow {} done, {} calls replayed from its journal", self.run, self.replayed.load(Ordering::Relaxed));
                        println!("{value}");
                        return Ok(true);
                    } else if let Some(why) = message["failed"].as_str() {
                        eprintln!("harness: workflow {} failed: {why}\nharness: what finished is kept; `harness workflow resume {}` runs it again from there", self.run, self.run);
                        return Ok(false);
                    } else if let Some(id) = message.as_object_mut().and_then(|fields| fields.remove("call")) {
                        let key = keys.next(&message);
                        tokio::spawn(self.clone().answer(id, key, message, replies.clone(), stops.clone()));
                    }
                }
                Some(reply) = replied.recv() => {
                    let mut line = serde_json::to_vec(&reply)?;
                    line.push(b'\n');
                    stdin.write_all(&line).await?;
                }
                Some(why) = stopped.recv() => {
                    eprintln!("harness: workflow {} stopped: {why}", self.run);
                    return Ok(false);
                }
            }
        }
    }

    async fn answer(self: Arc<Self>, id: Value, key: String, request: Value, replies: mpsc::UnboundedSender<Value>, stops: mpsc::UnboundedSender<String>) {
        let reply = match self.call(&key, &request).await {
            Ok(Answer::Value(value)) => json!({ "reply": id, "value": value }),
            Ok(Answer::Stop(why)) => {
                let _ = stops.send(why);
                return;
            }
            Err(e) => json!({ "reply": id, "error": e.to_string() }),
        };
        let _ = replies.send(reply);
    }

    async fn call(&self, key: &str, request: &Value) -> Result<Answer> {
        let known = self.journal.calls.get(key).cloned().unwrap_or_default();
        if let Some(value) = known.end {
            self.replayed.fetch_add(1, Ordering::Relaxed);
            return Ok(Answer::Value(value));
        }
        let opts = &request["opts"];
        let label = opts["label"].as_str().map(str::to_owned);
        let start = |kind: &str| self.journal.write(&Record::Start { key: key.to_owned(), kind: kind.to_owned(), label: label.clone() });
        match request["kind"].as_str() {
            Some("agent") => self.agent(key, request, known, start).await.map(Answer::Value),
            Some("script") => {
                if known.started && opts["safeToRepeat"] != true && !self.repeat.contains(key) {
                    let (run, path) = (&self.run, request["path"].as_str().unwrap_or_default());
                    let step = label.clone().map_or_else(|| format!("script {path}"), |label| format!("{label} (script {path})"));
                    return Ok(Answer::Stop(format!(
                        "the step {step} started in an earlier start of this run and did not finish, so it may already have written to GitHub. \
                         Check what it did; to run it again, `harness workflow resume {run} --repeat {key} --token-stdin`"
                    )));
                }
                let path = self.pinned(request)?;
                start("script")?;
                let value = self.script(&path, request).await?;
                self.journal.write(&Record::End { key: key.to_owned(), value: value.clone() })?;
                Ok(Answer::Value(value))
            }
            _ => Err(Error::Refused("not a call the workflow host knows".into())),
        }
    }

    /// Opens the call's session, or follows the one it opened in an earlier start, until its turn ends with no question
    /// open, and answers the last `result` the agent gave, or null.
    async fn agent(&self, key: &str, request: &Value, known: Call, start: impl FnOnce(&str) -> Result<()>) -> Result<Value> {
        let _slot = self.agents.acquire().await.map_err(|_| Error::ShutDown)?;
        let mut client = Client::connect(&self.dir, &self.token).await?;
        let (session, clone, resumed) = match known.session {
            Some(session) => {
                // Written down before its prompt was sent: a session that never got it gets it now.
                let mut prompted = false;
                client.events(&session, 0, |event| prompted |= matches!(event.body, Body::Prompted { .. } | Body::Waiting | Body::TurnStarted)).await?;
                client.call(Op::Watch { session: session.clone(), after: 0 }).await?;
                if !prompted {
                    client.call(Op::Send { session: session.clone(), text: self.prompt(request)?, permissions: None }).await?;
                }
                (session, known.clone, prompted)
            }
            None => {
                start("agent")?;
                let (open, clone) = self.open(request).await?;
                let opened = async {
                    let prompt = self.prompt(request)?;
                    let opened = client.call(open).await?;
                    let session = opened["session"].as_str().ok_or_else(|| Error::Protocol("`open` named no session".into()))?.to_owned();
                    Ok::<_, Error>((session, prompt))
                };
                let (session, prompt) = match opened.await {
                    Ok(opened) => opened,
                    Err(e) => {
                        clone.iter().for_each(|clone| drop(std::fs::remove_dir_all(clone)));
                        return Err(e);
                    }
                };
                // Before the prompt, so a later start follows this session rather than open a second agent beside it.
                let limits_not_enforced = clone.is_some();
                self.journal.write(&Record::Session { key: key.to_owned(), id: session.clone(), clone: clone.clone(), limits_not_enforced })?;
                if limits_not_enforced {
                    eprintln!("harness: session {session}: {LIMITS_NOT_ENFORCED}: its provider cannot hold it to its role's tools, so it works in a throwaway clone");
                }
                client.call(Op::Send { session: session.clone(), text: prompt, permissions: None }).await?;
                (session, clone, false)
            }
        };
        let value = follow(&mut client, &session, resumed).await?;
        self.journal.write(&Record::End { key: key.to_owned(), value: value.clone() })?;
        let _ = client.call(Op::Close { session }).await;
        clone.iter().for_each(|clone| drop(std::fs::remove_dir_all(clone)));
        Ok(value)
    }

    /// The call's first prompt: its role's text, if it names one, then its task.
    fn prompt(&self, request: &Value) -> Result<String> {
        let task = request["prompt"].as_str().unwrap_or_default();
        Ok(match request["opts"]["agentType"].as_str() {
            Some(role) => format!("{}\n\n---\n\n{task}", self.role(role)?),
            None => task.to_owned(),
        })
    }

    /// The session an agent call opens, and the throwaway clone it works in, if it has one.
    async fn open(&self, request: &Value) -> Result<(Op, Option<PathBuf>)> {
        let (opts, header) = (&request["opts"], &self.journal.header);
        let text = |name: &str| opts[name].as_str().map(str::to_owned);
        let (mut cwd, mut repo, mut clone) = (Some(header.cwd.clone()), None, None);
        if let Some(role) = text("agentType") {
            self.role(&role)?;
            // No provider holds a session to its role's tools yet (H21b), so each role works in a throwaway clone,
            // where what it writes touches neither the run's folder nor another call's work.
            let made = self.throwaway().await?;
            (cwd, clone) = (Some(made.clone()), Some(made));
        } else if text("isolation").as_deref() == Some("worktree") {
            let named = header.repo.clone().ok_or_else(|| Error::Refused("`isolation: 'worktree'` needs the run's --repo".into()))?;
            (cwd, repo) = (None, Some(named));
        }
        let open = Op::Open {
            provider: text("provider").unwrap_or_else(|| header.provider.clone()),
            cwd,
            repo,
            base: None,
            branch: None,
            locked: false,
            model: text("model"),
            login: text("login"),
            effort: text("effort"),
            permissions: header.permissions,
            ends_with_client: false,
            tools: vec![],
            result_schema: Some(opts["schema"].clone()).filter(|schema| !schema.is_null()),
        };
        Ok((open, clone))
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

    /// A clone of the run's folder in the temp folder, which pushes where the run's folder pushes.
    async fn throwaway(&self) -> Result<PathBuf> {
        let from = &self.journal.header.cwd;
        let into = std::env::temp_dir().join(format!("harness-{}-{}", self.run, random_hex(8)));
        let git = |args: &[&std::ffi::OsStr]| tokio::process::Command::new("git").args(PINNED).args(args).stdin(Stdio::null()).output();
        let cloned = git(&["clone".as_ref(), "--quiet".as_ref(), "--no-hardlinks".as_ref(), "--".as_ref(), from.as_os_str(), into.as_os_str()]).await?;
        if !cloned.status.success() {
            let why = String::from_utf8_lossy(&cloned.stderr);
            return Err(Error::Refused(format!("a role works in a throwaway clone of the run's folder, and git could not clone {}: {}", from.display(), why.trim())));
        }
        let origin = git(&["-C".as_ref(), from.as_os_str(), "remote".as_ref(), "get-url".as_ref(), "origin".as_ref()]).await?;
        let url = String::from_utf8_lossy(&origin.stdout).trim().to_owned();
        let into_git = ["-C".as_ref(), into.as_os_str(), "remote".as_ref()];
        let set = if origin.status.success() && !url.is_empty() {
            git(&[&into_git[..], &["set-url".as_ref(), "origin".as_ref(), url.as_ref()]].concat()).await?
        } else {
            git(&[&into_git[..], &["remove".as_ref(), "origin".as_ref()]].concat()).await?
        };
        if !set.status.success() {
            let _ = std::fs::remove_dir_all(&into);
            return Err(Error::Refused("git could not point the throwaway clone away from the run's folder".into()));
        }
        Ok(into)
    }

    /// The script's file, which must be inside the run's --scripts folder, checked before the step is written down.
    fn pinned(&self, request: &Value) -> Result<PathBuf> {
        let refused = || Error::Refused("script() runs only a file inside the run's --scripts folder".into());
        let root = self.journal.header.scripts.as_ref().ok_or_else(refused)?.canonicalize().map_err(|_| refused())?;
        let path = root.join(request["path"].as_str().unwrap_or_default()).canonicalize().map_err(|_| refused())?;
        if !path.starts_with(&root) || !path.is_file() {
            return Err(refused());
        }
        Ok(path)
    }

    /// Runs a file of the run's --scripts folder with its arguments, in the run's folder, with no model. Answers its
    /// exit code (null when a signal ended it) and its output, stdout then stderr, each cut at 1 MiB, with token shapes
    /// masked: the journal keeps it, and every start must answer the same.
    async fn script(&self, path: &Path, request: &Value) -> Result<Value> {
        let header = &self.journal.header;
        let args: Vec<&str> = request["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let limit = request["opts"]["timeoutMs"].as_u64().map_or(SCRIPT_TIME_LIMIT, Duration::from_millis);
        // A group of its own, so a time limit stops what it started too, and so the host's end does not stop it
        // halfway through an effect.
        let mut child = tokio::process::Command::new(path)
            .args(&args)
            .current_dir(&header.cwd)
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
            Ok((status, output)) => json!({ "exitCode": status?.code(), "output": crate::redact::text(&output, &[]) }),
            Err(_) => {
                if let Some(pid) = child.id() {
                    // SAFETY: kill has no memory preconditions; the group is the child's own.
                    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
                }
                let _ = child.wait().await;
                json!({ "exitCode": null, "output": "", "timedOut": true })
            }
        })
    }
}

/// Up to `OUTPUT_MAX` bytes of a stream, the rest read and dropped so the writer never waits on a full pipe.
async fn capped(stream: impl AsyncRead + Unpin) -> String {
    let mut kept = vec![];
    let mut stream = stream;
    let _ = (&mut stream).take(OUTPUT_MAX).read_to_end(&mut kept).await;
    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
    String::from_utf8_lossy(&kept).into_owned()
}

/// How long the end of a turn waits for what may still follow it: a background task a driver reports on a later tick,
/// or a turn the agent starts by itself.
const SETTLE: Duration = Duration::from_secs(2);

/// Follows the session's events until a turn the agent or its provider ended has settled with no question open and no
/// background task running, and answers the last `result`, or null. A turn the harness cut, by a stop, a shutdown or a
/// killed agent, is no end: the call fails unanswered and is followed again on resume. `resumable`: the session was
/// prompted in an earlier start; if it no longer runs and has not ended, it is resumed once with "carry on".
async fn follow(client: &mut Client, session: &str, mut resumable: bool) -> Result<Value> {
    let (mut value, mut questions, mut background, mut ended, mut seen) = (Value::Null, HashSet::new(), false, false, 0);
    let mut refused = String::new();
    loop {
        let settled = ended && questions.is_empty() && !background;
        let push = if settled {
            match tokio::time::timeout(SETTLE, client.push()).await {
                Ok(push) => push?,
                Err(_) => return Ok(value),
            }
        } else {
            client.push().await?
        };
        let event = match push {
            Some(Push::Event { session: of, event }) if of == session => event,
            Some(Push::Event { .. }) => continue,
            Some(Push::Lost { reason, .. }) => return Err(Error::Said(format!("the events of session {session} were lost ({reason}); resume the workflow to follow it again"))),
            Some(Push::End { .. }) | None if settled => return Ok(value),
            Some(Push::End { .. }) | None if resumable => {
                resumable = false;
                // The harness may have resumed it itself since: then it is watched again from where it was left.
                let resumed = client.call(Op::Resume { session: session.to_owned(), carry_on: Some(CARRY_ON.into()), permissions: None }).await;
                if let Err(e) = resumed {
                    refused = format!(", and it could not be resumed: {e}");
                    client.call(Op::Watch { session: session.to_owned(), after: seen }).await?;
                }
                continue;
            }
            Some(Push::End { .. }) | None => return Err(Error::Said(format!("session {session} stopped before its work ended{refused}; resume the workflow to follow it again"))),
        };
        seen = seen.max(event.seq);
        match event.body {
            Body::Result { data } => value = data,
            Body::Question { id, text } => {
                eprintln!("harness: session {session} asks: {text}\nharness: answer with `harness answer {session} {id} --text <answer> --token-stdin`");
                questions.insert(id);
            }
            // An answer comes as the next prompt, and any other close ends this start of the session.
            Body::QuestionClosed { id, .. } => {
                questions.remove(&id);
                ended = false;
            }
            Body::Permission { id, tool, .. } => eprintln!("harness: session {session} asks to use {tool}: `harness answer {session} {id} allow|deny --token-stdin`"),
            Body::Background { running } => background = running,
            // A stop or a shutdown cancels the turn or cuts it with one of these failures; the agent's own end is the
            // work's.
            Body::TurnEnded { how } => ended = how != TurnEnd::Cancelled,
            Body::Failed { kind, .. } => ended = !matches!(kind, FailKind::AgentStopped | FailKind::Stuck | FailKind::Harness),
            Body::Started { .. } | Body::Prompted { .. } | Body::TurnStarted => ended = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_and_resume_take_their_flags_once_and_anything_else_is_refused() {
        let (command, data, token) = parse(&["run", "w.js", "--args", "{\"a\":1}", "--provider", "mock", "--scripts", "s", "--data", "d", "--token-stdin"]).unwrap();
        let expected = Command::Run { script: "w.js".into(), args: json!({"a": 1}), provider: "mock".into(), permissions: Permissions::Ask, repo: None, roles: None, scripts: Some("s".into()) };
        assert_eq!((command, data, token), (expected, Some("d".into()), true));
        let (command, ..) = parse(&["resume", "wf-0123abcd", "--repeat", "k-1", "--repeat", "k-2"]).unwrap();
        assert_eq!(command, Command::Resume { run: "wf-0123abcd".into(), repeat: vec!["k-1".into(), "k-2".into()] });
        let (command, ..) = parse(&["run", "w.js"]).unwrap();
        assert!(matches!(command, Command::Run { provider, args: Value::Null, .. } if provider == "claude"));
        assert!(matches!(parse(&["run", "w.js", "--permissions", "auto"]), Some((Command::Run { permissions: Permissions::Auto, .. }, ..))));
        for wrong in [&["run"][..], &["run", "w.js", "--args", "{"], &["run", "w.js", "--provider", "a", "--provider", "b"], &["run", "w.js", "--repeat", "k"], &["resume", "r", "--args", "1"], &["walk", "w.js"], &["run", "w.js", "--data"], &["run", "w.js", "--permissions", "always"]] {
            assert_eq!(parse(wrong), None, "{wrong:?}");
        }
    }
}
