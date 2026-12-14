//! The app's line to the harness for runs: one connection that watches every followed session and answers its client
//! tool calls, and a short-lived connection for each call that may take a while (an open clones, a clean-up fetches),
//! so no run's events wait behind another's call.
//!
//! The watching connection reads each session from the last event the app applied, so after a dropped connection or a
//! harness restart it gets what it missed, in pages, and nothing twice. A watch that ends with "events were lost" adds
//! one row to the run and reads on from the first event the harness still holds; the same loss twice at one place
//! stops the watch rather than ask again.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use harness::api::Op;
use harness::client::{Client, Push};
use harness::event::{Body, Decision, Event};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

use super::consumer;
use super::tracker::{Attention, RunNotifier};
use crate::domain::{Run, RunState};
use crate::inbox::Core;
use crate::model_choice::AgentPermissions;

/// How the link gets a connection the harness has proven. The token stays with whoever implements it.
#[async_trait]
pub trait Connect: Send + Sync {
    async fn connect(&self) -> Result<Client, String>;
    /// Changes when connections go to another harness, so the watching one lets go of the last.
    fn moved(&self) -> Option<watch::Receiver<u64>> {
        None
    }
    /// The host of your server, while agents run there and not on this Mac.
    fn server(&self) -> Option<String> {
        None
    }
    /// The calls agents wait on, on the harness they leave, were answered: the move can go on.
    fn left(&self) {}
    /// What starts a wave's workflow host, beside this harness.
    async fn host(&self) -> Result<Arc<dyn super::wave_host::Launch>, String> {
        Err("This harness can't run a wave's workflow.".into())
    }
}

/// Answers a run's call of a tool the app declared: the output, and whether it is an error.
#[async_trait]
pub trait ClientTools: Send + Sync {
    async fn call(&self, run: &Run, name: &str, input: &Value) -> (Value, bool);
}

/// Declares no tools: every call is an error.
pub struct NoTools;

#[async_trait]
impl ClientTools for NoTools {
    async fn call(&self, _run: &Run, name: &str, _input: &Value) -> (Value, bool) {
        (Value::String(format!("Gossamr has no tool called {name}.")), true)
    }
}

/// Why a second answer or a message waits: the harness took the person's answer, and the agent has not had it yet.
pub const ANSWER_ON_ITS_WAY: &str = "Your answer is on its way to the agent. Send more once it has arrived.";
/// A message to a run whose session the harness no longer runs, with no turn it could have lost.
pub const NOT_RUNNING: &str = "Its agent isn't running any more, so it takes no message. Ask Pip to start it again.";

/// An answer to a permission request the run's session does not hold open.
pub const NOT_OPEN: &str = "That request isn't open any more: it was answered or withdrawn, or it isn't this run's.";
/// An answer to a permission request of a session the harness no longer runs.
pub const NOT_RUNNING_TO_ANSWER: &str = "Its agent isn't running any more, so the request can't be answered.";

/// What a call of the app's tools gets when agents move to another harness while it waits.
pub const MOVED_AWAY: &str = "Gossamr moved agents to another harness, so no one here can answer this call";

const RETRY_FIRST: Duration = Duration::from_millis(100);
const RETRY_MOST: Duration = Duration::from_secs(5);
/// Why a message did not resume a session and reach it: the harness refused the resume, or took it and then not the
/// message.
#[derive(Debug, PartialEq, Eq)]
pub enum NotResumed {
    Refused(String),
    NotSent(String),
}

/// How long `caught_up` waits for an event before it asks the harness again.
const CAUGHT_UP_TICK: Duration = Duration::from_millis(500);

/// How long a follow waits for the watching connection to take its watch. The connection takes commands one at a
/// time, so one held up would otherwise hold the launch lock, and every start, answer and message with it.
pub const FOLLOW_TAKES_UP_TO: Duration = Duration::from_secs(30);

enum Command {
    /// Watch the session from after `after`; answered once the harness took the watch.
    Follow { session: String, after: u64, done: oneshot::Sender<Result<(), String>> },
    /// Posts a client tool's result on the watching connection.
    Answer { session: String, call: String, output: Value, error: bool },
    /// Finishes a wave's run whose background ended between turns, if no turn has started since.
    Settle { session: String },
    /// Closes a finished run's session at rest, if nothing reached it since rest `due` was asked for.
    Rest { session: String, due: u64 },
}

#[derive(Clone)]
pub struct Link {
    inner: Arc<Inner>,
}

struct Inner {
    core: Arc<Core>,
    connect: Arc<dyn Connect>,
    tools: Arc<dyn ClientTools>,
    notifier: Arc<dyn RunNotifier>,
    changed: Arc<dyn Fn(&str) + Send + Sync>,
    commands: mpsc::UnboundedSender<Command>,
    /// Counts the events applied, for whoever waits on a run's state.
    applied: watch::Sender<u64>,
    /// Event types this build could not read, each logged once.
    unread: std::sync::Mutex<std::collections::HashSet<String>>,
    /// Calls of the app's tools whose answer is on its way, so a reconnect does not answer them again.
    answering: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Settings' choice of who settles a Claude agent's permission prompts, sent with each call that can reach or start
    /// a session's agent, so a change reaches agents already started: the next message, answer, resume or take back.
    permissions: std::sync::Mutex<AgentPermissions>,
    /// One change of the choice is sent to the sessions at a time, each with the choice of that moment, so a quick
    /// second change is never overtaken by the first.
    choosing: tokio::sync::Mutex<()>,
    /// The runtime the link started on: a change of Settings comes from a thread that has none.
    runtime: tokio::runtime::Handle,
    /// Where a working run's streamed text goes.
    live: std::sync::OnceLock<LiveSink>,
    /// What each open session that the app may close at rest has for it, until its `closed` is applied.
    resting: std::sync::Mutex<HashMap<String, Resting>>,
    rest_asks: std::sync::atomic::AtomicU64,
    /// How long a test's finished runs rest before their close, or never: in place of `REST_AFTER` and
    /// `REST_AFTER_BACKGROUND`.
    #[cfg(test)]
    rest_after: std::sync::Mutex<Option<Option<Duration>>>,
    /// While true, a close at rest that is due waits before it takes its session's lock.
    #[cfg(test)]
    closes_held: watch::Sender<bool>,
    /// The next close at rest the harness takes reads as if its answer never came.
    #[cfg(test)]
    lose_close_reply: std::sync::Mutex<bool>,
    /// Counts the closes at rest that have compared the app's copy of their session with the harness's listing.
    #[cfg(test)]
    rest_checks: watch::Sender<u64>,
    /// While true, a close at rest that found its session idle waits, under the session's lock, before it sends Close.
    #[cfg(test)]
    close_sends_held: watch::Sender<bool>,
    /// The block each session streams: its run, the run's connection and the text so far.
    streaming: std::sync::Mutex<std::collections::HashMap<String, Stream>>,
    /// How many of the next follows fail, for a test of what a failed follow leaves.
    #[cfg(test)]
    failing_follows: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    follow_limit: std::sync::Mutex<Option<Duration>>,
    #[cfg(test)]
    holding_follows: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    unpushed_limit: std::sync::Mutex<Option<Duration>>,
}

/// A session's close at rest. A message, answer, resume, hand over or stop takes the due close off under `lock`, which
/// the close holds too: what the harness takes first wins, so a close never cuts the turn a message started, and a
/// message after the close finds the session closing and resumes it.
#[derive(Default)]
struct Resting {
    lock: Arc<tokio::sync::Mutex<()>>,
    due: Option<RestDue>,
    /// Calls that reached the session: one since the close was asked for may have started a turn the app has not read.
    reached: u64,
    /// Closes tried again after a failure, since the last that went through.
    retries: u32,
}

struct RestDue {
    /// The number of the ask, so only the latest is acted on.
    asked: u64,
    at: tokio::time::Instant,
    reached: u64,
}

/// How many times a close at rest that failed is tried again; the next connect judges the session afresh.
const REST_RETRIES: u32 = 3;

/// What became of a close at rest sent to the harness.
enum Closing {
    Sent,
    /// It never took it.
    Refused(String),
    /// It was sent, and its answer never came: the harness may have taken it.
    Unknown(String),
}

pub type LiveSink = Arc<dyn Fn(&LiveBlock) + Send + Sync>;

/// How long a finish's count of unpushed commits may hold up the events of every session.
const UNPUSHED_LIMIT: Duration = Duration::from_secs(2);

/// A working run's block as far as it has streamed, for the page.
pub struct LiveBlock<'a> {
    pub connection_id: &'a str,
    pub run_id: &'a str,
    /// Masked and cut as its row will be. Empty when the block ended.
    pub text: &'a str,
    /// When the harness sent what this adds, by its clock.
    pub sent_ms: i64,
}

struct Stream {
    run_id: String,
    connection_id: String,
    text: String,
}

