//! Pip's turns, each a locked harness session of its own: Claude Code on the harness's locked profile, with Pip's
//! tools as the session's client tools and nothing else, on a connection of the turn's own, so the session ends when
//! the turn does or when the app goes. Pip runs on Claude only: no other provider has a locked profile.
//!
//! No call is answered before the session has said which tools its agent has (`tools`, from Claude's `init`) and they
//! are exactly Pip's own on the session's endpoint: a turn whose agent has another tool, or lacks one, is stopped.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(test)]
use async_trait::async_trait;
use harness::api::Op;
use harness::client::{Client, Push};
use harness::event::{Body, ClosedBy, TurnEnd};
use harness::tools::ToolSpec;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::agent::mcp::{self, PipTools};
use crate::agent::{AgentEvent, AgentRequest, EventStream, TurnUsage};
use crate::error::{Error, Result};
use crate::runs::link::Connect;

const RUN_TIMEOUT: Duration = Duration::from_secs(600);
const STOPPED: &str = "Stopped";
const TIMED_OUT: &str = "Claude took longer than 10 minutes and was stopped";
const SESSION_CLOSED: &str = "Pip's session closed";
/// How long a turn waits for the harness to close its session before it lets the connection go, which closes it too.
const CLOSE_WAIT: Duration = Duration::from_secs(3);

/// Why a turn was stopped when its agent's tools were not exactly Pip's.
pub const NOT_PIPS_TOOLS: &str = "Pip's Claude offered tools other than Gossamr's own, so the turn was stopped and nothing it asked for was done.";
/// Why a turn was stopped when its agent asked for a permission, which the locked profile never does.
pub const ASKED_PERMISSION: &str = "Pip's Claude asked for a permission, which Pip never answers, so the turn was stopped.";
/// Why a turn was stopped when its agent called a tool before saying which tools it has.
pub const TOOLS_UNCHECKED: &str = "Pip's Claude called a tool before it said which tools it has, so the turn was stopped and nothing it asked for was done.";

/// Which login and model a turn runs on: the login folder as the person typed it (`None`: their usual setup), and the
/// model and effort Pip always passes, so the CLI's own, costlier default is never used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Launch {
    pub login: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// The harness Pip's turns run on, and the provider they open: `claude`, or a debug build's mock.
struct OnHarness {
    connect: Arc<dyn Connect>,
    provider: String,
}

#[derive(Default)]
pub struct ClaudeCodeProvider {
    harness: Option<OnHarness>,
    running: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    #[cfg(test)]
    stand_in: Option<Arc<dyn StandIn>>,
    /// Every `tools` a session said, for a test to read.
    #[cfg(test)]
    pub(crate) offered: Arc<Mutex<Vec<Vec<String>>>>,
    /// How long a turn may take, in place of `RUN_TIMEOUT`.
    #[cfg(test)]
    pub(crate) limit: Option<Duration>,
}

/// A scripted agent that tests put where the harness session would be.
#[cfg(test)]
#[async_trait]
pub(crate) trait StandIn: Send + Sync {
    async fn run(&self, req: AgentRequest) -> Result<EventStream>;

    fn cancel(&self, run_id: &str);
}

/// Pip's tools as the session declares them to the harness.
fn declared(tools: &PipTools) -> Vec<ToolSpec> {
    let spec = |tool: Value| ToolSpec {
        name: tool["name"].as_str().unwrap_or_default().to_owned(),
        description: tool["description"].as_str().unwrap_or_default().to_owned(),
        input_schema: tool["inputSchema"].clone(),
    };
    tools.list().into_iter().map(spec).collect()
}

/// Whether a turn's tool calls may be answered: once the session has said its agent's tools, and only while every
/// `tools` it says names exactly Pip's own on the session's endpoint, by their full names.
struct Gate {
    expected: HashSet<String>,
    checked: bool,
}

impl Gate {
    fn new(endpoint: &str, declared: &[ToolSpec]) -> Gate {
        Gate { expected: declared.iter().map(|tool| format!("mcp__{endpoint}__{}", tool.name)).collect(), checked: false }
    }

    /// Takes what the agent says it has; an error is why the turn must stop.
    fn told(&mut self, names: &[String]) -> std::result::Result<(), &'static str> {
        let said: HashSet<&str> = names.iter().map(String::as_str).collect();
        let exact = said.len() == names.len() && said.len() == self.expected.len() && self.expected.iter().all(|name| said.contains(name.as_str()));
        self.checked = exact;
        if exact { Ok(()) } else { Err(NOT_PIPS_TOOLS) }
    }

    fn may_answer(&self) -> std::result::Result<(), &'static str> {
        if self.checked { Ok(()) } else { Err(TOOLS_UNCHECKED) }
    }
}

