//! The app against a second harness, with its own data folder and socket, reached through a forward as `ssh -L` makes
//! one and over TLS. The forward is a relay in this process: an SSH server is not something a test can count on. Both
//! harnesses are served in this process too, so none is left behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use harness::api::{Op, SOCKET};
use harness::client::Client;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use super::server::{remove_socket, Forwarder, Forwarding, Server};
use super::*;
use crate::domain::{Run, RunState};
use crate::runs::link::served::{Served, WAIT};
use crate::runs::link::{ClientTools, Link};
use crate::runs::on_harness::ViaSidecar;
use crate::secrets::{FileVault, Vault};

/// Joins each connection to the far socket, as `ssh -L near:far` does. `away` turns new connections away at once, as a
/// network that is down does; `cut` ends those it holds, once the harness has closed its end of each.
#[derive(Default)]
struct Relay {
    away: AtomicBool,
    cut: Mutex<Vec<(tokio::sync::oneshot::Sender<()>, tokio::task::JoinHandle<()>)>>,
    started: AtomicUsize,
    stopped: AtomicUsize,
}

impl Relay {
    async fn cut(&self) {
        let held: Vec<_> = self.cut.lock().unwrap().drain(..).collect();
        for (cut, joined) in held {
            let _ = cut.send(());
            let _ = tokio::time::timeout(WAIT, joined).await;
        }
    }
}

struct Relaying(Arc<Relay>);

impl Forwarder for Relaying {
    fn start(&self, server: &Server, near: &Path) -> std::io::Result<Box<dyn Forwarding>> {
        let listener = std::os::unix::net::UnixListener::bind(near)?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        let (relay, far) = (self.0.clone(), PathBuf::from(&server.socket));
        relay.started.fetch_add(1, SeqCst);
        let task = tokio::spawn(async move {
            while let Ok((near, _)) = listener.accept().await {
                if relay.away.load(SeqCst) {
                    continue;
                }
                let (cut, cutting) = tokio::sync::oneshot::channel();
                let joined = tokio::spawn(join(near, far.clone(), cutting));
                relay.cut.lock().unwrap().push((cut, joined));
            }
        });
        Ok(Box::new(Running { task, relay: self.0.clone(), near: near.to_owned() }))
    }
}

async fn join(mut near: UnixStream, far: PathBuf, cutting: tokio::sync::oneshot::Receiver<()>) {
    let Ok(mut far) = UnixStream::connect(&far).await else { return };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut near, &mut far) => {}
        _ = cutting => {
            drop(near);
            // Read to the end, so the cut is over only once the harness has let the connection go.
            let _ = far.shutdown().await;
            let _ = tokio::time::timeout(WAIT, far.read_to_end(&mut Vec::new())).await;
        }
    }
}

struct Running {
    task: tokio::task::JoinHandle<()>,
    relay: Arc<Relay>,
    near: PathBuf,
}

impl Forwarding for Running {
    fn alive(&mut self) -> bool {
        !self.task.is_finished()
    }
    fn last_words(&self) -> String {
        "the relay stopped".into()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        for (cut, _) in self.relay.cut.lock().unwrap().drain(..) {
            let _ = cut.send(());
        }
        remove_socket(&self.near);
        self.relay.stopped.fetch_add(1, SeqCst);
    }
}

/// Answers `read_ticket`, counting the calls it answered; `T-held` it never answers, as a tool still at work.
#[derive(Default)]
struct Tickets(AtomicUsize);

#[async_trait]
impl ClientTools for Tickets {
    async fn call(&self, _run: &Run, _name: &str, input: &Value) -> (Value, bool) {
        if input["key"] == "T-held" {
            std::future::pending::<()>().await;
        }
        self.0.fetch_add(1, SeqCst);
        (json!({ "key": input["key"], "text": "Fix the login page" }), false)
    }
}

/// On the server: a first turn, a turn that calls the app's tool and carries on with what it got, and one whose call
/// the app is still answering.
const ON_THE_SERVER: &str = r#"{"prompt": null}
{"say": "On the server."}
{"end": "done"}
{"prompt": null}
{"call": {"name": "read_ticket", "input": {"key": "T-1"}}}
{"say": "Carried on without it."}
{"end": "done"}
{"prompt": null}
{"call": {"name": "read_ticket", "input": {"key": "T-held"}}}
{"say": "Went on."}
{"end": "done"}
{"prompt": null}"#;

