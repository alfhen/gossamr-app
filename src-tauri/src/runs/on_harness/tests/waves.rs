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

/// What the prep answers, and what each of the stand-in pipeline's agents answers too: the mock plays one script.
const PREPARES: &str = r#"{"prompt": null}
{"call": {"name": "result", "input": {"prs": [{"id": "T01", "title": "Add the cart", "branch": "feat/cart", "notes": "Build plan entry T01."}], "checks": ["cargo test"], "context": "A shop."}}}
{"end": "done"}"#;

/// A stand-in for agent-pr-pipeline: its wave workflow opens the pull request with a step that writes, builds with an
/// agent, then waits on a slow step until the test lets it go. Each step counts its runs in the wave's temp folder.
pub(super) fn stand_in_pipeline(root: &std::path::Path) {
    std::fs::create_dir_all(root.join("workflows")).unwrap();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::create_dir_all(root.join("agents")).unwrap();
    std::fs::write(root.join("agents/implementer.md"), "---\nname: implementer\n---\n\nYou build one plan entry.\n").unwrap();
    std::fs::write(
        root.join("workflows/run-wave.js"),
        "const io = name => `PIPELINE_IO_TMP=${args.tmp} bash ${args.pluginRoot}/scripts/io.sh ${name}`\n\
         await agentPrPipelineScript({ command: io('opened.sh'), label: 'Open PR' })\n\
         await agent(`Build ${args.prs[0].id}`, { label: 'Implement', agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree' })\n\
         await agentPrPipelineScript({ command: io('slow.sh'), label: 'Bot status' })\n\
         return { prs: args.prs.map(pr => ({ id: pr.id, ready: true })) }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("scripts/io.sh"),
        "echo run >> \"$PIPELINE_IO_TMP/$1.count\"\n\
         [ \"$1\" = opened.sh ] && sleep 0.4\n\
         while [ \"$1\" = slow.sh ] && [ ! -e \"$PIPELINE_IO_TMP/release\" ]; do sleep 0.1; done\n\
         echo ok\n",
    )
    .unwrap();
}

pub(super) async fn until_wave(rig: &Rig, id: &str, what: &str, done: impl Fn(&Wave) -> bool) -> Wave {
    let waited = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let wave = rig.fx.core.wave_in(&rig.fx.scope, id).await.unwrap();
            if done(&wave) {
                return wave;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
    .await;
    match waited {
        Ok(wave) => wave,
        Err(_) => panic!("the wave never {what}: {:?}", rig.fx.core.wave_in(&rig.fx.scope, id).await.map(|w| (w.state, w.said, w.workflow, w.unsure))),
    }
}

pub(super) fn runs_of(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

#[tokio::test]
async fn a_wave_on_the_host_preps_then_runs_the_pipeline_and_a_cut_resumes_without_repeating_a_step_that_ended() {
    let (_repo, _, git) = bare_repo();
    let mut served = Served::idle();
    // The harness's own data folder, where the host keeps its journals, as the app's harness does.
    let setup = harness::work::Setup::new(Some(git.home.clone()), served.dir.clone()).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()));
    served.serve_on(PREPARES, 8, setup);
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, MOCK, 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    repo_files(rig.fx.github_routes.as_ref().unwrap(), true, true);
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();

    let tmp = rig.fx.core.data_dir().join("waves").join(&wave.id).join("tmp");
    let running = until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
    assert_eq!(running.state, WaveState::Running);
    let prep = running.prep.clone().unwrap();
    let args = running.args.clone().expect("what the prep chose is on the wave");
    assert_eq!((&args["prs"][0]["branch"], &args["repo"], &args["feedback"]), (&serde_json::json!("feat/cart"), &serde_json::json!("acme/webshop"), &serde_json::json!(false)));
    assert_eq!((args.get("bots"), args.get("botLogins")), (None, None), "a repo with no review bot set keeps the pipeline's own");
    assert_eq!(launched_bot_logins(&served), ["-", "-"], "the prep's host and the workflow's, neither given BOT_LOGINS");
    // Read from the journal every few seconds while the host runs.
    let calls = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let calls = rig.fx.core.with_app_db(|db| db.wave_calls(&wave.id)).await.unwrap();
            if calls.len() == 2 {
                return calls;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    });
    let calls = calls.await.expect("the prep's agent and the build's, each followed as a run");
    for (_, run) in &calls {
        let run = rig.fx.core.run(run).await.unwrap().unwrap();
        assert_eq!(run.spec.role.as_str(), crate::runs::consumer::WAVE_ROLE);
        assert!(rig.fx.core.is_wave_run(&run.id).await, "Pip neither wakes for nor answers a wave's agent");
        assert_eq!(rig.fx.core.wave_run(&run.id).await, None, "the guard lets it start no workflow, merge or push to the default branch");
    }
    // Each call that ended clean gives up its worktree, while the wave still runs.
    for (_, run) in &calls {
        let gone = async {
            while rig.svc.load(run).await.unwrap().worktree_removed_at.is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), gone).await.unwrap_or_else(|_| panic!("run {run} kept its worktree"));
    }

    // The app quits: its host goes with it.
    let stop = rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap();
    stop.notify_one();
    let cut = until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted).await;
    assert_eq!(cut.unsure, ["Bot status"], "only the step that started and did not end is put to you: {:?}", cut.said);

    // A review bot named while the wave was cut is not this wave's: its agents were told of none.
    let (connection, repo) = rig.fx.core.code_connection_for("acme/webshop").unwrap();
    rig.fx.core.with_app_db(move |db| db.set_landing_settings(&connection, &repo, crate::inbox::landing::LandingMode::Person, Some("later-review[bot]"))).await.unwrap();
    std::fs::write(tmp.join("release"), "").unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let done = until_wave(&rig, &wave.id, "finished", |w| w.state == WaveState::Done).await;
    assert_eq!(launched_bot_logins(&served), ["-", "-", "-"], "the resumed host is given no BOT_LOGINS either");
    assert!(done.unsure.is_empty());
    assert_eq!(runs_of(&tmp.join("opened.sh.count")), 1, "the step that wrote and ended is replayed from the journal, not run again");
    assert_eq!(runs_of(&tmp.join("slow.sh.count")), 2, "the unsure step runs again only on your Resume");
    let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap_err();
    assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_ENDED);

    let listed: Vec<_> = done.calls.iter().map(|c| (c.run == prep, c.kind.as_str(), c.label.as_deref(), c.role.as_deref(), c.provider.as_deref(), c.login.as_deref(), c.limits_not_enforced, c.ended)).collect();
    assert_eq!(
        listed,
        [
            (true, "agent", Some("Prepare the wave"), None, Some("mock"), Some("its usual login"), false, true),
            (false, "pipeline", Some("Open PR"), None, None, None, false, true),
            (false, "agent", Some("Implement"), Some("agent-pr-pipeline:implementer"), Some("mock"), Some("its usual login"), true, true),
            (false, "pipeline", Some("Bot status"), None, None, None, false, true),
        ],
        "each call of the prep and the workflow, from their journals"
    );
    let calls = rig.fx.core.wave_call_runs(&wave.id).await.unwrap();
    for call in done.calls.iter().filter(|c| c.kind == "agent") {
        assert!(calls.iter().any(|(session, run)| Some(session) == call.session.as_ref() && Some(run) == call.run_id.as_ref()), "{call:?} names the run that follows it");
    }
}