impl Link {
    /// Starts the watching task, which follows every session the app's runs still follow.
    pub fn start(core: Arc<Core>, connect: Arc<dyn Connect>, tools: Arc<dyn ClientTools>, notifier: Arc<dyn RunNotifier>, changed: Arc<dyn Fn(&str) + Send + Sync>) -> Link {
        let (commands, received) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner { core, connect, tools, notifier, changed, commands, applied: watch::channel(0).0, unread: Default::default(), answering: Default::default(), permissions: std::sync::Mutex::new(AgentPermissions::Ask), choosing: tokio::sync::Mutex::new(()), runtime: tokio::runtime::Handle::current(), live: Default::default(), resting: Default::default(), rest_asks: Default::default(), streaming: Default::default(), #[cfg(test)] failing_follows: Default::default(), #[cfg(test)] rest_after: Default::default(), #[cfg(test)] closes_held: watch::channel(false).0, #[cfg(test)] lose_close_reply: Default::default(), #[cfg(test)] rest_checks: watch::channel(0).0, #[cfg(test)] close_sends_held: watch::channel(false).0, #[cfg(test)] follow_limit: Default::default(), #[cfg(test)] holding_follows: Default::default(), #[cfg(test)] unpushed_limit: Default::default() });
        tokio::spawn(watching(Arc::downgrade(&inner), received));
        Link { inner }
    }

    /// From now on a finished run rests for `after` before its close, or with None is never closed at rest.
    #[cfg(test)]
    pub fn rest_after(&self, after: Option<Duration>) {
        *self.inner.rest_after.lock().unwrap() = Some(after);
    }

    /// Gives a finish's count of unpushed commits `limit`, so a test of what it says doesn't fail on the machine's load.
    #[cfg(test)]
    pub fn count_unpushed_within(&self, limit: Duration) {
        *self.inner.unpushed_limit.lock().unwrap() = Some(limit);
    }

    /// Holds every close at rest that comes due, before it takes its session's lock, until called with false.
    #[cfg(test)]
    pub fn hold_closes(&self, held: bool) {
        self.inner.closes_held.send_replace(held);
    }

    /// The next close at rest the harness takes reads as one whose answer was lost.
    #[cfg(test)]
    pub fn lose_next_close_reply(&self) {
        *self.inner.lose_close_reply.lock().unwrap() = true;
    }

    /// Holds every close at rest that found its session idle, under the session's lock, before it sends Close.
    #[cfg(test)]
    pub fn hold_close_sends(&self, held: bool) {
        self.inner.close_sends_held.send_replace(held);
    }

    /// Counts the closes at rest that have compared the app's copy of their session with the harness's listing.
    #[cfg(test)]
    pub fn rest_checks(&self) -> watch::Receiver<u64> {
        self.inner.rest_checks.subscribe()
    }

    /// Asks for a close at rest of `session` if its run rests as the app reads it now: for a change the app made
    /// itself, which no event of the session follows to ask for it.
    pub async fn rest_again(&self, session: &str) {
        self.inner.rest_again(session, consumer::REST_AFTER).await;
    }

    /// Sends each run's streamed text to `sink` from now on.
    pub fn on_live_text(&self, sink: LiveSink) {
        let _ = self.inner.live.set(sink);
    }

    /// Makes a call on a connection of its own and waits for its answer. A call that can start a session again has the
    /// harness watch it on that connection, which goes with this call, so the watching connection follows the session
    /// from what was applied: none of the new start's events is missed, and none applied twice.
    pub async fn call(&self, op: Op) -> Result<Value, String> {
        let resumes = match &op {
            Op::AnswerQuestion { session, .. } | Op::Resume { session, .. } | Op::TakeBack { session, .. } | Op::Send { session, .. } => Some(session.clone()),
            _ => None,
        };
        let answered = self.ask(op).await?;
        if let Some(session) = resumes {
            self.follow_taken(&session).await?;
        }
        Ok(answered)
    }

    /// The follow `call` makes once the harness took a call that can start `session` again.
    pub(crate) async fn follow_taken(&self, session: &str) -> Result<(), String> {
        let applied = self.inner.core.session_run(session).await.map_err(|e| e.to_string())?;
        if let Some((_, follow)) = applied.filter(|(_, follow)| !follow.ended) {
            // The harness took the call. A watch that is slow still comes once the watching connection gets to it, so
            // the call is not reported as failed for it.
            match self.follow_within(session, follow.seq).await {
                Some(followed) => followed?,
                None => eprintln!("{}; session {session} is watched once the watching connection gets to it", self.slow_watch()),
            }
        }
        Ok(())
    }

    /// The harness's answer to `op`, and nothing more: `call` without its follow.
    pub(crate) async fn ask(&self, mut op: Op) -> Result<Value, String> {
        let now = self.permissions();
        let asked = match &mut op {
            Op::Send { session, permissions, .. } | Op::AnswerQuestion { session, permissions, .. } | Op::Resume { session, permissions, .. } | Op::TakeBack { session, permissions } => {
                Some((session.clone(), *permissions.get_or_insert(now)))
            }
            Op::SetPermissions { session, permissions } => Some((session.clone(), *permissions)),
            _ => None,
        };
        let reaches = match &op {
            Op::Send { session, .. }
            | Op::AnswerQuestion { session, .. }
            | Op::Resume { session, .. }
            | Op::TakeBack { session, .. }
            | Op::Answer { session, .. }
            | Op::HandOver { session }
            | Op::Close { session } => Some(session.clone()),
            _ => None,
        };
        // A session the app read closed gets no entry, but still waits for a close at rest under way, whose entry stays
        // until it is done: its Close must reach the harness before a resume does, or it would stop the new start.
        let closed = match &reaches {
            Some(session) => matches!(self.inner.core.session_run(session).await, Ok(Some((_, follow))) if follow.closed),
            None => false,
        };
        let resting = match &reaches {
            Some(session) => {
                let lock = match closed {
                    true => self.inner.resting_if(session, |rest| rest.lock.clone()),
                    false => Some(self.inner.resting(session, |rest| rest.lock.clone())),
                };
                match lock {
                    Some(lock) => {
                        let guard = lock.lock_owned().await;
                        self.inner.resting_if(session, |rest| rest.due = None);
                        Some(guard)
                    }
                    None => None,
                }
            }
            None => None,
        };
        let answered = self.ask_once(op).await;
        if let Some(session) = &reaches {
            // A close the call took off, or one a turn's end asked for before the call's answer came (which this count
            // makes stale), is due again if the run rests as the app reads it: under the lock, so a call that follows
            // takes it off again, and the close finds any turn the call started by the harness's events.
            if answered.is_ok() {
                self.inner.resting_if(session, |rest| rest.reached += 1);
            }
            self.inner.rest_again(session, consumer::REST_AFTER).await;
        }
        drop(resting);
        if let (Some(session), true) = (&reaches, closed) {
            self.inner.forget_resting(session).await;
        }
        let Some((session, mut sent)) = asked else { return answered };
        let mut kept = answered.is_ok();
        // Settings may have changed while the call was on its way, and the harness applies its value after the
        // change's own: send the choice of now, until what was sent last is still the choice.
        loop {
            let now = self.permissions();
            if now == sent {
                break;
            }
            sent = now;
            kept = self.ask_once(Op::SetPermissions { session: session.clone(), permissions: now }).await.is_ok();
        }
        // A refused op may or may not have kept the choice: the harness's row says which. A choice made since this
        // call was sent is noted by its own call, so this one never writes an older value over it.
        let noted = match kept {
            true => Some(sent).filter(|sent| *sent == self.permissions()),
            false => self.kept_permissions(&session).await,
        };
        if let Some(permissions) = noted {
            self.note_permissions(&session, permissions).await;
        }
        answered
    }

    async fn ask_once(&self, op: Op) -> Result<Value, String> {
        let mut client = self.inner.connect.connect().await?;
        client.call(op).await.map_err(|e| e.to_string())
    }

    /// What the harness keeps for the session, if it can say.
    async fn kept_permissions(&self, session: &str) -> Option<AgentPermissions> {
        let listed = self.ask_once(Op::Sessions).await.ok()?;
        let row = listed.as_array()?.iter().find(|row| row["id"] == session)?;
        serde_json::from_value(row["permissions"].clone()).ok()
    }

    /// Settings' choice of who settles a Claude agent's permission prompts, from now on, for the calls that follow.
    pub fn set_permissions(&self, permissions: AgentPermissions) {
        *self.inner.permissions.lock().unwrap_or_else(|p| p.into_inner()) = permissions;
    }

    /// As `set_permissions`, and sent at once to every session the app follows whose agent may run, so an agent in
    /// the middle of a turn switches then, not at its next message. One the harness cannot reach takes it with its
    /// next message, answer or resume.
    pub fn choose_permissions(&self, permissions: AgentPermissions) {
        if self.permissions() == permissions {
            return;
        }
        self.set_permissions(permissions);
        let link = Link { inner: self.inner.clone() };
        self.inner.runtime.spawn(async move {
            let _one_at_a_time = link.inner.choosing.lock().await;
            let followed = match link.inner.core.followed_sessions().await {
                Ok(followed) => followed,
                Err(e) => return eprintln!("couldn't read the sessions to send agents' permissions to: {e}"),
            };
            for (session, _) in followed.into_iter().filter(|(_, follow)| !follow.closed) {
                if let Err(why) = link.ask(Op::SetPermissions { session: session.clone(), permissions: link.permissions() }).await {
                    eprintln!("couldn't send agents' permissions to session {session}; it takes them with its next message: {why}");
                }
            }
        });
    }

    /// What starts a wave's workflow host on the harness agents run on.
    pub async fn host(&self) -> Result<Arc<dyn super::wave_host::Launch>, String> {
        self.inner.connect.host().await
    }

    pub fn permissions(&self) -> AgentPermissions {
        *self.inner.permissions.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Keeps on the session's run what the harness was last asked for, for the run sheet to show.
    /// A change after the first says so on the run's timeline (`consumer::announce_permissions`): an answer, a take
    /// back or a change of Settings can move a run's agent to another mode.
    async fn note_permissions(&self, session: &str, permissions: AgentPermissions) {
        let noted = self.inner.core.apply_session(session, move |run, follow| {
            if follow.own_sandbox {
                return Vec::new();
            }
            run.agent_permissions = Some(permissions);
            let said = consumer::announce_permissions(run);
            said.map(|text| crate::domain::RunEvent { run_id: run.id.clone(), seq: 0, at: Utc::now(), kind: "update".into(), text: text.into(), detail: None }).into_iter().collect()
        });
        match noted.await {
            Ok(Some(applied)) => self.inner.after(&applied.before, &applied.run),
            Ok(None) => {}
            Err(e) => eprintln!("couldn't keep the permissions of session {session} on its run: {e}"),
        }
    }

    /// Makes the next `n` follows fail, as a watch the harness refused would.
    #[cfg(test)]
    pub fn fail_follows(&self, n: usize) {
        self.inner.failing_follows.store(n, std::sync::atomic::Ordering::SeqCst);
    }

    /// Opens a session for `run_id`, makes it the run's, and watches it, in that order: the run follows the session
    /// before any of its events is applied, and the app listens for its tool calls before it is sent a prompt.
    /// Its error is in the app's words, for the run to show.
    pub async fn open(&self, run_id: &str, op: Op) -> Result<String, String> {
        // The provider table says whose choice of permissions holds: Codex's sandbox and agy's settings decide for
        // themselves, and the choice in Settings is Claude's alone.
        let own_sandbox = matches!(&op, Op::Open { provider, .. } if harness::provider::Provider::named(provider).is_some_and(|p| !p.takes_permissions()));
        let asked = match &op {
            Op::Open { permissions, .. } if !own_sandbox => Some(*permissions),
            _ => None,
        };
        // One connection, so a session that can't be followed is closed on the harness that opened it, even when agents
        // moved meanwhile.
        let mut client = self.inner.connect.connect().await.map_err(|e| format!("it didn't open a session: {e}"))?;
        let opened = client.call(op).await.map_err(|e| format!("it didn't open a session: {e}"))?;
        let session = opened["session"].as_str().ok_or("it answered an open with no session")?.to_owned();
        let bound = self.inner.core.bind_run_session(run_id, &session).await;
        // Before the session is followed, so no event of its start finds the mark missing.
        let bound = match bound {
            Ok(()) if own_sandbox => self.inner.core.apply_session(&session, |_, follow| {
                follow.own_sandbox = true;
                Vec::new()
            }).await.map(|_| ()),
            other => other,
        };
        let bound = bound.map_err(|e| {
            eprintln!("couldn't bind session {session} to run {run_id}: {e}");
            "it opened a session but Gossamr couldn't keep it with its run".to_owned()
        });
        let followed = match bound {
            Ok(()) => self.follow(&session, 0).await.map_err(|e| format!("it opened a session but Gossamr couldn't follow it: {e}")),
            Err(e) => Err(e),
        };
        if let Err(why) = followed {
            // A session no run follows is one nothing would stop or clean up.
            let _ = client.call(Op::Close { session }).await;
            return Err(why);
        }
        if let Some(permissions) = asked {
            self.note_permissions(&session, permissions).await;
        }
        Ok(session)
    }

    /// Resumes a session that is not running with `carry_on` as its prompt, counting it, and follows it again. The harness
    /// refuses one a deny, a cancel, a stop or an open request forbids, or a shutdown gave up on, and says why.
    pub async fn carry_on(&self, session: &str, carry_on: &str) -> Result<(), String> {
        self.resume(session, Some(carry_on)).await
    }

    /// Resumes a session that is not running and sends it the person's or Pip's message as its next prompt. Not as a
    /// carry on: the harness refuses one after a stop, a deny, a cancel or a request left open, which the person's own
    /// choice to go on must not meet. A message starts the count of carry-ons again.
    pub async fn resume_with(&self, session: &str, text: &str) -> Result<(), NotResumed> {
        self.resume(session, None).await.map_err(NotResumed::Refused)?;
        // Asked apart from its follow, as the resume is: a watch that failed must not read as a message that was not
        // taken. Nothing is open to answer in a session just resumed.
        self.ask(Op::Send { permissions: None, session: session.to_owned(), text: text.to_owned() }).await.map_err(NotResumed::NotSent)?;
        let follow = self.inner.core.session_run(session).await.ok().flatten().map(|(_, follow)| follow).unwrap_or_default();
        if let Err(e) = self.follow(session, follow.seq).await {
            eprintln!("couldn't follow session {session} after a message resumed it; the next connect follows it: {e}");
        }
        Ok(())
    }

    /// Resumes a session that is not running, with `carry_on` as its prompt, counted, or with none, which starts the
    /// count again.
    async fn resume(&self, session: &str, carry_on: Option<&str>) -> Result<(), String> {
        let counted = carry_on.is_some();
        // While the harness keeps the session no resume is sent: its row says why, and what to do.
        if let Some(why) = self.kept(session).await {
            return Err(why);
        }
        // Counted, the cut taken and the session marked as starting, before the call, as a take back marks itself: the
        // call's watch may apply the new start's cut before it returns, which must read the new count, and a message or
        // a carry on that reads the follow meanwhile finds nothing to resume, and a message goes to the new start. A
        // refusal puts them back.
        let (carry_ons, cut) = match self.inner.core.session_run(session).await.map_err(|e| e.to_string())? {
            Some((_, follow)) => (follow.carry_ons, follow.cut),
            None => (0, None),
        };
        let mark = |carry_ons: u32, cut: Option<String>, resuming: bool| {
            self.inner.core.apply_session(session, move |_, follow| {
                (follow.carry_ons, follow.cut, follow.resuming) = (carry_ons, cut, resuming);
                Vec::new()
            })
        };
        mark(if counted { carry_ons + 1 } else { 0 }, None, true).await.map_err(|e| e.to_string())?;
        // Asked apart from its follow, so only a refusal puts the marks back.
        if let Err(why) = self.ask(Op::Resume { permissions: None, session: session.to_owned(), carry_on: carry_on.map(str::to_owned) }).await {
            if let Err(e) = mark(carry_ons, cut, false).await {
                eprintln!("couldn't put back the count of carry-ons of session {session}: {e}");
            }
            return Err(why);
        }
        // Taken: the session starts again whether or not this watch is set up, and the next connect follows it, so a
        // failed follow leaves it marked as starting and the message is sent all the same.
        let follow = self.inner.core.session_run(session).await.map_err(|e| e.to_string())?.map(|(_, follow)| follow).unwrap_or_default();
        if let Err(e) = self.follow(session, follow.seq).await {
            eprintln!("couldn't follow session {session} after its resume; the next connect follows it: {e}");
        }
        Ok(())
    }

    /// Waits until the harness answers, however long it takes to start. Asked less often as it goes on, as the watch
    /// connects: with no key yet, each ask reads the vault.
    pub async fn answers(&self) {
        let mut wait = RETRY_FIRST;
        while self.ask(Op::Sessions).await.is_err() {
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MOST);
        }
    }

    /// Once the harness answers, waits up to `limit` until the app has applied every event the harness holds for each
    /// session it follows, and marked lost each turn the harness no longer runs: after a harness start, once the watch
    /// has reconnected and caught up. False if that did not happen within `limit`.
    pub async fn caught_up(&self, limit: Duration) -> bool {
        // From the answer on: a harness still starting holds nothing for the app to catch up on yet.
        self.answers().await;
        let mut applied = self.applied();
        let caught_up = async {
            while !self.is_caught_up().await {
                // An event applied, or a moment for a harness still starting, before asking again.
                let _ = tokio::time::timeout(CAUGHT_UP_TICK, applied.changed()).await;
            }
        };
        tokio::time::timeout(limit, caught_up).await.is_ok()
    }

    async fn is_caught_up(&self) -> bool {
        let (Ok(listed), Ok(followed)) = (self.ask(Op::Sessions).await, self.inner.core.followed_sessions().await) else { return false };
        let rows: HashMap<&str, &Value> = listed.as_array().into_iter().flatten().filter_map(|row| Some((row["id"].as_str()?, row))).collect();
        followed.iter().all(|(session, follow)| match rows.get(session.as_str()) {
            Some(row) => row["last_seq"].as_u64().unwrap_or(0) <= follow.seq && !(follow.in_turn && !follow.closed && row["running"] != true),
            None => true,
        })
    }

    /// Takes a session handed over to Terminal back and follows it again. The harness watches the new start on the
    /// connection that asked, which is this call's own, so the watching connection reads it from what was applied.
    pub async fn take_back(&self, session: &str) -> Result<(), String> {
        // Marked before the call, whose watch may apply the new start's end before the call returns: a mark set after
        // it would undo the `failed` or `closed` that cleared it.
        let marked = self.inner.core.apply_session(session, |_, follow| {
            follow.taken_back = true;
            Vec::new()
        });
        marked.await.map_err(|e| e.to_string())?;
        if let Err(why) = self.ask(Op::TakeBack { permissions: None, session: session.to_owned() }).await {
            let _ = self.inner.core.apply_session(session, |_, follow| {
                follow.taken_back = false;
                Vec::new()
            }).await;
            return Err(why);
        }
        self.refollow(session, false).await
    }

    /// Follows again a session another client of the harness started again, as a wave's host does its calls.
    pub async fn follow_again(&self, session: &str) -> Result<(), String> {
        self.refollow(session, false).await
    }

    /// Follows again a session the harness took back while the app lost the answer: the start it missed reads as
    /// Resume here.
    pub async fn adopt(&self, session: &str) -> Result<(), String> {
        self.refollow(session, true).await
    }

    /// The harness's mark is gone, so the app reads it so before it follows, and a follow that fails leaves a session
    /// the next connect follows, not one handed over for good. Only a start the app has not read yet is marked a take
    /// back: one that came before the call returned has cleared the mark already.
    async fn refollow(&self, session: &str, missed: bool) -> Result<(), String> {
        let taken = self.inner.core.apply_session(session, move |run, follow| {
            run.handed_over = false;
            follow.closed = false;
            follow.taken_back |= missed;
            Vec::new()
        });
        let follow = taken.await.map_err(|e| e.to_string())?.map(|applied| applied.follow).unwrap_or_default();
        self.follow(session, follow.seq).await
    }

    /// Asks the harness to stop the session. The run reads stopped once the harness says it closed, never before.
    pub async fn stop(&self, session: &str) -> Result<(), String> {
        let asked = self.inner.core.apply_session(session, |_, follow| {
            follow.stop_asked = true;
            Vec::new()
        });
        asked.await.map_err(|e| e.to_string())?;
        let closed = self.call(Op::Close { session: session.to_owned() }).await.map(drop);
        if closed.as_ref().is_err_and(|why| not_running(why)) && self.lost_mid_turn(session).await {
            return self.inner.agent_lost(session).await;
        }
        if closed.is_err() {
            // Not stopped, so a later end of the agent is its own, not this stop's.
            let _ = self.inner.core.apply_session(session, |_, follow| {
                follow.stop_asked = false;
                Vec::new()
            }).await;
        }
        closed
    }

    /// The person's one way to reach the agent: the answer to its open question, else a message. Returns whether it
    /// answered a question. The run waits on its answer no more once the harness took it, though the agent may get it
    /// only when its turn ends.
    pub async fn send(&self, session: &str, text: &str) -> Result<bool, String> {
        let follow = self.inner.core.session_run(session).await.map_err(|e| e.to_string())?.map(|(_, follow)| follow).unwrap_or_default();
        if follow.answered.is_some() && follow.answered == follow.question {
            return Err(ANSWER_ON_ITS_WAY.into());
        }
        // The harness's own copy, for a question the app has not read yet.
        let question = match follow.question {
            Some(question) => Some(question),
            None => self.open_question(session).await,
        };
        let Some(question) = question else {
            return match self.call(Op::Send { permissions: None, session: session.to_owned(), text: text.to_owned() }).await {
                Ok(_) => Ok(false),
                Err(why) if not_running(&why) && self.lost_mid_turn(session).await => {
                    self.inner.agent_lost(session).await?;
                    Err(super::consumer::AGENT_LOST.into())
                }
                Err(why) if not_running(&why) => Err(NOT_RUNNING.into()),
                Err(why) => Err(why),
            };
        };
        self.call(Op::AnswerQuestion { permissions: None, session: session.to_owned(), question: question.clone(), text: text.to_owned() }).await?;
        let noted = self.inner.core.apply_session(session, |run, follow| {
            super::consumer::answered(run, follow, &question);
            Vec::new()
        });
        if let Some(applied) = noted.await.map_err(|e| e.to_string())? {
            self.inner.after(&applied.before, &applied.run);
        }
        Ok(true)
    }

    /// Answers the open permission request `request` of `session`, once, for that request alone: never "always", never
    /// for the session. The run waits on it no more once the harness took it.
    pub async fn permit(&self, session: &str, request: &str, decision: Decision) -> Result<(), String> {
        match self.call(Op::Answer { session: session.to_owned(), request: request.to_owned(), decision, message: None }).await {
            Ok(_) => {}
            Err(why) if why.starts_with("no open permission request") => return Err(NOT_OPEN.into()),
            Err(why) if not_running(&why) => return Err(NOT_RUNNING_TO_ANSWER.into()),
            Err(why) => return Err(why),
        }
        // The harness took it, so it is taken: a run that can't note it now reads it from the `answered` event.
        let noted = self.inner.core.apply_session(session, |run, follow| {
            consumer::permission_answered(run, follow, request);
            Vec::new()
        });
        match noted.await {
            Ok(Some(applied)) => self.inner.after(&applied.before, &applied.run),
            Ok(None) => {}
            Err(e) => eprintln!("the harness took an answer to a request of session {session}, but Gossamr couldn't note it: {e}"),
        }
        Ok(())
    }

    /// Whether the app follows `session` as not closed though the harness does not run it and stored nothing past what
    /// the app applied: its harness went with no shutdown.
    async fn lost_mid_turn(&self, session: &str) -> bool {
        let Ok(Some((_, follow))) = self.inner.core.session_run(session).await else { return false };
        // Only a turn the app reads as running can have been lost: a finished run stays finished.
        if follow.closed || !follow.in_turn {
            return false;
        }
        self.listed(session).await.is_some_and(|row| row["running"] != true && row["last_seq"].as_u64().unwrap_or(0) <= follow.seq)
    }

    /// The harness's row for `session` in its listing.
    pub async fn listed(&self, session: &str) -> Option<Value> {
        let listed = self.call(Op::Sessions).await.ok()?;
        listed.as_array()?.iter().find(|row| row["id"] == session).cloned()
    }

    /// Why the harness resumes `session` for no one now, from its row: `held` while it could not check for agents an
    /// earlier harness left running, or `given_up` while an agent or process this session left may still run.
    pub async fn kept(&self, session: &str) -> Option<String> {
        kept_by(&self.listed(session).await?)
    }

    async fn open_question(&self, session: &str) -> Option<String> {
        let listed = self.call(Op::Sessions).await.ok()?;
        let row = listed.as_array()?.iter().find(|row| row["id"] == session)?;
        row["open_question"].as_str().map(str::to_owned)
    }

    /// Watches a session from after `after`, once the watching connection is up.
    pub async fn follow(&self, session: &str, after: u64) -> Result<(), String> {
        self.follow_within(session, after).await.unwrap_or_else(|| Err(self.slow_watch()))
    }

    /// `follow`, or None when the watching connection didn't take the watch within `follow_limit`. Starts, answers and
    /// messages follow under the launch lock, so one watching connection that is held up must not hold up every
    /// other action, and Pip's start with them. The command stays queued, so the watch is still taken later.
    async fn follow_within(&self, session: &str, after: u64) -> Option<Result<(), String>> {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            let left = self.inner.failing_follows.load(SeqCst);
            if left > 0 {
                self.inner.failing_follows.store(left - 1, SeqCst);
                return Some(Err("the watch failed, for a test".into()));
            }
        }
        let (done, answered) = oneshot::channel();
        if self.inner.commands.send(Command::Follow { session: session.to_owned(), after, done }).is_err() {
            return Some(Err("the link to the harness has stopped".to_owned()));
        }
        let answered = tokio::time::timeout(self.follow_limit(), answered).await.ok()?;
        Some(answered.unwrap_or_else(|_| Err("the link to the harness has stopped".to_owned())))
    }

