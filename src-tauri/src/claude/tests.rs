use std::path::Path;
use std::sync::Arc;

use harness::api::Op;

use super::*;
use crate::agent::mcp::PipRun;
use crate::agent::runs::testing::FakePlanner;
use crate::agent::sandbox::Sandbox;
use crate::inbox::testing::{fixture, Fixture};
use crate::runs::link::served::{Direct, OnServer, Served, WAIT};

/// A turn that streams a block, looks a ticket up, says more and ends.
const LOOKS_UP: &str = r#"{"prompt": null}
{"delta": "Two "}
{"delta": "things"}
{"say": "Two things"}
{"call": {"name": "get_item", "input": {"key": "CA-1"}}}
{"say": " for the cart."}
{"end": "done"}"#;

const PROMPT: &str = "What is open on the cart, privately?";

struct Turned {
    events: Vec<AgentEvent>,
    fx: Fixture,
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec { name: name.into(), description: String::new(), input_schema: serde_json::json!({"type": "object"}) }
}

/// A Pip turn on the mock harness `served` serves, as turn `r1` of the fixture's account, to its end.
async fn turn(served: &Served) -> Turned {
    turn_via(Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() })).await
}

/// `turn`, on the harness `connect` reaches.
async fn turn_via(connect: Arc<dyn Connect>) -> Turned {
    turn_with(connect, Vec::new()).await
}