fn launched_bot_logins(served: &Served) -> Vec<String> {
    std::fs::read_to_string(served.dir.join(crate::runs::link::served::LAUNCHED_BOT_LOGINS)).unwrap_or_default().lines().map(str::to_owned).collect()
}

#[tokio::test]
async fn a_wave_in_a_repo_with_a_review_bot_set_waits_for_and_counts_that_bot_and_tells_its_agents_of_it_and_a_resume_keeps_that_bot() {
    let (_repo, _, git) = bare_repo();
    let mut served = Served::idle();
    let setup = harness::work::Setup::new(Some(git.home.clone()), served.dir.clone()).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()));
    served.serve_on(PREPARES, 8, setup);
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, MOCK, 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    repo_files(rig.fx.github_routes.as_ref().unwrap(), true, true);
    let (connection, repo) = rig.fx.core.code_connection_for("acme/webshop").unwrap();
    rig.fx.core.with_app_db(move |db| db.set_landing_settings(&connection, &repo, crate::inbox::landing::LandingMode::Person, Some("shop-review[bot]"))).await.unwrap();
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();

    let running = until_wave(&rig, &wave.id, "started its workflow", |w| w.args.is_some()).await;
    let args = running.args.unwrap();
    assert_eq!(args["bots"], serde_json::json!("the review bot (login \"shop-review[bot]\")"));
    assert_eq!(args["botLogins"], serde_json::json!(["shop-review[bot]"]), "the bot waiter waits for that bot");
    let launched = || launched_bot_logins(&served);
    assert!(within(std::time::Duration::from_secs(10), || async { launched().len() == 2 }).await, "{:?}", launched());
    assert_eq!(launched(), ["shop-review[bot]", "shop-review[bot]"], "the prep's host and the workflow's, whose script steps read BOT_LOGINS");
    let stop = rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap();
    stop.notify_one();
    until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted).await;

    // The setting changed while the wave was cut: the resumed host still counts the bot the journal told its agents of.
    let (connection, repo) = rig.fx.core.code_connection_for("acme/webshop").unwrap();
    rig.fx.core.with_app_db(move |db| db.set_landing_settings(&connection, &repo, crate::inbox::landing::LandingMode::Person, Some("later-review[bot]"))).await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    assert!(within(std::time::Duration::from_secs(10), || async { launched().len() == 3 }).await, "{:?}", launched());
    assert_eq!(launched()[2], "shop-review[bot]");
    std::fs::write(rig.fx.core.data_dir().join("waves").join(&wave.id).join("tmp").join("release"), "").unwrap();
    until_wave(&rig, &wave.id, "finished", |w| w.state == WaveState::Done).await;
}