/// On this Mac: a turn whose call the app is still answering when agents move.
const ON_THIS_MAC: &str = r#"{"prompt": null}
{"call": {"name": "read_ticket", "input": {"key": "T-held"}}}
{"say": "Went on here."}
{"end": "done"}
{"prompt": null}"#;

/// Opens a mock session in `cwd` that offers the app's `read_ticket`.
fn open_in(cwd: &Path) -> Op {
    let tools = vec![harness::tools::ToolSpec { name: "read_ticket".into(), description: String::new(), input_schema: json!({ "type": "object" }) }];
    Op::Open { provider: "mock".into(), cwd: Some(cwd.to_path_buf()), repo: None, base: None, branch: None, locked: false, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client: false, tools, result_schema: None, agent: None }
}

/// Once the app took a call of `session`'s and is still answering it.
async fn until_held(rig: &crate::runs::rig::Rig, session: &str) {
    let held = tokio::time::timeout(WAIT, async {
        while rig.fx.core.session_run(session).await.unwrap().unwrap().1.calls.is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    held.await.expect("the app took the call");
}

/// The results of `session`'s calls of the app's tools, as the harness stored them.
async fn results(client: &mut Client, session: &str) -> Vec<Value> {
    let mut events = Vec::new();
    client.events(session, 0, |event| events.push(serde_json::to_value(event).unwrap())).await.unwrap();
    let calls: Vec<Value> = events.iter().filter(|e| e["type"] == "client_tool_call").map(|e| e["id"].clone()).collect();
    events.into_iter().filter(|e| e["type"] == "tool_result" && calls.contains(&e["id"])).collect()
}

async fn last_seq(client: &mut Client, session: &str) -> Option<u64> {
    let listed = client.call(Op::Sessions).await.unwrap();
    listed.as_array().unwrap().iter().find(|row| row["id"] == session).map(|row| row["last_seq"].as_u64().unwrap())
}

/// The session's stored events, once `turns` of its turns have ended.
async fn turns_ended(client: &mut Client, session: &str, turns: usize) -> Vec<Value> {
    let ended = tokio::time::timeout(WAIT, async {
        loop {
            let mut events = Vec::new();
            client.events(session, 0, |event| events.push(serde_json::to_value(event).unwrap())).await.unwrap();
            if events.iter().filter(|e| e["type"] == "turn_ended").count() >= turns {
                return events;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    ended.await.unwrap_or_else(|_| panic!("session {session} did not end {turns} turns"))
}

async fn applied_up_to(link: &Link, rig: &crate::runs::rig::Rig, session: &str, seq: u64) {
    let mut applied = link.applied();
    let reached = tokio::time::timeout(WAIT, async {
        loop {
            let (_, follow) = rig.fx.core.session_run(session).await.unwrap().unwrap();
            if follow.seq >= seq {
                return;
            }
            let _ = tokio::time::timeout(std::time::Duration::from_millis(200), applied.changed()).await;
        }
    });
    reached.await.unwrap_or_else(|_| panic!("the app did not apply session {session}'s events up to {seq}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_moves_agents_to_a_second_harness_through_a_forward_and_back() {
    let (mut here, mut there) = (Served::new(ON_THIS_MAC, 4), Served::new(ON_THE_SERVER, 4));
    let vault_file = here._tmp.path().join("vault.json");
    let vault = || Vault::new(Box::new(FileVault::new(vault_file.clone())));
    vault().save(TOKEN_ACCOUNT, &here.token.hex()).unwrap();
    let relay = Arc::new(Relay::default());
    let sidecar = Sidecar::new(here.dir.clone(), here._tmp.path().join("no-harness"), Box::new(vault()), Limits::default()).with_forwarder(Box::new(Relaying(relay.clone())));
    let sidecar = Arc::new(Some(sidecar));
    let manager = sidecar.as_ref().as_ref().unwrap();
    assert_eq!((manager.ensure().await.state, manager.status().server), (State::Running, None), "agents run here, on the harness it adopted");

    let rig = crate::runs::rig::ready().await;
    let tickets = Arc::new(Tickets::default());
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let link = Link::start(rig.fx.core.clone(), Arc::new(ViaSidecar(sidecar.clone())), tickets.clone(), rig.notices.clone(), changed);
    link.answers().await;
    // An agent here waits on a call the app is still answering.
    let run_here = rig.set(&rig.queued(2).await, |r| r.state = RunState::Launching).await;
    let session_here = link.open(&run_here.id, open_in(here._tmp.path())).await.unwrap();
    link.call(Op::Send { permissions: None, session: session_here.clone(), text: "the brief".into() }).await.unwrap();
    until_held(&rig, &session_here).await;

    // A token the server's harness does not hold moves nothing, and fails no call here.
    let server = Server { host: "build-box".into(), socket: there.dir.join(SOCKET).display().to_string() };
    let refused = manager.choose(Some((server.clone(), Some(harness::auth::Token::random().hex())))).await.unwrap_err();
    assert!(refused.contains("doesn't know this token"), "{refused}");
    assert_eq!(manager.status().server, None);
    assert!(super::server::load(&here.dir).is_none(), "nothing kept");
    assert!(results(&mut here.client().await, &session_here).await.is_empty(), "the agent here still waits on its call");

    let moved = manager.choose(Some((server.clone(), Some(there.token.hex())))).await.unwrap();
    // Once the server took the token, the call here fails at once: no answer would reach this Mac's harness now.
    let failed = results(&mut here.client().await, &session_here).await;
    assert_eq!(failed.iter().map(|r| (r["error"].clone(), r["output"].clone())).collect::<Vec<_>>(), [(json!(true), json!(crate::runs::link::MOVED_AWAY))]);
    assert_eq!((moved.state, moved.server.as_ref()), (State::Running, Some(&server)), "{moved:?}");
    assert_eq!(vault().load::<String>(super::server::SERVER_TOKEN_ACCOUNT).unwrap(), Some(there.token.hex()), "the server's token is kept apart");
    assert_eq!(super::server::load(&here.dir), Some(server.clone()), "the choice outlives the app");

    // A run opened now runs there, through the forward, and not here.
    let run = rig.queued(1).await;
    let run = rig.set(&run, |r| r.state = RunState::Launching).await;
    let session = link.open(&run.id, open_in(there._tmp.path())).await.unwrap();
    link.call(Op::Send { permissions: None, session: session.clone(), text: "the brief".into() }).await.unwrap();
    let mut direct = there.client().await;
    assert!(last_seq(&mut here.client().await, &session).await.is_none(), "not on the harness here");
    turns_ended(&mut direct, &session, 1).await;
    let first_turn = last_seq(&mut direct, &session).await.unwrap();
    applied_up_to(&link, &rig, &session, first_turn).await;

    // The connection drops and stays down. The agent calls the app's tool meanwhile: the call fails at once.
    relay.away.store(true, SeqCst);
    relay.cut().await;
    direct.call(Op::Send { permissions: None, session: session.clone(), text: "carry on".into() }).await.unwrap();
    let events = turns_ended(&mut direct, &session, 2).await;
    let result = events.iter().find(|e| e["type"] == "tool_result").expect("the call has a result");
    assert_eq!((result["error"].clone(), result["output"].clone()), (json!(true), json!(harness::session::CLIENT_AWAY)), "{events:?}");
    assert_eq!(tickets.0.load(SeqCst), 0, "no one answered it");

    // Back, the app reads what it missed from the last event it applied.
    relay.away.store(false, SeqCst);
    let missed = last_seq(&mut direct, &session).await.unwrap();
    assert!(missed > first_turn);
    applied_up_to(&link, &rig, &session, missed).await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(rows.iter().any(|text| text.contains("Carried on without it.")), "{rows:?}");

    // A call the app is still answering when agents move back fails at once on the server: its answer could only reach
    // the harness here.
    direct.call(Op::Send { permissions: None, session: session.clone(), text: "once more".into() }).await.unwrap();
    until_held(&rig, &session).await;

    // And back to this Mac: the forward stops, and the app's connections go to the harness here again.
    let back = manager.choose(None).await.unwrap();
    let events = turns_ended(&mut direct, &session, 3).await;
    let failed = events.iter().rfind(|e| e["type"] == "tool_result").unwrap();
    assert_eq!((failed["error"].clone(), failed["output"].clone()), (json!(true), json!(crate::runs::link::MOVED_AWAY)), "{events:?}");
    assert_eq!((back.state, back.server), (State::Running, None), "{:?}", back.message);
    assert_eq!(relay.stopped.load(SeqCst), relay.started.load(SeqCst), "every forward the app started, it stopped");
    assert!(!here.dir.join("server.sock").exists() && super::server::load(&here.dir).is_none());
    let listed = link.call(Op::Sessions).await.unwrap();
    assert!(listed.as_array().unwrap().iter().all(|row| row["id"] != session.as_str()), "the app talks to the harness here: {listed}");
    let watched = link.call(Op::Watch { session: session.clone(), after: 0 }).await;
    assert!(watched.is_err(), "the server's session is not here; it waits until agents move back");

    drop(link);
    there.shut_down().await;
    here.shut_down().await;
}

const FAKE_SSH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/test-support/fake-ssh.sh");

#[test]
fn a_server_is_refused_when_ssh_could_read_it_as_an_option_or_another_path() {
    let server = |host: &str, socket: &str| Server { host: host.into(), socket: socket.into() };
    assert_eq!(server("me@build-box", "/home/me/.local/share/gossamr-harness/harness.sock").refused(), None);
    let refused = [("-oProxyCommand=x", "/s.sock"), ("", "/s.sock"), ("two words", "/s.sock"), ("box", "relative.sock"), ("box", "/a:b.sock"), ("box", "/a\n.sock"), ("box", "/x/${HOME}/h.sock"), ("box", "/x/%d/h.sock")];
    for (host, socket) in refused {
        assert!(server(host, socket).refused().is_some(), "{host:?} {socket:?}");
    }
}

#[tokio::test]
async fn the_ssh_forward_takes_no_prompt_ends_with_the_host_and_is_stopped_by_its_own_pid() {
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("server.sock");
    let server = Server { host: "build-box".into(), socket: "/srv/h/harness.sock".into() };
    let mut forward = super::server::Ssh(FAKE_SSH.into()).start(&server, &near).unwrap();
    let pid_file = tmp.path().join("ssh-pid");
    let waited = tokio::time::timeout(WAIT, async {
        while !pid_file.exists() || std::fs::read_to_string(&pid_file).unwrap().trim().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    waited.await.unwrap();
    let args = std::fs::read_to_string(tmp.path().join("ssh-args")).unwrap();
    let expected = ["-N", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ExitOnForwardFailure=yes", "-o", "StreamLocalBindUnlink=yes", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-o", "ControlMaster=no", "-o", "ControlPath=none", "-L"];
    let mut want: Vec<String> = expected.map(str::to_owned).into();
    want.extend([format!("{}:/srv/h/harness.sock", near.display()), "--".into(), "build-box".into()]);
    assert_eq!(args.lines().collect::<Vec<_>>(), want);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(tmp.path().join("forward.pid")).unwrap().permissions().mode() & 0o777, 0o600, "only you can read it");
    let timed_out = super::server::ready(forward.as_mut(), &near, std::time::Duration::from_millis(200)).await.unwrap_err();
    assert!(timed_out.contains("wasn't ready"), "{timed_out}");
    let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    // SAFETY: signal 0 only asks whether the pid is there.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "it runs until stopped");
    drop(forward);
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "stopped and reaped");
    assert!(!tmp.path().join("forward.pid").exists());
}

#[tokio::test]
async fn a_forward_a_quit_left_running_is_stopped_by_its_recorded_pid_and_start_time() {
    let tmp = tempfile::tempdir().unwrap();
    let near = tmp.path().join("server.sock");
    let server = Server { host: "build-box".into(), socket: "/srv/h/harness.sock".into() };
    let forward = super::server::Ssh(FAKE_SSH.into()).start(&server, &near).unwrap();
    let pid_file = tmp.path().join("forward.pid");
    let recorded: Value = serde_json::from_slice(&std::fs::read(&pid_file).unwrap()).unwrap();
    let ssh: harness::process::Process = serde_json::from_value(recorded["ssh"].clone()).unwrap();
    assert_eq!(recorded["app"]["pid"], json!(std::process::id()), "the app that started it");
    // As after a quit: the app's handle is gone, and the process still runs.
    std::mem::forget(forward);
    let write = |ssh: &harness::process::Process, app: Value| std::fs::write(&pid_file, serde_json::to_vec(&json!({ "ssh": ssh, "app": app, "server": recorded["server"] })).unwrap()).unwrap();
    // Another running Gossamr's forward, which this app uses, is left alone.
    // SAFETY: getppid has no preconditions: the process that ran this test, alive and not this one.
    let parent = unsafe { libc::getppid() } as u32;
    let other_app = json!({ "pid": parent, "started": harness::process::started_of(parent).unwrap() });
    write(&ssh, other_app);
    assert_eq!(super::server::kept_by_another(tmp.path()), Some(server.clone()));
    super::server::stop_left(tmp.path());
    assert!(harness::process::alive(&ssh), "another app's");
    // A process at the recorded pid that started at another time, as after a reboot, is sent nothing.
    write(&harness::process::Process { started: ssh.started + 1, ..ssh.clone() }, json!({ "pid": u32::MAX, "started": 0 }));
    super::server::stop_left(tmp.path());
    assert!(harness::process::alive(&ssh), "not the recorded process");
    // One whose app has gone is stopped.
    write(&ssh, json!({ "pid": u32::MAX, "started": 0 }));
    super::server::stop_left(tmp.path());
    let gone = tokio::time::timeout(WAIT, async {
        while harness::process::alive(&ssh) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    gone.await.expect("the recorded ssh stopped");
    assert!(!pid_file.exists());
    // Reaped here, as launchd reaps it once the app that started it has gone.
    // SAFETY: waitpid on this process's own child.
    unsafe { libc::waitpid(ssh.pid as libc::pid_t, std::ptr::null_mut(), 0) };
}

#[test]
fn an_ssh_whose_pid_cannot_be_recorded_is_stopped_at_once_and_writes_through_no_link() {
    let tmp = tempfile::tempdir().unwrap();
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::write(&elsewhere, "kept").unwrap();
    std::os::unix::fs::symlink(&elsewhere, tmp.path().join("forward.pid")).unwrap();
    let server = Server { host: "build-box".into(), socket: "/srv/h/harness.sock".into() };
    assert!(super::server::Ssh(FAKE_SSH.into()).start(&server, &tmp.path().join("server.sock")).is_err(), "no forward the app couldn't stop after a quit");
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "kept");
    if let Ok(pid) = std::fs::read_to_string(tmp.path().join("ssh-pid")) {
        // SAFETY: signal 0 only asks whether the pid is there.
        assert_eq!(unsafe { libc::kill(pid.trim().parse().unwrap(), 0) }, -1, "stopped and reaped");
    }
}

/// As `ssh` to a server that drops every packet: it runs, and its forward never comes.
struct Hanging;

impl Forwarder for Hanging {
    fn start(&self, _server: &Server, _near: &Path) -> std::io::Result<Box<dyn Forwarding>> {
        Ok(Box::new(Silent))
    }
}

struct Silent;

impl Forwarding for Silent {
    fn alive(&mut self) -> bool {
        true
    }
    fn last_words(&self) -> String {
        String::new()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_back_never_waits_on_a_server_that_does_not_answer() {
    let here = Served::new(r#"{"prompt": null}"#, 4);
    let vault = Vault::new(Box::new(FileVault::new(here._tmp.path().join("vault.json"))));
    vault.save(TOKEN_ACCOUNT, &here.token.hex()).unwrap();
    vault.save(super::server::SERVER_TOKEN_ACCOUNT, &harness::auth::Token::random().hex()).unwrap();
    super::server::keep(&here.dir, Some(&Server { host: "build-box".into(), socket: "/srv/h/harness.sock".into() })).unwrap();
    let manager = Arc::new(Sidecar::new(here.dir.clone(), here._tmp.path().join("no-harness"), Box::new(vault), Limits::default()).with_forwarder(Box::new(Hanging)));
    let waiting = tokio::spawn({
        let manager = manager.clone();
        async move { manager.client().await.map(|_| ()) }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let back = tokio::time::timeout(std::time::Duration::from_secs(5), manager.choose(None)).await.expect("the move back did not wait for ssh");
    assert_eq!((back.unwrap().server, manager.status().server), (None, None));
    let gave_up = tokio::time::timeout(WAIT, waiting).await.unwrap().unwrap().unwrap_err();
    assert!(gave_up.contains("moved"), "{gave_up}");
}

#[tokio::test(flavor = "multi_thread")]
async fn back_from_your_server_a_harness_you_stopped_here_stays_stopped_and_settings_says_this_mac() {
    let (here, there) = (Served::new(r#"{"prompt": null}"#, 4), Served::new(r#"{"prompt": null}"#, 4));
    let vault = Vault::new(Box::new(FileVault::new(here._tmp.path().join("vault.json"))));
    vault.save(TOKEN_ACCOUNT, &here.token.hex()).unwrap();
    let manager = Sidecar::new(here.dir.clone(), here._tmp.path().join("no-harness"), Box::new(vault), Limits::default()).with_forwarder(Box::new(Relaying(Arc::new(Relay::default()))));
    assert_eq!(manager.ensure().await.state, State::Running);
    assert_eq!(manager.act(Action::Stop).await.state, State::Stopped);
    let server = Server { host: "build-box".into(), socket: there.dir.join(SOCKET).display().to_string() };
    assert_eq!(manager.choose(Some((server, Some(there.token.hex())))).await.unwrap().state, State::Running);
    let back = manager.choose(None).await.unwrap();
    assert_eq!((back.state, back.server), (State::Stopped, None), "{:?}", back.message);
    assert_eq!(manager.ensure().await.server, None);
}

/// As a forward to a harness past its caps: every connection is dropped before TLS starts.
struct Dropping;

struct DropsAll {
    task: tokio::task::JoinHandle<()>,
    near: PathBuf,
}

impl Forwarder for Dropping {
    fn start(&self, _server: &Server, near: &Path) -> std::io::Result<Box<dyn Forwarding>> {
        let listener = std::os::unix::net::UnixListener::bind(near)?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::UnixListener::from_std(listener)?;
        let task = tokio::spawn(async move {
            while let Ok((dropped, _)) = listener.accept().await {
                drop(dropped);
            }
        });
        Ok(Box::new(DropsAll { task, near: near.to_owned() }))
    }
}

impl Forwarding for DropsAll {
    fn alive(&mut self) -> bool {
        !self.task.is_finished()
    }
    fn last_words(&self) -> String {
        String::new()
    }
}

impl Drop for DropsAll {
    fn drop(&mut self) {
        self.task.abort();
        remove_socket(&self.near);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_while_the_app_connects_again_to_a_server_stops_the_retries_and_says_agents_moved() {
    let here = Served::new(r#"{"prompt": null}"#, 4);
    let vault = Vault::new(Box::new(FileVault::new(here._tmp.path().join("vault.json"))));
    vault.save(TOKEN_ACCOUNT, &here.token.hex()).unwrap();
    vault.save(super::server::SERVER_TOKEN_ACCOUNT, &harness::auth::Token::random().hex()).unwrap();
    super::server::keep(&here.dir, Some(&Server { host: "build-box".into(), socket: "/srv/h/harness.sock".into() })).unwrap();
    let manager = Arc::new(Sidecar::new(here.dir.clone(), here._tmp.path().join("no-harness"), Box::new(vault), Limits::default()).with_forwarder(Box::new(Dropping)));
    let connecting = tokio::spawn({
        let manager = manager.clone();
        async move { manager.client().await.map(|_| ()) }
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    manager.choose(None).await.unwrap();
    let gave_up = tokio::time::timeout(std::time::Duration::from_secs(2), connecting).await.expect("the retries went on after the move").unwrap().unwrap_err();
    assert!(gave_up.contains("moved"), "{gave_up}");
}