    /// What a follow that gave up says.
    fn slow_watch(&self) -> String {
        format!("Gossamr's watch of the harness was slow: it didn't take this session within {} seconds", self.follow_limit().as_secs())
    }

    /// How long a follow waits for its watch; see `FOLLOW_TAKES_UP_TO`.
    pub fn follow_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(limit) = *self.inner.follow_limit.lock().unwrap_or_else(|e| e.into_inner()) {
            return limit;
        }
        FOLLOW_TAKES_UP_TO
    }

    /// Leaves every follow from now on unanswered, as a watching connection that is held up does, and has a follow give
    /// up after `limit`.
    #[cfg(test)]
    pub fn hold_follows(&self, limit: Duration) {
        *self.inner.follow_limit.lock().unwrap() = Some(limit);
        self.inner.holding_follows.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Changes each time events are applied.
    pub fn applied(&self) -> watch::Receiver<u64> {
        self.inner.applied.subscribe()
    }
}

/// Where a watch stood when its events were lost, so the same loss at the same place is not asked for again.
type LostAt = HashMap<String, u64>;

async fn watching(inner: std::sync::Weak<Inner>, mut commands: mpsc::UnboundedReceiver<Command>) {
    let mut wait = RETRY_FIRST;
    let mut said: Option<String> = None;
    let mut lost_at = LostAt::new();
    #[cfg(test)]
    let mut held = Vec::new();
    // No strong hold on the link while waiting, so the task ends once the last `Link` is dropped.
    let connect = |inner: &std::sync::Weak<Inner>| inner.upgrade().map(|link| link.connect.clone());
    let mut moved = connect(&inner).and_then(|connector| connector.moved());
    loop {
        let Some(connector) = connect(&inner) else { return };
        // A move from now on is one this connection may not have gone to.
        if let Some(moved) = moved.as_mut() {
            moved.mark_unchanged();
        }
        let mut client = match connector.connect().await {
            Ok(client) => client,
            Err(e) => {
                // At start the manager has not made its key or started the harness yet, so only a failure that
                // outlasts the backoff is a fault worth a line, and the same one is said once.
                if wait == RETRY_MOST && said.as_deref() != Some(e.as_str()) {
                    eprintln!("couldn't reach the harness: {e}");
                    said = Some(e);
                }
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(RETRY_MOST);
                continue;
            }
        };
        let Some(link) = inner.upgrade() else { return };
        let followed = follow_all(&link, &mut client).await;
        drop(link);
        if let Err(e) = followed {
            eprintln!("couldn't watch the harness's sessions: {e}");
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MOST);
            continue;
        }
        said = None;
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    None => return,
                    #[cfg(test)]
                    Some(Command::Follow { done, .. }) if inner.upgrade().is_some_and(|link| link.holding_follows.load(std::sync::atomic::Ordering::SeqCst)) => held.push(done),
                    Some(Command::Follow { session, after, done }) => {
                        let watched = match client.call(Op::Watch { session, after }).await {
                            Ok(_) => Ok(()),
                            // Watched already, as every followed session is after a reconnect.
                            Err(e) if e.to_string().contains("already watches") => Ok(()),
                            Err(e) => Err(e.to_string()),
                        };
                        let _ = done.send(watched);
                    }
                    Some(Command::Answer { session, call, output, error }) => {
                        if let Err(e) = client.call(Op::ToolResult { session, call: call.clone(), output, error }).await {
                            eprintln!("couldn't answer a tool call: {e}");
                        }
                        // Posted or not, it is no longer on its way: a call still without a result is answered again.
                        if let Some(link) = inner.upgrade() {
                            link.answering.lock().unwrap_or_else(|e| e.into_inner()).remove(&call);
                        }
                    }
                    Some(Command::Settle { session }) => {
                        if let Some(link) = inner.upgrade() {
                            link.settle_background(&session).await;
                        }
                    }
                    Some(Command::Rest { session, due }) => {
                        // Off this task: the close waits on the session's lock, and every session's events wait on this.
                        if let Some(link) = inner.upgrade() {
                            tokio::spawn(async move { link.rest(&session, due).await });
                        }
                    }
                },
                // Watched again on the harness agents moved to: a session of the one before is not there, and waits.
                _ = changed(&mut moved) => {
                    if let Some(link) = inner.upgrade() {
                        link.leave(&mut client).await;
                    }
                    connector.left();
                    break;
                }
                // `push` keeps what it has read, so a command that wins the race loses no event.
                push = client.push() => {
                    let Some(link) = inner.upgrade() else { return };
                    match push {
                        Ok(Some(Push::Event { session, event })) => {
                            // Not stored, so not passed: the watch starts again from the last event that was.
                            if link.take(&session, event).await.is_err() {
                                tokio::time::sleep(wait).await;
                                wait = (wait * 2).min(RETRY_MOST);
                                break;
                            }
                            wait = RETRY_FIRST;
                        }
                        Ok(Some(Push::Lost { session, reason })) => {
                            if link.lost(&mut client, &session, &reason, &mut lost_at).await.is_err() {
                                tokio::time::sleep(wait).await;
                                wait = (wait * 2).min(RETRY_MOST);
                                break;
                            }
                        }
                        // A watch ends for a session the harness does not run once every stored event was sent. One
                        // the app still reads as mid-turn lost its agent with a harness that went with no shutdown,
                        // after it stored events the app had not read yet.
                        Ok(Some(Push::End { session })) => {
                            if link.ended_mid_turn(&session).await {
                                if let Err(e) = link.agent_lost(&session).await {
                                    eprintln!("couldn't end the lost turn of session {session}: {e}");
                                }
                            }
                        }
                        // The harness went away or restarted: watch again from what was applied, after a wait, so a
                        // connection that keeps failing is not tried again at once.
                        Ok(None) | Err(_) => {
                            tokio::time::sleep(wait).await;
                            wait = (wait * 2).min(RETRY_MOST);
                            break;
                        }
                    }
                }
            }
        }
    }
}