#[tokio::test]
async fn a_prep_that_names_a_branch_the_repo_has_fails_the_wave_and_says_so_before_any_build() {
    let (_repo, _, git) = bare_repo();
    let mut served = Served::idle();
    let setup = harness::work::Setup::new(Some(git.home.clone()), served.dir.clone()).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()));
    served.serve_on(PREPARES, 8, setup);
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, MOCK, 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    let routes = rig.fx.github_routes.clone().unwrap();
    repo_files(&routes, true, true);
    crate::codehost::github::testserver::add_route(&routes, "/repos/acme/webshop/branches/feat/cart", vec![crate::codehost::github::testserver::Reply::ok(r#"{"name": "feat/cart"}"#)]);
    crate::codehost::github::testserver::add_route(&routes, "/repos/acme/webshop/contents/docs/goals.md?ref=refs%2Fheads%2Ffeat%2Fcart", vec![crate::codehost::github::testserver::file_reply("# Goals\n")]);
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let failed = until_wave(&rig, &wave.id, "failed", |w| w.state == WaveState::Failed).await;
    assert_eq!(failed.said.as_deref(), Some("Gossamr refused the prep's choice: feat/cart is already a branch of acme/webshop"));
    assert!(failed.workflow.is_none() && failed.args.is_none(), "no workflow started");
    let tmp = rig.fx.core.data_dir().join("waves").join(&wave.id).join("tmp");
    assert_eq!(runs_of(&tmp.join("opened.sh.count")), 0);
}

#[tokio::test]
async fn a_role_that_cant_run_refuses_the_start_and_the_wave_says_which_and_why() {
    let served = Served::new(PREPARES, 4);
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, "claude", 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    repo_files(rig.fx.github_routes.as_ref().unwrap(), true, true);
    crate::config::AppConfig::update(&rig.fx.core.data_dir(), |config| {
        config.providers.push(crate::connections::ProviderInstance { id: "codex".into(), driver: crate::connections::Driver::Codex, display_name: "Codex".into(), ..crate::connections::default_claude() });
        config.set_wave_role("reviewer", Some(&crate::model_choice::ModelChoice { instance_id: "codex".into(), model: "default".into(), effort: None })).unwrap();
    })
    .unwrap();
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap_err().to_string();
    assert!(refused.starts_with("The role reviewer runs on Codex, which needs a model picked for it"), "{refused}");
    let wave = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!((wave.state, wave.said.as_deref()), (WaveState::Proposed, Some(refused.as_str())), "it stays proposed and says why");
    assert!(sessions(&served).await.is_empty(), "nothing ran");
}

/// A wave on the host on the mock and the fake GitHub, with the stand-in pipeline at its root, proposed.
pub(super) async fn host_wave(script: &str) -> (Served, Rig, tempfile::TempDir, std::path::PathBuf, Wave, std::path::PathBuf, tempfile::TempDir) {
    let (repo, _, git) = bare_repo();
    let mut served = Served::idle();
    let setup = harness::work::Setup::new(Some(git.home.clone()), served.dir.clone()).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()));
    served.serve_on(script, 8, setup);
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, MOCK, 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    repo_files(rig.fx.github_routes.as_ref().unwrap(), true, true);
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    let tmp = rig.fx.core.data_dir().join("waves").join(&wave.id).join("tmp");
    (served, rig, pipeline, root, wave, tmp, repo)
}

/// The run that follows the wave's build call, once it has one.
async fn build_run(rig: &Rig, wave: &str) -> String {
    let found = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            for (_, run) in rig.fx.core.wave_call_runs(wave).await.unwrap() {
                if rig.fx.core.run(&run).await.unwrap().is_some_and(|r| r.spec.brief.starts_with("Implement")) {
                    return run;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
    found.await.expect("the wave's build call was followed")
}

/// Each agent waits a while before it answers, so a call is still running when the test acts.
const PREPARES_SLOWLY: &str = r#"{"prompt": null}
{"sleep": 2500}
{"call": {"name": "result", "input": {"prs": [{"id": "T01", "title": "Add the cart", "branch": "feat/cart", "notes": "Build plan entry T01."}], "checks": ["cargo test"], "context": "A shop."}}}
{"end": "done"}"#;

#[tokio::test]
async fn stopping_a_host_wave_or_its_workstream_stops_its_host_and_its_calls_and_the_workflow_starts_none_again() {
    for by_workstream in [false, true] {
        let (served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES_SLOWLY).await;
        // As run-wave.js's own call(): a call that fails is asked once more, in a new session.
        let run_wave = std::fs::read_to_string(root.join("workflows/run-wave.js")).unwrap().replace(
            "await agent(`Build ${args.prs[0].id}`, { label: 'Implement', agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree' })",
            "const build = () => agent(`Build ${args.prs[0].id}`, { label: 'Implement', agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree' })\ntry { await build() } catch (e) { await build() }",
        );
        std::fs::write(root.join("workflows/run-wave.js"), run_wave).unwrap();
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
        let building = build_run(&rig, &wave.id).await;
        let building = rig.svc.load(&building).await.unwrap();
        until_state(&rig, &building, RunState::Working).await;

        let said = if by_workstream {
            rig.svc.stop_workstream(&rig.fx.scope, &wave.workstream).await.unwrap();
            crate::runs::wave_host::WORKSTREAM_STOPPED
        } else {
            crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
            crate::runs::wave_host::YOU_STOPPED
        };
        assert!(!hosted(&rig, &wave.id), "Stop returns once the host let go, so no run it stops next can be asked again");
        let stopped = until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped).await;
        assert_eq!((stopped.said.as_deref(), stopped.resumable), (Some(said), false));
        until_state(&rig, &building, RunState::Stopped).await;
        // Its call never ended, but the wave did for good: its worktree goes, as Clean up's would.
        let gone = async {
            while rig.svc.load(&building.id).await.unwrap().worktree_removed_at.is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), gone).await.expect("the stopped call's worktree was removed");
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert_eq!(sessions(&served).await.len(), 2, "no call was started again (by_workstream {by_workstream})");
        assert_eq!(runs_of(&tmp.join("slow.sh.count")), 0, "the workflow went no further");
        let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap_err();
        assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_ENDED);
    }
}

fn hosted(rig: &Rig, wave: &str) -> bool {
    rig.fx.core.hosting.lock().unwrap().contains_key(wave)
}

