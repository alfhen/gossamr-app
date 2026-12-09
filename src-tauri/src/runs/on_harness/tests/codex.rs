//! Codex runs on the harness: H10's list with the mock standing in for Codex, served under the `codex` driver's name
//! so the app opens it as it opens Codex; the one-time stop of the old `codex exec` path; the protocol check; and Codex's
//! approvals.

use std::time::Duration;

use harness::driver::{Capabilities, Command, Launch, Link as AgentLink, OpenError};
use harness::event::FailKind;
use tokio::sync::mpsc;

use super::*;
use crate::connections::Driver;
use crate::domain::RunFailure;

/// The app on `served`, with every instance on Codex.
async fn on_codex_of(served: &Served, cap: usize) -> Rig {
    on_harness_tuned(served, "claude", cap, CATCH_UP_TAKES_UP_TO, Duration::ZERO, crate::runs::rig::driven(Driver::Codex)).await
}

/// A harness that serves the mock playing `script` as `codex`, with `limit` turns at once, a home and a git; and the
/// app on it, with every instance on Codex and `cap` agents at once.
async fn on_codex(script: &str, limit: usize, cap: usize) -> (tempfile::TempDir, Served, Git, Rig) {
    let (repo, setup, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_as(script, limit, setup, "codex");
    let rig = on_codex_of(&served, cap).await;
    (repo, served, git, rig)
}

/// What the harness knows of the machine in `git`'s temp repo, again, for a harness started after a shutdown.
fn setup_of(git: &Git) -> harness::work::Setup {
    let data = git.home.parent().unwrap().join("data");
    harness::work::Setup::new(Some(git.home.clone()), data).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()))
}

#[test]
fn a_codex_run_opens_on_the_harnesss_codex_driver_and_the_mock_stands_in_for_it_in_a_debug_build() {
    assert_eq!((provider_for("claude", Driver::Codex), provider_for("claude", Driver::Claude)), ("codex".to_owned(), "claude".to_owned()));
    assert_eq!(provider_for(MOCK, Driver::Codex), MOCK);
}

#[test]
fn a_codex_open_names_the_driver_its_login_and_a_chosen_model_and_no_effort() {
    let run = Run::queued("r1".into(), "p1".into(), "c1".into(), None, crate::domain::fixtures::run_spec(), chrono::Utc::now());
    let Op::Open { provider, cwd, repo, branch, model, effort, login, locked, .. } = open_op(&run, "codex", Some("gpt-5.5".into()), Some("~/.codex-work".into()), AgentPermissions::Auto) else { unreachable!() };
    assert_eq!((provider.as_str(), cwd, repo, branch), ("codex", None, Some(run.spec.repo.clone()), Some(run.spec.name.clone())), "in a worktree on the run's branch");
    assert_eq!((model.as_deref(), effort, login.as_deref(), locked), (Some("gpt-5.5"), None, Some("~/.codex-work"), false));
}

#[tokio::test]
async fn a_codex_run_opens_a_session_on_codex_in_a_worktree_sends_its_brief_and_reads_done() {
    let (_repo, served, git, rig) = on_codex(TWO_TURNS, 4, 6).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().expect("the run is its session");
    let listed = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).expect("listed");
    assert_eq!(listed["provider"], "codex");
    assert!(git.worktree(&done.spec.name).is_dir(), "in the worktree the harness made");
    assert!(prompted(&served, &session, &first_prompt(&done)).await, "the brief alone: the harness adds the guard");
    assert!(rig.cli.0.lock().unwrap().calls.is_empty(), "nothing of Claude's own CLI");
    assert_eq!(done.last_detail.as_deref(), Some("First."));
    // Codex's own sandbox setting decides what it may do: the run shows no mode of Gossamr's, now or after a change.
    assert_eq!(done.agent_permissions, None);
    rig.svc.set_settings(crate::config::AgentSettings { permissions: AgentPermissions::Ask, ..rig.svc.settings() }).unwrap();
    rig.svc.message_agent(&run.id, "Once more.", crate::domain::Actor::Person).await.unwrap();
    let again = until_detail(&rig, &run, "Back again.").await;
    assert_eq!(again.agent_permissions, None);
    let rows = rig.fx.core.run_events(&run.id).await.unwrap();
    assert!(!rows.iter().any(|row| row.text == crate::runs::link::NOW_ASK), "no line says it moved to Ask");
}