async fn changed(moved: &mut Option<watch::Receiver<u64>>) {
    if let Some(moved) = moved {
        if moved.changed().await.is_ok() {
            return;
        }
    }
    std::future::pending().await
}

/// Watches every session the app still follows, from after the last event it applied, and answers the calls of its
/// tools that a quit left with no result.
async fn follow_all(link: &Inner, client: &mut Client) -> Result<(), String> {
    let followed = link.core.followed_sessions().await.map_err(|e| e.to_string())?;
    // A harness that went with no shutdown recorded no end for a turn it was running: its listing says which. A session
    // with stored events past what was applied is watched, and its watch's end says whether they held its end. A
    // listing that fails cuts nothing, and every session is watched all the same.
    let listed = client.call(Op::Sessions).await.unwrap_or_else(|e| {
        eprintln!("couldn't list the harness's sessions: {e}");
        Value::Null
    });
    let rows: std::collections::HashMap<String, &Value> = listed.as_array().into_iter().flatten().filter_map(|row| Some((row["id"].as_str()?.to_owned(), row))).collect();
    // Any session the listing names a branch for, followed or not: one that closed, or was cut, before its open kept
    // the branch still has it filled in.
    for (session, row) in &rows {
        link.keep_branch(session, row).await;
    }
    for (session, follow) in followed {
        let lost = rows.get(&session).is_some_and(|row| row["running"] != true && row["last_seq"].as_u64().unwrap_or(0) <= follow.seq);
        if follow.in_turn && lost {
            link.agent_lost(&session).await?;
            continue;
        }
        link.recover_permissions(client, &session, &follow).await;
        // A settle the app went away during: the events after it, read now, take it up if a turn came.
        if follow.background_ended.is_some() {
            link.settle_later(&session);
        }
        if let Err(e) = client.call(Op::Watch { session: session.clone(), after: follow.seq }).await {
            eprintln!("couldn't watch session {session}: {e}");
            continue;
        }
        // A finished run left open, by a quit or by a release before closes at rest. One with events still to replay
        // is judged when they are applied; one the listing could not say of waits long enough for any to be.
        let after = match rows.get(&session) {
            Some(row) if row["last_seq"].as_u64().unwrap_or(0) > follow.seq => None,
            Some(_) => Some(consumer::REST_AFTER),
            None => Some(consumer::REST_AFTER_BACKGROUND),
        };
        link.resting_if(&session, |rest| rest.retries = 0);
        if let Some(after) = after {
            link.rest_again(&session, after).await;
        }
        if follow.calls.is_empty() {
            continue;
        }
        // A call whose result the harness took while the app was away has it among the events not applied yet, on any
        // page of them. A page that can't be read answers none of its calls.
        let Some(answered) = results_after(client, &session, follow.seq).await else { continue };
        let Ok(Some((run_id, _))) = link.core.session_run(&session).await else { continue };
        if let Ok(Some(run)) = link.core.run(&run_id).await {
            for (id, name, input) in follow.calls.into_iter().filter(|(id, ..)| !answered.contains(id.as_str())) {
                if !link.answering.lock().unwrap_or_else(|e| e.into_inner()).contains(&id) {
                    link.answer_tool(&session, run.clone(), id, name, input);
                }
            }
        }
    }
    Ok(())
}

