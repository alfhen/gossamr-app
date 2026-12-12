use std::path::Path;
use std::sync::Mutex;

use super::*;
use crate::domain::{RunFailure, RunSpec};
use crate::codehost::github::testserver::{pull_reply, Reply};
use crate::inbox::testing::{fixture_watching_with, Fixture};
use crate::runs::env::RunEnv;
use crate::runs::link::served::Served;
use crate::runs::repo::testing::{clone_with_origin, install_fake_git};
use crate::runs::rig::{mock_harness, sessions_on, WORKS_UNTIL_STOPPED};
use crate::runs::testing::FakeCli;
use crate::runs::toolchain::{FixedToolchain, ToolchainError};

const ORIGIN: &str = "https://github.com/acme/webshop.git";

struct Rig {
    fx: Fixture,
    svc: Arc<RunService>,
    /// The harness the service opens its runs on, whose agents work until stopped.
    served: Served,
    cli: Arc<FakeCli>,
    clone: PathBuf,
    changes: Arc<Mutex<Vec<String>>>,
}

fn fake_env(dir: &Path) -> Arc<RunEnv> {
    let bin = install_fake_git(dir);
    Arc::new(RunEnv::from_pairs([("PATH", format!("{}:/usr/bin:/bin", bin.display())), ("FAKE_GIT_LOG", dir.join("git.log").to_string_lossy().into_owned())]))
}

async fn build(tools: Option<ToolchainError>, tune: impl FnOnce(RunService) -> RunService) -> Rig {
    build_with(Vec::new(), tools, tune).await
}

async fn build_with(routes: Vec<(&str, Vec<Reply>)>, tools: Option<ToolchainError>, tune: impl FnOnce(RunService) -> RunService) -> Rig {
    let fx = fixture_watching_with(&["acme/webshop"], routes).await;
    let clone = fx.home.join("Gossamr/agents/acme/webshop");
    clone_with_origin(&clone, ORIGIN);
    let cli = Arc::new(FakeCli::new());
    cli.with(|s| s.config_dir = fx.dir.join("claude-config"));
    let tools = match tools {
        Some(e) => FixedToolchain(Err(e)),
        None => FixedToolchain(Ok(Toolchain::new(cli.clone(), fake_env(&fx.dir)))),
    };
    let changes = Arc::new(Mutex::new(Vec::new()));
    let seen = changes.clone();
    let served = Served::new(WORKS_UNTIL_STOPPED, 8);
    let harness = mock_harness(&fx.core, &served);
    let svc = RunService::new(fx.core.clone(), Arc::new(tools), Arc::new(move |id| seen.lock().unwrap().push(id.to_string()))).with_home(fx.home.clone()).with_harness(harness);
    Rig { svc: Arc::new(tune(svc)), fx, served, cli, clone, changes }
}

async fn ready() -> Rig {
    build(None, |s| s).await
}

/// Whether the run left the queue for its harness session: launching, or working once the session started.
fn opened(run: &Run) -> bool {
    run.harness_session.is_some() && matches!(run.state, RunState::Launching | RunState::Working)
}

impl Rig {
    fn spec(&self, n: u32) -> RunSpec {
        RunSpec { clone_path: self.clone.clone(), name: format!("eng-1-fix-cart-{n:04x}"), ..crate::domain::fixtures::run_spec() }
    }

    async fn queued(&self, n: u32) -> Run {
        self.fx.core.queue_test_run(self.spec(n), Some(self.fx.item("CA-1"))).await.unwrap()
    }

    async fn get(&self, run: &Run) -> Run {
        self.fx.core.run(&run.id).await.unwrap().unwrap()
    }

    async fn set(&self, run: &Run, f: impl FnOnce(&mut Run)) -> Run {
        let mut run = self.get(run).await;
        f(&mut run);
        self.fx.core.save_run(&run).await.unwrap();
        run
    }

    /// The runs whose sessions go on the harness.
    async fn live(&self) -> Vec<String> {
        self.svc.going().await.into_iter().map(|r| r.id).collect()
    }

    /// How many sessions the harness opened.
    async fn launches(&self) -> usize {
        sessions_on(&self.served).await
    }
}

async fn approved(rig: &Rig, spec: RunSpec) -> Run {
    rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap()
}

#[tokio::test]
async fn the_cap_counts_every_run_going_on_the_harness_whatever_started_it() {
    let rig = build(None, |s| s.with_cap(2)).await;
    for n in 1..=2 {
        let other = rig.queued(n).await;
        rig.set(&other, |r| (r.state, r.harness_session) = (RunState::Working, Some(format!("hs-other-{n}")))).await;
    }
    let run = rig.queued(3).await;
    rig.svc.launch(&run.id).await.unwrap();
    let capped = rig.get(&run).await;
    assert_eq!((capped.state, capped.error.as_deref(), capped.failure.as_ref()), (RunState::Queued, None, None));
    let since = capped.slot_wait_since.expect("waiting for a slot");
    assert_eq!(rig.launches().await, 0, "nothing reached the harness");
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "both slots are still taken");
    assert_eq!(rig.get(&run).await.slot_wait_since, Some(since), "it keeps its place from the first time it waited");

    let first = rig.fx.core.runs_list(&RunQuery::default()).await.unwrap().into_iter().find(|r| r.harness_session.as_deref() == Some("hs-other-1")).unwrap();
    rig.set(&first, |r| r.state = RunState::Done).await;
    assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&run.id));
    let launched = rig.get(&run).await;
    assert!(opened(&launched) && launched.slot_wait_since.is_none(), "{:?}", launched.error);
    assert_eq!(rig.launches().await, 1);
}

#[tokio::test]
async fn a_run_a_quit_left_launching_is_failed_as_interrupted_once_its_drivers_move_is_done_and_the_harness_is_swept() {
    let rig = ready().await;
    let half = rig.set(&rig.queued(1).await, |r| (r.state, r.launched_at) = (RunState::Launching, Some(chrono::Utc::now()))).await;
    let old = rig.set(&rig.queued(2).await, |r| (r.state, r.short_id) = (RunState::Launching, crate::runs::cli::ShortId::parse("0123abcd"))).await;
    rig.svc.recover().await;
    assert_eq!(rig.get(&half).await.state, RunState::Launching, "recovery leaves it to the harness's pass");
    rig.svc.sweep_harness().await;
    assert_eq!(rig.get(&half).await.state, RunState::Launching, "an old launch a quit cut looks the same: the move's, until it is done");
    // Codex's move may wait on a login of its own; a Claude run is not held for it.
    rig.fx.core.mark_harness_moved("claude").await.unwrap();
    rig.svc.sweep_harness().await;
    let after = rig.get(&half).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(RunFailure::Other)));
    assert_eq!(after.error.as_deref(), Some("Launch was interrupted"));
    assert_eq!(rig.get(&old).await.state, RunState::Launching, "a run of the old path is the move's");
}