#[tokio::test]
async fn a_codex_run_takes_your_answer_a_later_message_wakes_it_and_a_stop_reads_stopped_once_closed() {
    let (_repo, _served, _git, rig) = on_codex(ASKS, 4, 6).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsAnswer).await;
    assert_eq!(asking.needs.as_deref(), Some("Which colour should the button be?"));
    rig.svc.answer(&run.id, "Blue").await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.last_detail.as_deref(), Some("Blue it is."));
    let (_, how) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Pip).await.unwrap();
    assert_eq!(how, crate::runs::message::Delivery::Queued);
    until_state(&rig, &run, RunState::Working).await;
    rig.svc.stop(&run.id).await.unwrap();
    until_state(&rig, &run, RunState::Stopped).await;
}

#[tokio::test]
async fn a_codex_run_a_harness_restart_cut_carries_on_where_it_was() {
    let (_repo, mut served, git, rig) = on_codex(BUILDS_ON, 4, 6).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    served.shut_down().await;
    let mock: Arc<dyn harness::driver::Driver> = Arc::new(served.mock());
    served.serve_drivers(vec![("codex".into(), mock)], 4, || setup_of(&git)).await;
    let cut = until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    assert_eq!(cut.state, RunState::Stopped);
    rig.svc.carry_on_after_restart().await;
    let going = until_detail(&rig, &run, "Back on the build.").await;
    assert_eq!(going.state, RunState::Working);
    assert!(prompted(&served, &cut.harness_session.unwrap(), CARRY_ON).await, "the carry on reached the agent");
}

#[tokio::test]
async fn clean_up_of_a_codex_run_with_unpushed_work_is_refused_with_the_harnesss_reason_and_keeps_the_work() {
    let (_repo, _served, git, rig) = on_codex(FINISHES, 4, 6).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let worktree = git.worktree(&done.spec.name);
    std::fs::write(worktree.join("FIX"), "fixed\n").unwrap();
    git.run(&worktree, &["add", "FIX"]);
    git.run(&worktree, &["commit", "--quiet", "-m", "the fix"]);
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(!message.is_empty(), "the harness says why");
    assert!(worktree.join("FIX").is_file(), "the work stays");
}

#[tokio::test]
async fn codex_runs_wait_for_a_slot_in_the_apps_queue_and_at_the_harnesss_limit() {
    let (_repo, served, _git, rig) = on_codex(ASKS, 4, 1).await;
    let first = rig.launched(1).await;
    until_state(&rig, &first, RunState::NeedsAnswer).await;
    let second = rig.get(&rig.launched(2).await).await;
    assert_eq!((second.state, second.harness_session.is_none()), (RunState::Queued, true), "the app's own cap holds");
    assert_eq!(sessions(&served).await.len(), 1);

    let (_repo, _served, _git, rig) = on_codex(WORKS_LONG, 1, 6).await;
    let first = rig.launched(1).await;
    until_state(&rig, &first, RunState::Working).await;
    let second = rig.launched(2).await;
    assert_eq!(until_detail(&rig, &second, crate::runs::consumer::SLOT_WAIT).await.state, RunState::Launching, "it waits at the harness");
    rig.svc.stop(&first.id).await.unwrap();
    until_state(&rig, &second, RunState::Working).await;
}

