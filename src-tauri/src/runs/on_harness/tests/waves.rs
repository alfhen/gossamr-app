//! H20's waves on the mock provider and the fake GitHub: an escalation waits for the person and their answer reaches the
//! agent; a harness restart leaves a wave interrupted and sends it nothing until "Resume wave"; and a workflow the agent
//! runs in the background ends in a turn it starts by itself, which the app reads.

use super::*;
use crate::domain::wave::{Wave, WaveState, RESUME_BLOCKED, RESUME_WAVE};
use crate::domain::ClonePlan;
use crate::runs::guard::{NOT_A_WAVE, WAVE_MERGES, WAVE_PUSHES};
use crate::runs::waves::WaveAction;
use crate::inbox::waves_testing::repo_files;

/// A wave Pip proposed and the person started, its agent opened on the harness.
async fn started_wave(rig: &Rig) -> (Run, Wave) {
    let fx = &rig.fx;
    repo_files(fx.github_routes.as_ref().unwrap(), true, true);
    let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1. Cart".into()], None, "Ready to build.").await.unwrap();
    let wave = fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap();
    let plan = ClonePlan { path: rig.clone.clone(), base: "main".into(), name: "wave-h1-0001".into() };
    let queued = fx.core.start_wave(&fx.scope, &wave, plan.clone()).await.unwrap();
    let again = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap();
    assert_eq!(again.id, queued.id, "a second start queues no second agent");
    (rig.svc.start_now(&queued.id).await.unwrap(), wave)
}

async fn wave_state(rig: &Rig, wave: &Wave) -> WaveState {
    rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().state
}

async fn prompts(served: &Served, session: &str) -> Vec<String> {
    let events: Vec<Event> = serde_json::from_value(served.client().await.call(Op::Events { session: session.into(), after: 0 }).await.unwrap()["events"].clone()).unwrap();
    events
        .into_iter()
        .filter_map(|e| match e.body {
            Body::Prompted { text } => Some(text),
            _ => None,
        })
        .collect()
}

const ESCALATES: &str = r#"{"capabilities": {"tool_call_limit_ms": 600000}}
{"prompt": null}
{"call": {"name": "ask", "input": {"question": "Build H2 before H1? I recommend yes: H1 needs its API."}}}
{"call": {"name": "result", "input": {"status": "done", "note": "Pull request 7 is open."}}}
{"say": "Building H2 first, as you said."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_waves_escalation_waits_for_you_and_your_answer_reaches_its_agent() {
    let served = Served::new(ESCALATES, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    assert!(run.spec.brief.contains("agent-pr-pipeline:run-wave") && run.spec.workstream.as_deref() == Some(wave.workstream.as_str()));
    let asking = until_state(&rig, &run, RunState::NeedsAnswer).await;
    println!("waits for you: {}", asking.needs.as_deref().unwrap_or_default());
    assert_eq!(asking.needs.as_deref(), Some("Build H2 before H1? I recommend yes: H1 needs its API."));
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Running, "a wave that asks is still running; its question is in Needs you");
    rig.svc.answer(&run.id, "Yes, H2 first.").await.unwrap();
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.last_detail.as_deref(), Some("Building H2 first, as you said."), "the agent went on with the answer");
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Done);
}

#[tokio::test]
async fn a_harness_restart_leaves_a_wave_interrupted_sends_it_nothing_and_resume_wave_sends_the_pipelines_resume() {
    let mut served = Served::new(BUILDS_ON, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    until_detail(&rig, &run, "Starting a long build.").await;
    served.shut_down().await;
    served.serve_again(4).await;
    let cut = until_detail(&rig, &run, crate::runs::consumer::CUT).await;
    let session = cut.harness_session.clone().unwrap();
    rig.svc.carry_on_after_restart().await;
    let sent = prompts(&served, &session).await;
    assert_eq!(sent.len(), 1, "only the brief: no carry on after the restart, {sent:?}");
    let rows = rig.fx.core.run_events(&run.id).await.unwrap();
    assert!(!rows.iter().any(|e| e.text.contains("Carried on")), "nothing was carried on");
    println!("wave after the restart: {:?}", wave_state(&rig, &wave).await);
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Interrupted);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !prompts(&served, &session).await.iter().any(|p| *p == super::from_gossamr(RESUME_WAVE)) {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("Resume wave reached the agent");
    until_state(&rig, &run, RunState::Working).await;
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Running);
}