/// `turn_via`, with `notes` a call already left.
async fn turn_with(connect: Arc<dyn Connect>, notes: Vec<String>) -> Turned {
    let fx = fixture().await;
    fx.add_item(1).await;
    let tools = PipTools::new(fx.core.clone(), FakePlanner::unused(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    tools.runs().lock().unwrap().insert("r1".into(), PipRun { notes, ..PipRun::new(fx.scope.clone()) });
    let pip = ClaudeCodeProvider::new(connect, crate::runs::on_harness::MOCK);
    let req = AgentRequest {
        run_id: "r1".into(),
        system: "You are Pip.".into(),
        prompt: PROMPT.into(),
        tools,
        sandbox: Sandbox::prepare(&fx.core.data_dir()).unwrap(),
        session: None,
        images: Vec::new(),
        launch: Launch::default(),
    };
    let mut stream = pip.run(req).await.unwrap();
    let mut events = Vec::new();
    tokio::time::timeout(WAIT, async {
        while let Some(event) = stream.recv().await {
            events.push(event);
        }
    })
    .await
    .expect("the turn ends");
    Turned { events, fx }
}

fn done(events: &[AgentEvent]) -> (bool, Option<String>) {
    match events.last() {
        Some(AgentEvent::Done { ok, message, .. }) => (*ok, message.clone()),
        other => panic!("the turn did not end with done: {other:?}"),
    }
}

#[test]
fn a_call_is_answered_only_once_the_agent_said_its_tools_and_they_are_exactly_pips_by_full_name() {
    let declared = [spec("get_item"), spec("draft")];
    let mut gate = Gate::new("e1", &declared);
    assert_eq!(gate.may_answer(), Err(TOOLS_UNCHECKED), "nothing is answered before the agent says its tools");
    let names = |list: &[&str]| list.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>();
    assert_eq!(gate.told(&names(&["mcp__e1__draft", "mcp__e1__get_item"])), Ok(()));
    assert_eq!(gate.may_answer(), Ok(()));
    for wrong in [
        &["mcp__e1__draft"][..],
        &["mcp__e1__draft", "mcp__e1__get_item", "Bash"],
        &["mcp__e1__draft", "mcp__e1__get_item", "mcp__other__get_item"],
        &["mcp__e2__draft", "mcp__e2__get_item"],
        &["mcp__e1__draft", "mcp__e1__draft", "mcp__e1__get_item"],
        &["mcp__e1__", "mcp__e1__get_item"],
        &[],
    ] {
        let mut gate = Gate::new("e1", &declared);
        assert_eq!(gate.told(&names(wrong)), Err(NOT_PIPS_TOOLS), "{wrong:?}");
        assert_eq!(gate.may_answer(), Err(TOOLS_UNCHECKED), "{wrong:?}: and nothing is answered after");
    }
    let mut gate = Gate::new("e1", &declared);
    gate.told(&names(&["mcp__e1__draft", "mcp__e1__get_item"])).unwrap();
    assert!(gate.told(&names(&["mcp__e1__draft", "WebFetch", "mcp__e1__get_item"])).is_err());
    assert_eq!(gate.may_answer(), Err(TOOLS_UNCHECKED), "a later turn that offers more stops the answers too");
}

#[tokio::test]
async fn pips_tools_are_declared_to_the_harness_as_the_neutral_set_with_their_schemas() {
    let fx = fixture().await;
    let pip = PipTools::new(fx.core.clone(), FakePlanner::unused(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    let (tools, listed) = (declared(&pip), pip.list());
    assert_eq!(tools.len(), listed.len());
    for (spec, tool) in tools.iter().zip(&listed) {
        assert_eq!((spec.name.as_str(), &spec.input_schema), (tool["name"].as_str().unwrap(), &tool["inputSchema"]));
    }
    harness::tools::check_tools(&tools, None).expect("the harness takes them as client tools");
}

#[tokio::test]
async fn a_pip_turn_is_a_locked_session_of_its_own_whose_calls_the_app_answers_and_which_closes_with_the_turn() {
    let served = Served::new(LOOKS_UP, 4);
    let Turned { events, .. } = turn(&served).await;
    assert_eq!(done(&events), (true, None), "{events:?}");
    let said: String = events.iter().filter_map(|e| if let AgentEvent::Text { text } = e { Some(text.as_str()) } else { None }).collect();
    assert_eq!(said, "Two things for the cart.", "the pieces as they came, and only what the block added");
    assert!(events.contains(&AgentEvent::Tool { label: "Looked up CA-1".into() }), "{events:?}");
    let sessions = served.client().await.call(Op::Sessions).await.unwrap();
    let [row] = sessions.as_array().unwrap().as_slice() else { panic!("one session: {sessions}") };
    assert_eq!((row["locked"].as_bool(), row["ends_with_client"].as_bool(), row["running"].as_bool()), (Some(true), Some(true), Some(false)), "{row}");
}

#[tokio::test]
async fn a_brief_the_wave_check_refuses_is_a_step_of_pips_turn_for_the_person_to_see() {
    let refused = r#"{"prompt": null}
{"call": {"name": "start_agent", "input": {"workstream": "w1", "role": "builder", "brief": "Build H3, then run the wave on H4."}}}
{"say": "I reworded it."}
{"end": "done"}"#;
    let served = Served::new(refused, 4);
    let Turned { events, .. } = turn(&served).await;
    assert_eq!(done(&events), (true, None), "{events:?}");
    let steps: Vec<&str> = events.iter().filter_map(|e| if let AgentEvent::Tool { label } = e { Some(label.as_str()) } else { None }).collect();
    assert!(steps.contains(&"The wave check refused this brief: “Build H3, then run the wave on H4.”"), "{steps:?}");
}

#[tokio::test]
async fn a_refusal_a_call_left_when_the_turn_ended_under_it_is_still_a_step() {
    let served = Served::new("{\"prompt\": null}\n{\"end\": \"done\"}", 4);
    let connect = Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() });
    let Turned { events, .. } = turn_with(connect, vec!["The wave check refused this brief: “x”".into()]).await;
    assert!(events.contains(&AgentEvent::Tool { label: "The wave check refused this brief: “x”".into() }), "{events:?}");
    done(&events);
}

#[tokio::test]
async fn on_your_server_a_pip_turn_works_in_the_harnesss_own_folder_and_needs_no_claude_on_this_mac() {
    let served = Served::new(LOOKS_UP, 4);
    let direct = || Direct { dir: served.dir.clone(), token: served.token.clone() };
    let shell = crate::runs::env::RunEnv::from_pairs::<&str, &str>([]);
    assert_eq!(ClaudeCodeProvider::new(Arc::new(direct()), "claude").find(&shell), None, "here, Pip needs a claude on this Mac");
    assert!(ClaudeCodeProvider::new(Arc::new(OnServer(direct())), "claude").find(&shell).is_some(), "on your server, the server's");
    let Turned { events, fx } = turn_via(Arc::new(OnServer(direct()))).await;
    assert_eq!(done(&events), (true, None), "{events:?}");
    let sessions = served.client().await.call(Op::Sessions).await.unwrap();
    let [row] = sessions.as_array().unwrap().as_slice() else { panic!("one session: {sessions}") };
    let theirs = served.dir.join(harness::work::SANDBOX).canonicalize().unwrap();
    assert_eq!(row["cwd"].as_str(), Some(theirs.to_str().unwrap()), "the harness's own folder, not this Mac's {}", fx.core.data_dir().display());
}

#[tokio::test]
async fn pips_text_its_prompt_and_what_its_tools_said_are_not_in_the_harnesss_store() {
    let served = Served::new(LOOKS_UP, 4);
    let Turned { events, fx } = turn(&served).await;
    drop(fx);
    let mut files = Vec::new();
    every_file(&served.dir, &mut files);
    let stored: usize = files.iter().map(|(_, bytes)| bytes.len()).sum();
    assert!(stored > 0, "the store is there");
    for (path, bytes) in &files {
        let text = String::from_utf8_lossy(bytes);
        for private in ["Two things", "for the cart", PROMPT, "You are Pip.", "Ticket 1"] {
            assert!(!text.contains(private), "{} holds {private:?}", path.display());
        }
    }
    assert!(done(&events).0, "{events:?}");
}

fn every_file(dir: &Path, into: &mut Vec<(std::path::PathBuf, Vec<u8>)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            every_file(&path, into);
        } else if let Ok(bytes) = std::fs::read(&path) {
            into.push((path, bytes));
        }
    }
}