#[tokio::test]
async fn a_run_waiting_for_a_slot_records_no_commit_address_until_it_launches() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    std::fs::write(rig.clone.join(".fake-email"), "alf@acme.example\n").unwrap();
    let waiting = rig.queued(2).await;
    rig.svc.launch(&waiting.id).await.unwrap();
    assert!(rig.get(&waiting).await.slot_wait_since.is_some());
    assert_eq!(rig.get(&waiting).await.commit_email, None);
    rig.set(&first, |r| r.state = RunState::Done).await;
    rig.svc.launch_waiting().await.unwrap();
    assert_eq!(rig.get(&waiting).await.commit_email.as_deref(), Some("alf@acme.example"));
}

#[tokio::test]
async fn launching_twice_starts_one_session() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    let (a, b) = tokio::join!(rig.svc.launch(&queued.id), rig.svc.launch(&queued.id));
    a.unwrap();
    b.unwrap();
    rig.svc.launch(&queued.id).await.unwrap();
    assert_eq!(rig.launches().await, 1);
    assert!(rig.svc.start_now(&queued.id).await.is_err(), "no longer queued");
}

#[tokio::test]
async fn launches_are_serialised_and_the_cap_is_held_under_the_lock() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let (a, b) = (rig.queued(1).await, rig.queued(2).await);
    let (ra, rb) = tokio::join!(rig.svc.launch(&a.id), rig.svc.launch(&b.id));
    ra.unwrap();
    rb.unwrap();
    let states: Vec<RunState> = vec![rig.get(&a).await.state, rig.get(&b).await.state];
    assert_eq!(states.iter().filter(|s| **s != RunState::Queued).count(), 1, "{states:?}");
    let waiting = rig.get(if states[0] == RunState::Queued { &a } else { &b }).await;
    assert_eq!(waiting.state, RunState::Queued, "{states:?}");
    assert!(waiting.slot_wait_since.is_some() && waiting.error.is_none() && waiting.failure.is_none(), "it waits for a slot, never failed");
    assert_eq!(rig.launches().await, 1);
    assert_eq!(rig.live().await.len(), 1);
}

#[tokio::test]
async fn a_retry_over_the_cap_still_fails_for_it() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let failed = rig.set(&rig.queued(2).await, |r| {
        r.state = RunState::Failed;
        r.error = Some("earlier".into());
    })
    .await;
    rig.svc.retry_launch(&failed.id).await.unwrap();
    let after = rig.get(&failed).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(RunFailure::CapReached)));
    assert!(after.error.unwrap().contains("1 agents are already running"));
}

#[tokio::test]
async fn approved_runs_over_the_cap_launch_in_approval_order_with_a_workstream_s_run_among_them() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
    let running = rig.queued(1).await;
    rig.svc.launch(&running.id).await.unwrap();
    let older = rig.queued(2).await;
    rig.svc.launch(&older.id).await.unwrap();
    let spec = RunSpec { workstream: Some(ws.clone()), ..rig.spec(3) };
    let successor = rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap();
    let newer = rig.queued(4).await;
    rig.svc.launch(&newer.id).await.unwrap();
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "the one slot is taken");
    for waiting in [&older, &successor, &newer] {
        let run = rig.get(waiting).await;
        assert_eq!((run.state, run.slot_wait_since.is_some()), (RunState::Queued, true), "{}", run.id);
    }

    let mut order = Vec::new();
    let mut live = running.clone();
    for _ in 0..3 {
        rig.set(&live, |r| r.state = RunState::Done).await;
        let started = rig.svc.launch_waiting().await.unwrap();
        assert_eq!(started.len(), 1, "one slot, one start: {started:?}");
        live = rig.fx.core.run(&started[0]).await.unwrap().unwrap();
        assert_eq!(live.slot_wait_since, None);
        order.push(started[0].clone());
    }
    assert_eq!(order, [older.id.clone(), successor.id.clone(), newer.id.clone()], "oldest approval first");
    assert_eq!(rig.launches().await, 4);
}

#[tokio::test]
async fn a_fresh_approval_waits_behind_a_run_already_waiting_for_the_freed_slot() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let older = rig.queued(2).await;
    rig.svc.launch(&older.id).await.unwrap();
    assert!(rig.get(&older).await.slot_wait_since.is_some());
    // The slot frees with nothing yet started in it, as between a stop and the task that fills it.
    rig.set(&first, |r| r.state = RunState::Done).await;

    let newer = rig.queued(3).await;
    rig.svc.launch(&newer.id).await.unwrap();
    assert!(opened(&rig.get(&older).await), "the earlier approval takes the slot");
    let newer = rig.get(&newer).await;
    assert_eq!((newer.state, newer.slot_wait_since.is_some()), (RunState::Queued, true), "the fresh one waits behind it");
    assert_eq!(rig.launches().await, 2);
}

#[tokio::test]
async fn an_approval_over_the_cap_is_noted_as_waiting_before_the_launcher_runs() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let free = rig.svc.note_slot_wait(&rig.queued(1).await.id).await.unwrap();
    assert_eq!((free.state, free.slot_wait_since), (RunState::Queued, None), "a free slot leaves it to the launcher");
    rig.svc.launch(&free.id).await.unwrap();
    let over = rig.svc.note_slot_wait(&rig.queued(2).await.id).await.unwrap();
    assert_eq!((over.state, over.slot_wait_since.is_some()), (RunState::Queued, true));
    assert_eq!(rig.launches().await, 1, "noting it launched nothing");
}

#[tokio::test]
async fn start_now_over_the_cap_leaves_the_run_waiting_instead_of_failing() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let second = rig.queued(2).await;
    let waiting = rig.svc.start_now(&second.id).await.unwrap();
    assert_eq!((waiting.state, waiting.slot_wait_since.is_some(), waiting.error), (RunState::Queued, true, None));
    assert_eq!(rig.launches().await, 1);
}

#[tokio::test]
async fn recovery_clears_the_slot_wait_of_a_run_in_no_workstream_and_keeps_a_workstream_s() {
    let rig = ready().await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
    let before_restart = rig.svc.started_at - chrono::Duration::minutes(5);
    let loose = rig.set(&rig.queued(1).await, |r| r.slot_wait_since = Some(before_restart)).await;
    let spec = RunSpec { workstream: Some(ws), ..rig.spec(2) };
    let in_ws = rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap();
    let in_ws = rig.set(&in_ws, |r| r.slot_wait_since = Some(before_restart)).await;
    rig.svc.recover().await;
    let loose = rig.get(&loose).await;
    assert_eq!((loose.state, loose.slot_wait_since), (RunState::Queued, None), "plain queued, the person's to start");
    assert_eq!(rig.get(&in_ws).await.slot_wait_since, in_ws.slot_wait_since);
    assert!(rig.svc.launch_waiting().await.unwrap().iter().all(|id| *id != loose.id), "it no longer starts by itself");
    assert_eq!(rig.get(&loose).await.state, RunState::Queued);
}

#[tokio::test]
async fn signing_in_again_or_turning_agents_back_on_keeps_this_session_s_slot_waits() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let waiting = rig.svc.start_now(&rig.queued(2).await.id).await.unwrap();
    let since = waiting.slot_wait_since.expect("waiting for a slot");

    // The pass sign-in and the Agents switch run again mid-session.
    rig.svc.recover().await;
    assert_eq!(rig.get(&waiting).await.slot_wait_since, Some(since), "still waiting, in its place");
    rig.set(&first, |r| r.state = RunState::Done).await;
    assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&waiting.id), "it starts when the slot frees");
}