#[tokio::test]
async fn a_codex_run_handed_over_resumes_in_terminal_with_codex_resume_and_takes_a_message_only_once_you_took_it_back() {
    let (_repo, served, _git, rig) = on_codex(TWO_TURNS, 4, 6).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    let provider = rig.fx.core.session_run(&session).await.unwrap().unwrap().1.provider_session.unwrap();
    let command = rig.svc.resume_command(&run.id).await.unwrap();
    assert!(command.ends_with(&format!(" 'resume' '{provider}'")), "Codex's own resume, by thread: {command}");
    let opened = rig.opened.0.lock().unwrap().last().cloned().expect("Terminal opened");
    assert!(std::fs::read_to_string(opened).unwrap().contains(&format!("' resume {provider}\n")), "Terminal runs it too");
    let refused = rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::message::HANDED_OVER_ASK, "nothing resumes it until you say you took it back");
    assert!(!sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true));
    rig.svc.take_back(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Back again.").await;
}

const ASKS_FOR_A_ROOT: &str = r#"{"prompt": null}
{"permission": {"kind": "file_change", "tool": "file_change", "input": {"changes": [{"path": "/w/a.txt", "kind": {"type": "add"}, "diff": "a\n"}], "grantRoot": "/w", "reason": null}}}
{"permission": {"kind": "file_change", "tool": "file_change", "input": {"grantRoot": null, "reason": null}}}
{"permission": {"kind": "file_change", "tool": "file_change", "input": {"changes": [{"path": "/w/b.txt", "kind": {"type": "update", "move_path": null}, "diff": "@@ -1 +1 @@\n-a\n+b\n"}], "grantRoot": null, "reason": null}}}
{"say": "Went on after the answers."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn permission_a_codex_change_that_asks_for_a_folder_or_hides_its_changes_takes_only_a_deny_and_says_why_and_one_without_takes_an_allow() {
    let (_repo, served, _git, rig) = on_codex(ASKS_FOR_A_ROOT, 4, 6).await;
    let run = rig.launched(1).await;
    let root = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].clone();
    assert!(root.deny_only && root.why.as_deref().is_some_and(|why| why.starts_with("asks to write under /w for the rest of the session")), "{root:?}");
    let shown = rig.fx.core.shown(rig.get(&run).await).permissions[0].clone();
    assert_eq!((shown.deny_only, shown.why.as_deref()), (true, root.why.as_deref()), "the page's copy says the same");
    let refused = refused(&rig, &run, &root.id, Decision::Allow).await;
    assert!(refused.contains("can only be denied"), "{refused}");
    rig.svc.answer_permission(&run.id, &root.id, Decision::Deny).await.unwrap();

    let hidden = until_detail_or_permission(&rig, &run, &root.id).await;
    let hidden = rig.get(&run).await.permissions.into_iter().find(|open| open.id == hidden).expect("the second request");
    assert!(hidden.deny_only && hidden.why.as_deref().is_some_and(|why| why.starts_with("names changes the agent never showed")), "{hidden:?}");
    assert!(refused_allow(&rig, &run, &hidden.id).await);
    rig.svc.answer_permission(&run.id, &hidden.id, Decision::Deny).await.unwrap();

    let plain = until_detail_or_permission(&rig, &run, &hidden.id).await;
    let plain = rig.get(&run).await.permissions.into_iter().find(|open| open.id == plain).expect("the third request");
    assert!(!plain.deny_only && plain.why.is_none(), "a change that names no folder and shows its changes: {plain:?}");
    assert_eq!(plain.input["changes"][0]["path"], "/w/b.txt", "its paths and diff, for the page to show");
    rig.svc.answer_permission(&run.id, &plain.id, Decision::Allow).await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    let decisions: Vec<Decision> = answers(&served, &done).await.into_iter().map(|(_, decision, _)| decision).collect();
    assert_eq!(decisions, [Decision::Deny, Decision::Deny, Decision::Allow]);
}

async fn refused_allow(rig: &Rig, run: &Run, request: &str) -> bool {
    refused(rig, run, request, Decision::Allow).await.contains("can only be denied")
}