fn turn_usage(input_tokens: u64, output_tokens: u64, cache_read_tokens: u64, cache_creation_tokens: u64, cost_usd: Option<f64>) -> TurnUsage {
    TurnUsage { input_tokens, output_tokens, cache_creation_tokens, cache_read_tokens, cost_usd }
}

/// A short, human description of a tool call, e.g. `Looked up CA-412`.
fn tool_label(name: &str, input: &Value) -> String {
    mcp::tool_label(name, input).unwrap_or_else(|| format!("Used {name}"))
}

/// How a turn ended: whether it did, and why not.
fn ended(ok: bool, message: impl Into<String>) -> (bool, Option<String>) {
    (ok, (!ok).then(|| message.into()))
}

/// Why a push that came while Pip waited on `tool` ends the turn: its session closed, failed or was lost, or the
/// harness went. None for anything else, which the turn takes up once the call has answered.
fn closed_while(push: &harness::error::Result<Option<Push>>, session: &str, tool: &str) -> Option<String> {
    let why = match push {
        Ok(Some(Push::Event { session: of, event })) if of == session => match &event.body {
            Body::Failed { reason, .. } => reason.clone(),
            Body::Closed { by } => closed_by(*by).to_owned(),
            _ => return None,
        },
        Ok(Some(Push::Lost { session: of, reason })) if of == session => reason.clone(),
        Ok(Some(Push::End { session: of })) if of == session => WATCH_ENDED.to_owned(),
        Ok(Some(_)) => return None,
        Ok(None) | Err(_) => "Gossamr lost the harness".to_owned(),
    };
    Some(format!("{SESSION_CLOSED} while it waited on {tool}: {why}"))
}

const WATCH_ENDED: &str = "the harness stopped sending its events";

/// How a turn ends on a push that is not one of its session's events: the harness lost or stopped sending them, or
/// the connection went. None for a push the turn reads past.
fn link_end(push: &harness::error::Result<Option<Push>>, session: &str) -> Option<String> {
    match push {
        Ok(Some(Push::Lost { session: of, reason })) if of == session => Some(format!("Pip's turn was stopped: {reason}")),
        // The harness ends its watch after the session's `closed`, which ends the turn first; one with none is ended here.
        Ok(Some(Push::End { session: of })) if of == session => Some(format!("{SESSION_CLOSED} in the middle of the turn: {WATCH_ENDED}")),
        Ok(Some(_)) => None,
        Ok(None) | Err(_) => Some("Gossamr lost the harness in the middle of Pip's turn".to_owned()),
    }
}

/// Why a session's start ended, in words.
fn closed_by(by: ClosedBy) -> &'static str {
    match by {
        ClosedBy::Shutdown => "the harness shut down",
        ClosedBy::Stop => "it was stopped",
        ClosedBy::HandOver => "it was handed over to Terminal",
        ClosedBy::Agent => "Claude exited",
        ClosedBy::ClientLeft => "Gossamr's connection to the harness closed",
        ClosedBy::Signal => "Claude was stopped from outside",
        ClosedBy::Harness => "the harness could not go on with it",
        ClosedBy::HarnessWent => "the harness that ran it went away",
        ClosedBy::Unknown => "the harness did not say why",
    }
}

/// What a turn asks the harness for: a locked session on `provider` whose only tools are `declared`, Pip's own,
/// served by the harness on the session's own endpoint. It names no server of the app's: the agents' route of the
/// app's MCP server is out of Pip's reach. On your server (`away`) it names no folder of this Mac: the harness there
/// has its own.
fn open_op(provider: &str, req: &AgentRequest, declared: Vec<ToolSpec>, away: bool) -> Op {
    let mock = provider == crate::runs::on_harness::MOCK;
    let chosen = |value: &Option<String>| value.clone().filter(|_| !mock);
    Op::OpenLocked {
        provider: provider.to_owned(),
        cwd: (!away).then(|| req.sandbox.path().to_path_buf()),
        model: chosen(&req.launch.model),
        login: chosen(&req.launch.login),
        effort: chosen(&req.launch.effort),
        tools: declared,
        system: Some(req.system.clone()),
        images: req.images.iter().map(|i| harness::driver::Image { media_type: i.media_type.clone(), data: i.data.clone() }).collect(),
        continues: req.session.clone(),
    }
}

