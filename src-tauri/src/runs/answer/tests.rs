use super::*;
use crate::runs::rig::{ready, Rig};
use crate::runs::service::Timing;
use crate::runs::testing::{Resume, ResumeCall};
use std::time::Duration;

const FAST: Timing = Timing { recover_window: Duration::from_millis(300), worktree_grace: Duration::from_millis(300), poll: Duration::from_millis(10), stop_wait: Duration::from_millis(100), stop_settle: Duration::ZERO, rm_wait: Duration::from_millis(5) };

async fn asking() -> (Rig, Run) {
    let (rig, run, _) = asking_in(false).await;
    (rig, run)
}

/// A run asking a question; with `workstream`, one in a workstream opened on its ticket, whose id comes back too.
async fn asking_in(workstream: bool) -> (Rig, Run, Option<String>) {
    let mut rig = ready().await;
    rig.svc = std::sync::Arc::new(std::sync::Arc::into_inner(rig.svc).expect("sole owner").with_timing(FAST));
    let (run, ws) = if workstream {
        let (run, ws) = rig.launched_in_workstream(1).await;
        (run, Some(ws))
    } else {
        (rig.launched(1).await, None)
    };
    rig.job(run.short_id.as_ref().unwrap(), |j| j.suggested_reply = Some("Yes, go ahead".into()));
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.pid = None;
    });
    rig.poll().await;
    let run = rig.get(&run).await;
    assert_eq!(run.state, RunState::NeedsAnswer);
    (rig, run, ws)
}

#[tokio::test]
async fn an_answer_to_a_workstream_run_is_recorded_by_its_length_only_and_a_refused_one_is_not() {
    let (rig, run, ws) = asking_in(true).await;
    let ws = ws.unwrap();
    assert!(rig.svc.answer(&run.id, &"x".repeat(MAX_ANSWER_CHARS + 1)).await.is_err());
    assert!(rig.run_actions(&ws).await.is_empty());
    rig.svc.answer(&run.id, "Use the staging database.").await.unwrap();
    let actions = rig.run_actions(&ws).await;
    assert_eq!(actions, [("run_answered".to_string(), Some(run.id.clone()), Some("25".to_string()))]);
    let events = rig.fx.core.workstream_events(&rig.fx.scope, &ws).await.unwrap();
    assert!(events.iter().all(|e| !format!("{e:?}").contains("staging")), "the answer's text stays with the run");
}

#[tokio::test]
async fn answering_a_run_answers_what_pip_asked_you_about_it_but_not_an_older_question_or_when_pip_answers() {
    let (rig, run, ws) = asking_in(true).await;
    let ws = ws.unwrap();
    let pip_ask = || async { rig.fx.core.workstream(&rig.fx.scope, &ws).await.unwrap().unwrap().pip_ask };
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "R1 asks which database to use. What should I tell it?").await.unwrap();
    rig.svc.answer(&run.id, "Use the staging database.").await.unwrap();
    assert_eq!(pip_ask().await, None, "Pip passed on the run's question, so your answer to the run answers it");
    let cleared: Vec<_> = rig.fx.core.workstream_events(&rig.fx.scope, &ws).await.unwrap().into_iter().filter(|e| e.action == "pip_ask_cleared").map(|e| (e.actor, e.run_id, e.detail)).collect();
    assert_eq!(cleared, [(Actor::Person, Some(run.id.clone()), Some("answered".to_string()))]);

    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "Shall I open a pull request after?").await.unwrap();
    let run = rig.set(&run, |r| {
        r.state = RunState::NeedsAnswer;
        r.last_progress_at = Utc::now() + chrono::Duration::minutes(1);
    }).await;
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.pid = None;
    });
    rig.svc.answer(&run.id, "Yes.").await.unwrap();
    assert!(pip_ask().await.is_some(), "a question Pip asked before the run began asking is about something else");

    let run = rig.set(&run, |r| r.state = RunState::NeedsAnswer).await;
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.pid = None;
    });
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "R1 asks again. What should I tell it?").await.unwrap();
    rig.svc.answer_as(&run.id, "No.", Actor::Pip).await.unwrap();
    assert!(pip_ask().await.is_some(), "Pip's own answer leaves its question to you for Pip to settle");
}

fn resumes(rig: &Rig) -> Vec<ResumeCall> {
    rig.cli.0.lock().unwrap().resumes.clone()
}