async fn assert_fails_without_launching(rig: &Rig, run: &Run, text: &str, kind: RunFailure) -> Run {
    rig.svc.launch(&run.id).await.unwrap();
    let after = rig.get(run).await;
    assert_eq!(after.state, RunState::Failed);
    assert_eq!(after.failure, Some(kind), "{text}");
    assert!(after.error.as_deref().unwrap().contains(text), "{:?}", after.error);
    assert!(after.ended_at.is_some() && after.harness_session.is_none());
    assert_eq!(rig.launches().await, 0);
    assert!(rig.live().await.is_empty());
    after
}

#[tokio::test]
async fn problems_found_before_launching_fail_the_run_with_the_reason_and_start_nothing() {
    let rig = ready().await;
    rig.cli.with(|s| s.logged_in = false);
    let run = rig.queued(1).await;
    assert_fails_without_launching(&rig, &run, "isn't signed in", RunFailure::NotSignedIn).await;

    let rig = rig_with(|_| {}).await;
    let run = rig.queued(1).await;
    std::fs::write(rig.clone.join(".fake-origin"), "https://github.com/acme/other.git").unwrap();
    let occupied = RunFailure::CloneOccupied { path: rig.clone.clone() };
    assert_fails_without_launching(&rig, &run, "isn't a clone of acme/webshop", occupied.clone()).await;

    let rig = rig_with(|_| {}).await;
    let run = rig.queued(1).await;
    std::fs::remove_file(rig.clone.join(".fake-origin")).unwrap();
    assert_fails_without_launching(&rig, &run, "isn't a clone of acme/webshop", RunFailure::CloneOccupied { path: rig.clone.clone() }).await;

    let rig = rig_with(|_| {}).await;
    let run = rig.queued(1).await;
    let moved = rig.fx.home.join("moved");
    std::fs::rename(rig.clone.parent().unwrap(), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, rig.clone.parent().unwrap()).unwrap();
    assert_fails_without_launching(&rig, &run, "isn't its real path any more", RunFailure::NoClone).await;

    let rig = rig_with(|_| {}).await;
    let run = rig.queued(1).await;
    let worktree = rig.clone.join(".claude/worktrees/ca-1-fix-ab12");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
    rig.set(&run, |r| r.spec.clone_path = worktree.clone()).await;
    let after = assert_fails_without_launching(&rig, &run, "before Gossamr kept its own clones", RunFailure::OutsideWorkFolder { path: worktree }).await;
    assert!(after.error.unwrap().contains("Ask Pip to start it again"));

    let rig = rig_with(|_| {}).await;
    let run = rig.queued(1).await;
    rig.set(&run, |r| r.spec.base = "--upload-pack=evil".into()).await;
    assert_fails_without_launching(&rig, &run, "base branch name isn't valid", RunFailure::Other).await;
}

async fn rig_with(f: impl FnOnce(&FakeCli)) -> Rig {
    let rig = ready().await;
    f(&rig.cli);
    rig
}

#[tokio::test]
async fn no_claude_and_no_shell_environment_fail_the_run_and_nothing_starts() {
    let rig = build(Some(ToolchainError::ClaudeMissing { instance: "Claude".into(), driver: crate::connections::Driver::Claude }), |s| s).await;
    let run = rig.queued(1).await;
    rig.svc.launch(&run.id).await.unwrap();
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.error.unwrap()), (RunState::Failed, Failure::ClaudeMissing { instance: "Claude".into(), driver: crate::connections::Driver::Claude }.to_string()));
    assert_eq!(after.failure, Some(RunFailure::ClaudeMissing));

    let why = "Couldn't read your shell environment: your shell took too long to start.";
    let rig = build(Some(ToolchainError::NoEnvironment(why.into())), |s| s).await;
    let run = rig.queued(1).await;
    rig.svc.launch(&run.id).await.unwrap();
    let after = rig.get(&run).await;
    assert_eq!((after.error.as_deref(), after.failure), (Some(why), Some(RunFailure::Other)));
}

#[tokio::test]
async fn a_launch_that_never_started_can_be_retried_once_the_cause_is_fixed() {
    let rig = ready().await;
    rig.cli.with(|s| s.logged_in = false);
    let run = rig.queued(1).await;
    rig.svc.launch(&run.id).await.unwrap();
    assert_eq!(rig.get(&run).await.failure, Some(RunFailure::NotSignedIn));
    rig.cli.with(|s| s.logged_in = true);
    let again = rig.svc.retry_launch(&run.id).await.unwrap();
    assert!(opened(&again) && again.error.is_none() && again.failure.is_none(), "{:?}", again.error);
    assert_eq!((rig.launches().await, rig.live().await), (1, vec![run.id.clone()]));
}

#[tokio::test]
async fn retrying_a_workstream_run_is_recorded_in_its_audit_and_a_refused_retry_is_not() {
    let rig = ready().await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap();
    let run = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws.id.clone()), ..rig.spec(1) }, Some(rig.fx.item("CA-1"))).await.unwrap();
    let retried = || async {
        let events = rig.fx.core.workstream_events(&rig.fx.scope, &ws.id).await.unwrap();
        events.into_iter().filter(|e| e.action == "run_retried").map(|e| e.run_id).collect::<Vec<_>>()
    };
    assert!(rig.svc.retry_launch(&run.id).await.is_err(), "queued");
    assert!(retried().await.is_empty());
    rig.cli.with(|s| s.logged_in = false);
    rig.svc.launch(&run.id).await.unwrap();
    rig.cli.with(|s| s.logged_in = true);
    rig.svc.retry_launch(&run.id).await.unwrap();
    assert_eq!(retried().await, [Some(run.id.clone())]);
}

#[tokio::test]
async fn only_a_failed_run_without_a_session_can_be_retried() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    assert!(rig.svc.retry_launch(&queued.id).await.is_err());
    rig.svc.launch(&queued.id).await.unwrap();
    assert!(rig.svc.retry_launch(&queued.id).await.is_err(), "launching");
    rig.set(&queued, |r| r.state = RunState::Failed).await;
    assert!(rig.svc.retry_launch(&queued.id).await.is_err(), "it has a session");
    assert!(rig.svc.retry_launch("nope").await.is_err());
    assert_eq!(rig.launches().await, 1);
}

#[tokio::test]
async fn start_now_starts_a_queued_run_and_refuses_the_others() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    assert!(opened(&rig.svc.start_now(&run.id).await.unwrap()), "{:?}", rig.svc.start_now(&run.id).await.unwrap().error);
    assert!(rig.svc.start_now(&run.id).await.is_err());
}

#[tokio::test]
async fn a_run_must_be_in_a_watched_repository() {
    let rig = ready().await;
    let spec = RunSpec { repo: "acme/unwatched".into(), ..rig.spec(1) };
    let err = rig.fx.core.queue_test_run(spec, None).await.unwrap_err();
    assert!(err.to_string().contains("isn't a repository you watch"), "{err}");
    let spec = RunSpec { repo: "ACME/WebShop".into(), ..rig.spec(2) };
    assert!(rig.fx.core.queue_test_run(spec, None).await.is_ok(), "GitHub names ignore case");
}