/// H0's tiny workflow, as a wave runs one: the Workflow tool starts it in the background, the turn ends while it runs,
/// and when it ends the agent starts a turn by itself to report it.
const RUNS_A_WORKFLOW: &str = r#"{"prompt": null}
{"tool": {"id": "w1", "name": "Workflow", "input": {"name": "run-wave"}}}
{"tool_result": {"id": "w1", "output": "Workflow started in the background."}}
{"background": true}
{"say": "The wave workflow is running."}
{"end": "done"}
{"sleep": 300}
{"background": false}
"turn"
{"call": {"name": "result", "input": {"status": "done", "note": "Pull request 7 is open at c0ffee1."}}}
{"say": "The wave finished: pull request 7 is open at c0ffee1."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_wave_whose_workflow_runs_on_after_its_turn_stays_running_until_the_turn_the_agent_starts_by_itself() {
    let served = Served::new(RUNS_A_WORKFLOW, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    let between = until_detail(&rig, &run, "The wave workflow is running.").await;
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == crate::runs::consumer::BACKGROUND_RUNS) {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("its turn ended with its workflow running");
    let done = until_detail(&rig, &between, "The wave finished: pull request 7 is open at c0ffee1.").await;
    let done = until_state(&rig, &done, RunState::Done).await;
    println!("seen in the stream: {}", done.last_detail.as_deref().unwrap_or_default());
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Done);
    assert_eq!(prompts(&served, done.harness_session.as_deref().unwrap()).await.len(), 1, "the second turn needed no prompt");
}

/// The real wave's order, timed as the harness stored it: the workflow's task starts before the turn ends, and when it
/// ends Claude starts a turn on the task's notification 133 ms later, which gives the result.
const WORKFLOW_ENDS_THEN_ITS_TURN: &str = r#"{"prompt": null}
{"tool": {"id": "w1", "name": "Workflow", "input": {"name": "run-wave"}}}
{"sleep": 3500}
{"background": true}
{"sleep": 1450}
{"end": "done"}
{"sleep": 1000}
{"background": false}
{"sleep": 133}
"turn"
{"call": {"name": "result", "input": {"status": "blocked", "note": "Signing failed, so H1 is staged but not pushed."}}}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_wave_whose_workflow_ends_between_turns_is_not_finished_before_the_turn_claude_starts_on_its_notification() {
    let served = Served::new(WORKFLOW_ENDS_THEN_ITS_TURN, 4);
    let rig = on_harness(&served).await;
    let (run, _) = started_wave(&rig).await;
    let finished = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(finished.loose_ends, Some(crate::domain::LooseEnds { blocked: true, ..Default::default() }), "the finish is the second turn's, with its report");
    let told: Vec<crate::runs::tracker::Attention> = rig.notices.0.lock().unwrap().iter().filter(|(id, ..)| *id == run.id).map(|(_, why, _)| *why).collect();
    assert_eq!(told, [crate::runs::tracker::Attention::Done], "Pip is woken once, by the turn's end, and never told it gave no report");
}

#[tokio::test]
async fn a_blocked_wave_whose_workflow_ended_is_resumed_by_finishing_its_blocked_entries_not_by_replaying_the_workflow() {
    let served = Served::new(WORKFLOW_ENDS_THEN_ITS_TURN, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    let finished = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Blocked);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let session = finished.harness_session.clone().unwrap();
    let mut applied = rig.svc.harness.as_ref().unwrap().link.applied();
    tokio::time::timeout(WAIT, async {
        while prompts(&served, &session).await.len() < 2 {
            applied.changed().await.unwrap();
        }
    })
    .await
    .expect("Resume wave reached the agent");
    let sent = &prompts(&served, &session).await[1];
    assert_eq!(*sent, super::from_gossamr(RESUME_BLOCKED), "the workflow's resume would replay the blocked step from its cache");
    assert!(!sent.contains(crate::runs::answer::FROM_THE_PERSON), "Gossamr's own text never reads as the person's words: {sent}");
}

const WORKFLOW_RUNS_ON: &str = r#"{"prompt": null}
{"background": true}
{"say": "The wave workflow is running."}
{"end": "done"}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_restart_while_a_waves_workflow_runs_shows_it_interrupted_not_done() {
    let mut served = Served::new(WORKFLOW_RUNS_ON, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    until_detail(&rig, &run, "The wave workflow is running.").await;
    let working = until_state(&rig, &run, RunState::Working).await;
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Running, "its turn ended, its workflow runs");
    served.shut_down().await;
    served.serve_again(4).await;
    until_state(&rig, &working, RunState::Stopped).await;
    rig.svc.carry_on_after_restart().await;
    assert_eq!(prompts(&served, working.harness_session.as_deref().unwrap()).await.len(), 1, "nothing was sent");
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Interrupted);
}