/// The ids of the tool results the harness stored for `session` after `after`, read page by page.
async fn results_after(client: &mut Client, session: &str, after: u64) -> Option<std::collections::HashSet<String>> {
    let (mut answered, mut after) = (std::collections::HashSet::new(), after);
    loop {
        let page = client.call(Op::Events { session: session.to_owned(), after }).await.ok()?;
        let events = page["events"].as_array().cloned().unwrap_or_default();
        answered.extend(events.iter().filter(|e| e["type"] == "tool_result").filter_map(|e| e["id"].as_str().map(str::to_owned)));
        after = events.last().and_then(|e| e["seq"].as_u64()).unwrap_or(after);
        if page["more"] != true || events.is_empty() {
            return Some(answered);
        }
    }
}

/// The `permission` events the harness stored for `session` up to `upto` whose id is in `ids`, read page by page.
async fn asked_up_to(client: &mut Client, session: &str, upto: u64, ids: &[&str]) -> Option<Vec<Event>> {
    let (mut asked, mut after) = (Vec::new(), 0);
    loop {
        let page = client.call(Op::Events { session: session.to_owned(), after }).await.ok()?;
        let events = page["events"].as_array().cloned().unwrap_or_default();
        after = events.last().and_then(|e| e["seq"].as_u64()).unwrap_or(after);
        // One event of a type this build can't read is passed over, as the watch does.
        let read = events.into_iter().filter_map(|e| serde_json::from_value::<Event>(e).ok());
        let wanted = |body: &Body| match body {
            Body::Permission { id, .. } => ids.contains(&id.as_str()),
            Body::Withheld { of, kept } => of == "permission" && kept.get("id").and_then(Value::as_str).is_some_and(|id| ids.contains(&id)),
            _ => false,
        };
        asked.extend(read.filter(|e| e.seq <= upto && wanted(&e.body)));
        if page["more"] != true || after >= upto || after == 0 {
            return Some(asked);
        }
    }
}