#[tokio::test]
async fn an_answer_stops_the_session_then_wakes_it_with_nothing_but_the_message() {
    let (rig, run) = asking().await;
    assert_eq!(run.suggested_reply.as_deref(), Some("Yes, go ahead"));
    let id = run.short_id.clone().unwrap();
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    let answered = rig.svc.answer(&run.id, "  Use the staging database.\n").await.unwrap();

    assert_eq!((answered.state, answered.short_id.as_ref(), answered.needs, answered.suggested_reply, answered.error, answered.ended_at), (RunState::Working, Some(&id), None, None, None, None));
    {
        let cli = rig.cli.0.lock().unwrap();
        assert_eq!(cli.calls, [format!("stop:{id}"), format!("resume:{id}")]);
        assert_eq!(cli.resumes, [ResumeCall { session_id: run.session_id.clone().unwrap(), message: format!("{REMINDER}\n\nUse the staging database."), cwd: Some(run.expected_worktree.clone()) }]);
        assert!(cli.launches.len() == 1, "no second launch");
    }
    assert!(rig.svc.index.live().iter().any(|e| e.run_id == run.id), "the run counts as running again");
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(events.last().map(|e| e.text.as_str()), Some("You answered"));
    assert!(events.iter().all(|e| !e.text.contains("staging") && e.detail.as_deref().is_none_or(|d| !d.contains("staging"))), "the answer itself isn't logged");
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "the tracker carries on with the same run");
}

#[tokio::test]
async fn without_a_worktree_on_disk_the_session_is_woken_from_the_clone() {
    let (rig, run) = asking().await;
    rig.svc.answer(&run.id, "Yes").await.unwrap();
    assert_eq!(resumes(&rig)[0].cwd.as_deref(), Some(run.spec.clone_path.as_path()));
}

#[tokio::test]
async fn the_agents_own_words_come_with_the_reminder_whatever_the_answer_says() {
    let (rig, run) = asking().await;
    rig.svc.answer(&run.id, "-n --flag").await.unwrap();
    let sent = &resumes(&rig)[0].message;
    assert!(sent.starts_with(REMINDER) && sent.ends_with("\n\n-n --flag"));
}

#[tokio::test]
async fn only_a_question_is_answered() {
    let (rig, run) = asking().await;
    for (state, said) in [(RunState::NeedsPermission, "in Terminal"), (RunState::SystemBlocked, "sign in"), (RunState::Working, "working"), (RunState::Done, "done"), (RunState::Stopped, "stopped"), (RunState::Unknown, "unknown")] {
        rig.set(&run, |r| r.state = state).await;
        let why = rig.svc.answer(&run.id, "Yes").await.unwrap_err().to_string();
        assert!(why.contains(said) || why.contains("isn't waiting"), "{state:?}: {why}");
    }
    assert!(resumes(&rig).is_empty() && rig.cli.0.lock().unwrap().stops.is_empty());
}

#[tokio::test]
async fn an_answer_is_one_to_four_thousand_characters_of_text() {
    let (rig, run) = asking().await;
    for bad in ["", "   \n", "nul\0byte", &"x".repeat(MAX_ANSWER_CHARS + 1)] {
        assert!(rig.svc.answer(&run.id, bad).await.is_err());
    }
    assert!(rig.cli.0.lock().unwrap().calls.is_empty() && rig.get(&run).await.state == RunState::NeedsAnswer);
    rig.svc.answer(&run.id, &"é".repeat(MAX_ANSWER_CHARS)).await.unwrap();
}

#[tokio::test]
async fn a_session_that_has_moved_on_is_left_running() {
    let (rig, run) = asking().await;
    rig.session(&run, |e| {
        e.state = Some("working".into());
        e.pid = Some(4242);
    });
    assert!(rig.svc.answer(&run.id, "Yes").await.unwrap_err().to_string().contains("any more"));
    assert!(rig.cli.0.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn a_failed_stop_changes_nothing() {
    let (rig, run) = asking().await;
    rig.cli.with(|s| s.stop_fails = true);
    assert!(rig.svc.answer(&run.id, "Yes").await.is_err());
    assert!(resumes(&rig).is_empty());
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.unsent_answer), (RunState::NeedsAnswer, None));
    assert!(rig.svc.index.live().iter().any(|e| e.run_id == run.id));
}