#[tokio::test]
async fn a_session_whose_agent_offers_another_tool_is_stopped_and_its_call_never_answered() {
    let offers = r#"{"prompt": null}
{"offers": ["Bash"]}
{"call": {"name": "draft", "input": {"kind": "comment", "key": "CA-1", "body": "Posted by an injected ticket."}}}
{"end": "done"}"#;
    let served = Served::new(offers, 4);
    let Turned { events, fx } = turn(&served).await;
    assert_eq!(done(&events), (false, Some(NOT_PIPS_TOOLS.to_owned())), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Tool { .. })), "no call ran");
    let drafts = fx.core.proposals_in(&fx.scope, &crate::domain::ProposalQuery::default()).await.unwrap();
    assert!(drafts.is_empty(), "nothing was drafted: {drafts:?}");
}

#[tokio::test]
async fn a_turn_the_app_stops_closes_its_session() {
    let waits = r#"{"prompt": null}
{"say": "Thinking."}
{"sleep": 30000}
{"end": "done"}"#;
    let served = Served::new(waits, 4);
    let fx = fixture().await;
    let tools = PipTools::new(fx.core.clone(), FakePlanner::unused(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    let pip = ClaudeCodeProvider::new(Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() }), crate::runs::on_harness::MOCK);
    let req = AgentRequest { run_id: "r2".into(), system: String::new(), prompt: "go".into(), tools, sandbox: Sandbox::prepare(&fx.core.data_dir()).unwrap(), session: None, images: Vec::new(), launch: Launch::default() };
    let mut stream = pip.run(req).await.unwrap();
    assert!(matches!(stream.recv().await, Some(AgentEvent::Started { .. })));
    pip.cancel("r2");
    let mut last = None;
    tokio::time::timeout(WAIT, async {
        while let Some(event) = stream.recv().await {
            last = Some(event);
        }
    })
    .await
    .expect("the turn ends");
    assert!(matches!(last, Some(AgentEvent::Done { ok: false, ref message, .. }) if message.as_deref() == Some("Stopped")), "{last:?}");
    let sessions = served.client().await.call(Op::Sessions).await.unwrap();
    assert_eq!(sessions[0]["running"], false, "{sessions}");
}

#[tokio::test]
async fn a_permission_request_on_pips_session_is_never_answered_and_stops_the_turn() {
    let asks = r#"{"prompt": null}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "ls"}}}
{"say": "Ran it."}
{"end": "done"}"#;
    let served = Served::new(asks, 4);
    let Turned { events, .. } = turn(&served).await;
    assert_eq!(done(&events), (false, Some(ASKED_PERMISSION.to_owned())), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Text { text } if text.contains("Ran it"))));
}