/// What the harness says of a session it does not run: one a harness that went with no shutdown left as it was.
fn not_running(why: &str) -> bool {
    why.contains("is not running")
}

impl Inner {
    /// Whether the app reads `session` as in a turn that nothing closed, now that its watch ended.
    async fn ended_mid_turn(&self, session: &str) -> bool {
        matches!(self.core.session_run(session).await, Ok(Some((_, follow))) if follow.in_turn && !follow.closed)
    }

    /// Gives a run with no branch yet the branch and worktree the harness made for its session, as its open keeps
    /// them: an open whose listing failed, or that the app quit after, is filled in at the next connect.
    async fn keep_branch(&self, session: &str, row: &Value) {
        let (Some(branch), Some(worktree)) = (row["branch"].as_str(), row["cwd"].as_str()) else { return };
        // Read first, so a run that has its branch, or a session no run follows, costs no write.
        let Ok(Some((run_id, _))) = self.core.session_run(session).await else { return };
        if !matches!(self.core.run(&run_id).await, Ok(Some(run)) if run.branch.is_none()) {
            return;
        }
        let (branch, worktree) = (branch.to_owned(), std::path::PathBuf::from(worktree));
        let kept = self.core.apply_session(session, move |run, _| {
            if run.branch.is_none() {
                run.branch = Some(branch);
                run.expected_worktree = worktree;
            }
            Vec::new()
        });
        if let Err(e) = kept.await {
            eprintln!("couldn't keep the branch of session {session}: {e}");
        }
    }

    /// Reads again from the harness what the app holds of the open permission requests only in memory: the harness's own
    /// copy of each, which a restart lost. A run saved before runs kept their requests has them only in its follow, and
    /// gets them back too. A list it cannot read now is left for the next connect; until then, a request whose stored
    /// copy the app masked shows that copy, masked, so deny-only.
    async fn recover_permissions(&self, client: &mut Client, session: &str, follow: &crate::domain::SessionFollow) {
        let Ok(Some((run_id, _))) = self.core.session_run(session).await else { return };
        let Ok(Some(run)) = self.core.run(&run_id).await else { return };
        let missing: Vec<&str> = follow.permissions.iter().map(|(id, ..)| id.as_str()).filter(|id| !run.permissions.iter().any(|open| open.id == *id)).collect();
        let wanted: Vec<&str> = follow.permissions.iter().map(|(id, ..)| id.as_str()).filter(|id| missing.contains(id) || !self.core.holds_shown(&run_id, id)).collect();
        if wanted.is_empty() {
            return;
        }
        let Some(asked) = asked_up_to(client, session, follow.seq, &wanted).await else { return };
        for copy in asked.iter().filter_map(consumer::harness_copy) {
            self.core.keep_shown(&run_id, copy);
        }
        if missing.is_empty() {
            (self.changed)(&run.connection_id);
            return;
        }
        match self.core.apply_session(session, |run, follow| {
            consumer::recover_permissions(run, follow, &asked);
            Vec::new()
        }).await {
            Ok(Some(applied)) => self.after(&applied.before, &applied.run),
            Ok(None) => {}
            Err(e) => eprintln!("couldn't keep the permission requests of session {session}: {e}"),
        }
    }

    /// Ends, in the app only, the turn of a session the harness does not run though the app follows it as running: the
    /// harness that ran it went with no shutdown, so nothing recorded its end. Pip is not woken.
    async fn agent_lost(&self, session: &str) -> Result<(), String> {
        let now = Utc::now();
        self.stream_ended(session, now.timestamp_millis());
        let lost = self.core.apply_session(session, |run, follow| consumer::agent_lost(run, follow, now));
        if let Some(applied) = lost.await.map_err(|e| e.to_string())? {
            self.after(&applied.before, &applied.run);
        }
        Ok(())
    }

    /// Adds a streamed piece to its block and sends the page the block so far.
    async fn streamed(&self, session: &str, piece: &str, sent_ms: i64) {
        let Some(live) = self.live.get() else { return };
        let known = self.streams().get(session).map(|streamed| (streamed.run_id.clone(), streamed.connection_id.clone()));
        let (run_id, connection_id) = match known {
            Some(known) => known,
            None => {
                let Ok(Some((run_id, _))) = self.core.session_run(session).await else { return };
                let Ok(Some(run)) = self.core.run(&run_id).await else { return };
                (run_id, run.connection_id)
            }
        };
        let text = {
            let mut streams = self.streams();
            let stream = streams.entry(session.to_owned()).or_insert_with(|| Stream { run_id: run_id.clone(), connection_id: connection_id.clone(), text: String::new() });
            stream.text.push_str(piece);
            consumer::live_text(&stream.text)
        };
        live(&LiveBlock { connection_id: &connection_id, run_id: &run_id, text: &text, sent_ms });
    }

    /// The session's block ended, or its turn did: the page drops what it streamed once the block's row is read.
    fn stream_ended(&self, session: &str, sent_ms: i64) {
        let ended = self.streams().remove(session);
        if let (Some(live), Some(ended)) = (self.live.get(), ended) {
            live(&LiveBlock { connection_id: &ended.connection_id, run_id: &ended.run_id, text: "", sent_ms });
        }
    }