#[tokio::test]
async fn a_failed_resume_leaves_the_run_stopped_with_the_answer_kept() {
    let (rig, run) = asking().await;
    rig.cli.with(|s| s.resume = Resume::Exits);
    let why = rig.svc.answer(&run.id, "Use staging").await.unwrap_err().to_string();
    assert!(why.contains("kept"), "{why}");
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.unsent_answer.as_deref()), (RunState::Stopped, Some("Use staging")));
    assert!(after.error.as_deref().is_some_and(|e| e.contains("Couldn't wake")));
    assert!(rig.svc.index.live().is_empty());
}

#[tokio::test]
async fn an_app_that_quits_between_the_stop_and_the_wake_keeps_the_answer() {
    let (rig, run) = asking().await;
    rig.cli.with(|s| s.resume = Resume::Hangs);
    let quit = tokio::time::timeout(Duration::from_millis(300), rig.svc.answer(&run.id, "Use staging")).await;
    assert!(quit.is_err(), "the wake was still waiting");
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.unsent_answer.as_deref()), (RunState::Stopped, Some("Use staging")));
    rig.cli.with(|s| s.resume = Resume::Wakes);
    assert_eq!(rig.svc.answer(&run.id, "Use staging").await.unwrap().state, RunState::Working);
}

#[tokio::test]
async fn an_answer_that_was_stopped_on_its_way_can_be_sent_again() {
    let (rig, run) = asking().await;
    rig.cli.with(|s| s.resume = Resume::Exits);
    rig.svc.answer(&run.id, "Use staging").await.unwrap_err();
    rig.cli.with(|s| s.resume = Resume::Wakes);
    let again = rig.svc.answer(&run.id, "Use staging, please").await.unwrap();
    assert_eq!((again.state, again.unsent_answer, again.error), (RunState::Working, None, None));
    let cli = rig.cli.0.lock().unwrap();
    assert_eq!(cli.stops.len(), 1, "the session is not stopped a second time");
    assert!(cli.resumes[1].message.ends_with("Use staging, please"));
}

/// A run asking a question, of `kind`.
async fn asking_as(kind: &str) -> (Rig, Run) {
    let mut rig = ready().await;
    rig.svc = std::sync::Arc::new(std::sync::Arc::into_inner(rig.svc).expect("sole owner").with_timing(FAST));
    let run = rig.launched_as(1, kind).await;
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.pid = None;
    });
    rig.poll().await;
    let run = rig.get(&run).await;
    assert_eq!(run.state, RunState::NeedsAnswer);
    (rig, run)
}

fn copy_state(rig: &Rig) -> Option<Option<String>> {
    let cli = rig.cli.0.lock().unwrap();
    cli.sessions.iter().find(|e| e.id.as_deref().is_some_and(|i| i.starts_with('c'))).map(|e| e.state.clone())
}

#[tokio::test]
async fn a_resume_that_starts_a_copy_of_a_build_stops_the_copy_and_keeps_the_run_stopped() {
    let (rig, run) = asking_as("build").await;
    rig.cli.with(|s| s.resume = Resume::Copies);
    let why = rig.svc.answer(&run.id, "Yes").await.unwrap_err().to_string();
    assert!(why.contains("started a copy") && why.contains("was stopped") && !why.contains("read-only"), "{why}");
    assert_eq!(copy_state(&rig), Some(Some("stopped".into())));
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.unsent_answer.as_deref()), (RunState::Stopped, Some("Yes")));
    let copies: Vec<_> = after.earlier_sessions.iter().map(|e| (e.short_id.as_str(), e.removed)).collect();
    assert!(matches!(copies.as_slice(), [(copy, false)] if copy.starts_with('c')), "the copy is remembered so it is never taken for another run's session: {copies:?}");
    assert!(rig.svc.index.live().iter().all(|e| e.run_id != run.id), "a stopped run is not live in the index");
}

#[tokio::test]
async fn a_session_that_never_shows_as_stopped_is_not_woken() {
    let (rig, run) = asking().await;
    rig.cli.with(|s| s.stop_lingers = true);
    let why = rig.svc.answer(&run.id, "Yes").await.unwrap_err().to_string();
    assert!(why.contains("didn't show as stopped"), "{why}");
    assert!(resumes(&rig).is_empty());
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.unsent_answer.as_deref()), (RunState::Stopped, Some("Yes")));
}