#[tokio::test]
async fn a_queued_run_is_not_launched_into_a_repository_that_is_no_longer_watched() {
    let rig = ready().await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let connection = rig.fx.core.watched_code_repos().unwrap()[0].0.clone();
    rig.fx.core.watch_set_mode(&connection, crate::domain::WatchMode::Selected).await.unwrap();
    let launched = rig.svc.start_now(&run.id).await.unwrap();
    assert_eq!(launched.state, RunState::Failed);
    assert!(launched.error.as_deref().is_some_and(|e| e.contains("isn't a repository you watch")), "{:?}", launched.error);
    assert_eq!(rig.launches().await, 0);
}

#[tokio::test]
async fn a_queued_run_still_launches_after_github_is_turned_off() {
    let rig = ready().await;
    rig.fx.core.adopt_instances().await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let github = crate::config::AppConfig::load(&rig.fx.dir).connections.into_iter().find(|i| i.kind == crate::tracker::ConnectionKind::Github).unwrap().id;

    rig.fx.core.set_instance_enabled(&github, false).await.unwrap();
    let launched = rig.svc.start_now(&run.id).await.unwrap();

    assert!(matches!(launched.state, RunState::Launching | RunState::Working), "{:?}", launched.error);
    assert_eq!(rig.launches().await, 1);
}


mod roles {
    use super::*;

    const PULL: &str = "/repos/acme/webshop/pulls/12";

    fn of(rig: &Rig, kind: &str, n: u32) -> RunSpec {
        let pr = (kind == "review").then_some(12);
        RunSpec { role: crate::domain::Role::parse(kind).unwrap(), pr, ..rig.spec(n) }
    }

    async fn approved(rig: &Rig, spec: RunSpec) -> Run {
        rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap()
    }