#[tokio::test]
async fn a_host_whose_workflow_fails_ends_the_wave_failed_with_why_and_you_can_end_it_or_resume_it_until_its_journal_is_gone() {
    for journal_gone in [false, true] {
        let (served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES).await;
        let run_wave = std::fs::read_to_string(root.join("workflows/run-wave.js")).unwrap();
        std::fs::write(root.join("workflows/run-wave.js"), format!("if ((await import('node:fs')).existsSync(`${{args.tmp}}/fail`)) throw new Error('no prs to build')\n{run_wave}")).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("fail"), "").unwrap();
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
        let failed = until_wave(&rig, &wave.id, "failed", |w| w.state == WaveState::Failed && !hosted(&rig, &w.id)).await;
        assert!(failed.said.as_deref().is_some_and(|said| said.contains("no prs to build")), "{:?}", failed.said);
        assert!(failed.resumable, "a workflow that failed runs again from what finished on your Resume");
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
        let again = until_wave(&rig, &wave.id, "failed again", |w| w.state == WaveState::Failed && !hosted(&rig, &w.id)).await;
        assert!(again.resumable);

        if journal_gone {
            std::fs::remove_dir_all(served.dir.join(harness::workflow::FOLDER).join(again.workflow.as_deref().unwrap())).unwrap();
            crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
            let gone = until_wave(&rig, &wave.id, "ended", |w| w.state == WaveState::Failed && !w.resumable && !hosted(&rig, &w.id)).await;
            assert!(gone.said.as_deref().is_some_and(|said| said.contains("nothing to resume")), "{:?}", gone.said);
        } else {
            crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
            let ended = until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped).await;
            assert!(!ended.resumable, "ended by hand, for good");
        }
        let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap_err();
        assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_ENDED);
    }
}

#[tokio::test]
async fn a_wave_whose_changed_workflow_no_longer_asks_a_step_that_started_puts_it_to_you_and_resume_goes_on_without_it() {
    let (_served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
    rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
    until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted && !hosted(&rig, &w.id)).await;

    let run_wave = std::fs::read_to_string(root.join("workflows/run-wave.js")).unwrap().replace("await agentPrPipelineScript({ command: io('slow.sh'), label: 'Bot status' })\n", "");
    std::fs::write(root.join("workflows/run-wave.js"), run_wave).unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let asked = until_wave(&rig, &wave.id, "asked to forget", |w| !w.forget.is_empty() && !hosted(&rig, &w.id)).await;
    assert_eq!((asked.state, asked.forget.as_slice(), asked.unsure.as_slice(), asked.resumable), (WaveState::Interrupted, ["Bot status".to_owned()].as_slice(), [].as_slice(), true));

    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let done = until_wave(&rig, &wave.id, "finished", |w| w.state == WaveState::Done).await;
    assert!(done.forget.is_empty());
    assert_eq!(runs_of(&tmp.join("slow.sh.count")), 1, "the forgotten step never ran again");
}

#[tokio::test]
async fn a_hosts_session_is_followed_as_soon_as_its_journal_names_it() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(PREPARES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    // The build's session opens a moment after its workflow's host starts, while the step before it runs.
    let wf = until_wave(&rig, &wave.id, "started its workflow", |w| w.workflow.is_some()).await.workflow.unwrap();
    let journal = served.dir.join(harness::workflow::FOLDER).join(&wf).join("journal.jsonl");
    let named = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            if std::fs::read_to_string(&journal).unwrap_or_default().lines().any(|line| line.starts_with("{\"session\"")) {
                return std::time::Instant::now();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    let named = named.await.expect("the journal named the build's session");
    build_run(&rig, &wave.id).await;
    let after = named.elapsed();
    assert!(after < std::time::Duration::from_millis(800), "followed {after:?} after the journal named it");
}

#[tokio::test]
async fn a_host_call_that_begins_to_merge_is_stopped_on_sight_and_ends_its_wave_for_good() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(MERGES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let stopped = until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped && !hosted(&rig, &w.id)).await;
    assert_eq!((stopped.said.as_deref(), stopped.resumable, stopped.workflow.as_deref()), (Some(WAVE_MERGES), false, None));
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(sessions(&served).await.len(), 1, "nothing of the wave started again");
    let refused = crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap_err();
    assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_ENDED);
}

#[tokio::test]
async fn a_stop_while_the_prep_hands_over_to_the_workflow_starts_no_workflow() {
    let (served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    // Asking GitHub whether the prep's branch is new takes a while, as it can.
    let asked = "/repos/acme/webshop/branches/feat/cart";
    rig.fx.github_route(asked, vec![crate::codehost::github::testserver::Reply::status(404, r#"{"message": "Not Found"}"#).after(std::time::Duration::from_secs(3))]);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let handing_over = async {
        while !rig.fx.github_seen().iter().any(|(_, target)| target == asked) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), handing_over).await.expect("the prep ended and its branch was asked of GitHub");
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
    let stopped = until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped && !hosted(&rig, &w.id)).await;
    assert_eq!(stopped.said.as_deref(), Some(crate::runs::wave_host::YOU_STOPPED));
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(runs_of(&tmp.join("opened.sh.count")), 0, "the workflow never ran");
    assert_eq!(stopped.workflow, None, "nor was it started");
    assert_eq!(sessions(&served).await.len(), 1, "only the prep's agent ran");
}

#[tokio::test]
async fn stopping_one_agent_of_a_host_wave_stops_the_wave_for_good_so_its_workflow_asks_none_again() {
    let (served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES_SLOWLY).await;
    // As run-wave.js's own call(): a call that fails is asked once more, in a new session.
    let run_wave = std::fs::read_to_string(root.join("workflows/run-wave.js")).unwrap().replace(
        "await agent(`Build ${args.prs[0].id}`, { label: 'Implement', agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree' })",
        "const build = () => agent(`Build ${args.prs[0].id}`, { label: 'Implement', agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree' })\ntry { await build() } catch (e) { await build() }",
    );
    std::fs::write(root.join("workflows/run-wave.js"), run_wave).unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
    until_state(&rig, &building, RunState::Working).await;
    rig.svc.stop(&building.id).await.unwrap();
    let stopped = until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped && !hosted(&rig, &w.id)).await;
    assert_eq!((stopped.said.as_deref(), stopped.resumable), (Some(crate::runs::wave_host::ONE_AGENT_STOPPED), false));
    until_state(&rig, &building, RunState::Stopped).await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(sessions(&served).await.len(), 2, "no call was asked again");
    assert_eq!(runs_of(&tmp.join("slow.sh.count")), 0, "the workflow went no further");
}