/// When a Codex fails the harness's protocol check: at the start of a session, in the middle of a turn, or at a resume.
#[derive(Clone, Copy, PartialEq)]
enum Fails {
    AtStart,
    /// Once its process runs, before its thread starts, as when the `initialize` answer names no version.
    BeforeThread,
    InTurn,
    AtResume,
}

/// A Codex the harness's protocol check refuses, `when` it says.
struct Unsupported(Fails);

const NO_TURN_START: &str = "this Codex version is not supported: it has no turn/start";
const NO_VERSION: &str = "this Codex version is not supported: its initialize answer names no version";
const THREAD: &str = "019a0000-0000-7000-8000-000000000001";

impl harness::driver::Driver for Unsupported {
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn open(&self, launch: Launch) -> std::result::Result<AgentLink, OpenError> {
        if self.0 == Fails::AtStart || (self.0 == Fails::AtResume && launch.resume.is_some()) {
            return Err(OpenError { kind: FailKind::VersionNotSupported, message: NO_TURN_START.into() });
        }
        let (commands, mut asked) = mpsc::unbounded_channel();
        let (output, said) = mpsc::unbounded_channel();
        if self.0 == Fails::BeforeThread {
            let _ = output.send(Body::Failed { kind: FailKind::VersionNotSupported, reason: NO_VERSION.into(), resets_at: None });
            return Ok(AgentLink { commands, output: said, process: None, tree: None });
        }
        let _ = output.send(Body::Started { provider_session: THREAD.into(), resumed: launch.resume.is_some() });
        let fails = self.0 == Fails::InTurn;
        tokio::spawn(async move {
            while let Some(command) = asked.recv().await {
                match command {
                    Command::Prompt(_) => {
                        let _ = output.send(Body::TurnStarted);
                        if fails {
                            let _ = output.send(Body::Failed { kind: FailKind::VersionNotSupported, reason: NO_VERSION.into(), resets_at: None });
                            return;
                        }
                        let _ = output.send(Body::Text { text: "Done.".into() });
                        let _ = output.send(Body::TurnEnded { how: harness::event::TurnEnd::Done });
                    }
                    Command::Stop | Command::Kill => return,
                    _ => {}
                }
            }
        });
        Ok(AgentLink { commands, output: said, process: None, tree: None })
    }
}