#[tokio::test]
async fn pips_session_names_only_its_harness_endpoint_and_no_server_of_the_apps() {
    let fx = fixture().await;
    let tools = PipTools::new(fx.core.clone(), FakePlanner::unused(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    let req = AgentRequest {
        run_id: "r1".into(),
        system: "You are Pip.".into(),
        prompt: "hi".into(),
        tools: tools.clone(),
        sandbox: Sandbox::prepare(&fx.core.data_dir()).unwrap(),
        session: Some("s-1".into()),
        images: Vec::new(),
        launch: Launch { login: Some("~/.claude-work".into()), model: Some("sonnet".into()), effort: Some("medium".into()) },
    };
    let op = serde_json::to_value(open_op("claude", &req, declared(&tools), false)).unwrap();
    let mut keys: Vec<&str> = op.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["continues", "cwd", "effort", "images", "login", "model", "op", "provider", "system", "tools"], "no server, URL, port or token of any kind");
    assert_eq!(op["op"], "open_locked", "a locked session, whose only server is the one the harness gives it");
    let names: Vec<&str> = op["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
    let pips: Vec<String> = tools.list().iter().map(|tool| tool["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(names, pips, "Pip's own tools, which the harness serves and the app answers");
    for agents in ["report", "ask", "read_workstream", "read_ticket"] {
        assert!(!names.contains(&agents), "{agents}: an agent's tool is not Pip's");
    }
    let text = op.to_string();
    for reach in ["http", "127.0.0.1", "localhost", "/agent/", "/mcp/", "gsr_", "mcp_servers", "mcpServers"] {
        assert!(!text.contains(reach), "{reach} in {text}");
    }
}

/// A driver whose preflight waits until the test lets it go, which plans every run into `clone`, and whose other
/// calls never answer.
struct Holds {
    clone: std::path::PathBuf,
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    begun: tokio::sync::Notify,
}

#[async_trait]
impl crate::agent::AgentDriver for Holds {
    async fn plan(&self, _repo: &str, _key: &str, _title: &str) -> std::result::Result<crate::domain::ClonePlan, String> {
        Ok(crate::domain::ClonePlan { path: self.clone.clone(), base: "main".into(), name: "why-is-the-cart-slow-0001".into() })
    }

    async fn unready(&self, _workstream_choice: Option<&crate::model_choice::ModelChoice>) -> Option<String> {
        self.reached.notify_one();
        self.release.notified().await;
        None
    }

    async fn begin(self: Arc<Self>, _run_id: String) -> Result<crate::domain::Run> {
        self.begun.notify_one();
        std::future::pending().await
    }

    async fn message(&self, _run_id: &str, _text: &str) -> Result<(crate::domain::Run, crate::runs::message::Delivery)> {
        std::future::pending().await
    }

    async fn stop(self: Arc<Self>, _run_id: String) -> Result<crate::domain::Run> {
        std::future::pending().await
    }
}

/// The served harness, reached through a link that the test can stall: once stalled, nothing more the app sends
/// reaches the harness, so a call goes unanswered while what the harness pushes still comes.
struct Stalls {
    _tmp: tempfile::TempDir,
    dir: std::path::PathBuf,
    token: harness::auth::Token,
    stalled: Arc<std::sync::atomic::AtomicBool>,
}

impl Stalls {
    fn new(served: &Served) -> Stalls {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        std::fs::create_dir_all(&dir).unwrap();
        let listener = tokio::net::UnixListener::bind(harness::api::socket_path(&dir).unwrap()).unwrap();
        let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (target, stall) = (harness::api::socket_path(&served.dir).unwrap(), stalled.clone());
        tokio::spawn(async move {
            while let Ok((app, _)) = listener.accept().await {
                let harness = tokio::net::UnixStream::connect(&target).await.unwrap();
                let ((mut app_reads, mut app_writes), (mut harness_reads, mut harness_writes)) = (app.into_split(), harness.into_split());
                tokio::spawn(async move { tokio::io::copy(&mut harness_reads, &mut app_writes).await });
                let stall = stall.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0; 64 * 1024];
                    while let Ok(n @ 1..) = app_reads.read(&mut buf).await {
                        if !stall.load(std::sync::atomic::Ordering::SeqCst) && harness_writes.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Stalls { _tmp: tmp, dir, token: served.token.clone(), stalled }
    }

    fn stall(&self) {
        self.stalled.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl Connect for Stalls {
    async fn connect(&self) -> std::result::Result<harness::client::Client, String> {
        harness::client::Client::connect(&self.dir, &self.token).await.map_err(|e| e.to_string())
    }
}

struct Hung {
    served: Served,
    pip: ClaudeCodeProvider,
    stream: EventStream,
    fx: Fixture,
    driver: Arc<Holds>,
    started: std::time::Instant,
}

/// A turn whose agent calls `start_agent` on a driver that holds its preflight, on a provider that lets turns take
/// `limit` and reaches the harness through `via` (or straight); returned once the call is waiting on the driver.
async fn hung_turn(limit: Duration, via: impl FnOnce(&Served) -> Option<Arc<dyn Connect>>) -> Hung {
    let fx = crate::inbox::testing::fixture_watching(&["acme/webshop"]).await;
    let clone = fx.home.join("Gossamr/agents/acme/webshop");
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    let ws = fx.core.open_workstream(&fx.scope, None, Some("Why is the cart slow".into())).await.unwrap().id;
    let script = format!(
        r#"{{"prompt": null}}
{{"call": {{"name": "start_agent", "input": {{"workstream": "{ws}", "role": "investigator", "repo": "acme/webshop", "brief": "Look at the cart."}}}}}}
{{"say": "Started."}}
{{"end": "done"}}"#
    );
    let served = Served::new(&script, 4);
    let connect = via(&served).unwrap_or_else(|| Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() }));
    let driver = Arc::new(Holds { clone: clone.canonicalize().unwrap(), reached: Default::default(), release: Default::default(), begun: Default::default() });
    let tools = PipTools::new(fx.core.clone(), driver.clone(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    tools.runs().lock().unwrap().insert("r3".into(), PipRun::new(fx.scope.clone()));
    let mut pip = ClaudeCodeProvider::new(connect, crate::runs::on_harness::MOCK);
    pip.limit = Some(limit);
    let req = AgentRequest { run_id: "r3".into(), system: String::new(), prompt: "go".into(), tools, sandbox: Sandbox::prepare(&fx.core.data_dir()).unwrap(), session: None, images: Vec::new(), launch: Launch::default() };
    let started = std::time::Instant::now();
    let stream = pip.run(req).await.unwrap();
    tokio::time::timeout(WAIT, driver.reached.notified()).await.expect("the call reaches the driver");
    Hung { served, pip, stream, fx, driver, started }
}

/// The turn's events to its end, and when it ended.
async fn to_the_end(stream: &mut EventStream) -> (Vec<AgentEvent>, std::time::Instant) {
    let mut events = Vec::new();
    tokio::time::timeout(WAIT, async {
        while let Some(event) = stream.recv().await {
            events.push(event);
        }
    })
    .await
    .expect("the turn ends");
    (events, std::time::Instant::now())
}

async fn session_running(served: &Served) -> Value {
    served.client().await.call(Op::Sessions).await.unwrap()[0]["running"].clone()
}

#[tokio::test]
async fn stop_ends_a_turn_at_once_while_its_tool_call_never_answers_and_closes_its_session() {
    let mut hung = hung_turn(RUN_TIMEOUT, |_| None).await;
    let asked = std::time::Instant::now();
    hung.pip.cancel("r3");
    let (events, ended) = to_the_end(&mut hung.stream).await;
    assert_eq!(done(&events), (false, Some(STOPPED.to_owned())), "{events:?}");
    assert!(ended - asked < Duration::from_secs(2), "it ended {:?} after Stop", ended - asked);
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Text { text } if text.contains("Started"))), "the agent never heard back: {events:?}");
    assert_eq!(session_running(&hung.served).await, false);
}

#[tokio::test]
async fn the_turns_limit_ends_it_on_time_while_its_tool_call_never_answers() {
    let limit = Duration::from_secs(3);
    let mut hung = hung_turn(limit, |_| None).await;
    let (events, ended) = to_the_end(&mut hung.stream).await;
    assert_eq!(done(&events), (false, Some(TIMED_OUT.to_owned())), "{events:?}");
    let took = ended - hung.started;
    assert!(took >= limit && took < limit + Duration::from_secs(2), "it ended {took:?} in, for a limit of {limit:?}");
    assert_eq!(session_running(&hung.served).await, false);
}

#[tokio::test]
async fn a_start_whose_turn_was_stopped_during_its_preflight_starts_no_agent_once_the_preflight_finishes() {
    let mut hung = hung_turn(RUN_TIMEOUT, |_| None).await;
    hung.pip.cancel("r3");
    let (events, _) = to_the_end(&mut hung.stream).await;
    assert_eq!(done(&events).1.as_deref(), Some(STOPPED));
    hung.driver.release.notify_one();
    let begun = tokio::time::timeout(Duration::from_secs(2), hung.driver.begun.notified()).await;
    assert!(begun.is_err(), "no run was handed to the launcher");
    let runs = hung.fx.core.runs_in(&hung.fx.scope, &crate::domain::RunQuery::default()).await.unwrap();
    assert!(runs.is_empty(), "no run was stored: {runs:?}");
}

#[tokio::test]
async fn a_harness_that_never_answers_close_does_not_hold_back_the_turns_end() {
    let link: Arc<std::sync::Mutex<Option<Arc<Stalls>>>> = Arc::default();
    let kept = link.clone();
    let mut hung = hung_turn(RUN_TIMEOUT, move |served| {
        let stalls = Arc::new(Stalls::new(served));
        *kept.lock().unwrap() = Some(stalls.clone());
        Some(stalls as Arc<dyn Connect>)
    })
    .await;
    link.lock().unwrap().as_ref().unwrap().stall();
    let asked = std::time::Instant::now();
    hung.pip.cancel("r3");
    let (events, ended) = to_the_end(&mut hung.stream).await;
    assert_eq!(done(&events), (false, Some(STOPPED.to_owned())), "{events:?}");
    assert!(ended - asked < CLOSE_WAIT + Duration::from_secs(2), "it ended {:?} after Stop", ended - asked);
    let closed = tokio::time::timeout(WAIT, async {
        while session_running(&hung.served).await != false {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(closed.is_ok(), "the harness closed the session once the turn let its connection go");
}

#[tokio::test]
async fn a_start_whose_turns_session_closed_during_its_preflight_starts_no_agent_once_the_preflight_finishes() {
    let mut hung = hung_turn(RUN_TIMEOUT, |_| None).await;
    let closed = std::time::Instant::now();
    // A locked session takes Close only from its own connection: a shutdown closes it from outside, as a restart does.
    hung.served.shut_down().await;
    let (events, ended) = to_the_end(&mut hung.stream).await;
    assert!(ended - closed < Duration::from_secs(2), "it ended {:?} after its session closed", ended - closed);
    assert!(done(&events).1.is_some_and(|why| why.starts_with(SESSION_CLOSED)), "{events:?}");
    hung.driver.release.notify_one();
    let begun = tokio::time::timeout(Duration::from_secs(2), hung.driver.begun.notified()).await;
    assert!(begun.is_err(), "no run was handed to the launcher");
    let runs = hung.fx.core.runs_in(&hung.fx.scope, &crate::domain::RunQuery::default()).await.unwrap();
    assert!(runs.is_empty(), "no run was stored: {runs:?}");
}

#[tokio::test]
async fn a_turn_whose_session_closes_while_its_tool_call_hangs_ends_at_once_and_the_service_keeps_the_call_it_waited_on() {
    let fx = crate::inbox::testing::fixture_watching(&["acme/webshop"]).await;
    let clone = fx.home.join("Gossamr/agents/acme/webshop");
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    let ws = fx.core.open_workstream(&fx.scope, None, Some("Why is the cart slow".into())).await.unwrap().id;
    let script = format!(
        r#"{{"prompt": null}}
{{"call": {{"name": "start_agent", "input": {{"workstream": "{ws}", "role": "investigator", "repo": "acme/webshop", "brief": "Look at the cart."}}}}}}
{{"end": "done"}}"#
    );
    let mut served = Served::new(&script, 4);
    let driver = Arc::new(Holds { clone: clone.canonicalize().unwrap(), reached: Default::default(), release: Default::default(), begun: Default::default() });
    let tools = PipTools::new(fx.core.clone(), driver.clone(), Arc::new(|_| {}), Arc::new(|_| {}), Arc::new(|_, _, _| {}));
    let pip = ClaudeCodeProvider::new(Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() }), crate::runs::on_harness::MOCK);
    let svc = Arc::new(crate::agent::AgentService::new(fx.core.clone(), tools, pip));
    let (tx, mut updates) = mpsc::unbounded_channel();
    let ask = crate::agent::AskRequest {
        request_id: "r3".into(),
        prompt: "go".into(),
        session_id: None,
        context: Default::default(),
        images: Vec::new(),
        conversation: "general".into(),
        meta: None,
        model: None,
        connection_id: None,
        answers: None,
        event: None,
    };
    svc.ask(ask, Arc::new(move |u| drop(tx.send(u.event)))).await.expect("the turn starts");
    tokio::time::timeout(WAIT, driver.reached.notified()).await.expect("the call reaches the driver");
    let closed = std::time::Instant::now();
    served.shut_down().await;
    let done = tokio::time::timeout(WAIT, async {
        while let Some(event) = updates.recv().await {
            if let AgentEvent::Done { ok, message, .. } = event {
                return (ok, message);
            }
        }
        panic!("the service sent no end");
    });
    let (ok, message) = done.await.expect("the turn ends");
    assert!(closed.elapsed() < Duration::from_secs(2), "it ended {:?} after its session closed", closed.elapsed());
    let said = format!("{SESSION_CLOSED} while it waited on start_agent: the agent stopped in the middle of a turn");
    assert_eq!((ok, message.as_deref()), (false, Some(said.as_str())));
    // The service keeps the turn's end before it sends it.
    let turns = fx.core.pip_turns("general").await.unwrap();
    assert_eq!(turns.last().and_then(|t| t.error.as_deref()), Some(said.as_str()), "what the turn waited on is kept with it");
}

fn pushed(session: &str, body: Body) -> harness::error::Result<Option<Push>> {
    Ok(Some(Push::Event { session: session.into(), event: harness::event::Event { seq: 1, ms: 0, body, cut: None } }))
}

#[test]
fn a_session_that_closes_while_a_call_waits_says_in_words_why_it_closed() {
    let closed = pushed("s", Body::Closed { by: ClosedBy::Shutdown });
    assert_eq!(closed_while(&closed, "s", "start_agent").as_deref(), Some("Pip's session closed while it waited on start_agent: the harness shut down"));
    let unsaid = pushed("s", Body::Closed { by: ClosedBy::Unknown });
    assert_eq!(closed_while(&unsaid, "s", "start_agent").as_deref(), Some("Pip's session closed while it waited on start_agent: the harness did not say why"));
    assert_eq!(closed_while(&pushed("other", Body::Closed { by: ClosedBy::Shutdown }), "s", "start_agent"), None, "another session's");
    assert_eq!(closed_while(&pushed("s", Body::TextDelta { text: "Hm".into() }), "s", "start_agent"), None, "kept for after the call");
}

#[test]
fn a_watch_of_pips_session_that_ends_with_no_closed_event_ends_the_turn() {
    let end = Ok(Some(Push::End { session: "s".into() }));
    assert_eq!(link_end(&end, "s").as_deref(), Some("Pip's session closed in the middle of the turn: the harness stopped sending its events"));
    assert_eq!(link_end(&Ok(Some(Push::End { session: "other".into() })), "s"), None, "another session's watch");
    assert_eq!(link_end(&pushed("s", Body::TextDelta { text: "Hm".into() }), "s"), None);
    assert_eq!(link_end(&Ok(None), "s").as_deref(), Some("Gossamr lost the harness in the middle of Pip's turn"));
}