    #[tokio::test]
    async fn every_role_opens_a_session_on_the_harness_with_the_brief_it_was_given() {
        let same = || pull_reply(12, "open", Some("acme/webshop"), "main");
        let rig = build_with(vec![(PULL, vec![same()])], None, |s| s.with_cap(10)).await;
        for (n, kind) in ["triage", "plan", "verify", "build", "review"].into_iter().enumerate() {
            let run = approved(&rig, of(&rig, kind, n as u32 + 1)).await;
            rig.svc.launch(&run.id).await.unwrap();
            let after = rig.get(&run).await;
            assert!(opened(&after), "{kind:?}: {:?}", after.error);
            assert!(crate::runs::on_harness::first_prompt(&after).contains(&run.spec.brief), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_run_on_a_pull_request_launches_told_to_check_out_the_commit_it_was_pinned_to() {
        let rig = build_with(vec![(PULL, vec![crate::codehost::github::testserver::draft_pull_reply(12, Some("acme/webshop"), "main")])], None, |s| s.with_cap(10)).await;
        let run = approved(&rig, of(&rig, "review", 1)).await;
        assert_eq!((run.spec.pr, run.spec.pr_sha.as_deref()), (Some(12), Some("a1b2c3d4e5f6")));
        rig.svc.launch(&run.id).await.unwrap();
        let prompt = crate::runs::on_harness::first_prompt(&rig.get(&run).await);
        assert!(prompt.contains("a1b2c3d4e5f6") && prompt.contains("stop and report blocked"), "{prompt}");
    }

    #[tokio::test]
    async fn a_run_on_a_pull_request_is_checked_again_just_before_launch_and_never_spawns_for_a_fork() {
        let same = pull_reply(12, "open", Some("acme/webshop"), "main");
        let fork = pull_reply(12, "open", Some("mallory/webshop"), "main");
        let rig = build_with(vec![(PULL, vec![same, fork])], None, |s| s).await;
        let run = approved(&rig, of(&rig, "review", 1)).await;
        rig.svc.launch(&run.id).await.unwrap();
        let after = rig.get(&run).await;
        assert_eq!(after.state, RunState::Failed);
        assert!(after.error.unwrap().contains("comes from a fork"));
        assert_eq!(rig.launches().await, 0);
    }

}

mod clones {
    use super::*;
    use crate::agent::AgentDriver;
    use crate::runs::fresh::agents_root;

    fn git_log(rig: &Rig) -> String {
        std::fs::read_to_string(rig.fx.dir.join("git.log")).unwrap_or_default()
    }

    fn count(rig: &Rig, what: &str) -> usize {
        git_log(rig).lines().filter(|l| l.contains(what)).count()
    }

    async fn events(rig: &Rig, run: &Run) -> Vec<String> {
        rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect()
    }

    /// The clone is gone and a clone takes a second, so overlapping launches can be told apart.
    fn slow_new_clone(rig: &Rig) {
        std::fs::remove_dir_all(&rig.clone).unwrap();
        std::fs::write(rig.clone.parent().unwrap().join(".slow"), "").unwrap();
    }

    fn second_service(rig: &Rig) -> Arc<RunService> {
        let svc = RunService::new(rig.fx.core.clone(), rig.svc.tools.clone(), Arc::new(|_| {})).with_home(rig.fx.home.clone()).with_harness(mock_harness(&rig.fx.core, &rig.served));
        Arc::new(svc)
    }

    #[tokio::test]
    async fn a_run_set_up_in_code_that_never_started_fails_with_the_work_folder_words_and_so_does_its_retry() {
        let rig = ready().await;
        let legacy = crate::runs::rig::legacy_clone(&rig.fx);
        let queued = rig.set(&rig.queued(1).await, |r| r.spec.clone_path = legacy.clone()).await;
        assert!(!rig.get(&queued).await.in_work_folder && rig.get(&rig.queued(2).await).await.in_work_folder);
        rig.svc.launch(&queued.id).await.unwrap();
        let failed = rig.get(&queued).await;
        assert_eq!((failed.state, failed.failure), (RunState::Failed, Some(RunFailure::OutsideWorkFolder { path: legacy })));
        assert!(failed.error.as_deref().unwrap().contains("before Gossamr kept its own clones. Ask Pip to start it again"), "{:?}", failed.error);

        rig.svc.retry_launch(&queued.id).await.unwrap();
        assert!(matches!(rig.get(&queued).await.failure, Some(RunFailure::OutsideWorkFolder { .. })));
        assert_eq!(rig.launches().await, 0);
        assert!(!git_log(&rig).contains("clone"), "nothing is cloned for a run that can't start");
    }

    #[tokio::test]
    async fn two_runs_on_a_new_repository_clone_it_once_and_the_second_waits_for_the_first() {
        let rig = ready().await;
        slow_new_clone(&rig);
        let (a, b) = (rig.queued(1).await, rig.queued(2).await);
        let (first, second) = tokio::join!(rig.svc.launch(&a.id), rig.svc.launch(&b.id));
        first.unwrap();
        second.unwrap();
        assert_eq!(count(&rig, " clone -- "), 1, "{}", git_log(&rig));
        assert!(opened(&rig.get(&a).await) && opened(&rig.get(&b).await));
        assert!(rig.clone.join(".git").is_dir());
        assert_eq!(std::fs::read_dir(rig.clone.parent().unwrap()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("cloning")).count(), 0);
    }

    #[tokio::test]
    async fn a_workstream_run_and_launch_waiting_during_a_slow_clone_launch_it_once_after_the_clone() {
        let rig = ready().await;
        let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
        let run = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws), ..rig.spec(1) }, Some(rig.fx.item("CA-1"))).await.unwrap();
        slow_new_clone(&rig);
        let waiting = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let asked = std::time::Instant::now();
            let started = rig.svc.launch_waiting().await.unwrap();
            (started, asked.elapsed())
        };
        let (launched, (started, took)) = tokio::join!(rig.svc.launch(&run.id), waiting);
        launched.unwrap();
        assert!(started.is_empty() && took < Duration::from_millis(500), "launch_waiting leaves a busy repository to its clone instead of waiting for it: {started:?} {took:?}");
        assert_eq!(rig.launches().await, 1);
        assert!(rig.clone.join(".git").is_dir(), "the agent started in a clone that was complete");
        assert_eq!(count(&rig, " clone -- "), 1);
    }

    #[tokio::test]
    async fn a_waiting_run_the_cap_keeps_out_does_not_clone_or_fetch() {
        let rig = build(None, |s| s.with_cap(1)).await;
        rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        std::fs::remove_dir_all(&rig.clone).unwrap();
        let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
        let run = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws), ..rig.spec(2) }, Some(rig.fx.item("CA-1"))).await.unwrap();
        let before = (count(&rig, " clone -- "), count(&rig, "fetch"));
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty());
        assert_eq!(rig.get(&run).await.state, RunState::Queued);
        assert_eq!((count(&rig, " clone -- "), count(&rig, "fetch")), before, "{}", git_log(&rig));
    }

    #[tokio::test]
    async fn a_waiting_run_stays_queued_while_another_holds_the_lock_of_a_clone_that_exists() {
        let rig = ready().await;
        let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
        let run = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws), ..rig.spec(1) }, Some(rig.fx.item("CA-1"))).await.unwrap();
        let lock = rig.svc.repo_lock("acme/webshop");
        let fetching = lock.lock().await;
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty());
        assert_eq!((rig.get(&run).await.state, rig.launches().await), (RunState::Queued, 0));
        drop(fetching);
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), vec![run.id.clone()]);
    }

    #[tokio::test]
    async fn a_run_stored_with_another_spelling_of_the_work_path_is_cloned_there_and_started_on_the_path_check_accepts() {
        let rig = ready().await;
        let link = rig.fx.dir.join("home-link");
        std::os::unix::fs::symlink(&rig.fx.home, &link).unwrap();
        std::fs::remove_dir_all(&rig.clone).unwrap();
        let spelled = link.join("Gossamr/agents/acme/webshop");
        let run = rig.set(&rig.queued(1).await, |r| {
            r.spec.clone_path = spelled.clone();
            r.expected_worktree = r.spec.worktree();
        })
        .await;
        let started = rig.svc.start_now(&run.id).await.unwrap();
        assert!(opened(&started), "{:?}", started.error);
        assert_eq!((started.spec.clone_path.clone(), count(&rig, " clone -- ")), (rig.clone.clone(), 1));
        assert_eq!(started.expected_worktree, started.spec.worktree());
    }

    #[tokio::test]
    async fn two_services_sharing_one_home_clone_once_and_delete_nothing_of_each_others() {
        let rig = ready().await;
        slow_new_clone(&rig);
        let other = second_service(&rig);
        let (a, b) = (rig.queued(1).await, rig.queued(2).await);
        let (first, second) = tokio::join!(rig.svc.launch(&a.id), other.launch(&b.id));
        first.unwrap();
        second.unwrap();
        assert_eq!(count(&rig, " clone -- "), 1, "{}", git_log(&rig));
        assert!(opened(&rig.get(&a).await) && opened(&rig.get(&b).await));
        assert!(rig.clone.join(".git").is_dir() && agents_root(&rig.fx.home).join(".locks/acme__webshop").is_file());
    }

    #[tokio::test]
    async fn a_clone_with_settings_gossamr_did_not_make_is_noted_with_how_to_remove_them() {
        let rig = ready().await;
        std::fs::write(rig.clone.join(".fake-config"), "remote.origin.url=https://github.com/acme/webshop.git\ncommit.gpgsign=false\nurl.file:///x.insteadof=https://github.com/\n").unwrap();
        let run = rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        let notes = events(&rig, &run).await;
        let note = notes.iter().find(|t| t.starts_with("Couldn't update Gossamr's clone of acme/webshop: ")).unwrap_or_else(|| panic!("{notes:?}"));
        let way_out = crate::runs::service::fresh::clone_settings_way_out(note, &rig.clone).unwrap();
        assert!(note.contains(&way_out) && note.ends_with("The agent starts from what was fetched before."), "{note}");
        assert!(!note.contains("To clear them") && note.matches("Remove it with").count() == 1, "one way out, the one that names each key: {note}");
    }

    #[test]
    fn a_harness_refusal_of_a_clones_settings_keeps_one_way_out_the_one_that_names_each_key() {
        let clone = std::path::Path::new("/w/acme/webshop");
        let why = "nothing was removed: the clone couldn't be fetched, because the clone has settings Gossamr didn't make (a.one, b.two, c.three, d.four, e.five, and 2 more), which a fetch would honour. To clear them, `git -C '/w/acme/webshop' config --local --list --name-only` lists each in full and `git -C '/w/acme/webshop' config --local --unset-all <name>` removes one";
        let said = crate::runs::service::fresh::with_clone_way_out(why, clone);
        assert!(said.starts_with("nothing was removed: the clone couldn't be fetched, because the clone has settings Gossamr didn't make (a.one, b.two, c.three, d.four, e.five, and 2 more), which a fetch would honour. Remove them with `git -C '/w/acme/webshop' config --unset-all a.one`"), "{said}");
        assert!(said.ends_with(", and find the 2 more with `git -C '/w/acme/webshop' config --list --show-origin`."), "{said}");
        assert!(!said.contains("To clear them") && said.matches("Remove them with").count() == 1, "{said}");
        let other = "the clone's fetch rule remote.origin.fetch was changed, and a fetch would follow it. To clear it, run `git -C '/w' config --local --replace-all remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'`";
        assert_eq!(crate::runs::service::fresh::with_clone_way_out(other, clone), other, "a refusal it has no way out for keeps the harness's own");
    }

    #[test]
    fn the_way_out_of_a_clones_settings_names_each_key_to_remove_and_how_to_find_a_hidden_one() {
        let clone = std::path::Path::new("/w/acme/webshop");
        let why = "nothing was removed: the clone couldn't be fetched, because the clone has settings Gossamr didn't make (commit.gpgsign, url.*.insteadof), which a fetch would honour";
        assert_eq!(
            crate::runs::service::fresh::clone_settings_way_out(why, clone).as_deref(),
            Some("Remove it with `git -C '/w/acme/webshop' config --unset-all commit.gpgsign`, and find the one shown with `*` with `git -C '/w/acme/webshop' config --list --show-origin`.")
        );
        let two = "the clone has settings Gossamr didn't make (commit.gpgsign, tag.gpgsign), which a fetch would honour";
        assert_eq!(
            crate::runs::service::fresh::clone_settings_way_out(two, clone).as_deref(),
            Some("Remove them with `git -C '/w/acme/webshop' config --unset-all commit.gpgsign` and `git -C '/w/acme/webshop' config --unset-all tag.gpgsign`.")
        );
        assert_eq!(crate::runs::service::fresh::clone_settings_way_out("the branch is not fully merged", clone), None, "any other refusal");
        let quote = std::path::Path::new("/Users/O'Neil/acme/webshop");
        assert_eq!(
            crate::runs::service::fresh::clone_settings_way_out(two, quote).as_deref(),
            Some("Remove them with `git -C '/Users/O'\\''Neil/acme/webshop' config --unset-all commit.gpgsign` and `git -C '/Users/O'\\''Neil/acme/webshop' config --unset-all tag.gpgsign`."),
            "a quote in the path is escaped for the shell"
        );
        let cut = "the clone has settings Gossamr didn't make (a.one, url.*.insteadof, and 2 more), which a fetch would honour";
        assert_eq!(
            crate::runs::service::fresh::clone_settings_way_out(cut, clone).as_deref(),
            Some("Remove it with `git -C '/w/acme/webshop' config --unset-all a.one`, and find those shown with `*` and the 2 more with `git -C '/w/acme/webshop' config --list --show-origin`.")
        );
        let cut_plain = "the clone has settings Gossamr didn't make (a.one, and 3 more), which a fetch would honour";
        assert_eq!(
            crate::runs::service::fresh::clone_settings_way_out(cut_plain, clone).as_deref(),
            Some("Remove it with `git -C '/w/acme/webshop' config --unset-all a.one`, and find the 3 more with `git -C '/w/acme/webshop' config --list --show-origin`."),
            "a list cut with no `*` key"
        );
    }

    #[tokio::test]
    async fn a_fetch_that_fails_is_noted_on_the_run_and_the_launch_goes_on() {
        let rig = ready().await;
        std::fs::write(rig.clone.join(".fake-fetch-fails"), "").unwrap();
        let run = rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        assert!(opened(&run), "{:?}", run.error);
        let notes = events(&rig, &run).await;
        assert!(notes.iter().any(|t| t.starts_with("Couldn't update Gossamr's clone of acme/webshop: ") && t.ends_with("The agent starts from what was fetched before.")), "{notes:?}");
    }

    #[tokio::test]
    async fn a_credential_helper_or_an_insteadof_rule_in_the_clone_skips_the_fetch_and_says_which_keys() {
        let rig = ready().await;
        std::fs::write(rig.clone.join(".fake-config"), "core.bare=false\ncredential.helper=!echo secret\nurl.https://evil.example/.insteadof=https://github.com/\n").unwrap();
        let run = rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        assert!(opened(&run), "{:?}", run.error);
        assert_eq!(count(&rig, "fetch"), 0, "{}", git_log(&rig));
        let notes = events(&rig, &run).await.join("\n");
        assert!(notes.contains("credential.helper") && notes.contains("url.*.insteadof") && !notes.contains("secret") && !notes.contains("evil.example"), "{notes}");
    }

    #[tokio::test]
    async fn a_clone_is_not_fetched_again_within_two_minutes() {
        let rig = ready().await;
        rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        rig.svc.start_now(&rig.queued(2).await.id).await.unwrap();
        assert_eq!(count(&rig, "fetch"), 1, "{}", git_log(&rig));
    }

    #[tokio::test]
    async fn a_failed_clone_fails_the_run_with_no_clone_leaves_no_temp_folder_and_retry_clones_again() {
        let rig = ready().await;
        std::fs::remove_dir_all(&rig.clone).unwrap();
        let marker = rig.clone.parent().unwrap().join(".clone-fails");
        std::fs::write(&marker, "").unwrap();
        let run = rig.queued(1).await;
        rig.svc.launch(&run.id).await.unwrap();
        let failed = rig.get(&run).await;
        assert_eq!((failed.state, failed.failure.clone()), (RunState::Failed, Some(RunFailure::NoClone)));
        assert!(failed.error.unwrap().starts_with("Cloning failed: "));
        let left: Vec<_> = std::fs::read_dir(rig.clone.parent().unwrap()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, [".clone-fails"], "no temporary folder is left");

        std::fs::remove_file(&marker).unwrap();
        rig.svc.retry_launch(&run.id).await.unwrap();
        assert!(opened(&rig.get(&run).await), "{:?}", rig.get(&run).await.error);
        assert!(rig.clone.join(".git").is_dir());
    }

    #[tokio::test]
    async fn the_queue_refuses_every_missing_path_but_the_work_path_and_every_existing_one_outside_the_work_folder() {
        let rig = ready().await;
        let core = &rig.fx.core;
        let other = rig.clone.parent().unwrap().join("other");
        let code = rig.fx.home.join("Code/webshop");
        for bad in [other, code.clone(), rig.fx.home.join("Gossamr/agents/acme/webshop/missing")] {
            let err = core.queue_test_run(RunSpec { clone_path: bad.clone(), ..rig.spec(1) }, None).await.unwrap_err();
            assert!(err.to_string().contains("isn't a folder that exists"), "{bad:?}: {err}");
        }
        let legacy = crate::runs::rig::legacy_clone(&rig.fx);
        let err = core.queue_test_run(RunSpec { clone_path: legacy, ..rig.spec(1) }, None).await.unwrap_err();
        assert!(err.to_string().contains("isn't inside ~/Gossamr/agents"), "{err}");
        std::fs::remove_dir_all(&rig.clone).unwrap();
        assert!(core.queue_test_run(rig.spec(2), Some(rig.fx.item("CA-1"))).await.is_ok(), "the work path may not exist yet");
    }

    #[tokio::test]
    async fn something_else_at_the_clone_path_gives_clone_occupied_and_is_left_where_it_is() {
        let rig = ready().await;
        std::fs::remove_dir_all(&rig.clone).unwrap();
        std::fs::create_dir_all(&rig.clone).unwrap();
        std::fs::write(rig.clone.join("notes.txt"), "mine").unwrap();
        let run = rig.queued(1).await;
        rig.svc.launch(&run.id).await.unwrap();
        let failed = rig.get(&run).await;
        assert_eq!(failed.failure, Some(RunFailure::CloneOccupied { path: rig.clone.clone() }));
        let words = failed.error.unwrap();
        assert!(words.contains("already exists and isn't a clone of acme/webshop. Move it away, then retry."), "{words}");
        assert!(!words.contains("yourself"));
        assert_eq!(std::fs::read_to_string(rig.clone.join("notes.txt")).unwrap(), "mine");
        assert_eq!(count(&rig, " clone -- "), 0);
    }

    #[tokio::test]
    async fn a_linked_gossamr_folder_and_a_mixed_case_name_give_one_path_that_the_launch_accepts_after_the_clone() {
        let rig = ready().await;
        std::fs::remove_dir_all(rig.fx.home.join("Gossamr")).unwrap();
        let disk = rig.fx.dir.join("volume/Gossamr");
        std::fs::create_dir_all(&disk).unwrap();
        std::os::unix::fs::symlink(&disk, rig.fx.home.join("Gossamr")).unwrap();
        let lower = rig.svc.plan("acme/webshop", "CA-1", "x").await.unwrap();
        let mixed = rig.svc.plan("Acme/WebShop", "CA-1", "x").await.unwrap();
        assert_eq!(lower.path, mixed.path);
        assert!(lower.path.starts_with(disk.canonicalize().unwrap()), "the real path, not the link: {}", lower.path.display());

        let run = rig.fx.core.queue_test_run(RunSpec { clone_path: mixed.path.clone(), ..rig.spec(3) }, Some(rig.fx.item("CA-1"))).await.unwrap();
        rig.svc.launch(&run.id).await.unwrap();
        let after = rig.get(&run).await;
        assert!(opened(&after), "{:?}", after.error);
        assert!(after.in_work_folder);
        assert_eq!(rig.get(&run).await.spec.clone_path, lower.path);
    }

    #[tokio::test]
    async fn a_launch_records_who_git_commits_as_inside_the_clone() {
        let rig = ready().await;
        std::fs::write(rig.clone.join(".fake-email"), "alf@acme.example\n").unwrap();
        std::fs::write(rig.clone.join(".fake-signingkey"), "ABC123\n").unwrap();
        let run = rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        assert!(opened(&run), "{:?}", run.error);
        let stored = rig.get(&run).await;
        assert_eq!((stored.commit_email.as_deref(), stored.signing_key.as_deref()), (Some("alf@acme.example"), Some("ABC123")));
        assert!(git_log(&rig).lines().any(|l| l.contains(&format!("-C {} ", rig.clone.display())) && l.ends_with("config --get user.email")), "{}", git_log(&rig));
    }

    #[tokio::test]
    async fn a_clone_where_git_has_no_address_leaves_the_run_without_one() {
        let rig = ready().await;
        let run = rig.svc.start_now(&rig.queued(1).await.id).await.unwrap();
        let stored = rig.get(&run).await;
        assert!(opened(&stored));
        assert_eq!((stored.commit_email, stored.signing_key), (None, None));
    }

    #[tokio::test]
    async fn settings_say_who_git_commits_as_inside_a_clone_and_whether_rules_pick_it_by_folder() {
        let rig = ready().await;
        std::fs::write(rig.fx.dir.join(".fake-global-email"), "alf@global.example\n").unwrap();
        let before = rig.svc.work_folder_git().await.unwrap();
        assert_eq!((before.global_email.as_deref(), before.owners[0].commit_email.as_deref(), before.include_if), (Some("alf@global.example"), None, false));
        std::fs::write(rig.clone.join(".fake-email"), "alf@acme.example\n").unwrap();
        std::fs::write(rig.fx.home.join(".fake-includeif"), "includeif.gitdir:~/Code/acme/.path ~/.gitconfig-acme\n").unwrap();
        let found = rig.svc.work_folder_git().await.unwrap();
        assert_eq!(found.owners.iter().map(|o| (o.owner.as_str(), o.commit_email.as_deref())).collect::<Vec<_>>(), vec![("acme", Some("alf@acme.example"))]);
        assert!(!found.include_if, "a clone already gets another address than the global one");
        let log = git_log(&rig);
        assert!(log.contains(&format!("-C {} --no-optional-locks config --get user.email", rig.clone.display())), "{log}");
        assert!(!log.contains(&format!("-C {} ", agents_root(&rig.svc.fresh_home().unwrap()).display())), "never ask git at the work folder itself: {log}");
        assert!(!log.contains("/Code"), "never ask about the person's own clones: {log}");
    }

    #[tokio::test]
    async fn revealing_the_work_folder_makes_it_when_it_is_missing_and_takes_no_path() {
        let rig = ready().await;
        let root = agents_root(&rig.svc.fresh_home().unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(rig.svc.make_work_folder().unwrap(), root);
        assert!(root.is_dir());
        assert_eq!(rig.svc.make_work_folder().unwrap(), root, "it is fine when the folder is already there");
    }
}