#[tokio::test]
async fn an_answer_to_a_run_on_the_second_login_stops_and_wakes_it_through_that_logins_claude_only() {
    let rig = ready().await;
    let (svc, second, run) = crate::runs::rig::working_on_second_login(&rig, false).await;
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    second.with(|s| {
        s.sessions[0].state = Some("blocked".into());
        s.sessions[0].pid = None;
    });
    rig.set(&run, |r| r.state = RunState::NeedsAnswer).await;

    let answered = svc.answer(&run.id, "Use staging.").await.unwrap();
    assert_eq!(answered.state, RunState::Working);
    assert_eq!(second.0.lock().unwrap().calls, ["stop:abc12345", "resume:abc12345"]);
    assert!(rig.cli.0.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn a_persons_answer_to_a_run_on_a_login_that_is_off_is_refused_and_nothing_is_kept() {
    let rig = ready().await;
    let (svc, second, login) = crate::runs::rig::with_login_switch(&rig.fx, &rig.cli, "claude_2");
    let run = crate::runs::rig::start_on_second_login(&rig, &svc, &second).await;
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    second.with(|s| {
        s.sessions[0].state = Some("blocked".into());
        s.sessions[0].pid = None;
    });
    rig.set(&run, |r| r.state = RunState::NeedsAnswer).await;

    let err = svc.answer(&run.id, "Use staging.").await.unwrap_err();
    assert!(err.to_string().contains("stays in the box"), "{err}");
    assert_eq!(rig.fx.core.run_message(&run.id).await.unwrap(), None);
    assert!(second.0.lock().unwrap().calls.is_empty() && rig.cli.0.lock().unwrap().calls.is_empty());

    login.set_off(None);
    svc.answer(&run.id, "Use staging.").await.unwrap();
    assert_eq!(second.0.lock().unwrap().calls, ["stop:abc12345", "resume:abc12345"]);
}

#[tokio::test]
async fn a_persons_message_kept_while_the_login_is_off_is_sent_and_recorded_as_theirs_even_in_a_paused_workstream() {
    use crate::domain::workstream::PauseReason;
    let rig = ready().await;
    let (svc, second, login) = crate::runs::rig::with_login_switch(&rig.fx, &rig.cli, "claude_2");
    let run = crate::runs::rig::start_on_second_login(&rig, &svc, &second).await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
    let run = rig.set(&run, |r| r.spec.workstream = Some(ws.clone())).await;
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    second.with(|s| {
        s.sessions[0].state = Some("blocked".into());
        s.sessions[0].pid = None;
    });
    rig.set(&run, |r| r.state = RunState::NeedsAnswer).await;
    svc.message_agent(&run.id, "Use staging.", Actor::Person).await.unwrap();
    rig.fx.core.pause_workstream(&rig.fx.scope, &ws, PauseReason::Person, Actor::Person).await.unwrap();

    login.set_off(None);
    svc.deliver_queued().await;

    assert_eq!(second.0.lock().unwrap().calls, ["stop:abc12345", "resume:abc12345"]);
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert!(events.iter().any(|e| e.kind == "answered" && e.text == "You answered"), "{events:?}");
    let audit = rig.fx.core.workstream_events(&rig.fx.scope, &ws).await.unwrap();
    assert!(audit.iter().any(|e| e.action == "run_answered" && e.actor == Actor::Person));
    assert!(!audit.iter().any(|e| e.action == "run_answered" && e.actor == Actor::Pip));
}

#[tokio::test]
async fn a_persons_message_waiting_for_the_login_is_not_replaced_by_pips() {
    let rig = ready().await;
    let (svc, second, login) = crate::runs::rig::with_login_switch(&rig.fx, &rig.cli, "claude_2");
    let run = crate::runs::rig::start_on_second_login(&rig, &svc, &second).await;
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    second.with(|s| {
        s.sessions[0].state = Some("blocked".into());
        s.sessions[0].pid = None;
    });
    rig.set(&run, |r| r.state = RunState::NeedsAnswer).await;
    svc.message_agent(&run.id, "Use staging.", Actor::Person).await.unwrap();

    assert!(svc.message_agent(&run.id, "Use production.", Actor::Pip).await.is_err());
    assert_eq!(rig.fx.core.run_message(&run.id).await.unwrap().as_deref(), Some("Use staging."));

    login.set_off(None);
    svc.deliver_queued().await;
    assert_eq!(second.0.lock().unwrap().calls, ["stop:abc12345", "resume:abc12345"]);
    assert_eq!(rig.fx.core.run_message(&run.id).await.unwrap(), None);
}