#[tokio::test]
async fn a_pause_gossamr_made_cuts_a_host_wave_for_you_to_resume_and_your_own_pause_stops_it_for_good() {
    for by_you in [false, true] {
        let (_served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(PREPARES_SLOWLY).await;
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
        let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
        until_state(&rig, &building, RunState::Working).await;
        let reason = if by_you { crate::domain::workstream::PauseReason::Person } else { crate::domain::workstream::PauseReason::Ceiling };
        rig.fx.core.pause_workstream(&rig.fx.scope, &wave.workstream, reason, crate::domain::Actor::Person).await.unwrap();
        let held = until_wave(&rig, &wave.id, "was held", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
        let expected = if by_you { (WaveState::Stopped, crate::runs::wave_host::WORKSTREAM_PAUSED, false) } else { (WaveState::Interrupted, crate::runs::wave_host::WORKSTREAM_HELD, true) };
        assert_eq!((held.state, held.said.as_deref().unwrap_or_default(), held.resumable), expected, "by you {by_you}");
    }
}

#[tokio::test]
async fn a_host_whose_runner_dies_ends_the_wave_failed_and_your_resume_goes_on() {
    let (_served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES).await;
    let run_wave = std::fs::read_to_string(root.join("workflows/run-wave.js")).unwrap();
    std::fs::write(root.join("workflows/run-wave.js"), format!("if ((await import('node:fs')).existsSync(`${{args.tmp}}/die`)) process.exit(3)\n{run_wave}")).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("die"), "").unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let failed = until_wave(&rig, &wave.id, "failed", |w| w.state == WaveState::Failed && !hosted(&rig, &w.id)).await;
    assert!(failed.said.as_deref().is_some_and(|said| said.contains("runner stopped before the workflow ended")), "{:?}", failed.said);
    assert!(failed.resumable, "a runner that died runs again from what finished on your Resume");

    std::fs::remove_file(tmp.join("die")).unwrap();
    std::fs::write(tmp.join("release"), "").unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    until_wave(&rig, &wave.id, "finished", |w| w.state == WaveState::Done).await;
}

#[tokio::test]
async fn a_wave_whose_unfinished_steps_file_changed_puts_it_to_you_to_go_on_without() {
    let (_served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(PREPARES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
    rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
    until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted && !hosted(&rig, &w.id)).await;

    let io = std::fs::read_to_string(root.join("scripts/io.sh")).unwrap();
    std::fs::write(root.join("scripts/io.sh"), format!("{io}# changed\n")).unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    let asked = until_wave(&rig, &wave.id, "asked to forget", |w| !w.forget.is_empty() && !hosted(&rig, &w.id)).await;
    assert_eq!((asked.state, asked.forget.as_slice(), asked.resumable), (WaveState::Interrupted, ["Bot status".to_owned()].as_slice(), true));
    assert!(asked.said.as_deref().is_some_and(|said| said.contains("changed since it started")), "{:?}", asked.said);
    assert_eq!(runs_of(&tmp.join("slow.sh.count")), 1, "the changed step did not run");
}

#[tokio::test]
async fn clean_up_waits_for_a_waves_call_to_end_and_never_removes_a_worktree_with_work_in_it() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(PREPARES_SLOWLY).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
    let building = until_state(&rig, &building, RunState::Working).await;
    let refused = rig.svc.cleanup(&building.id).await.unwrap_err();
    assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_CALL_CLEANUP);

    let session = building.harness_session.clone().unwrap();
    let listed = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).unwrap();
    let worktree = std::path::PathBuf::from(listed["cwd"].as_str().unwrap());
    std::fs::write(worktree.join("notes.txt"), "not committed\n").unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
    until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped && !hosted(&rig, &w.id)).await;
    until_state(&rig, &building, RunState::Stopped).await;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert!(worktree.join("notes.txt").exists(), "the worktree with work in it stays");
    assert_eq!(rig.svc.load(&building.id).await.unwrap().worktree_removed_at, None);
    // Once the wave ended for good, Clean up takes it, and refuses as git would.
    match rig.svc.cleanup(&building.id).await.unwrap() {
        crate::runs::cleanup::Cleanup::Refused { .. } => {}
        other => panic!("cleaned up a worktree with work in it: {other:?}"),
    }
    assert!(worktree.join("notes.txt").exists());
}