impl ClaudeCodeProvider {
    /// Pip on the harness `connect` reaches, opening sessions on `provider`.
    pub fn new(connect: Arc<dyn Connect>, provider: &str) -> Self {
        Self { harness: Some(OnHarness { connect, provider: provider.to_owned() }), ..Self::default() }
    }

    #[cfg(test)]
    pub(crate) fn standing_in(stand_in: Arc<dyn StandIn>) -> Self {
        Self { stand_in: Some(stand_in), ..Self::default() }
    }

    /// `claude` as the environment `shell` finds it, so a turn is refused before it starts when it isn't installed. A
    /// stand-in, and the mock, need none.
    pub fn find(&self, shell: &crate::runs::env::RunEnv) -> Option<PathBuf> {
        #[cfg(test)]
        if self.stand_in.is_some() {
            return Some(PathBuf::from("claude"));
        }
        if self.harness.as_ref().is_some_and(|on| on.provider == crate::runs::on_harness::MOCK) {
            return Some(PathBuf::from(crate::runs::on_harness::MOCK));
        }
        // On your server Pip runs the server's `claude`, which its harness checks.
        if self.harness.as_ref().is_some_and(|on| on.connect.server().is_some()) {
            return Some(PathBuf::from(crate::connections::Driver::Claude.binary()));
        }
        crate::runs::toolchain::find_binary(crate::connections::Driver::Claude, shell)
    }

    /// Starts a turn. The stream ends with exactly one `Done`, including after a cancel or a crash, and once it has
    /// ended the turn's session is closed.
    pub async fn run(&self, req: AgentRequest) -> Result<EventStream> {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.run(req).await;
        }
        let Some(on) = &self.harness else { return Err(Error::Claude("Gossamr has no harness to run Pip on.".into())) };
        let unreachable = |e: String| Error::Claude(format!("Pip couldn't reach the harness: {e}"));
        let mut client = on.connect.connect().await.map_err(unreachable)?;
        let declared = declared(&req.tools);
        let open = open_op(&on.provider, &req, declared.clone(), on.connect.server().is_some());
        let opened = client.call(open).await.map_err(|e| Error::Claude(format!("Pip couldn't start: {e}")))?;
        let (Some(session), Some(endpoint)) = (opened["session"].as_str().map(str::to_owned), opened["endpoint"].as_str()) else {
            return Err(Error::Claude("the harness opened Pip's session but did not name it".into()));
        };
        let gate = Gate::new(endpoint, &declared);
        // Registered before the prompt goes, since the agent may call the tools straight away.
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.running.lock().expect("lock poisoned").insert(req.run_id.clone(), cancel_tx);
        if let Err(e) = client.call(Op::Send { session: session.clone(), text: req.prompt, permissions: None }).await {
            self.running.lock().expect("lock poisoned").remove(&req.run_id);
            return Err(Error::Claude(format!("Pip couldn't start: {e}")));
        }
        let (tx, rx) = mpsc::unbounded_channel();
        #[cfg(test)]
        let limit = self.limit.unwrap_or(RUN_TIMEOUT);
        #[cfg(not(test))]
        let limit = RUN_TIMEOUT;
        let turn = Turn { client, session, gate, tools: req.tools, run_id: req.run_id, tx, limit, #[cfg(test)] offered: self.offered.clone() };
        tokio::spawn(turn.drive(cancel_rx, self.running.clone()));
        Ok(rx)
    }

    /// Stops the turn; its stream then ends with a failed `Done`. Unknown or finished turns are ignored.
    pub fn cancel(&self, run_id: &str) {
        #[cfg(test)]
        if let Some(stand_in) = &self.stand_in {
            return stand_in.cancel(run_id);
        }
        if let Some(tx) = self.running.lock().expect("lock poisoned").remove(run_id) {
            let _ = tx.send(());
        }
    }
}