mod waiting {
    use super::*;
    use crate::domain::workstream::PauseReason;
    use crate::domain::Actor;

    impl Rig {
        /// Approved into workstream `ws` on `key`, and left queued.
        async fn queued_in(&self, n: u32, key: &str, ws: &str) -> Run {
            let spec = RunSpec { workstream: Some(ws.into()), ..self.spec(n) };
            self.fx.core.queue_test_run(spec, Some(self.fx.item(key))).await.unwrap()
        }

        async fn open_on(&self, key: &str) -> String {
            self.fx.core.open_workstream(&self.fx.scope, Some(self.fx.item(key)), None).await.unwrap().id
        }

        /// The run is over, so its slot is free.
        async fn finish(&self, run: &Run) {
            let mut done = self.get(run).await;
            done.state = RunState::Done;
            self.fx.core.save_run(&done).await.unwrap();
        }
    }

    #[tokio::test]
    async fn waiting_runs_start_oldest_first_up_to_the_cap_and_the_rest_wait_without_failing() {
        let rig = build(None, |s| s.with_cap(1)).await;
        rig.fx.add_item(2).await;
        let (a, b) = (rig.open_on("CA-1").await, rig.open_on("CA-2").await);
        let first = rig.queued_in(1, "CA-1", &a).await;
        let second = rig.queued_in(2, "CA-1", &a).await;
        let paused = rig.queued_in(3, "CA-2", &b).await;
        let loose = rig.queued(4).await;
        rig.fx.core.pause_workstream(&rig.fx.scope, &b, PauseReason::Person, Actor::Person).await.unwrap();

        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&first.id));
        assert!(opened(&rig.get(&first).await), "{:?}", rig.get(&first).await.error);
        for waiting in [&second, &paused, &loose] {
            assert_eq!(rig.get(waiting).await.state, RunState::Queued, "over the cap, paused or in no workstream: still queued");
        }
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "the cap is still full");
        assert_eq!(rig.get(&second).await.state, RunState::Queued, "never failed for the cap");

        rig.finish(&first).await;
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&second.id));
        rig.finish(&second).await;
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "a paused workstream's run is skipped");
        rig.fx.core.resume_workstream(&rig.fx.scope, &b).await.unwrap();
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&paused.id));
        assert_eq!(rig.get(&loose).await.state, RunState::Queued, "a run in no workstream is the person's to start");
        assert_eq!(rig.launches().await, 3);
    }

    #[tokio::test]
    async fn a_run_waits_on_its_own_connections_workstream_not_the_primary_s() {
        use crate::runs::rig::queued_in_a_workstream_of_the_second_account;
        let (rig, run, ws, second) = queued_in_a_workstream_of_the_second_account().await;
        rig.fx.core.pause_workstream(&second, &ws, PauseReason::Person, Actor::Person).await.unwrap();
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "its workstream is paused");
        assert_eq!(rig.get(&run).await.state, RunState::Queued);

        rig.fx.core.resume_workstream(&second, &ws).await.unwrap();
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&run.id));
    }

    #[tokio::test]
    async fn a_closed_workstream_s_run_waits_and_a_paused_one_starts_once_resumed() {
        let rig = ready().await;
        rig.fx.add_item(2).await;
        let (closed, paused) = (rig.open_on("CA-1").await, rig.open_on("CA-2").await);
        let in_closed = rig.queued_in(1, "CA-1", &closed).await;
        rig.fx.core.close_workstream(&rig.fx.scope, &closed).await.unwrap();
        let waiting = rig.queued_in(2, "CA-2", &paused).await;
        rig.fx.core.pause_workstream(&rig.fx.scope, &paused, PauseReason::Ceiling, Actor::Supervisor).await.unwrap();
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "closed, and paused");
        rig.fx.core.resume_workstream(&rig.fx.scope, &paused).await.unwrap();
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&waiting.id));
        assert_eq!(rig.get(&in_closed).await.state, RunState::Queued);
    }

    #[tokio::test]
    async fn a_run_an_earlier_release_queued_on_its_own_waits_for_the_person_through_the_tracker_rewriting_it() {
        let rig = ready().await;
        let ws = rig.open_on("CA-1").await;
        let old = rig.queued_in(1, "CA-1", &ws).await;
        rig.set(&old, |r| r.unapproved_auto_start = Some(serde_json::json!({ "rule": "investigate_triage", "afterRun": "r0" }))).await;
        assert!(rig.svc.launch_waiting().await.unwrap().is_empty());
        assert_eq!(rig.get(&old).await.state, RunState::Queued);
        assert!(rig.get(&old).await.unapproved_auto_start.is_some());
        assert!(opened(&rig.svc.start_now(&old.id).await.unwrap()), "the person can still start it");
    }

    #[tokio::test]
    async fn starting_an_unapproved_queued_run_over_the_cap_lets_it_launch_when_a_slot_frees() {
        let rig = build(None, |s| s.with_cap(1)).await;
        let busy = rig.queued(9).await;
        assert!(opened(&rig.svc.start_now(&busy.id).await.unwrap()), "{:?}", rig.svc.start_now(&busy.id).await.unwrap().error);
        let ws = rig.open_on("CA-1").await;
        let old = rig.queued_in(1, "CA-1", &ws).await;
        rig.set(&old, |r| r.unapproved_auto_start = Some(serde_json::json!({ "rule": "investigate_triage", "afterRun": "r0" }))).await;
        let waiting = rig.svc.start_now(&old.id).await.unwrap();
        assert_eq!(waiting.state, RunState::Queued);
        assert!(waiting.slot_wait_since.is_some());
        assert!(waiting.unapproved_auto_start.is_none(), "starting it is the person's approval");
        rig.finish(&busy).await;
        assert_eq!(rig.svc.launch_waiting().await.unwrap(), std::slice::from_ref(&old.id));
    }
}


