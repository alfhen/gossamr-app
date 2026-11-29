//! Gemini runs on the harness: the mock stands in for agy, served under the `gemini` driver's name so the app opens it
//! as it opens Gemini, with agy's capabilities: a tool call is cut at 180 s, so `ask` returns early and the answer is
//! the next prompt, and a deny ends the turn.

use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::connections::Driver;
use crate::domain::RunFailure;

/// A harness that serves the mock playing `script` as `gemini`, and the app on it, with every instance on Gemini.
async fn on_gemini(script: &str) -> (tempfile::TempDir, Served, Git, Rig) {
    let (repo, setup, git) = bare_repo();
    let mut served = Served::idle();
    served.serve_as(script, 4, setup, "gemini");
    let rig = on_harness_tuned(&served, "claude", 6, CATCH_UP_TAKES_UP_TO, Duration::ZERO, crate::runs::rig::driven(Driver::Gemini)).await;
    (repo, served, git, rig)
}

#[test]
fn a_gemini_run_opens_on_the_harnesss_gemini_driver() {
    assert_eq!(provider_for("claude", Driver::Gemini), "gemini");
    assert_eq!(provider_for(MOCK, Driver::Gemini), MOCK);
    assert!(Driver::ALL.into_iter().all(runs_on_harness));
}

/// agy's capabilities: the `ask` call returns before agy's cut, so the answer comes as the next prompt.
const ASKS_STREAMS_AND_GOES_ON: &str = r#"{"capabilities": {"tool_call_limit_ms": 300, "deny_ends_turn": true}}
{"prompt": null}
{"delta": "Reading "}
{"delta": "the cart."}
{"say": "Reading the cart."}
{"call": {"name": "ask", "input": {"question": "Which colour should the button be?"}}}
{"say": "I'll wait for your answer."}
{"end": "done"}
{"prompt": null}
{"say": "Blue it is."}
{"end": "done"}
{"prompt": null}
{"say": "On it."}
{"sleep": 600000}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn a_gemini_run_streams_its_text_asks_takes_your_answer_as_its_next_prompt_and_a_stop_reads_stopped() {
    let (_repo, served, git, rig) = on_gemini(ASKS_STREAMS_AND_GOES_ON).await;
    let lives = Arc::new(Mutex::new(Vec::<String>::new()));
    let heard = lives.clone();
    rig.svc.harness.as_ref().unwrap().link.on_live_text(Arc::new(move |block| heard.lock().unwrap().push(block.text.to_owned())));
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsAnswer).await;
    assert_eq!(asking.needs.as_deref(), Some("Which colour should the button be?"));
    let session = asking.harness_session.clone().expect("the run is its session");
    let listed = sessions(&served).await.into_iter().find(|row| row["id"] == session.as_str()).expect("listed");
    assert_eq!(listed["provider"], "gemini");
    assert!(git.worktree(&asking.spec.name).is_dir(), "in the worktree the harness made");
    assert!(rig.cli.0.lock().unwrap().calls.is_empty(), "no old path");
    assert_eq!(asking.agent_permissions, None, "agy's own settings decide: the run shows no mode of Gossamr's");
    assert!(lives.lock().unwrap().starts_with(&["Reading ".to_owned(), "Reading the cart.".to_owned()]), "live text: {:?}", lives.lock().unwrap());

    // Past agy's cut: the call returned, the turn ended, and the question is still open.
    turn_ended(&rig, &run).await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer, "the question outlives the turn");
    rig.svc.answer(&run.id, "Blue").await.unwrap();
    until_detail(&rig, &run, "Blue it is.").await;
    assert!(prompted(&served, &session, "Blue").await, "the answer reached agy as a prompt");
    rig.svc.message_agent(&run.id, "Make it darker.", crate::domain::Actor::Person).await.unwrap();
    until_detail(&rig, &run, "On it.").await;
    rig.svc.stop(&run.id).await.unwrap();
    until_state(&rig, &run, RunState::Stopped).await;
}

/// Until the run's timeline says its turn finished.
async fn turn_ended(rig: &Rig, run: &Run) {
    tokio::time::timeout(WAIT, async {
        while !rig.fx.core.run_events(&run.id).await.unwrap().iter().any(|row| row.kind == "done") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the turn ended");
}

const ASKS_PERMISSION: &str = r#"{"capabilities": {"deny_ends_turn": true}}
{"prompt": null}
{"permission": {"kind": "command", "tool": "execute", "input": {"command": "git push"}}}
{"say": "Pushed."}
{"end": "done"}
{"prompt": null}"#;

#[tokio::test]
async fn permission_a_gemini_request_comes_to_needs_you_and_a_deny_stops_the_run_after_a_deny() {
    let (_repo, served, _git, rig) = on_gemini(ASKS_PERMISSION).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsPermission).await;
    let request = asking.permissions[0].clone();
    assert_eq!((request.tool.as_str(), request.input["command"].as_str()), ("execute", Some("git push")));
    rig.svc.answer_permission(&run.id, &request.id, Decision::Deny).await.unwrap();
    let denied = until_detail(&rig, &run, crate::runs::consumer::STOPPED_AFTER_DENY).await;
    assert_ne!(denied.state, RunState::NeedsPermission);
    let decisions: Vec<Decision> = answers(&served, &denied).await.into_iter().map(|(_, decision, _)| decision).collect();
    assert_eq!(decisions, [Decision::Deny]);
}

const SIGNED_OUT: &str = r#"{"prompt": null}
{"signed_out": "Authentication required"}
{"prompt": null}"#;

#[tokio::test]
async fn a_signed_out_agy_fails_the_run_as_not_signed_in() {
    let (_repo, _served, _git, rig) = on_gemini(SIGNED_OUT).await;
    let run = rig.launched(1).await;
    let failed = until_state(&rig, &run, RunState::Failed).await;
    assert_eq!(failed.failure, Some(RunFailure::NotSignedIn), "{:?}", failed.error);
}

#[tokio::test]
async fn a_gemini_run_is_not_handed_over_to_terminal_since_agy_has_no_resume_there() {
    let (_repo, served, _git, rig) = on_gemini(ASKS_STREAMS_AND_GOES_ON).await;
    let run = rig.launched(1).await;
    let asking = until_state(&rig, &run, RunState::NeedsAnswer).await;
    turn_ended(&rig, &run).await;
    rig.svc.answer(&run.id, "Blue").await.unwrap();
    until_detail(&rig, &run, "Blue it is.").await;
    until_state(&rig, &run, RunState::Done).await;
    let refused = rig.svc.attach(&run.id).await.unwrap_err().to_string();
    assert_eq!(refused, "agy has no command to resume a session in Terminal, so this run stays in Gossamr.");
    assert!(!rig.get(&run).await.handed_over && rig.opened.0.lock().unwrap().is_empty(), "nothing was stopped or opened");
    let session = asking.harness_session.unwrap();
    assert!(sessions(&served).await.iter().any(|row| row["id"] == session.as_str() && row["handed_over"] != true));
}