/// One turn's session, read on its own connection until the turn ends.
struct Turn {
    client: Client,
    session: String,
    gate: Gate,
    tools: PipTools,
    run_id: String,
    tx: mpsc::UnboundedSender<AgentEvent>,
    limit: Duration,
    #[cfg(test)]
    offered: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Turn {
    /// Says the steps its calls left since it last did.
    fn send_notes(&self) {
        for label in self.tools.take_notes(&self.run_id) {
            let _ = self.tx.send(AgentEvent::Tool { label });
        }
    }

    async fn drive(mut self, mut cancel: oneshot::Receiver<()>, running: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>) {
        let deadline = tokio::time::sleep(self.limit);
        tokio::pin!(deadline);
        let (mut provider_session, mut usage, mut streamed) = (None, None, String::new());
        // What came while a tool call was waiting and did not end the turn, taken up before the next push.
        let mut held = std::collections::VecDeque::new();
        let (ok, message) = loop {
            let push = match held.pop_front() {
                Some(push) => Ok(Some(push)),
                None => tokio::select! {
                    push = self.client.push() => push,
                    _ = &mut cancel => break ended(false, STOPPED),
                    _ = &mut deadline => break ended(false, TIMED_OUT),
                },
            };
            let body = match push {
                Ok(Some(Push::Event { session, event })) if session == self.session => event.body,
                push => match link_end(&push, &self.session) {
                    Some(why) => break ended(false, why),
                    None => continue,
                },
            };
            match body {
                Body::Started { provider_session: id, .. } => {
                    provider_session = Some(id.clone());
                    let _ = self.tx.send(AgentEvent::Started { session_id: id });
                }
                Body::Tools { names } => {
                    #[cfg(test)]
                    self.offered.lock().expect("lock poisoned").push(names.clone());
                    if let Err(why) = self.gate.told(&names) {
                        break ended(false, why);
                    }
                }
                Body::TextDelta { text } => {
                    streamed.push_str(&text);
                    let _ = self.tx.send(AgentEvent::Text { text });
                }
                // The block, whose pieces went as they came: only what they lacked goes now.
                Body::Text { text } => {
                    let rest = text.strip_prefix(streamed.as_str()).unwrap_or_default();
                    if !rest.is_empty() {
                        let _ = self.tx.send(AgentEvent::Text { text: rest.to_owned() });
                    }
                    streamed.clear();
                }
                Body::ClientToolCall { id, name, input } => {
                    if let Err(why) = self.gate.may_answer() {
                        let refused = Op::ToolResult { session: self.session.clone(), call: id, output: Value::String(why.into()), error: true };
                        let _ = self.client.call(refused).await;
                        break ended(false, why);
                    }
                    let _ = self.tx.send(AgentEvent::Tool { label: tool_label(&name, &input) });
                    // A task of its own, so Stop and the limit end the turn while a call hangs. It is left to finish
                    // rather than dropped: a tool cut off between its writes (a run stored but never handed to the
                    // launcher) would leave them half done. What it says then goes nowhere.
                    let (tools, run_id, tool) = (self.tools.clone(), self.run_id.clone(), name.clone());
                    let mut call = tokio::spawn(async move { tools.call(&run_id, &name, &input).await });
                    // The session is read meanwhile, so one that closes under the call ends the turn at once.
                    let answered = loop {
                        tokio::select! {
                            answered = &mut call => break Ok(answered.unwrap_or_else(|_| ("The tool failed.".to_owned(), true))),
                            push = self.client.push() => match closed_while(&push, &self.session, &tool) {
                                Some(why) => break Err(why),
                                None => held.extend(push.ok().flatten()),
                            },
                            _ = &mut cancel => break Err(STOPPED.to_owned()),
                            _ = &mut deadline => break Err(TIMED_OUT.to_owned()),
                        }
                    };
                    let (text, error) = match answered {
                        Ok(answered) => answered,
                        Err(why) => break ended(false, why),
                    };
                    self.send_notes();
                    let answer = Op::ToolResult { session: self.session.clone(), call: id, output: Value::String(text), error };
                    if let Err(e) = self.client.call(answer).await {
                        break ended(false, format!("Pip's tool answer didn't reach Claude: {e}"));
                    }
                }
                // The locked profile asks nothing, and Pip never answers a permission request: one that came means the
                // profile did not hold, so the turn goes, unanswered.
                Body::Permission { .. } => break ended(false, ASKED_PERMISSION),
                Body::Usage { input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, cost_usd } => {
                    usage = Some(turn_usage(input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, cost_usd));
                }
                Body::TurnEnded { how } => break ended(how == TurnEnd::Done, "Pip stopped"),
                Body::Failed { reason, .. } => break ended(false, reason),
                Body::Closed { .. } => break ended(false, "Claude exited unexpectedly"),
                _ => {}
            }
        };
        running.lock().expect("lock poisoned").remove(&self.run_id);
        // Those of a call that a stop cut short: they go with the run below.
        self.send_notes();
        // At once, not when the app has read the end: a call still going must not start what an ended turn asked for.
        self.tools.runs().lock().expect("lock poisoned").remove(&self.run_id);
        // Closed here, and by the harness when this connection goes in any case.
        let _ = tokio::time::timeout(CLOSE_WAIT, self.client.call(Op::Close { session: self.session.clone() })).await;
        let _ = self.tx.send(AgentEvent::Done { session_id: provider_session, ok, message, usage });
    }
}

#[cfg(test)]
mod tests;