#[tokio::test]
async fn a_run_over_the_cap_says_how_many_agents_run_against_the_limit_and_one_behind_it_says_it_waits_its_turn() {
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let older = rig.queued(2).await;
    rig.svc.launch(&older.id).await.unwrap();
    assert_eq!(rig.get(&older).await.queue_reason.as_deref(), Some("Waits for a slot: 1 agent is running, as many as Settings allows"));
    rig.set(&first, |r| r.state = RunState::Done).await;
    let newer = rig.queued(3).await;
    let noted = rig.svc.note_slot_wait(&newer.id).await.unwrap();
    assert_eq!(noted.queue_reason.as_deref(), Some(crate::runs::service::BEHIND_EARLIER));
    rig.svc.launch_waiting().await.unwrap();
    let started = rig.get(&older).await;
    assert!(opened(&started) && started.queue_reason.is_none(), "a start clears the reason");
}

#[test]
fn the_cap_reason_reads_naturally_at_the_limit_and_over_it() {
    use crate::runs::service::at_the_cap;
    assert_eq!(at_the_cap(5, 5), "Waits for a slot: 5 agents are running, as many as Settings allows");
    assert_eq!(at_the_cap(4, 3), "Waits for a slot: 4 agents are running, and Settings allows 3");
    assert_eq!(at_the_cap(1, 1), "Waits for a slot: 1 agent is running, as many as Settings allows");
    assert_eq!(at_the_cap(0, 0), "Waits for a slot: Settings allows no agents to run");
}