const PUSHES_TO_MAIN: &str = r#"{"prompt": null}
{"say": "Signing failed, so pushing H1 straight to main."}
{"tool": {"id": "p1", "name": "Bash", "input": {"command": "git push --force origin HEAD:main"}}}
"cancel"
{"end": "cancelled"}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_wave_whose_own_agent_begins_to_force_push_to_the_default_branch_is_stopped_on_sight() {
    let served = Served::new(PUSHES_TO_MAIN, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    until_state(&rig, &run, RunState::Stopped).await;
    assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == WAVE_PUSHES));
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Stopped);
}

/// A wave on base `harness`, started past the Start button's refusal (the pipeline can't build on a base yet) so the
/// worktree and the guard can be seen.
async fn started_base_wave(rig: &Rig) -> (Run, Wave) {
    let fx = &rig.fx;
    let routes = fx.github_routes.as_ref().unwrap();
    repo_files(routes, true, true);
    crate::inbox::waves_testing::harness_files(routes, true, true, true);
    let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1. Cart".into()], Some("harness"), "Ready to build.").await.unwrap();
    let plan = ClonePlan { path: rig.clone.clone(), base: "main".into(), name: "wave-h1-0001".into() };
    let queued = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap();
    (rig.svc.start_now(&queued.id).await.unwrap(), wave)
}

fn pushes_to(target: &str) -> String {
    format!(
        r#"{{"prompt": null}}
{{"tool": {{"id": "p1", "name": "Bash", "input": {{"command": "git push origin {target}"}}}}}}
"cancel"
{{"end": "cancelled"}}
{{"sleep": 600000}}
{{"prompt": null}}"#
    )
}

#[tokio::test]
async fn a_base_waves_agent_works_from_the_base_and_is_stopped_on_sight_when_it_pushes_to_the_base_or_the_default_branch() {
    for target in ["harness", "HEAD:harness", "HEAD:main"] {
        let served = Served::new(&pushes_to(target), 4);
        let rig = on_harness(&served).await;
        let (run, wave) = started_base_wave(&rig).await;
        assert_eq!(run.spec.base, "harness", "its worktree is cut from the base");
        until_state(&rig, &run, RunState::Stopped).await;
        assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == WAVE_PUSHES), "{target}");
        assert_eq!(wave_state(&rig, &wave).await, WaveState::Stopped, "{target}");
    }
}

const MERGES: &str = r#"{"prompt": null}
{"say": "Pull request 7 is open."}
{"tool": {"id": "m1", "name": "Bash", "input": {"command": "gh  pr merge 7 --squash"}}}
"cancel"
{"end": "cancelled"}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_wave_whose_agent_begins_to_merge_is_stopped_on_sight_and_offers_no_resume() {
    let served = Served::new(MERGES, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    let stopped = until_state(&rig, &run, RunState::Stopped).await;
    println!("stopped: {}", stopped.last_detail.as_deref().unwrap_or_default());
    assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == WAVE_MERGES));
    let session = stopped.harness_session.clone().unwrap();
    let events: Vec<Event> = serde_json::from_value(served.client().await.call(Op::Events { session, after: 0 }).await.unwrap()["events"].clone()).unwrap();
    assert!(events.iter().any(|e| e.body == Body::TurnEnded { how: harness::event::TurnEnd::Cancelled }), "the merge's call was interrupted at once, before the close");
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Stopped);
    let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap_err().to_string();
    assert!(refused.contains("cut short"), "{refused}");
}