    fn streams(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Stream>> {
        self.streaming.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Applies a pushed event. An error means it was not stored, and nothing after it may be.
    async fn take(&self, session: &str, event: Event) -> Result<(), ()> {
        if let Body::TextDelta { text } = &event.body {
            self.streamed(session, text, event.ms).await;
            return Ok(());
        }
        // Said before the block's row is, so the page never shows the block twice.
        // A block never outlives its turn, nor its start.
        if matches!(event.body, Body::Text { .. } | Body::TurnEnded { .. } | Body::Failed { .. } | Body::Closed { .. } | Body::HandedOver | Body::Started { .. } | Body::TurnStarted) {
            self.stream_ended(session, event.ms);
        }
        if let Some(of) = consumer::unreadable(&event.body) {
            if self.unread.lock().unwrap_or_else(|e| e.into_inner()).insert(of.to_owned()) {
                eprintln!("the harness sent an event this build cannot read ({of}); its number is passed over");
            }
        }
        let call = match &event.body {
            Body::ClientToolCall { id, name, input } => Some((id.clone(), name.clone(), input.clone())),
            _ => None,
        };
        let unpushed = self.unpushed_at_end(session, &event.body).await;
        let now = Utc::now();
        let mut fresh = false;
        let applied = self
            .core
            .apply_session_reporting(session, |run, follow| {
                fresh = event.seq == 0 || event.seq > follow.seq;
                let report = fresh.then(|| consumer::report_of(&event.body)).flatten();
                let rows = consumer::fold(run, follow, &event, now);
                if let (true, Some(unpushed), RunState::Done) = (fresh, unpushed, run.state) {
                    run.loose_ends.get_or_insert_with(Default::default).unpushed = unpushed;
                }
                // The version is the app's to know, from the instance's last probe: the harness's check can't read it.
                if let (true, Some(crate::domain::RunFailure::VersionNotSupported { version: None }), Body::Failed { reason, .. }) = (fresh, &run.failure, &event.body) {
                    let version = self.core.provider_version(run.instance_id());
                    run.error = Some(super::redact::redact(&super::failure::not_supported(version.as_deref(), reason)));
                    run.failure = Some(crate::domain::RunFailure::VersionNotSupported { version });
                }
                (rows, report)
            })
            .await;
        let applied = match applied {
            Ok(Some(applied)) => applied,
            Ok(None) => return Ok(()),
            Err(e) => {
                eprintln!("couldn't apply an event of session {session}: {e}");
                return Err(());
            }
        };
        // The request as the harness sent it, for the page and the allow: `app.sqlite` has only the app-masked copy.
        if let Some(copy) = consumer::harness_copy(&event).filter(|copy| applied.run.permissions.iter().any(|open| open.id == copy.id)) {
            self.core.keep_shown(&applied.run.id, copy);
        }
        self.after(&applied.before, &applied.run);
        if fresh && applied.follow.background_ended.is_some() {
            self.settle_later(session);
        }
        if fresh && consumer::rests(&applied.run, &applied.follow) {
            let after = if matches!(event.body, Body::Background { .. }) { consumer::REST_AFTER_BACKGROUND } else { consumer::REST_AFTER };
            self.rest_later(session, after);
        }
        if fresh && applied.follow.closed {
            self.forget_resting(session).await;
        }
        let mut guarded = vec![applied.run.spec.base.as_str()];
        // A wave with a base runs in a worktree cut from that base; the default branch stays off limits too.
        let default_branch = match fresh && consumer::is_wave(&applied.run) {
            true => self.core.wave_default_branch(&applied.run.id).await.unwrap_or_else(|e| {
                eprintln!("couldn't read the default branch of wave run {}: {e}", applied.run.id);
                None
            }),
            false => None,
        };
        guarded.extend(default_branch.as_deref());
        let seen = super::guard::seen(&event.body, &guarded);
        if fresh && !seen.is_empty() {
            // Only a run with the wave's role that the waves table names is a wave; one whose lookup failed is neither.
            let wave = if consumer::is_wave(&applied.run) { self.core.wave_run(&applied.run.id).await } else { Some(false) };
            if let Some(why) = seen.into_iter().find_map(|seen| super::guard::refusal(seen, wave)) {
                self.stop_on_sight(session, why).await;
            }
        }
        // A call read again after a reconnect was answered the first time.
        if let (Some((id, name, input)), true) = (call, fresh) {
            self.answer_tool(session, applied.run, id, name, input);
        }
        Ok(())
    }

    /// Asks for `settle_background` once the moment a new turn takes to start has passed.
    fn settle_later(&self, session: &str) {
        let (commands, session) = (self.commands.clone(), session.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(consumer::BACKGROUND_SETTLE).await;
            let _ = commands.send(Command::Settle { session });
        });
    }

    async fn settle_background(&self, session: &str) {
        match self.core.apply_session(session, |run, follow| consumer::finish_settled(run, follow, Utc::now())).await {
            Ok(Some(applied)) => {
                self.after(&applied.before, &applied.run);
                if consumer::rests(&applied.run, &applied.follow) {
                    self.rest_later(session, consumer::REST_AFTER_BACKGROUND);
                }
                // Done already, so `after` sees no change: the finish's wake, held for its background, goes now.
                if applied.run.state == RunState::Done && applied.before.state == RunState::Done && applied.before.background_held.is_some() && applied.run.background_held.is_none() {
                    self.notifier.notify(&applied.run, Attention::Done);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("couldn't finish the run of session {session}: {e}"),
        }
    }

    /// Asks for `rest` once a finished run's session has sat idle for `after`. A later ask replaces this one, unless
    /// this one is due later: the wait after background work ends is not cut short by an event that follows it.
    fn rest_later(&self, session: &str, after: Duration) {
        #[cfg(test)]
        let after = match *self.rest_after.lock().unwrap() {
            Some(Some(after)) => after,
            Some(None) => return,
            None => after,
        };
        let at = tokio::time::Instant::now() + after;
        let asked = self.rest_asks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let armed = self.resting(session, |rest| {
            if rest.due.as_ref().is_some_and(|due| due.at > at) {
                return false;
            }
            rest.due = Some(RestDue { asked, at, reached: rest.reached });
            true
        });
        if !armed {
            return;
        }
        let (commands, session) = (self.commands.clone(), session.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            let _ = commands.send(Command::Rest { session, due: asked });
        });
    }

    /// What `f` makes of the close at rest of `session`, made if it has none.
    fn resting<R>(&self, session: &str, f: impl FnOnce(&mut Resting) -> R) -> R {
        f(self.resting.lock().unwrap_or_else(|p| p.into_inner()).entry(session.to_owned()).or_default())
    }

    /// Drops the entry of a session the app reads closed: nothing is due for it, and a resume makes it again. One whose
    /// lock is held stays, so a call that comes meanwhile still waits for the close that holds it; whoever holds it
    /// asks again once done.
    async fn forget_resting(&self, session: &str) {
        if !matches!(self.core.session_run(session).await, Ok(Some((_, follow))) if follow.closed) {
            return;
        }
        let mut resting = self.resting.lock().unwrap_or_else(|p| p.into_inner());
        if resting.get(session).is_some_and(|rest| rest.lock.try_lock().is_ok()) {
            resting.remove(session);
        }
    }

    /// What `f` makes of the close at rest of `session`, if it has one.
    fn resting_if<R>(&self, session: &str, f: impl FnOnce(&mut Resting) -> R) -> Option<R> {
        self.resting.lock().unwrap_or_else(|p| p.into_inner()).get_mut(session).map(f)
    }

    /// Closes the session of a run that finished and sits idle, so its agent's process ends, unless anything reached
    /// it since rest `due` was asked for, or the harness holds events of it the app has not applied: the app's copy of
    /// the session can lag, so it alone never says the agent is idle. The close is no Stop: the run reads as it did,
    /// and a message resumes it.
    async fn rest(&self, session: &str, due: u64) {
        let is_due = |rest: &Resting| rest.due.as_ref().is_some_and(|it| it.asked == due);
        #[cfg(test)]
        let _ = self.closes_held.subscribe().wait_for(|held| !*held).await;
        // Asked first too, so a session that closed meanwhile gets no entry again.
        let Some(Some(lock)) = self.resting_if(session, |rest| is_due(rest).then(|| rest.lock.clone())) else { return };
        let resting = lock.lock_owned().await;
        self.close_at_rest(session, due).await;
        drop(resting);
        // Its `closed` may have come while the close held the lock, and left the entry for it.
        self.forget_resting(session).await;
    }

    /// `rest` under the session's lock.
    async fn close_at_rest(&self, session: &str, due: u64) {
        let is_due = |rest: &Resting| rest.due.as_ref().is_some_and(|it| it.asked == due);
        let untouched = self.resting_if(session, |rest| {
            let untouched = is_due(rest) && rest.due.as_ref().is_some_and(|it| it.reached == rest.reached);
            if is_due(rest) {
                rest.due = None;
            }
            untouched
        });
        // Anything that reached it since asks for its own close once its events are applied.
        if untouched != Some(true) {
            return;
        }
        let stored = match self.connect.connect().await {
            Ok(mut client) => client.call(Op::Sessions).await.map_err(|e| e.to_string()),
            Err(why) => Err(why),
        };
        let stored = match stored {
            Ok(listed) => listed.as_array().into_iter().flatten().find(|row| row["id"] == session).map(|row| row["last_seq"].as_u64().unwrap_or(0)),
            Err(e) => {
                eprintln!("couldn't list the harness's sessions before a close at rest, so it is tried again later: {e}");
                return self.retry_rest(session).await;
            }
        };
        // Not listed: the harness has nothing to close.
        let Some(stored) = stored else { return };
        let mut rests = false;
        let marked = self.core.apply_session(session, |run, follow| {
            rests = consumer::rests(run, follow) && follow.seq >= stored;
            follow.rested |= rests;
            Vec::new()
        });
        if let Err(e) = marked.await {
            eprintln!("couldn't mark session {session} to close at rest, so it is tried again later: {e}");
            return self.retry_rest(session).await;
        }
        #[cfg(test)]
        self.rest_checks.send_modify(|checks| *checks += 1);
        // Events still to apply ask for its close again, if it still rests once they are.
        if !rests {
            return;
        }
        #[cfg(test)]
        let _ = self.close_sends_held.subscribe().wait_for(|held| !*held).await;
        match self.send_close(session).await {
            Closing::Sent => self.resting_if(session, |rest| rest.retries = 0).unwrap_or(()),
            // One the harness no longer runs is closing or closed already: its `closed` keeps the mark.
            Closing::Refused(why) if not_running(&why) => {}
            // Still open, so no close of it is on its way, and a message to it is no resume.
            Closing::Refused(why) => {
                let _ = self.core.apply_session(session, |_, follow| {
                    follow.rested &= follow.closed;
                    Vec::new()
                }).await;
                eprintln!("the harness refused to close the idle session {session} of a finished run, so it is tried again later: {why}");
                self.retry_rest(session).await;
            }
            // The harness may have taken it, so the mark stays for its `closed`, and the close is sent again: one it took
            // already is refused as not running.
            Closing::Unknown(why) => {
                eprintln!("couldn't tell whether the harness closed the idle session {session} of a finished run, so it is sent again later: {why}");
                self.retry_rest(session).await;
            }
        }
    }

    /// Sends the close of `session` on a connection of its own, and says whether the harness took it.
    async fn send_close(&self, session: &str) -> Closing {
        let mut client = match self.connect.connect().await {
            Ok(client) => client,
            Err(why) => return Closing::Refused(why),
        };
        #[cfg(test)]
        let lose_reply = std::mem::take(&mut *self.lose_close_reply.lock().unwrap());
        let closed = client.call(Op::Close { session: session.to_owned() }).await;
        #[cfg(test)]
        if lose_reply && closed.is_ok() {
            return Closing::Unknown("the connection went before its answer".into());
        }
        match closed {
            Ok(_) => Closing::Sent,
            // Only the harness's own words say it did not take it; any other failure may come after it did.
            Err(harness::error::Error::Said(why)) => Closing::Refused(why),
            Err(e) => Closing::Unknown(e.to_string()),
        }
    }

    /// Asks for `rest` again after a failure, up to `REST_RETRIES` times in a row.
    async fn retry_rest(&self, session: &str) {
        let retries = self.resting(session, |rest| {
            rest.retries += 1;
            rest.retries
        });
        if retries <= REST_RETRIES {
            self.rest_later(session, consumer::REST_AFTER_BACKGROUND);
        } else {
            eprintln!("gave up closing the idle session {session} of a finished run for now: the next connect judges it again");
        }
    }

    /// Asks for `rest` after `after` if the run of `session` still rests, as the app last read it.
    async fn rest_again(&self, session: &str, after: Duration) {
        let Ok(Some((run, follow))) = self.core.session_run(session).await else { return };
        if matches!(self.core.run(&run).await, Ok(Some(run)) if consumer::rests(&run, &follow)) {
            self.rest_later(session, after);
        }
    }

    /// Stops `session` for what it began, as a Stop does, and says why on the run. A call of a wave on the host ends
    /// the wave first: its host lets go before the call fails, so the workflow starts it again in no new session, and
    /// the wave's other calls are stopped with it.
    async fn stop_on_sight(&self, session: &str, why: &str) {
        if let Ok(Some(wave)) = self.core.wave_of_session(session).await {
            let hosted = self.core.hosting.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&wave);
            if let Err(e) = self.core.stop_hosted_wave(&wave, why).await {
                eprintln!("couldn't stop wave {wave} for what session {session} began: {e}");
            }
            // A host here stops the rest once it has let go; with none, nothing else would.
            if !hosted {
                for (other, _) in self.core.wave_call_runs(&wave).await.unwrap_or_default().into_iter().filter(|(other, _)| other != session) {
                    self.interrupt(&other).await;
                }
            }
        }
        let noted = self.core.apply_session(session, |run, follow| {
            follow.stop_asked = true;
            run.last_detail = Some(why.to_owned());
            vec![crate::domain::RunEvent { run_id: run.id.clone(), seq: 0, at: Utc::now(), kind: "error".into(), text: why.to_owned(), detail: None }]
        });
        if let Err(e) = noted.await {
            eprintln!("couldn't note the stop of session {session}: {e}");
        }
        self.interrupt(session).await;
    }

    /// Interrupts the running call of `session` at once, before the close and its grace, and closes it.
    async fn interrupt(&self, session: &str) {
        let closed = match self.connect.connect().await {
            Ok(mut client) => {
                let _ = client.call(Op::Cancel { session: session.to_owned() }).await;
                client.call(Op::Close { session: session.to_owned() }).await.map(drop).map_err(|e| e.to_string())
            }
            Err(why) => Err(why),
        };
        if let Err(e) = closed {
            eprintln!("couldn't stop session {session} for what it began: {e}");
        }
    }

    /// The commits the branch of `session`'s run has that no remote branch has, read when its turn ends as done, so
    /// the end and what it left are stored together, before Pip and the page are told. Every session's events wait on
    /// it, so it gets `UNPUSHED_LIMIT` in all and says nothing past it. Nothing is counted once the run's pull request
    /// is merged or closed: its branch may be gone from the remote, and every commit would count.
    async fn unpushed_at_end(&self, session: &str, body: &Body) -> Option<u32> {
        if !matches!(body, Body::TurnEnded { how: harness::event::TurnEnd::Done }) {
            return None;
        }
        let (run_id, _) = self.core.session_run(session).await.ok()??;
        let run = self.core.run(&run_id).await.ok()??;
        let branch = run.branch.clone()?;
        if self.core.pull_request_ended(&run) {
            return None;
        }
        let shell = self.core.shell();
        let limit = self.unpushed_limit();
        let count = async move {
            let git = super::repo::Git::new(shell.get().await.ok()?).with_read_limit(limit);
            git.unpushed(&run.expected_worktree, &branch).await
        };
        tokio::time::timeout(limit, count).await.ok().flatten().filter(|n| *n > 0)
    }

    fn unpushed_limit(&self) -> Duration {
        #[cfg(test)]
        if let Some(limit) = *self.unpushed_limit.lock().unwrap() {
            return limit;
        }
        UNPUSHED_LIMIT
    }

    /// Fails, on the harness agents leave, each call of the app's tools an agent there waits on: its answer could only
    /// reach the other harness, and the agent would wait for its call's limit.
    async fn leave(&self, client: &mut Client) {
        let Ok(followed) = self.core.followed_sessions().await else { return };
        for (session, follow) in followed {
            for (call, ..) in follow.calls {
                let failed = Op::ToolResult { session: session.clone(), call, output: Value::String(MOVED_AWAY.into()), error: true };
                if let Err(e) = client.call(failed).await {
                    eprintln!("couldn't fail a call of session {session} as agents moved: {e}");
                }
            }
        }
    }

    fn answer_tool(&self, session: &str, run: Run, call: String, name: String, input: Value) {
        self.answering.lock().unwrap_or_else(|e| e.into_inner()).insert(call.clone());
        let (tools, commands, session) = (self.tools.clone(), self.commands.clone(), session.to_owned());
        tokio::spawn(async move {
            let (output, error) = tools.call(&run, &name, &input).await;
            let _ = commands.send(Command::Answer { session, call, output, error });
        });
    }

    /// Records the loss once and reads on from the first event the harness still holds.
    async fn lost(&self, client: &mut Client, session: &str, reason: &str, lost_at: &mut LostAt) -> Result<(), ()> {
        let follow = match self.core.session_run(session).await {
            Ok(Some((_, follow))) => follow,
            Ok(None) => return Ok(()),
            Err(e) => {
                eprintln!("couldn't read how far session {session} is followed: {e}");
                return Err(());
            }
        };
        if lost_at.get(session) == Some(&follow.seq) {
            eprintln!("events of session {session} were lost again at {}; it is no longer watched", follow.seq);
            return Ok(());
        }
        // A failed read is not an empty page: what it could not read may still be there, so nothing is passed over.
        let page = match client.call(Op::Events { session: session.to_owned(), after: follow.seq }).await {
            Ok(page) => page,
            Err(e) => {
                eprintln!("couldn't read what session {session} still holds after a loss: {e}");
                return Err(());
            }
        };
        let first = page["events"].get(0).and_then(|event| event["seq"].as_u64());
        let last = match first {
            Some(first) => first.saturating_sub(1),
            None => self.last_seq(client, session).await.unwrap_or(follow.seq),
        };
        let (now, reason) = (Utc::now(), reason.to_owned());
        let applied = self
            .core
            .apply_session(session, move |run, follow| {
                consumer::lost(run, follow, &reason, last, now)
            })
            .await;
        match applied {
            Ok(Some(applied)) => {
                // Only a loss that was recorded is one not to record again at the same place.
                lost_at.insert(session.to_owned(), follow.seq);
                self.after(&applied.before, &applied.run);
                if let Err(e) = client.call(Op::Watch { session: session.to_owned(), after: applied.follow.seq }).await {
                    eprintln!("couldn't watch session {session} again: {e}");
                    return Err(());
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("couldn't record the lost events of session {session}: {e}");
                return Err(());
            }
        }
        Ok(())
    }

    async fn last_seq(&self, client: &mut Client, session: &str) -> Option<u64> {
        let listed = client.call(Op::Sessions).await.ok()?;
        listed.as_array()?.iter().find(|s| s["id"] == session).and_then(|s| s["last_seq"].as_u64())
    }

    /// Tells the notifier, and so Pip, of a run that came to need the person, finished or failed; and the page.
    fn after(&self, before: &Run, run: &Run) {
        self.core.prune_shown(run);
        // A new request while the run already waits on one is a new need too.
        let new_need = run.state == before.state && run.needs.is_some() && run.needs != before.needs;
        if run.state != before.state || new_need {
            match run.state {
                RunState::NeedsAnswer | RunState::NeedsPermission => self.notifier.notify(run, Attention::Needs),
                RunState::Done => {
                    self.notifier.notify(run, Attention::Done);
                    // A workstream's build pushed its branch and opened a draft pull request; a review of it waits until
                    // a code sync has found that, so one is asked for now rather than at the next interval.
                    if run.spec.workstream.is_some() {
                        self.core.request_code_sync();
                    }
                }
                RunState::Failed => self.notifier.notify(run, Attention::Failed),
                RunState::Stopped => self.notifier.stopped(run),
                _ => {}
            }
        }
        if run != before {
            (self.changed)(&run.connection_id);
        }
        self.applied.send_modify(|n| *n += 1);
    }
}

/// What a run's timeline says when its agent's permissions change after its start.
pub const NOW_AUTO: &str = "Permissions are now Auto, as Agent settings say";
pub const NOW_ASK: &str = "Permissions are now Ask for each step, as Agent settings say";

/// Why the harness keeps the session of listed `row` from any resume, as its row says.
fn kept_by(row: &Value) -> Option<String> {
    row["held"].as_str().or_else(|| row["given_up"].as_str()).map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod served;
#[cfg(test)]
mod tests;