#[tokio::test]
async fn a_second_start_at_the_same_time_changes_nothing_of_the_wave_the_first_started() {
    let (_served, rig, _pipeline, root, wave, _tmp, _repo) = host_wave(PREPARES_SLOWLY).await;
    // One Start's check of the goals document is answered a second late. By then the other started the wave, and the
    // pipeline lost a script: a Start that went on that far would say so on the wave the other started.
    use crate::codehost::github::testserver::{add_route, file_reply};
    let late = file_reply("# Goals\n").after(std::time::Duration::from_secs(1));
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/contents/docs/goals.md?ref=refs%2Fheads%2Fmain", vec![file_reply("# Goals\n"), late]);
    let lose_a_script = async {
        until_wave(&rig, &wave.id, "started", |w| w.state == WaveState::Running).await;
        std::fs::rename(root.join("scripts/io.sh"), root.join("scripts/io.sh.kept")).unwrap();
    };
    let (first, second, ()) = tokio::join!(
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start),
        crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start),
        lose_a_script
    );
    assert_eq!((first.is_ok() as u8) + (second.is_ok() as u8), 1, "one Start starts it: {first:?} {second:?}");
    let now = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!((now.state, now.said), (WaveState::Running, None));
    assert!(hosted(&rig, &wave.id), "its host goes on");
}

#[tokio::test]
async fn a_wave_that_ends_for_good_while_its_host_runs_stops_the_host_without_being_told() {
    let (_served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
    // As a Stop that told a host that had already given way to the next: only the wave says so.
    rig.fx.core.note_wave_end(&wave.id, Some(crate::domain::wave::HostEnd::Stopped), Some(crate::runs::wave_host::YOU_STOPPED), &[], &[]).await.unwrap();
    let stopped = until_wave(&rig, &wave.id, "let go", |w| !hosted(&rig, &w.id)).await;
    assert_eq!((stopped.state, stopped.said.as_deref()), (WaveState::Stopped, Some(crate::runs::wave_host::YOU_STOPPED)));
}

#[tokio::test]
async fn a_stop_while_a_resume_finds_its_place_starts_no_host() {
    let (_served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
    rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
    until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted && !hosted(&rig, &w.id)).await;

    // The app's git answers late while the resume finds the wave's place, and the Stop comes then.
    let bin = rig.fx.dir.join("bin");
    std::fs::rename(bin.join("git"), bin.join("git.real")).unwrap();
    let late = "#!/bin/sh\nhere=$(dirname \"$FAKE_GIT_LOG\")\nif [ -f \"$here/.late\" ]; then touch \"$here/.asked\"; sleep 2; fi\nexec \"$(dirname \"$0\")/git.real\" \"$@\"\n";
    std::fs::write(bin.join("git"), late).unwrap();
    std::fs::set_permissions(bin.join("git"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    harness::repo::testing::wait_until_executable(&bin.join("git"));
    std::fs::write(rig.fx.dir.join(".late"), "").unwrap();
    let resume = tokio::spawn({
        let (core, svc, id) = (rig.fx.core.clone(), rig.svc.clone(), wave.id.clone());
        async move { crate::runs::waves::act(&core, &svc, &id, WaveAction::Resume).await }
    });
    let asked = async {
        while !rig.fx.dir.join(".asked").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), asked).await.expect("the resume asked git");
    std::fs::remove_file(rig.fx.dir.join(".late")).unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();

    let refused = resume.await.unwrap().unwrap_err();
    assert_eq!(refused.to_string(), crate::runs::wave_host::WAVE_ENDED);
    let stopped = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!((stopped.state, stopped.said.as_deref(), hosted(&rig, &wave.id)), (WaveState::Stopped, Some(crate::runs::wave_host::YOU_STOPPED), false));
}

/// Each agent works a long while before it answers, so the build is still running while the test cuts and stops.
const WORKS_LONG: &str = r#"{"prompt": null}
{"sleep": 15000}
{"call": {"name": "result", "input": {"prs": [{"id": "T01", "title": "Add the cart", "branch": "feat/cart", "notes": "Build plan entry T01."}], "checks": ["cargo test"], "context": "A shop."}}}
{"end": "done"}"#;

/// A host wave cut while its build runs on, as when the app quits: the build's run and its session.
async fn cut_while_building(rig: &Rig, wave: &Wave) -> (Run, String) {
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(rig, &wave.id).await).await.unwrap();
    let building = until_state(rig, &building, RunState::Working).await;
    rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
    until_wave(rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted && !hosted(rig, &w.id)).await;
    let session = building.harness_session.clone().unwrap();
    (building, session)
}

async fn running(served: &Served, session: &str) -> bool {
    sessions(served).await.iter().any(|row| row["id"] == session && row["running"] == true)
}

async fn within<F: std::future::Future<Output = bool>>(limit: std::time::Duration, check: impl Fn() -> F) -> bool {
    let until = std::time::Instant::now() + limit;
    while std::time::Instant::now() < until {
        if check().await {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn a_stop_that_waited_on_a_resume_which_let_go_stops_the_waves_calls_itself() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(WORKS_LONG).await;
    let (building, session) = cut_while_building(&rig, &wave).await;
    assert!(running(&served, &session).await, "a cut leaves its agent running");
    // As a Resume that claimed the wave and lets go once it reads the wave stopped, having started nothing.
    rig.fx.core.hosting.lock().unwrap().insert(wave.id.clone(), std::sync::Arc::new(tokio::sync::Notify::new()));
    let letting_go = tokio::spawn({
        let (core, id) = (rig.fx.core.clone(), wave.id.clone());
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            core.hosting.lock().unwrap().remove(&id);
        }
    });
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
    letting_go.await.unwrap();
    assert!(within(std::time::Duration::from_secs(5), || async { rig.svc.load(&building.id).await.unwrap().state == RunState::Stopped }).await, "its call was stopped");
    assert!(!running(&served, &session).await);
}

#[tokio::test]
async fn a_stop_with_no_host_stops_a_session_the_app_never_took_up() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(WORKS_LONG).await;
    let (_, session) = cut_while_building(&rig, &wave).await;
    // As when the app quit after the journal named the session and before it was taken up as a run of the wave.
    let store = rusqlite::Connection::open(rig.fx.core.data_dir().join("app.sqlite")).unwrap();
    assert_eq!(store.execute("DELETE FROM wave_calls WHERE session = ?1", [&session]).unwrap(), 1);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
    assert!(within(std::time::Duration::from_secs(5), || async { !running(&served, &session).await }).await, "its agent was stopped");
}

#[tokio::test]
async fn a_host_whose_clean_up_is_slow_stops_its_calls_before_it_waits_for_it() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(WORKS_LONG).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
    let building = until_state(&rig, &building, RunState::Working).await;
    let session = building.harness_session.clone().unwrap();
    rig.svc.wave_cleanups_held.store(true, std::sync::atomic::Ordering::SeqCst);
    // The host starts its next clean-up within a couple of seconds, and it waits.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
    assert!(within(std::time::Duration::from_secs(3), || async { !running(&served, &session).await }).await, "its call was stopped while the clean-up waits");
    rig.svc.wave_cleanups_held.store(false, std::sync::atomic::Ordering::SeqCst);
    until_wave(&rig, &wave.id, "let go", |w| !hosted(&rig, &w.id)).await;
}