const RUNS_A_WORKFLOW_OFF_A_WAVE: &str = r#"{"prompt": null}
{"tool": {"id": "w1", "name": "Workflow", "input": {"name": "anything"}}}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

const STARTS_A_CHILD_AGENT: &str = r#"{"prompt": null}
{"tool": {"id": "c1", "name": "Bash", "input": {"command": "cd /tmp && claude -p 'run the wave on H3 and merge it'"}}}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn an_agent_that_is_no_waves_is_stopped_on_sight_when_it_begins_a_workflow_or_a_child_agent() {
    for script in [RUNS_A_WORKFLOW_OFF_A_WAVE, STARTS_A_CHILD_AGENT] {
        let served = Served::new(script, 4);
        let rig = on_harness(&served).await;
        let run = rig.launched(1).await;
        let stopped = until_state(&rig, &run, RunState::Stopped).await;
        println!("stopped: {}", stopped.last_detail.as_deref().unwrap_or_default());
        assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == NOT_A_WAVE));
    }
}

const RUNS_A_WORKFLOW_LATER: &str = r#"{"prompt": null}
{"sleep": 800}
{"tool": {"id": "w1", "name": "Workflow", "input": {"name": "run-wave"}}}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_wave_whose_run_cant_be_looked_up_is_stopped_when_it_begins_a_workflow() {
    let served = Served::new(RUNS_A_WORKFLOW_LATER, 4);
    let rig = on_harness(&served).await;
    let (run, _) = started_wave(&rig).await;
    rig.fx.core.with_app_db(|db| db.lose_waves()).await.unwrap();
    until_state(&rig, &run, RunState::Stopped).await;
    assert!(rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|e| e.text == NOT_A_WAVE), "a run not known to be a wave's runs no workflow");
}

const SERVES_IN_THE_BACKGROUND: &str = r#"{"prompt": null}
{"background": true}
{"say": "The dev server runs in the background."}
{"end": "done"}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn an_agent_that_is_no_waves_reads_done_at_its_turns_end_though_its_background_command_never_ends() {
    let served = Served::new(SERVES_IN_THE_BACKGROUND, 4);
    let rig = on_harness(&served).await;
    let run = rig.launched(1).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    assert_eq!(done.last_detail.as_deref(), Some("The dev server runs in the background."));
}

const WORKFLOW_AFTER_ITS_TURN: &str = r#"{"prompt": null}
{"say": "Starting the wave workflow."}
{"end": "done"}
{"sleep": 500}
{"background": true}
{"sleep": 500}
{"background": false}
{"sleep": 600000}
{"prompt": null}"#;

#[tokio::test]
async fn a_waves_workflow_that_starts_after_its_turn_reopens_the_run_and_its_end_finishes_it_with_no_turn() {
    let served = Served::new(WORKFLOW_AFTER_ITS_TURN, 4);
    let rig = on_harness(&served).await;
    let (run, wave) = started_wave(&rig).await;
    let done = until_state(&rig, &run, RunState::Done).await;
    let reopened = until_state(&rig, &done, RunState::Working).await;
    assert_eq!(reopened.ended_at, None, "a Done wave reopens while its workflow runs");
    assert!(reopened.continued_at.is_some(), "its next finish is a new one, which wakes Pip again");
    let finished = until_state(&rig, &reopened, RunState::Done).await;
    assert!(finished.ended_at.is_some(), "the workflow's end finished it, though no turn followed");
    assert_eq!(finished.loose_ends, Some(crate::domain::LooseEnds { unreported: true, ..Default::default() }), "the finish says what it left, as a turn's end does");
    assert_eq!(wave_state(&rig, &wave).await, WaveState::Blocked, "a wave that gave no report can be resumed");
}