/// The app on a harness whose `codex` fails the protocol check `when` it says, with Codex 0.180.0 installed as the
/// instance's last probe says.
async fn unsupported(when: Fails) -> (tempfile::TempDir, Served, Git, Rig) {
    let (repo, _, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_drivers(vec![("codex".into(), Arc::new(Unsupported(when)))], 4, || setup_of(&git)).await;
    let rig = on_codex_of(&served, 6).await;
    let probe = crate::probe::Snapshot { version: Some("0.180.0".into()), ..crate::probe::Snapshot::new(crate::probe::State::Ready, "Authenticated") };
    rig.fx.core.note_provider_answer(crate::connections::DEFAULT_CLAUDE, probe);
    (repo, served, git, rig)
}

fn says_not_supported(run: &Run, reason: &str) {
    assert_eq!((run.state, run.failure.clone()), (RunState::Failed, Some(RunFailure::VersionNotSupported { version: Some("0.180.0".into()) })));
    let error = run.error.clone().unwrap_or_default();
    assert!(error.starts_with(&format!("T{}", &reason[1..])), "the harness's words: {error}");
    assert!(error.contains("(Gossamr last saw Codex 0.180.0 installed)") && error.ends_with("Take over in Terminal to go on with it there."), "{error}");
}

#[tokio::test]
async fn a_codex_that_fails_the_protocol_check_at_the_start_fails_its_run_naming_the_version_and_take_over_opens_nothing_in_the_shared_clone() {
    let (_repo, _served, _git, rig) = unsupported(Fails::AtStart).await;
    let run = rig.launched(1).await;
    says_not_supported(&rig.get(&run).await, NO_TURN_START);
    assert!(rig.svc.message_agent(&run.id, "Go.", crate::domain::Actor::Person).await.is_err(), "nothing to message");
    let refused = rig.svc.take_over(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::control::NEVER_STARTED);
    assert!(rig.opened.0.lock().unwrap().is_empty(), "no Terminal, in the clone or anywhere");
}

#[tokio::test]
async fn a_codex_that_fails_the_protocol_check_before_its_thread_started_fails_its_run_and_take_over_opens_nothing() {
    let (_repo, _served, _git, rig) = unsupported(Fails::BeforeThread).await;
    let run = rig.launched(1).await;
    let failed = until_state(&rig, &run, RunState::Failed).await;
    says_not_supported(&failed, NO_VERSION);
    assert!(failed.harness_session.is_some(), "the harness opened a session");
    let refused = rig.svc.take_over(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::control::NEVER_STARTED);
    assert!(rig.opened.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_codex_that_fails_the_protocol_check_in_the_middle_of_a_turn_fails_its_run_naming_the_version_and_take_over_resumes_it_in_terminal() {
    let (_repo, _served, _git, rig) = unsupported(Fails::InTurn).await;
    let run = rig.launched(1).await;
    let failed = until_state(&rig, &run, RunState::Failed).await;
    says_not_supported(&failed, NO_VERSION);
    let notices = rig.notices.0.lock().unwrap().clone();
    assert!(notices.iter().any(|(id, why, _)| *id == run.id && *why == crate::runs::tracker::Attention::Failed), "Pip hears of it");
    // Once its session has closed, Terminal resumes the thread in its worktree.
    let session = failed.harness_session.clone().unwrap();
    let applied = rig.svc.harness.as_ref().unwrap().link.applied();
    let mut applied = applied;
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the session closed");
    rig.svc.take_over(&run.id).await.unwrap();
    let opened = rig.opened.0.lock().unwrap().last().cloned().expect("Terminal opened");
    assert!(std::fs::read_to_string(opened).unwrap().contains(&format!("' resume {THREAD}\n")));
    assert!(rig.get(&run).await.handed_over);
}

#[tokio::test]
async fn a_codex_that_fails_the_protocol_check_at_a_resume_fails_its_run_and_the_message_says_why() {
    let (_repo, mut served, git, rig) = unsupported(Fails::AtResume).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    served.shut_down().await;
    served.serve_drivers(vec![("codex".into(), Arc::new(Unsupported(Fails::AtResume)))], 4, || setup_of(&git)).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the restart closed it");
    let refused = rig.svc.message_agent(&run.id, "Once more.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert!(refused.contains("This Codex version is not supported") && refused.contains("Gossamr last saw Codex 0.180.0 installed"), "{refused}");
    says_not_supported(&rig.get(&run).await, NO_TURN_START);
}

/// A process of the test's own, in a group of its own as `codex exec` was started, and its start time.
fn old_codex() -> (std::process::Child, crate::domain::RunProcess) {
    use std::os::unix::process::CommandExt;
    let child = std::process::Command::new("/bin/sleep").arg("600").process_group(0).spawn().unwrap();
    let pid = child.id();
    let started = tokio::task::block_in_place(|| {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            if let Some(started) = harness::process::started_of(pid) {
                return started;
            }
            assert!(std::time::Instant::now() < deadline, "the process has a start time");
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    (child, crate::domain::RunProcess { pid, started })
}

fn gone(child: &mut std::process::Child) -> bool {
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_move_stops_each_codex_agent_the_old_path_has_going_by_its_stored_pid_and_start_time_once_and_marks_it_interrupted() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness_tuned(&served, MOCK, 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, crate::runs::rig::driven(Driver::Codex)).await;
    // Claude's runs moved a release before, which leaves Codex's to move.
    rig.fx.core.mark_harness_moved("claude").await.unwrap();
    let (mut live, process) = old_codex();
    let (mut reused, theirs) = old_codex();
    let going = rig.set(&old_path(&rig, 1, RunState::Working).await, |r| r.process = Some(process.clone())).await;
    // The pid is live, but its start time is not the one the run stored: the pid went to another process since.
    let stale = rig.set(&old_path(&rig, 2, RunState::NeedsPermission).await, |r| r.process = Some(crate::domain::RunProcess { started: theirs.started - 1, ..theirs.clone() })).await;
    let finished = rig.set(&old_path(&rig, 3, RunState::Done).await, |r| r.process = Some(theirs.clone())).await;

    rig.svc.move_to_harness().await;
    assert!(gone(&mut live), "the run's own codex exec was stopped");
    assert!(reused.try_wait().unwrap().is_none(), "a pid that is no longer the run's is never signalled");
    for run in [&going, &stale] {
        let moved = rig.get(run).await;
        assert_eq!((moved.state, moved.failure, moved.error.as_deref()), (RunState::Failed, Some(RunFailure::Interrupted), Some(INTERRUPTED)));
    }
    assert_eq!(rig.get(&finished).await.state, RunState::Done, "a run that is over is left alone");
    assert!(rig.fx.core.harness_moved("codex").await.unwrap());
    rig.set(&going, |r| r.state = RunState::Working).await;
    rig.svc.move_to_harness().await;
    assert_eq!(rig.get(&going).await.state, RunState::Working, "once");
    let _ = reused.kill();
    let _ = reused.wait();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_move_stops_a_codex_launch_a_quit_cut_before_it_stored_its_thread_by_the_process_its_folder_recorded() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness_tuned(&served, MOCK, 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, crate::runs::rig::driven(Driver::Codex)).await;
    rig.fx.core.mark_harness_moved("claude").await.unwrap();
    let (mut live, process) = old_codex();
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    // The old launch recorded its process and then waited for the thread id, which a quit cut.
    let folder = rig.fx.core.data_dir().join("agents/runs").join(&cut.id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("events-1.jsonl"), "").unwrap();
    std::fs::write(folder.join("process-1.json"), serde_json::json!({ "pid": process.pid, "started": process.started }).to_string()).unwrap();
    rig.svc.move_to_harness().await;
    assert!(gone(&mut live), "its codex exec was stopped");
    let after = rig.get(&cut).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(RunFailure::Interrupted)));
    assert!(rig.fx.core.harness_moved("codex").await.unwrap());
    assert!(!folder.exists(), "its folder goes once both moves are done");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_move_stops_a_codex_agent_on_record_by_its_pid_when_its_login_cant_be_read() {
    let served = Served::new(WORKS_LONG, 4);
    let tune = |mut svc: RunService| {
        svc.tools = Arc::new(super::Unreadable);
        svc
    };
    let rig = on_harness_tuned(&served, MOCK, 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, tune).await;
    rig.fx.core.mark_harness_moved("claude").await.unwrap();
    let (mut live, process) = old_codex();
    let (mut cut_live, cut_process) = old_codex();
    let going = rig.set(&old_path(&rig, 1, RunState::Working).await, |r| r.process = Some(process.clone())).await;
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(2), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    let folder = rig.fx.core.data_dir().join("agents/runs").join(&cut.id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("events-1.jsonl"), "").unwrap();
    std::fs::write(folder.join("process-1.json"), serde_json::json!({ "pid": cut_process.pid, "started": cut_process.started }).to_string()).unwrap();
    rig.svc.move_to_harness().await;
    assert!(gone(&mut live), "the codex exec its row recorded was stopped");
    assert!(gone(&mut cut_live), "and the one its folder recorded");
    for run in [&going, &cut] {
        let after = rig.get(run).await;
        assert_eq!((after.state, after.failure), (RunState::Failed, Some(RunFailure::Interrupted)));
    }
    assert!(rig.fx.core.harness_moved("codex").await.unwrap());
}

/// A toolchain source that knows no instance, as after the run's instance was removed.
struct Removed;

#[async_trait::async_trait]
impl crate::runs::toolchain::ToolchainSource for Removed {
    async fn get(&self) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        Err(crate::runs::toolchain::ToolchainError::UnknownInstance("gone".into()))
    }

    async fn for_instance(&self, id: &str) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        Err(crate::runs::toolchain::ToolchainError::UnknownInstance(id.into()))
    }

    async fn observe_instance(&self, id: &str) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        Err(crate::runs::toolchain::ToolchainError::UnknownInstance(id.into()))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_move_stops_a_live_codex_run_whose_instance_was_removed_by_its_stored_pid_and_start_time_in_codexs_own_pass() {
    let served = Served::new(WORKS_LONG, 4);
    let tune = |mut svc: RunService| {
        svc.tools = Arc::new(Removed);
        svc
    };
    let rig = on_harness_tuned(&served, MOCK, 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, tune).await;
    let (live, process) = old_codex();
    // Reaped as it goes, so the stop sees it gone.
    let reaped = std::thread::spawn(move || {
        let mut live = live;
        live.wait()
    });
    let (mut reused, theirs) = old_codex();
    let codex = rig.set(&old_path(&rig, 1, RunState::Working).await, |r| r.process = Some(process.clone())).await;
    let stale = rig.set(&old_path(&rig, 2, RunState::Working).await, |r| r.process = Some(crate::domain::RunProcess { started: theirs.started - 1, ..theirs.clone() })).await;
    let claude = old_path(&rig, 3, RunState::Working).await;
    // A later turn recorded its process in the run's folder and not in its row, as the old path's own stop read it.
    let (later, later_process) = old_codex();
    let later_reaped = std::thread::spawn(move || {
        let mut later = later;
        later.wait()
    });
    let in_folder = old_path(&rig, 4, RunState::Working).await;
    let folder = rig.fx.core.data_dir().join("agents/runs").join(&in_folder.id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("events-2.jsonl"), "").unwrap();
    std::fs::write(folder.join("process-2.json"), serde_json::json!({ "pid": later_process.pid, "started": later_process.started }).to_string()).unwrap();
    // Claude's pass is done already, so only Codex's runs: one with no process is Claude's, and left alone.
    rig.fx.core.mark_harness_moved("claude").await.unwrap();
    rig.svc.move_to_harness().await;
    let deadline = std::time::Instant::now() + WAIT;
    while !reaped.is_finished() {
        assert!(std::time::Instant::now() < deadline, "the run's codex exec was stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
    while !later_reaped.is_finished() {
        assert!(std::time::Instant::now() < deadline, "the later turn's codex exec, from its folder, was stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(reused.try_wait().unwrap().is_none(), "a pid that is no longer the run's is never signalled");
    for run in [&codex, &stale, &in_folder] {
        assert_eq!((rig.get(run).await.state, rig.get(run).await.failure), (RunState::Failed, Some(RunFailure::Interrupted)));
    }
    assert_eq!(rig.get(&claude).await.state, RunState::Working, "Claude's run is its own pass's");
    assert!(rig.fx.core.harness_moved("codex").await.unwrap());
    let _ = reused.kill();
    let _ = reused.wait();
}

/// A run as the app reads it after the move: its state, its failure and its reason.
type Read = (RunState, Option<RunFailure>, Option<String>);

/// Every state a run of the old path can be stored in.
const EVERY_STATE: [RunState; 10] = [
    RunState::Queued, RunState::Launching, RunState::Working, RunState::NeedsPermission, RunState::NeedsAnswer, RunState::SystemBlocked, RunState::Unknown, RunState::Stopped,
    RunState::Failed, RunState::Done,
];

/// What a run stored in `state` by the old path reads as once the move ran: one that could still be going is
/// interrupted, saying so (before your answer, if it waited on you), a queued one waits to start on the harness, and
/// one that is over stays as it was.
fn after_the_move(state: RunState) -> (RunState, Option<RunFailure>, Option<&'static str>) {
    match state {
        RunState::Queued => (RunState::Queued, None, None),
        RunState::NeedsAnswer => (RunState::Failed, Some(RunFailure::Interrupted), Some(INTERRUPTED_BEFORE_ANSWER)),
        RunState::Launching | RunState::Working | RunState::NeedsPermission | RunState::SystemBlocked | RunState::Unknown => (RunState::Failed, Some(RunFailure::Interrupted), Some(INTERRUPTED)),
        RunState::Failed => (RunState::Failed, Some(RunFailure::Other), Some("it failed before the move")),
        RunState::Stopped | RunState::Done => (state, None, None),
    }
}

/// Runs the old path stored in every state, with `process` for each that got a session; then the move, then each run as
/// the app reads it.
async fn every_state_after_the_move(rig: &Rig, process: Option<crate::domain::RunProcess>) -> Vec<(RunState, Read)> {
    let mut runs = Vec::new();
    for (n, state) in EVERY_STATE.into_iter().enumerate() {
        let queued = rig.fx.core.queue_test_run(rig.spec(n as u32 + 1), None).await.unwrap();
        let run = rig.set(&queued, |r| {
            r.state = state;
            if state != RunState::Queued {
                r.short_id = Some(crate::runs::cli::ShortId::parse(&format!("{:08x}", n + 1)).unwrap());
                r.process = process.clone();
            }
            if state == RunState::NeedsAnswer {
                r.needs = Some("Which colour?".into());
            }
            if state == RunState::Failed {
                (r.failure, r.error) = (Some(RunFailure::Other), Some("it failed before the move".into()));
            }
        })
        .await;
        runs.push((state, run));
    }
    rig.svc.move_to_harness().await;
    let mut read = Vec::new();
    for (state, run) in runs {
        let now = rig.get(&run).await;
        read.push((state, (now.state, now.failure, now.error)));
    }
    read
}

fn expected() -> Vec<(RunState, Read)> {
    EVERY_STATE.into_iter().map(|state| (state, after_the_move(state))).map(|(state, (to, failure, error))| (state, (to, failure, error.map(str::to_owned)))).collect()
}

#[tokio::test]
async fn an_app_sqlite_with_a_codex_run_of_the_old_path_in_every_state_reads_each_sensibly_after_the_move() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness_tuned(&served, MOCK, 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, crate::runs::rig::driven(Driver::Codex)).await;
    // A process the old path recorded that has gone since: its pid's start time is not this one.
    let gone = crate::domain::RunProcess { pid: std::process::id(), started: 1 };
    assert_eq!(every_state_after_the_move(&rig, Some(gone)).await, expected());
    assert!(rig.fx.core.harness_moved("codex").await.unwrap());
}

#[tokio::test]
async fn an_app_sqlite_with_a_claude_run_of_the_old_path_in_every_state_reads_each_sensibly_after_the_move() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    assert_eq!(every_state_after_the_move(&rig, None).await, expected());
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
    let stopped = rig.cli.0.lock().unwrap().stops.len();
    assert_eq!(stopped, 6, "the six that could still be going were stopped through the old path");
}

#[tokio::test]
async fn a_codex_that_fails_the_protocol_check_as_resume_here_takes_it_back_fails_the_run_and_says_why() {
    let (_repo, _served, _git, rig) = unsupported(Fails::AtResume).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    rig.svc.attach(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    let refused = rig.svc.take_back(&run.id).await.unwrap_err().to_string();
    assert!(refused.contains("This Codex version is not supported") && refused.contains("Gossamr last saw Codex 0.180.0 installed"), "{refused}");
    says_not_supported(&rig.get(&run).await, NO_TURN_START);
}