#[tokio::test]
async fn a_hold_gossamr_made_while_the_prep_hands_over_starts_no_workflow_and_resume_hands_over_once_it_lifts() {
    let (_served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    let asked = "/repos/acme/webshop/branches/feat/cart";
    let not_found = || crate::codehost::github::testserver::Reply::status(404, r#"{"message": "Not Found"}"#);
    rig.fx.github_route(asked, vec![not_found().after(std::time::Duration::from_secs(3))]);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let handing_over = async {
        while !rig.fx.github_seen().iter().any(|(_, target)| target == asked) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), handing_over).await.expect("the prep ended and its branch was asked of GitHub");
    rig.fx.core.pause_workstream(&rig.fx.scope, &wave.workstream, crate::domain::workstream::PauseReason::Ceiling, crate::domain::Actor::Person).await.unwrap();
    let held = until_wave(&rig, &wave.id, "was held", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
    assert_eq!((held.state, held.said.as_deref(), held.resumable, held.workflow.as_deref()), (WaveState::Interrupted, Some(crate::runs::wave_host::WORKSTREAM_HELD), true, None));
    assert_eq!(runs_of(&tmp.join("opened.sh.count")), 0, "the workflow never ran");

    rig.fx.github_route(asked, vec![not_found()]);
    rig.fx.core.resume_workstream(&rig.fx.scope, &wave.workstream).await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
}

#[tokio::test]
async fn a_branch_github_couldnt_check_leaves_the_wave_for_you_to_resume_and_resume_hands_over() {
    let (_served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    let asked = "/repos/acme/webshop/branches/feat/cart";
    rig.fx.github_route(asked, vec![crate::codehost::github::testserver::Reply::status(502, r#"{"message": "Bad Gateway"}"#)]);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let cut = until_wave(&rig, &wave.id, "stopped", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
    assert_eq!((cut.state, cut.resumable, cut.workflow.as_deref()), (WaveState::Interrupted, true, None));
    assert!(cut.said.as_deref().is_some_and(|said| said.contains("couldn't check that feat/cart is a new branch")), "{:?}", cut.said);

    rig.fx.github_route(asked, vec![crate::codehost::github::testserver::Reply::status(404, r#"{"message": "Not Found"}"#)]);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
}

#[tokio::test]
async fn a_prep_that_answered_nothing_fails_the_wave_for_good_and_says_why() {
    let (_served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave("{\"prompt\": null}\n{\"say\": \"Nothing to do.\"}\n{\"end\": \"done\"}").await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let ended = until_wave(&rig, &wave.id, "ended", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
    println!("the prep that answered nothing: {:?} {:?}", ended.state, ended.said);
    assert_eq!((ended.state, ended.resumable), (WaveState::Failed, false), "{:?}", ended.said);
    assert!(ended.said.as_deref().is_some_and(|said| said.contains("gave no arguments")), "{:?}", ended.said);
}

#[tokio::test]
async fn a_call_a_harness_restart_cut_is_followed_again_once_the_waves_resume_starts_it_again() {
    let (_repo, _, git) = bare_repo();
    let mut served = Served::idle();
    let dir = served.dir.clone();
    let setup = || harness::work::Setup::new(Some(git.home.clone()), dir.clone()).with_shell_env(crate::runs::env::RunEnv::from_pairs(git.env.clone()));
    // A resume starts past the turn it was in: the second is the one the host's carry on starts.
    served.serve_on(&format!("{WORKS_LONG}\n{WORKS_LONG}"), 8, setup());
    let pipeline = tempfile::tempdir().unwrap();
    let root = pipeline.path().canonicalize().unwrap();
    stand_in_pipeline(&root);
    let rig = on_harness_tuned(&served, MOCK, 6, crate::runs::on_harness::CATCH_UP_TAKES_UP_TO, std::time::Duration::ZERO, |svc| svc.with_pipeline_root(root.clone())).await;
    repo_files(rig.fx.github_routes.as_ref().unwrap(), true, true);
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, None, Some("Release 2".into())).await.unwrap();
    let wave = rig.fx.core.propose_wave(&rig.fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["T01. Cart".into()], None, "Ready to build.").await.unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
    let building = until_state(&rig, &building, RunState::Working).await;
    let session = building.harness_session.clone().unwrap();

    served.shut_down().await;
    let cut = until_wave(&rig, &wave.id, "was cut", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
    println!("after the harness stopped: {:?} {:?}", cut.state, cut.said);
    served.serve_drivers(vec![("mock".into(), std::sync::Arc::new(served.mock()) as std::sync::Arc<dyn harness::driver::Driver>)], 8, setup).await;
    until_detail(&rig, &building, crate::runs::consumer::CUT).await;
    let closed = |rig: &Rig| {
        let (core, session) = (rig.fx.core.clone(), session.clone());
        async move { core.session_run(&session).await.unwrap().is_some_and(|(_, follow)| follow.closed) }
    };
    assert!(closed(&rig).await, "a harness that stopped leaves the app not following it");

    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    assert!(within(std::time::Duration::from_secs(10), || async { running(&served, &session).await }).await, "the host started it again");
    assert!(within(std::time::Duration::from_secs(5), || async { !closed(&rig).await }).await, "and the app follows it again");
    until_state(&rig, &building, RunState::Working).await;
}

#[tokio::test]
async fn a_stop_while_an_ending_host_waits_on_its_clean_up_stops_the_waves_calls_once_it_lets_go() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(WORKS_LONG).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let building = rig.svc.load(&build_run(&rig, &wave.id).await).await.unwrap();
    let building = until_state(&rig, &building, RunState::Working).await;
    let session = building.harness_session.clone().unwrap();
    rig.svc.wave_cleanups_held.store(true, std::sync::atomic::Ordering::SeqCst);
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    // Cut, as when the app quits: the host ends, not for good, and waits on its clean-up.
    rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
    until_wave(&rig, &wave.id, "was cut", |w| w.said.is_some()).await;
    assert!(hosted(&rig, &wave.id), "still waiting on its clean-up");
    // As the guard's stop: a host is here, so it leaves the wave's other calls to it.
    assert!(rig.fx.core.stop_hosted_wave(&wave.id, WAVE_MERGES).await.unwrap());
    rig.svc.wave_cleanups_held.store(false, std::sync::atomic::Ordering::SeqCst);
    until_wave(&rig, &wave.id, "let go", |w| !hosted(&rig, &w.id)).await;
    assert!(within(std::time::Duration::from_secs(5), || async { !running(&served, &session).await }).await, "the build was stopped");
}

#[tokio::test]
async fn a_workflow_host_that_couldnt_start_leaves_the_prep_to_resume_and_the_wave_keeps_no_workflow() {
    let (served, rig, _pipeline, _root, wave, tmp, _repo) = host_wave(PREPARES).await;
    let asked = "/repos/acme/webshop/branches/feat/cart";
    rig.fx.github_route(asked, vec![crate::codehost::github::testserver::Reply::status(404, r#"{"message": "Not Found"}"#).after(std::time::Duration::from_secs(2))]);
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let handing_over = async {
        while !rig.fx.github_seen().iter().any(|(_, target)| target == asked) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), handing_over).await.expect("the prep ended and its branch was asked of GitHub");
    let refuse = served.dir.join(crate::runs::link::served::REFUSE_LAUNCHES);
    std::fs::write(&refuse, "").unwrap();
    let held = until_wave(&rig, &wave.id, "stopped", |w| w.state != WaveState::Running && !hosted(&rig, &w.id)).await;
    assert_eq!((held.state, held.said.as_deref(), held.resumable, held.workflow.as_deref(), held.args.is_none()), (WaveState::Interrupted, Some(crate::runs::wave_host::AGENTS_MOVED), true, None, true));

    std::fs::remove_file(&refuse).unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Resume).await.unwrap();
    until_wave(&rig, &wave.id, "reached its slow step", |_| runs_of(&tmp.join("slow.sh.count")) == 1).await;
}

#[tokio::test]
async fn after_a_restart_a_cut_waves_card_lists_the_calls_its_journals_hold_without_a_resume() {
    let (served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(WORKS_LONG).await;
    let (building, session) = cut_while_building(&rig, &wave).await;
    // As when the app quit after the journal named the build and before the card listed it.
    let store = rusqlite::Connection::open(rig.fx.core.data_dir().join("app.sqlite")).unwrap();
    assert_eq!(store.execute("UPDATE waves SET calls = NULL WHERE id = ?1", [&wave.id]).unwrap(), 1);
    assert!(rig.fx.core.wave_by_id(&wave.id).await.unwrap().unwrap().calls.is_empty());

    rig.svc.list_unhosted_wave_calls().await;
    let listed = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!(listed.state, WaveState::Interrupted, "nothing resumed");
    assert!(!hosted(&rig, &wave.id));
    let build = listed.calls.iter().find(|c| c.session.as_deref() == Some(session.as_str())).expect("the build is listed");
    assert_eq!(build.run_id.as_deref(), Some(building.id.as_str()));
    assert!(listed.calls.iter().any(|c| c.run == listed.prep.clone().unwrap()), "and the prep's call");
    assert!(running(&served, &session).await, "its agent is left as it was");
}