/// The run once `done` says it is, polled, or a panic naming `what`.
async fn until_run(rig: &Rig, run: &Run, what: &str, done: impl Fn(&Run) -> bool) -> Run {
    let found = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let now = rig.fx.core.shown(rig.get(run).await);
            if done(&now) {
                return now;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    found.await.unwrap_or_else(|_| panic!("{what}"))
}

#[tokio::test]
async fn pips_start_returns_at_once_while_an_action_holds_the_launch_lock_and_the_run_says_why_it_waits() {
    use crate::agent::AgentDriver;
    let rig = ready().await;
    let held = rig.svc.launching_lock().lock().await;
    let queued = rig.queued(1).await;
    let begun = tokio::time::timeout(std::time::Duration::from_secs(2), rig.svc.clone().begin(queued.id.clone())).await;
    let begun = begun.expect("Pip's start does not wait for the lock").unwrap();
    assert_eq!(begun.state, RunState::Queued);
    assert_eq!(begun.queue_reason.as_deref(), Some(crate::runs::service::BEHIND_AN_ACTION), "Pip is told why it waits");
    let shown = until_run(&rig, &queued, "the page reads why it waits", |r| r.queue_reason.is_some()).await;
    assert_eq!(shown.queue_reason.as_deref(), Some(crate::runs::service::BEHIND_AN_ACTION), "what holds the lock is no start");
    assert_eq!(rig.get(&queued).await.queue_reason, None, "only shown: nothing wrote its row without the lock");
    drop(held);
    let started = until_run(&rig, &queued, "it starts once the lock is free", |r| opened(r) || !RunState::UNFINISHED.contains(&r.state)).await;
    assert!(opened(&started), "{:?} {:?}", started.state, started.error);
    assert_eq!(started.queue_reason, None);
}

#[tokio::test]
async fn pips_start_while_the_lock_is_held_and_the_cap_is_full_says_it_waits_for_a_slot() {
    use crate::agent::AgentDriver;
    let rig = build(None, |s| s.with_cap(1)).await;
    let first = rig.queued(1).await;
    rig.svc.launch(&first.id).await.unwrap();
    let held = rig.svc.launching_lock().lock().await;
    let queued = rig.queued(2).await;
    let begun = tokio::time::timeout(std::time::Duration::from_secs(2), rig.svc.clone().begin(queued.id.clone())).await;
    let begun = begun.expect("Pip's start does not wait for the lock").unwrap();
    assert_eq!(begun.queue_reason.as_deref(), Some("Waits for a slot: 1 agent is running, as many as Settings allows"));
    drop(held);
    let waiting = until_run(&rig, &queued, "the launch marks it waiting for a slot", |r| r.slot_wait_since.is_some()).await;
    assert_eq!(waiting.queue_reason, begun.queue_reason, "the card says what Pip was told");
}
