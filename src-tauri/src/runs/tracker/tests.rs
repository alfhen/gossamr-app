use std::path::Path;
use std::sync::Arc;

use chrono::Duration as Span;

use super::*;
use crate::runs::toolchain::Toolchain;
use std::path::PathBuf;
use crate::runs::cli::{AgentEntry, ShortId, TimelineLine};
use crate::runs::index::RunIndex;
use crate::runs::rig::{line, ready, Rig};
use crate::runs::state::{quiet_for, QUIET_AFTER};
use crate::runs::testing::FakeCli;

const FAKE_TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

const SUMMARY: &str = "Triage complete: one line.";

fn permission(entry: &mut AgentEntry) {
    entry.status = Some("waiting".into());
    entry.waiting_for = Some("permission prompt".into());
}

fn working(entry: &mut AgentEntry) {
    entry.state = Some("working".into());
    entry.status = Some("busy".into());
    entry.waiting_for = None;
    entry.pid = Some(4242);
}

async fn launched() -> (Rig, Run) {
    let rig = ready().await;
    let run = rig.launched(1).await;
    (rig, run)
}

#[tokio::test]
async fn a_run_follows_its_session_from_working_to_a_permission_prompt_and_back_to_done() {
    let (rig, run) = launched().await;
    let id = run.short_id.clone().unwrap();
    assert_eq!(run.state, RunState::Launching);

    rig.poll().await;
    let now = rig.get(&run).await;
    assert_eq!(now.state, RunState::Working);
    assert_eq!(now.session_id.as_deref(), Some("b0000001-0000-4000-8000-000000000000"));
    assert!(rig.noticed().is_empty());

    rig.job(&id, |j| j.needs = Some("approve Bash: touch /work/scratch.txt".into()));
    rig.session(&run, permission);
    rig.poll().await;
    let asked = rig.get(&run).await;
    assert_eq!((asked.state, asked.needs.as_deref()), (RunState::NeedsPermission, Some("approve Bash: touch /work/scratch.txt")));
    assert_eq!(rig.noticed(), [(Attention::Needs, RunState::NeedsPermission)]);

    rig.poll().await;
    assert_eq!(rig.noticed().len(), 1, "the same prompt doesn't notify again");

    rig.job(&id, |j| j.needs = None);
    rig.session(&run, working);
    rig.poll().await;
    let resumed = rig.get(&run).await;
    assert_eq!((resumed.state, resumed.needs), (RunState::Working, None));

    rig.cli.with(|s| {
        s.answers.insert("b0000001-0000-4000-8000-000000000000".into(), "It is the cart rounding.\nFor Jira: close as duplicate.".into());
    });
    rig.job(&id, |j| {
        j.result = Some(SUMMARY.into());
        j.worktree_branch = Some("worktree-eng-1-fix-cart-0001".into());
        j.tokens = Some(578_000);
    });
    rig.session(&run, |e| {
        e.state = Some("done".into());
        e.status = Some("idle".into());
    });
    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!(done.state, RunState::Done);
    assert_eq!(done.result.as_deref(), Some("It is the cart rounding.\nFor Jira: close as duplicate."));
    assert_eq!((done.summary.as_deref(), done.result_complete), (Some(SUMMARY), true));
    assert_eq!((done.tokens, done.branch.as_deref()), (Some(578_000), Some("worktree-eng-1-fix-cart-0001")));
    assert!(done.ended_at.is_some());
    assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));
    assert!(rig.svc.index.live().is_empty(), "a finished run leaves the index's live list");
    assert!(!rig.changes.lock().unwrap().is_empty());

    rig.set(&run, |r| r.ended_at = Some(Utc::now() - Span::hours(7))).await;
    let polls = rig.cli.0.lock().unwrap().listings;
    rig.poll().await;
    assert_eq!(rig.cli.0.lock().unwrap().listings, polls, "nothing unfinished or lately finished, so claude isn't asked");
}

#[tokio::test]
async fn a_listing_that_is_ahead_of_a_lagging_state_file_wins() {
    let (rig, run) = launched().await;
    rig.job(&run.short_id.clone().unwrap(), |j| j.state = Some("working".into()));
    rig.session(&run, |e| e.state = Some("done".into()));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);
}

#[tokio::test]
async fn an_entry_that_disappears_makes_the_run_unknown_and_it_recovers_when_it_returns() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.cli.with(|s| s.sessions.clear());
    rig.poll().await;
    let lost = rig.get(&run).await;
    assert_eq!((lost.state, lost.error.as_deref()), (RunState::Unknown, Some("This session isn't listed any more")));
    assert!(rig.noticed().is_empty(), "unknown doesn't interrupt");
    assert_eq!(rig.svc.index.live().len(), 1, "it may still come back");

    rig.cli.with(|s| s.sessions.push(AgentEntry { name: None, ..FakeCli::session("b0000001", &run.expected_worktree) }));
    rig.poll().await;
    let back = rig.get(&run).await;
    assert_eq!((back.state, back.error), (RunState::Working, None));
}

#[tokio::test]
async fn a_session_that_stays_unlisted_fails_after_ten_minutes_frees_its_slot_and_is_noticed() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.cli.with(|s| s.sessions.clear());
    rig.poll().await;
    let lost = rig.get(&run).await;
    assert_eq!(lost.state, RunState::Unknown);
    assert!(lost.last_progress_at > Utc::now() - Span::seconds(5), "the clock starts when it first goes missing");
    assert_eq!(rig.svc.index.live().len(), 1);

    rig.set(&run, |r| r.last_progress_at = Utc::now() - Span::minutes(9)).await;
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Unknown);

    rig.set(&run, |r| r.last_progress_at = Utc::now() - Span::minutes(11)).await;
    rig.poll().await;
    let failed = rig.get(&run).await;
    assert_eq!((failed.state, failed.error.as_deref()), (RunState::Failed, Some(crate::runs::state::LOST)));
    assert!(failed.ended_at.is_some());
    assert!(rig.svc.index.live().is_empty(), "the slot is free again");
    assert_eq!(rig.noticed(), [(Attention::Failed, RunState::Failed)]);
}

#[tokio::test]
async fn an_odd_state_that_later_disappears_gets_its_own_ten_minutes() {
    let (rig, run) = launched().await;
    rig.session(&run, |e| e.state = Some("paused-by-quota".into()));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Unknown);
    rig.set(&run, |r| r.last_progress_at = Utc::now() - Span::hours(3)).await;
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Unknown, "still listed, so it stays unknown");

    rig.cli.with(|s| s.sessions.clear());
    rig.poll().await;
    rig.poll().await;
    let after = rig.get(&run).await;
    assert_eq!((after.state, after.error.as_deref()), (RunState::Unknown, Some(crate::runs::state::NOT_LISTED)));
}

#[tokio::test]
async fn a_launch_that_never_shows_up_fails_after_90_seconds_and_is_noticed() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    rig.poll().await;
    assert_eq!(rig.get(&queued).await.state, RunState::Queued, "a queued run is left alone");

    let run = rig.launched(2).await;
    rig.cli.with(|s| s.sessions.clear());
    rig.set(&run, |r| r.launched_at = Some(Utc::now() - Span::seconds(60))).await;
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Launching);

    rig.set(&run, |r| r.launched_at = Some(Utc::now() - Span::seconds(91))).await;
    rig.poll().await;
    let lost = rig.get(&run).await;
    assert_eq!((lost.state, lost.error.as_deref()), (RunState::Failed, Some("Launch wasn't found")));
    assert_eq!(rig.noticed(), [(Attention::Failed, RunState::Failed)]);
}

#[tokio::test]
async fn blocked_on_a_login_is_a_system_block_and_a_plain_block_is_a_question() {
    let (rig, run) = launched().await;
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.status = Some("idle".into());
        e.needs = Some("login required \u{2014} run /login".into());
    });
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::SystemBlocked);

    rig.session(&run, |e| {
        e.pid = None;
        e.needs = None;
    });
    rig.job(&run.short_id.clone().unwrap(), |j| j.needs = Some("Which environment should I look at?".into()));
    rig.poll().await;
    let asked = rig.get(&run).await;
    assert_eq!((asked.state, asked.needs.as_deref()), (RunState::NeedsAnswer, Some("Which environment should I look at?")));
    assert_eq!(rig.noticed(), [(Attention::Needs, RunState::SystemBlocked), (Attention::Needs, RunState::NeedsAnswer)]);
}

#[tokio::test]
async fn a_working_session_without_a_process_fails_on_the_second_poll_in_a_row() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.session(&run, |e| e.pid = None);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    rig.session(&run, |e| e.pid = Some(1));
    rig.poll().await;
    rig.session(&run, |e| e.pid = None);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "a poll with a process starts the count again");
    rig.poll().await;
    let died = rig.get(&run).await;
    assert_eq!((died.state, died.error.as_deref()), (RunState::Failed, Some("The agent process ended unexpectedly")));
    assert_eq!(rig.noticed(), [(Attention::Failed, RunState::Failed)]);
}

#[tokio::test]
async fn a_stop_done_in_terminal_shows_as_stopped_without_a_notice() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.session(&run, |e| {
        e.state = Some("stopped".into());
        e.pid = None;
    });
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
    assert!(rig.noticed().is_empty());
}

#[tokio::test]
async fn sessions_that_match_no_run_are_ignored() {
    let (rig, run) = launched().await;
    rig.cli.with(|s| {
        s.sessions.push(FakeCli::session("f0f0f0f0", std::path::Path::new("/tmp/foreign")));
        s.sessions.push(AgentEntry { kind: Some("interactive".into()), id: None, ..FakeCli::session("00000000", &run.expected_worktree) });
    });
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    assert_eq!(rig.fx.core.runs_list(&RunQuery::default()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_run_found_by_its_worktree_path_gets_the_short_id_and_goes_in_the_index() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    rig.set(&run, |r| r.state = RunState::Launching).await;
    rig.cli.with(|s| s.sessions.push(FakeCli::session("c0ffee01", &run.expected_worktree)));
    rig.poll().await;
    let found = rig.get(&run).await;
    assert_eq!((found.state, found.short_id.as_ref().map(ShortId::as_str)), (RunState::Working, Some("c0ffee01")));
    let [entry] = rig.svc.index.live().try_into().unwrap();
    assert_eq!(entry.short_id, found.short_id);
}

#[tokio::test]
async fn timeline_lines_become_events_once() {
    let (rig, run) = launched().await;
    let id = run.short_id.clone().unwrap();
    rig.job(&id, |j| j.timeline = vec![line("2026-09-30T10:00:00Z", "working", "Started"), line("2026-09-30T10:01:00Z", "working", "grep -rn cart src")]);
    rig.poll().await;
    rig.poll().await;
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(events.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["Started", "grep -rn cart src"]);
    assert_eq!(events[1].kind, "working");

    rig.job(&id, |j| j.timeline.push(line("2026-09-30T10:02:00Z", "working", "Reading cart.rs")));
    rig.poll().await;
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(events[2].text, "Reading cart.rs");
}

#[tokio::test]
async fn timeline_lines_without_a_time_or_text_are_handled_and_not_repeated() {
    let (rig, run) = launched().await;
    rig.job(&run.short_id.clone().unwrap(), |j| {
        j.timeline = vec![
            line("2026-09-30T10:00:00Z", "working", "Started"),
            TimelineLine { at: None, state: Some("blocked".into()), detail: Some("Needs a decision".into()), text: None },
            TimelineLine::default(),
            TimelineLine { at: Some("1790000500000".into()), state: None, detail: Some("a detail".into()), text: Some("a title".into()) },
        ]
    });
    rig.poll().await;
    rig.poll().await;
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(events.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["Started", "Needs a decision", "a title"]);
    assert_eq!(events[2].detail.as_deref(), Some("a detail"));
    assert_eq!(events[2].kind, "update");
}

#[tokio::test]
async fn at_most_500_events_are_kept_and_the_501st_is_dropped() {
    let (rig, run) = launched().await;
    let many = |n: usize| (0..n).map(|i| line(&format!("2026-09-30T10:{:02}:{:02}Z", i / 60, i % 60), "working", &format!("step {i}"))).collect::<Vec<_>>();
    rig.job(&run.short_id.clone().unwrap(), |j| j.timeline = many(501));
    rig.poll().await;
    rig.poll().await;
    let events = rig.fx.core.run_events(&run.id).await.unwrap();
    assert_eq!(events.len(), 500);
    assert_eq!(events.last().unwrap().text, "step 499");
}

#[tokio::test]
async fn secrets_are_redacted_before_anything_is_stored() {
    let (rig, run) = launched().await;
    let id = run.short_id.clone().unwrap();
    rig.job(&id, |j| {
        j.timeline = vec![TimelineLine {
            at: Some("2026-09-30T10:00:00Z".into()),
            state: Some("working".into()),
            detail: Some(format!("git push https://{FAKE_TOKEN}@github.com/acme/webshop")),
            text: Some(format!("export GITHUB_TOKEN={FAKE_TOKEN}")),
        }];
        j.detail = Some(format!("using {FAKE_TOKEN}"));
        j.needs = Some(format!("approve Bash: curl -H 'Authorization: Bearer {FAKE_TOKEN}' x"));
    });
    rig.session(&run, permission);
    rig.poll().await;
    rig.job(&id, |j| j.result = Some(format!("found AKIAIOSFODNN7EXAMPLE and {FAKE_TOKEN}")));
    rig.session(&run, |e| {
        e.state = Some("done".into());
        e.status = None;
        e.waiting_for = None;
    });
    rig.poll().await;

    let stored = serde_json::to_string(&(rig.get(&run).await, rig.fx.core.run_events(&run.id).await.unwrap())).unwrap();
    assert!(!stored.contains("abcdefghijklmnop") && !stored.contains("AKIAIOSFODNN7EXAMPLE"), "{stored}");
    assert!(stored.contains("[redacted]"));
}

#[tokio::test]
async fn words_from_a_job_are_capped() {
    let (rig, run) = launched().await;
    let long = "x".repeat(5_000);
    rig.job(&run.short_id.clone().unwrap(), |j| {
        j.detail = Some(long.clone());
        j.needs = Some(long.clone());
        j.timeline = vec![TimelineLine { at: Some("2026-09-30T10:00:00Z".into()), state: None, detail: Some(long.clone()), text: Some(long.clone()) }];
    });
    rig.session(&run, permission);
    rig.poll().await;
    let now = rig.get(&run).await;
    assert_eq!((now.needs.unwrap().len(), now.last_detail.unwrap().len()), (500, 500));
    let event = rig.fx.core.run_events(&run.id).await.unwrap().remove(0);
    assert_eq!((event.text.len(), event.detail.unwrap().len()), (500, 2_048));
}

#[tokio::test]
async fn being_quiet_never_notifies_and_new_tokens_reset_the_clock() {
    let (rig, run) = launched().await;
    let id = run.short_id.clone().unwrap();
    rig.poll().await;
    rig.set(&run, |r| {
        r.launched_at = Some(Utc::now() - Span::hours(3));
        r.last_progress_at = Utc::now() - Span::minutes(45);
        r.tokens = Some(100);
    })
    .await;
    rig.job(&id, |j| j.tokens = Some(100));
    rig.poll().await;
    let quiet = rig.get(&run).await;
    assert_eq!(quiet.state, RunState::Working);
    assert!(quiet_for(&quiet, Utc::now()).is_some_and(|d| d >= QUIET_AFTER));
    assert!(rig.noticed().is_empty());

    rig.job(&id, |j| j.tokens = Some(101));
    rig.poll().await;
    assert_eq!(quiet_for(&rig.get(&run).await, Utc::now()), None);
    assert!(rig.noticed().is_empty());
}

#[tokio::test]
async fn a_poll_that_cannot_list_sessions_changes_nothing() {
    let (rig, run) = launched().await;
    rig.cli.with(|s| s.list_fails = true);
    let polled = rig.svc.poll_at(Utc::now()).await;
    assert!(polled.busy);
    assert_eq!(rig.get(&run).await.state, RunState::Launching);
}

#[test]
fn notices_say_what_the_plan_says() {
    let run = |state: RunState, needs: Option<&str>, error: Option<&str>| {
        let mut r = Run::queued("r".into(), "p".into(), "c".into(), Some(crate::domain::ItemRef { connection_id: "c".into(), external_id: "10".into(), key: "CE-806".into() }), crate::domain::fixtures::run_spec(), Utc::now());
        (r.state, r.needs, r.error) = (state, needs.map(Into::into), error.map(Into::into));
        r
    };
    let n = notice_text(&run(RunState::NeedsPermission, Some("approve Bash: rm x"), None), Attention::Needs);
    assert_eq!((n.title.as_str(), n.body.as_str()), ("CE-806 needs you", "Claude wants to run a command"));
    let n = notice_text(&run(RunState::NeedsAnswer, Some("Which environment?"), None), Attention::Needs);
    assert_eq!(n.body, "Which environment?");
    assert_eq!(notice_text(&run(RunState::NeedsAnswer, None, None), Attention::Needs).body, "It is waiting for you");
    assert_eq!(notice_text(&run(RunState::SystemBlocked, None, None), Attention::Needs).body, "Claude needs you to sign in");
    let n = notice_text(&run(RunState::Done, None, None), Attention::Done);
    assert_eq!((n.title.as_str(), n.body.as_str()), ("CE-806 finished", "Open it to see what it found"));
    let n = notice_text(&run(RunState::Failed, None, Some("Claude isn't signed in.")), Attention::Failed);
    assert_eq!((n.title.as_str(), n.body.as_str()), ("CE-806 couldn't start", "Claude isn't signed in."));
    let n = notice_text(&run(RunState::Failed, None, Some("The agent process ended unexpectedly")), Attention::Failed);
    assert_eq!(n.title, "CE-806 stopped unexpectedly");
    let n = notice_text(&run(RunState::Failed, None, Some("This session hasn't been listed for 10 minutes")), Attention::Failed);
    assert_eq!(n.title, "CE-806 lost its session");
}

#[test]
fn focusing_within_30_seconds_opens_the_run_once_and_later_opens_nothing() {
    let open = OpenOnFocus::default();
    let t0 = Instant::now();
    assert_eq!(open.take(t0), None, "nothing pending");
    open.record("run-1", t0);
    assert_eq!(open.take(t0 + Duration::from_secs(29)).as_deref(), Some("run-1"));
    assert_eq!(open.take(t0 + Duration::from_secs(29)), None, "once");

    open.record("run-2", t0);
    assert_eq!(open.take(t0 + Duration::from_secs(31)), None, "too late");
    assert_eq!(open.take(t0 + Duration::from_secs(1)), None, "and it is gone");

    open.record("run-3", t0);
    open.record("run-4", t0 + Duration::from_secs(5));
    assert_eq!(open.take(t0 + Duration::from_secs(10)).as_deref(), Some("run-4"), "the latest notification wins");
}

#[tokio::test]
async fn a_run_is_never_stopped_for_how_long_it_has_run_or_how_many_tokens_it_used() {
    let (rig, run) = launched().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| j.tokens = Some(u64::MAX / 2));
    rig.set(&run, |r| r.launched_at = Some(Utc::now() - Span::days(3))).await;
    rig.svc.poll_at(Utc::now() + Span::days(3)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    assert!(rig.cli.0.lock().unwrap().stops.is_empty());
}

/// The session ends with `result` as its last message and `state.json` holds only the one-line summary.
fn finish_with(rig: &Rig, run: &Run, result: &str) {
    let short = run.short_id.as_ref().unwrap();
    rig.job(short, |j| j.result = Some(SUMMARY.into()));
    rig.cli.with(|s| {
        s.answers.insert(format!("{short}-0000-4000-8000-000000000000"), result.into());
    });
    rig.session(run, |e| {
        e.state = Some("done".into());
        e.status = Some("idle".into());
    });
}

async fn comment_drafts(rig: &Rig) -> Vec<crate::domain::Proposal> {
    let all = rig.fx.core.proposals(&crate::domain::ProposalQuery::default()).await.unwrap();
    all.into_iter().filter(|p| matches!(p.intent, crate::domain::Intent::Comment { .. })).collect()
}

#[tokio::test]
async fn an_answer_over_the_limit_is_cut_as_prose_without_preserving_draft_headings() {
    let (rig, run) = launched().await;
    rig.poll().await;
    let long = format!("{}\n\nFor Jira:\nClose it as a duplicate of CA-9.", "Findings, at length. ".repeat(1_500));
    assert!(long.chars().count() > RESULT_KEPT);
    finish_with(&rig, &run, &long);
    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!(done.result.as_deref(), Some(long.chars().take(RESULT_KEPT).collect::<String>().as_str()));
    assert!(done.result_complete);
    assert!(comment_drafts(&rig).await.is_empty());
}

#[tokio::test]
async fn finishing_any_role_leaves_the_report_for_pip_without_drafting_or_writing() {
    for role in ["investigate", "triage", "plan", "build", "review", "verify", "custom-role"] {
        let rig = ready().await;
        let run = rig.launched_as(1, role).await;
        rig.poll().await;
        let answer = "# Plan\nRound once.\n\nFor Jira:\nFound the cause.\n\nSubtasks:\n- One\n- Two\n- Three\n\nVerdict: pass";
        finish_with(&rig, &run, answer);
        rig.poll().await;
        rig.poll().await;
        assert!(rig.fx.core.proposals(&crate::domain::ProposalQuery::default()).await.unwrap().is_empty(), "{role}");
        assert!(rig.fx.tracker.intents().is_empty());
        assert_eq!(rig.fx.core.run_outcome(&run.id).await.unwrap().note.as_deref(), Some(answer));
        assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));
    }
}

#[tokio::test]
async fn a_ticketless_report_never_creates_an_automatic_ticket_draft() {
    let rig = ready().await;
    let run = rig.launched_ticketless(1).await;
    rig.poll().await;
    finish_with(&rig, &run, "New ticket:\nTitle: Add backoff\nKind: bug\nA description");
    rig.poll().await;
    assert!(rig.fx.core.proposals(&crate::domain::ProposalQuery::default()).await.unwrap().is_empty());
    assert!(rig.fx.tracker.intents().is_empty());
}

fn finish_without_a_transcript(rig: &Rig, run: &Run, summary: &str) {
    rig.job(run.short_id.as_ref().unwrap(), |j| j.result = Some(summary.into()));
    rig.session(run, |e| {
        e.state = Some("done".into());
        e.status = Some("idle".into());
    });
}

fn session_of(run: &Run) -> String {
    format!("{}-0000-4000-8000-000000000000", run.short_id.as_ref().unwrap())
}

#[tokio::test]
async fn a_run_whose_transcript_never_appears_keeps_the_summary_says_so_and_drafts_nothing() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_without_a_transcript(&rig, &run, "Triage complete. For Jira:\nA marker inside a summary.");
    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!(done.state, RunState::Done);
    assert_eq!((done.result.as_deref(), done.summary.as_deref(), done.result_complete), (done.summary.as_deref(), Some("Triage complete. For Jira:\nA marker inside a summary."), false));
    assert_eq!(rig.cli.0.lock().unwrap().answer_reads.len(), 1, "one look at the transition, no sleeping while the tracker holds its lock");
    assert!(comment_drafts(&rig).await.is_empty(), "a bare summary is never drafted from, whatever it says");
    assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));
}

#[tokio::test]
async fn a_final_message_that_lands_after_the_session_is_listed_done_is_found_without_drafting() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.cli.with(|s| s.answer_misses = 2);
    finish_with(&rig, &run, "Found it.\n\nFor Jira:\nAdd a backoff.");
    rig.poll().await;
    assert!(!rig.get(&run).await.result_complete && comment_drafts(&rig).await.is_empty());
    rig.poll().await;
    assert!(!rig.get(&run).await.result_complete);

    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!((done.result.as_deref(), done.result_complete), (Some("Found it.\n\nFor Jira:\nAdd a backoff."), true));
    assert_eq!(done.summary.as_deref(), Some(SUMMARY));
    assert_eq!(rig.cli.0.lock().unwrap().answer_reads.len(), 3);
    assert!(comment_drafts(&rig).await.is_empty());
    assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));
}

#[tokio::test]
async fn the_transcript_is_looked_for_by_session_id_under_the_runs_worktree_and_reported_folder() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| j.worktree_path = Some("/reported/by/state/json".into()));
    finish_with(&rig, &run, "Fine.");
    rig.poll().await;
    let reads = rig.cli.0.lock().unwrap().answer_reads.clone();
    let [(session, folders), ..] = reads.as_slice() else { panic!("{reads:?}") };
    assert_eq!(session, &session_of(&run));
    assert!(folders.contains(&PathBuf::from("/reported/by/state/json")) && folders.contains(&run.expected_worktree), "{folders:?}");
}

#[tokio::test]
async fn the_timelines_done_text_stands_in_when_the_transcript_cannot_be_read() {
    let (rig, run) = launched().await;
    rig.poll().await;
    let answer = "Done.\n\nFor Jira:\nThe consumer needs a backoff.";
    rig.job(run.short_id.as_ref().unwrap(), |j| {
        j.result = Some(SUMMARY.into());
        j.timeline.push(line("2026-01-01T00:05:00Z", "done", answer));
    });
    rig.session(&run, |e| e.state = Some("done".into()));
    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!((done.result.as_deref(), done.result_complete), (Some(answer), true));
    assert!(comment_drafts(&rig).await.is_empty());

    let (rig, run) = launched().await;
    rig.poll().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| {
        j.result = Some(SUMMARY.into());
        j.timeline.push(line("2026-01-01T00:05:00Z", "done", SUMMARY));
    });
    rig.session(&run, |e| e.state = Some("done".into()));
    rig.poll().await;
    assert!(!rig.get(&run).await.result_complete, "a done line equal to the summary proves nothing");
}

#[tokio::test]
async fn the_stored_answer_is_cleaned_like_any_other_agent_text() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_with(&rig, &run, &format!("Found it. {FAKE_TOKEN}\n\nFor Jira:\nAdd a backoff."));
    rig.poll().await;
    let done = rig.get(&run).await;
    let result = done.result.unwrap();
    assert!(!result.contains(FAKE_TOKEN) && result.contains("Add a backoff."), "{result}");
    let drafts = comment_drafts(&rig).await;
    assert!(drafts.is_empty());
}

#[tokio::test]
async fn a_very_long_answer_is_cut_to_the_stored_limit() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_with(&rig, &run, &"word ".repeat(10_000));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.result.unwrap().chars().count(), RESULT_KEPT);
}

#[tokio::test]
async fn opening_a_run_that_finished_with_only_a_summary_fills_in_the_answer_once_it_can_be_read_and_drafts_nothing() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_without_a_transcript(&rig, &run, SUMMARY);
    rig.poll().await;
    rig.set(&run, |r| r.ended_at = Some(Utc::now() - Span::hours(2))).await;
    assert!(!rig.svc.refresh_result(&run.id).await, "nothing to read yet");
    assert!(!rig.get(&run).await.result_complete);

    rig.cli.with(|s| {
        s.answers.insert(session_of(&run), "Found it.\n\nFor Jira:\nAdd a backoff.".into());
    });
    let told = rig.changes.lock().unwrap().len();
    assert!(rig.svc.refresh_result(&run.id).await);
    let healed = rig.get(&run).await;
    assert_eq!((healed.result.as_deref(), healed.summary.as_deref(), healed.result_complete), (Some("Found it.\n\nFor Jira:\nAdd a backoff."), Some(SUMMARY), true));
    assert_eq!(rig.changes.lock().unwrap().len(), told + 1, "the page is told to re-read the run");
    assert!(comment_drafts(&rig).await.is_empty(), "an old run isn't drafted from behind the person's back");
    assert!(!rig.svc.refresh_result(&run.id).await, "a complete result is left alone");
}

#[tokio::test]
async fn a_run_stored_before_summaries_were_kept_separately_gets_its_old_result_as_the_summary() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_without_a_transcript(&rig, &run, SUMMARY);
    rig.poll().await;
    rig.set(&run, |r| (r.summary, r.ended_at) = (None, Some(Utc::now() - Span::hours(1)))).await;
    rig.cli.with(|s| {
        s.answers.insert(session_of(&run), "Full.".into());
    });
    assert!(rig.svc.refresh_result(&run.id).await);
    assert_eq!(rig.get(&run).await.summary.as_deref(), Some(SUMMARY));
}

#[tokio::test]
async fn a_run_that_finished_a_moment_ago_is_polled_for_its_answer_without_drafting() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_without_a_transcript(&rig, &run, SUMMARY);
    rig.poll().await;
    assert!(comment_drafts(&rig).await.is_empty());
    assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));

    rig.cli.with(|s| {
        s.answers.insert(session_of(&run), "Found it.\n\nFor Jira:\nAdd a backoff.".into());
    });
    assert!(rig.svc.poll_at(Utc::now()).await.busy, "a run waiting for its answer keeps the next look soon");
    assert!(rig.get(&run).await.result_complete);
    assert!(comment_drafts(&rig).await.is_empty());
    assert_eq!(rig.noticed().last(), Some(&(Attention::Done, RunState::Done)));

    rig.poll().await;
    assert!(comment_drafts(&rig).await.is_empty(), "once complete it is left alone");
}

#[tokio::test]
async fn a_run_stops_being_polled_for_its_answer_after_two_minutes() {
    let (rig, run) = launched().await;
    rig.poll().await;
    finish_without_a_transcript(&rig, &run, SUMMARY);
    rig.poll().await;
    rig.set(&run, |r| r.ended_at = Some(Utc::now() - Span::minutes(3))).await;
    let reads = rig.cli.0.lock().unwrap().answer_reads.len();
    assert!(!rig.svc.poll_at(Utc::now()).await.busy);
    assert_eq!(rig.cli.0.lock().unwrap().answer_reads.len(), reads);
}

#[tokio::test]
async fn timeline_lines_with_fractions_of_a_second_are_stored_once_however_often_the_run_is_polled() {
    let (rig, run) = launched().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| {
        j.timeline = vec![
            TimelineLine { at: Some("2026-10-02T12:22:45.174Z".into()), state: Some("working".into()), detail: Some("Running git fetch origin main -q".into()), text: Some(String::new()) },
            line("2026-10-02T12:22:46.900Z", "working", "Reading the cart module"),
        ];
    });
    for _ in 0..5 {
        rig.poll().await;
    }
    let texts: Vec<String> = rig.fx.core.run_events(&run.id).await.unwrap().into_iter().map(|e| e.text).collect();
    assert_eq!(texts, ["Running git fetch origin main -q", "Reading the cart module"]);

    rig.job(run.short_id.as_ref().unwrap(), |j| j.timeline.push(line("2026-10-02T12:23:09.612Z", "working", "Done reading")));
    rig.poll().await;
    rig.poll().await;
    assert_eq!(rig.fx.core.run_events(&run.id).await.unwrap().len(), 3, "a new line is added once");
}

const ANSWER: &str = "Built it.\n\nFor Jira:\nPass-through rules added.";
const SECOND_ANSWER: &str = "Fixed the review comment.\n\nFor Jira:\nA different note.";

fn attached_idle(entry: &mut AgentEntry) {
    entry.state = Some("working".into());
    entry.status = Some("idle".into());
    entry.waiting_for = None;
    entry.pid = Some(4242);
}

/// Claude's answer to the person: in the transcript, and as the newest timeline line.
fn answered(rig: &Rig, run: &Run, at: &str, text: &str) {
    rig.cli.with(|s| {
        s.answers.insert(session_of(run), text.into());
    });
    rig.job(run.short_id.as_ref().unwrap(), |j| j.timeline.push(line(at, "working", text)));
}

/// The person typed a follow-up: a line with a detail and no text.
fn typed(rig: &Rig, run: &Run, at: &str) {
    let follow_up = TimelineLine { at: Some(at.into()), state: Some("working".into()), detail: Some("one more thing".into()), text: None };
    rig.job(run.short_id.as_ref().unwrap(), |j| j.timeline.push(follow_up));
}

async fn polls(rig: &Rig, n: u32) {
    for _ in 0..n {
        rig.poll().await;
    }
}

async fn attached_and_answered() -> (Rig, Run) {
    let (rig, run) = launched().await;
    rig.poll().await;
    answered(&rig, &run, "2026-01-01T00:05:00Z", ANSWER);
    rig.session(&run, attached_idle);
    rig.poll().await;
    rig.poll().await;
    (rig, run)
}

#[tokio::test]
async fn a_session_left_open_at_its_prompt_after_answering_is_done_on_the_second_idle_poll() {
    let (rig, run) = launched().await;
    rig.poll().await;
    answered(&rig, &run, "2026-01-01T00:05:00Z", ANSWER);
    rig.session(&run, attached_idle);

    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "one idle look is not enough");
    assert!(rig.noticed().is_empty() && comment_drafts(&rig).await.is_empty());

    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!((done.state, done.result.as_deref(), done.result_complete), (RunState::Done, Some(ANSWER), true));
    assert!(done.ended_at.is_some() && done.continued_at.is_none());
    assert_eq!(rig.noticed(), [(Attention::Done, RunState::Done)]);
    assert!(comment_drafts(&rig).await.is_empty());
    assert!(rig.svc.index.live().is_empty());

    for _ in 0..3 {
        rig.poll().await;
    }
    assert_eq!(rig.get(&run).await, done, "an idle session leaves a finished run alone");
    assert_eq!((rig.noticed().len(), comment_drafts(&rig).await.len()), (1, 0));

    let tally = rig.svc.stop_all().await.unwrap();
    assert_eq!(tally.stopped, 0);
    assert!(rig.cli.0.lock().unwrap().stops.is_empty(), "stop all never touches a finished run");
}

#[tokio::test]
async fn an_idle_session_that_has_not_answered_or_is_asking_or_has_work_in_the_background_stays_working() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.session(&run, attached_idle);
    let id = run.short_id.clone().unwrap();

    rig.job(&id, |j| j.timeline.push(TimelineLine { at: Some("2026-01-01T00:01:00Z".into()), state: Some("working".into()), detail: Some("Running ls".into()), text: None }));
    polls(&rig, 4).await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "between tool calls the newest line has no text");

    rig.job(&id, |j| j.timeline.push(line("2026-01-01T00:02:00Z", "blocked", "Which one?")));
    polls(&rig, 4).await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "a question is not an answer");

    answered(&rig, &run, "2026-01-01T00:03:00Z", ANSWER);
    rig.job(&id, |j| j.in_flight = Some(2));
    polls(&rig, 4).await;
    assert_eq!(rig.get(&run).await.state, RunState::Working, "background tasks are still going");
    assert!(rig.noticed().is_empty());

    rig.job(&id, |j| j.in_flight = Some(0));
    polls(&rig, 4).await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);
}

#[tokio::test]
async fn a_busy_look_between_two_idle_looks_starts_the_count_again() {
    let (rig, run) = launched().await;
    rig.poll().await;
    answered(&rig, &run, "2026-01-01T00:05:00Z", ANSWER);
    rig.session(&run, attached_idle);
    rig.poll().await;
    rig.session(&run, working);
    rig.poll().await;
    rig.session(&run, attached_idle);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);
}

#[tokio::test]
async fn a_finished_run_whose_session_carries_on_goes_back_to_working_and_finishes_again_telling_pips_waker_each_finish_and_drafting_nothing() {
    let (rig, run) = attached_and_answered().await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);

    typed(&rig, &run, "2026-01-01T00:10:00Z");
    rig.session(&run, working);
    let polled = rig.svc.poll_at(Utc::now()).await;
    assert!(polled.busy, "a finished run being worked on again is watched closely");
    let again = rig.get(&run).await;
    assert_eq!(again.state, RunState::Working);
    assert!(again.continued_at.is_some() && again.ended_at.is_none());
    assert_eq!(again.result.as_deref(), Some(ANSWER), "the earlier answer stays until there is a new one");
    assert_eq!(rig.svc.index.live().len(), 1, "it counts as running again");

    answered(&rig, &run, "2026-01-01T00:15:00Z", SECOND_ANSWER);
    rig.session(&run, attached_idle);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    rig.poll().await;
    let second = rig.get(&run).await;
    assert_eq!((second.state, second.result.as_deref()), (RunState::Done, Some(SECOND_ANSWER)));
    assert!(second.ended_at.is_some() && second.continued_at.is_some());
    assert!(rig.svc.index.live().is_empty());
    assert_eq!(rig.noticed(), [(Attention::Done, RunState::Done), (Attention::Done, RunState::Done)], "the second finish is news to Pip's waker too");
    assert!(comment_drafts(&rig).await.is_empty(), "no automatic draft");
}

#[tokio::test]
async fn a_finished_run_that_is_asked_something_or_blocked_after_carrying_on_notifies_like_any_other() {
    let (rig, run) = attached_and_answered().await;
    typed(&rig, &run, "2026-01-01T00:10:00Z");
    rig.session(&run, |e| {
        working(e);
        permission(e);
    });
    rig.job(run.short_id.as_ref().unwrap(), |j| j.needs = Some("approve Bash: ls".into()));
    rig.poll().await;
    let asked = rig.get(&run).await;
    assert_eq!((asked.state, asked.needs.as_deref()), (RunState::NeedsPermission, Some("approve Bash: ls")));
    assert_eq!(rig.noticed().last(), Some(&(Attention::Needs, RunState::NeedsPermission)));
}

#[tokio::test]
async fn a_finished_run_is_only_reopened_by_a_live_session_that_is_working_or_asking() {
    let (rig, run) = attached_and_answered().await;
    let before = rig.get(&run).await;
    for change in [
        (|e: &mut AgentEntry| e.state = Some("done".into())) as fn(&mut AgentEntry),
        |e| {
            e.state = Some("working".into());
            e.status = Some("busy".into());
            e.pid = None;
        },
        |e| {
            e.state = Some("stopped".into());
            e.pid = None;
        },
    ] {
        rig.session(&run, |e| {
            attached_idle(e);
            change(e);
        });
        rig.poll().await;
        assert_eq!(rig.get(&run).await, before);
    }
    rig.cli.with(|s| s.sessions.clear());
    rig.poll().await;
    assert_eq!(rig.get(&run).await, before, "an unlisted finished run stays finished");
}

#[tokio::test]
async fn a_finished_run_that_ended_long_ago_or_lost_its_worktree_is_not_watched() {
    let (rig, run) = attached_and_answered().await;
    typed(&rig, &run, "2026-01-01T00:10:00Z");
    rig.session(&run, working);
    rig.set(&run, |r| r.worktree_removed_at = Some(Utc::now())).await;
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);
    rig.set(&run, |r| {
        r.worktree_removed_at = None;
        r.ended_at = Some(Utc::now() - Span::hours(7));
    })
    .await;
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Done);
}

#[tokio::test]
async fn the_second_answer_of_a_continued_session_is_read_from_its_newest_timeline_line_when_the_transcript_is_unreadable() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| j.timeline.push(line("2026-01-01T00:05:00Z", "done", ANSWER)));
    rig.session(&run, |e| e.state = Some("done".into()));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.result.as_deref(), Some(ANSWER));

    typed(&rig, &run, "2026-01-01T00:10:00Z");
    rig.session(&run, working);
    rig.poll().await;
    rig.job(run.short_id.as_ref().unwrap(), |j| j.timeline.push(line("2026-01-01T00:15:00Z", "working", SECOND_ANSWER)));
    rig.session(&run, attached_idle);
    polls(&rig, 2).await;
    assert_eq!(rig.get(&run).await.result.as_deref(), Some(SECOND_ANSWER));
}

fn asking(entry: &mut AgentEntry) {
    entry.state = Some("blocked".into());
    entry.status = None;
    entry.pid = None;
}

/// A second start of the app: same accounts and listing, none of the first one's memory.
fn restarted(rig: &Rig) -> RunService {
    RunService::new(rig.fx.core.clone(), rig.svc.tools.clone(), RunIndex::load(&rig.fx.dir.join("index")), Arc::new(|_| {})).with_home(rig.fx.home.clone()).with_settings(rig.svc.settings())
}

#[tokio::test]
async fn a_listing_read_while_an_answer_is_in_flight_is_not_applied_over_the_answer() {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.session(&run, asking);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer);

    let answering = rig.svc.launching.lock().await;
    rig.session(&run, |e| e.state = Some("stopped".into()));
    let svc = rig.svc.clone();
    let polling = tokio::spawn(async move { svc.poll().await });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    rig.set(&run, |r| {
        r.state = RunState::Working;
        r.needs = None;
        r.ended_at = None;
    })
    .await;
    rig.session(&run, working);
    drop(answering);
    polling.await.unwrap();

    let after = rig.get(&run).await;
    assert_eq!((after.state, after.ended_at), (RunState::Working, None), "the poll read the listing after the answer finished");
}

async fn stopped_by_the_person() -> (Rig, Run) {
    let (rig, run) = launched().await;
    rig.poll().await;
    rig.svc.stop(&run.id).await.unwrap();
    let stopped = rig.get(&run).await;
    assert_eq!(stopped.state, RunState::Stopped);
    (rig, stopped)
}

#[tokio::test]
async fn a_stopped_run_whose_session_is_live_again_is_picked_up_and_follows_it() {
    let (rig, run) = stopped_by_the_person().await;
    rig.svc.poll_at(Utc::now() + Span::minutes(5)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped, "a session listed as stopped stays stopped");

    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.status = Some("idle".into());
        e.pid = Some(777);
    });
    rig.svc.poll_at(Utc::now() + Span::seconds(20)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped, "a stop is given a minute to settle before a live pid means anything");

    rig.job(run.short_id.as_ref().unwrap(), |j| j.needs = Some("Which branch?".into()));
    rig.svc.poll_at(Utc::now() + Span::minutes(2)).await;
    let asking = rig.get(&run).await;
    assert_eq!((asking.state, asking.needs.as_deref(), asking.ended_at), (RunState::NeedsAnswer, Some("Which branch?"), None));
    assert!(asking.continued_at.is_some() && asking.error.is_none());
    assert_eq!(rig.noticed().last(), Some(&(Attention::Needs, RunState::NeedsAnswer)));
    assert!(rig.svc.index.live().iter().any(|e| e.run_id == run.id));

    rig.session(&run, working);
    rig.svc.poll_at(Utc::now() + Span::minutes(3)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
}

#[tokio::test]
async fn a_stopped_run_is_not_picked_up_while_its_answer_is_unsent_or_it_was_removed() {
    let (rig, run) = stopped_by_the_person().await;
    rig.session(&run, working);
    rig.set(&run, |r| r.unsent_answer = Some("Yes".into())).await;
    rig.svc.poll_at(Utc::now() + Span::minutes(5)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
    rig.set(&run, |r| {
        r.unsent_answer = None;
        r.worktree_removed_at = Some(Utc::now());
    })
    .await;
    rig.svc.poll_at(Utc::now() + Span::minutes(5)).await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
}

/// Whether a code sync was asked for since the last look: the sync loop's `Notify` holds one permit until taken.
async fn sync_requested(rig: &Rig) -> bool {
    tokio::time::timeout(std::time::Duration::from_millis(200), rig.fx.core.wake.notified()).await.is_ok()
}

/// Approved and launched in a workstream opened on the ticket, as a run of `kind`.
async fn launched_in_workstream_as(rig: &Rig, n: u32, kind: &str) -> Run {
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap();
    let spec = crate::domain::RunSpec { role: crate::domain::Role::parse(kind).unwrap(), workstream: Some(ws.id.clone()), ..rig.spec(n) };
    let queued = rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap();
    rig.svc.start_now(&queued.id).await.unwrap()
}

/// Polls `run` from working to done, and says whether finishing asked for a code sync.
async fn finishing_requests_a_sync(rig: &Rig, run: &Run) -> bool {
    rig.poll().await;
    // Anything that asked for a sync before the run finished is taken first.
    while sync_requested(rig).await {}
    finish_with(rig, run, "Pushed the branch and opened a draft pull request.\n\nFor Jira:\nA fix is up for review.");
    rig.poll().await;
    assert_eq!(rig.get(run).await.state, RunState::Done);
    let asked = sync_requested(rig).await;
    rig.poll().await;
    assert!(!sync_requested(rig).await, "staying done asks for nothing more");
    asked
}

#[tokio::test]
async fn a_workstream_build_that_finishes_asks_for_a_code_sync_so_its_pull_request_is_found() {
    let rig = ready().await;
    let run = launched_in_workstream_as(&rig, 1, "build").await;
    assert!(finishing_requests_a_sync(&rig, &run).await);
}

#[tokio::test]
async fn every_role_in_a_workstream_requests_code_sync_but_unfiled_runs_do_not() {
    let rig = ready().await;
    let plan = launched_in_workstream_as(&rig, 1, "plan").await;
    assert!(finishing_requests_a_sync(&rig, &plan).await, "any role in a workstream");

    let rig = ready().await;
    let build = rig.launched_as(2, "build").await;
    assert!(build.spec.workstream.is_none());
    assert!(!finishing_requests_a_sync(&rig, &build).await, "a build outside a workstream");
}

#[derive(Default)]
struct Announced(std::sync::Mutex<Vec<(String, String, Option<String>)>>);

impl RunNotifier for Announced {
    fn notify(&self, _run: &Run, _why: Attention) {}

    fn announce(&self, notice: &crate::runs::notices::Outgoing) -> bool {
        self.0.lock().unwrap().push((notice.notice.title.clone(), notice.notice.body.clone(), notice.open_run.clone()));
        true
    }
}

#[tokio::test]
async fn a_question_pip_asks_is_a_need_that_notifies_once_and_clears_when_answered_or_dismissed() {
    let told = Arc::new(Announced::default());
    let rig = crate::runs::rig::ready_with({
        let told = told.clone();
        move |svc| svc.with_notifier(told)
    })
    .await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
    let notices = || told.0.lock().unwrap().clone();

    rig.poll().await;
    assert!(notices().is_empty(), "nothing waits");
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "Shall I build it, or\nplan first?").await.unwrap();
    rig.poll().await;
    assert_eq!(notices(), [("CA-1 is waiting on you".to_string(), "Pip asks: Shall I build it, or plan first?".to_string(), None)]);
    rig.poll().await;
    assert_eq!(notices().len(), 1, "a need that keeps waiting is told once");

    assert!(rig.fx.core.clear_pip_ask(&rig.fx.scope, &ws, "answered").await.unwrap());
    rig.poll().await;
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "And the review?").await.unwrap();
    rig.poll().await;
    assert_eq!(notices().len(), 2, "once nothing waited, the next question is news again");
    assert_eq!(notices()[1].1, "Pip asks: And the review?");
}

#[tokio::test]
async fn a_need_in_the_second_account_notifies_and_is_kept_in_that_accounts_cache() {
    let told = Arc::new(Announced::default());
    let (fx, second) = crate::inbox::testing::fixture_watching_two_jira(&["acme/webshop"], Vec::new()).await;
    fx.core.adopt_instances().await;
    let rig = crate::runs::rig::ready_on(fx, {
        let told = told.clone();
        move |svc| svc.with_notifier(told)
    })
    .await;
    let ws = rig.fx.core.open_workstream(&second, None, Some("Beta work".into())).await.unwrap().id;

    rig.poll().await;
    rig.fx.core.pip_asks_person(&second, &ws, "Which one?").await.unwrap();
    rig.poll().await;
    assert_eq!(*told.0.lock().unwrap(), [("Beta work is waiting on you".to_string(), "Pip asks: Which one?".to_string(), None)]);

    let kept = |scope: crate::auth::Scope| {
        let core = rig.fx.core.clone();
        async move { core.announced_needs(&scope).await.unwrap().unwrap_or_default() }
    };
    assert_eq!(kept(second).await.len(), 1);
    assert!(kept(rig.fx.scope.clone()).await.is_empty(), "the first account's cache does not hold the second's");
}

#[tokio::test]
async fn a_pending_review_draft_with_no_ticket_is_not_announced_again_after_a_restart() {
    use crate::domain::{CreatedBy, Intent, Origin};
    use crate::proposals::Draft;
    let told = Arc::new(Announced::default());
    let (fx, _second) = crate::inbox::testing::fixture_watching_two_jira(&["acme/webshop"], Vec::new()).await;
    fx.core.adopt_instances().await;
    let rig = crate::runs::rig::ready_on(fx, {
        let told = told.clone();
        move |svc| svc.with_notifier(told)
    })
    .await;
    rig.poll().await;
    let intent = Intent::GithubReview {
        connection_id: "github:ann".into(),
        item: None,
        run_id: "run-1".into(),
        repo: "acme/webshop".into(),
        number: 12,
        commit_sha: "a1b2c3d4e5f6".into(),
        summary: "Review summary.".into(),
        comments: Vec::new(),
    };
    rig.fx.core.propose(&rig.fx.scope, Draft { origin: Origin::chat("review-turn"), created_by: CreatedBy::Pip, intent, label: None, basis: None }).await.unwrap();

    rig.poll().await;
    assert_eq!(told.0.lock().unwrap().len(), 1, "the draft is announced once");

    let again = restarted(&rig).with_notifier(told.clone());
    again.poll_at(chrono::Utc::now()).await;
    assert_eq!(told.0.lock().unwrap().len(), 1, "a restart announces only what is new");
}

#[tokio::test]
async fn a_working_run_in_code_is_still_tracked_messaged_answered_and_stopped() {
    let rig = ready().await;
    let run = rig.launched_legacy(1).await;
    assert!(!rig.get(&run).await.in_work_folder);
    rig.session(&run, working);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);
    rig.session(&run, asking);
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer);
    std::fs::create_dir_all(&run.expected_worktree).unwrap();
    assert_eq!(rig.svc.answer(&run.id, "Use staging.").await.unwrap().state, RunState::Working);
    let (_, how) = rig.svc.message_agent(&run.id, "How is it going?", crate::domain::Actor::Person).await.unwrap();
    assert_eq!(how, crate::runs::message::Delivery::Queued);
    assert_eq!(rig.svc.stop_as(&run.id, crate::domain::Actor::Person).await.unwrap().state, RunState::Stopped);
    assert!(rig.get(&run).await.failure.is_none());
}

#[tokio::test]
async fn the_claude_and_projects_folders_are_remembered_for_each_instance_apart() {
    let rig = ready().await;
    let first = rig.svc.tools.get().await.unwrap();
    let other_cli = Arc::new(FakeCli::new());
    other_cli.with(|s| s.config_dir = rig.fx.dir.join("other-config"));
    let second = Toolchain { instance_id: "claude_2".into(), ..Toolchain::new(other_cli, first.env.clone()) };

    let (config, other_config) = (rig.fx.dir.join("claude-config"), rig.fx.dir.join("other-config"));
    assert_eq!(rig.svc.claude_config_dir(&first).await, Some(config.clone()));
    assert_eq!(rig.svc.claude_config_dir(&second).await, Some(other_config.clone()));
    assert_eq!(rig.svc.claude_config_dir(&first).await, Some(config.clone()), "asking for the second didn't replace the first");
    assert_eq!(rig.svc.claude_projects_dir(&first).await, Some(config.join("projects")));
    assert_eq!(rig.svc.claude_projects_dir(&second).await, Some(other_config.join("projects")));
}

fn on_second_login(run: &mut Run, short: &str) {
    run.runs_on = Some(crate::model_choice::ModelChoice { instance_id: "claude_2".into(), model: "default".into(), effort: None });
    run.state = RunState::Working;
    run.short_id = ShortId::parse(short);
}

#[tokio::test]
async fn a_run_follows_only_its_own_logins_listing_when_another_login_lists_the_same_short_id() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    let run = rig.set(&run, |r| on_second_login(r, "abc12345")).await;
    let (svc, second) = crate::runs::rig::with_second_login(&rig.fx, &rig.cli);
    rig.cli.with(|s| {
        let mut elsewhere = FakeCli::session("abc12345", Path::new("/somewhere/else"));
        elsewhere.state = Some("done".into());
        elsewhere.status = Some("idle".into());
        elsewhere.pid = None;
        s.sessions.push(elsewhere);
    });
    second.with(|s| {
        let mut asking = FakeCli::session("abc12345", &run.expected_worktree);
        asking.state = Some("blocked".into());
        asking.status = Some("idle".into());
        asking.needs = Some("Which one?".into());
        s.sessions.push(asking);
    });

    svc.poll_at(Utc::now()).await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer, "the run follows the second login's blocked session");
    svc.poll_at(Utc::now()).await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer, "the default login's finished session is not this run's");
}

#[tokio::test]
async fn a_run_on_the_second_login_is_tracked_while_the_default_login_has_no_toolchain() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    let run = rig.set(&run, |r| on_second_login(r, "abc12345")).await;
    let (svc, second) = crate::runs::rig::with_second_login_where(&rig.fx, &rig.cli, Some("claude"));
    second.with(|s| {
        let mut asking = FakeCli::session("abc12345", &run.expected_worktree);
        asking.state = Some("blocked".into());
        asking.status = Some("idle".into());
        asking.needs = Some("Which one?".into());
        s.sessions.push(asking);
    });

    svc.poll_at(Utc::now()).await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer);
}

#[tokio::test]
async fn a_run_on_a_login_that_is_turned_off_is_still_followed() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    let run = rig.set(&run, |r| on_second_login(r, "abc12345")).await;
    let (svc, second) = crate::runs::rig::with_login_off(&rig.fx, &rig.cli, "claude_2");
    second.with(|s| {
        let mut asking = FakeCli::session("abc12345", &run.expected_worktree);
        asking.state = Some("blocked".into());
        asking.status = Some("idle".into());
        asking.needs = Some("Which one?".into());
        s.sessions.push(asking);
    });

    svc.poll_at(Utc::now()).await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer);
}

#[tokio::test]
async fn a_queued_run_on_a_login_that_is_turned_off_does_not_start_its_cli() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    rig.set(&run, |r| r.runs_on = Some(crate::model_choice::ModelChoice { instance_id: "claude_2".into(), model: "default".into(), effort: None })).await;
    let (svc, second) = crate::runs::rig::with_login_off(&rig.fx, &rig.cli, "claude_2");

    svc.poll_at(Utc::now()).await;
    assert_eq!(second.0.lock().unwrap().listings, 0);
}

#[tokio::test]
async fn the_tracker_applies_what_a_backend_observes_whatever_backend_it_is() {
    use crate::runs::backend::tests::{Recorder, Seen};
    use crate::runs::rig::{backed_by, ready_with};
    let backend = Arc::new(Recorder::default());
    let rig = ready_with(backed_by(backend.clone())).await;
    let run = rig.launched(1).await;
    let step = |state, text: Option<&str>, answer: Option<&str>| Seen { state, text: text.map(Into::into), answer: answer.map(Into::into) };

    *backend.script.lock().unwrap() = Some(step(RunState::Working, None, None));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Working);

    *backend.script.lock().unwrap() = Some(step(RunState::NeedsAnswer, Some("Which branch?"), None));
    rig.poll().await;
    let asking = rig.get(&run).await;
    assert_eq!((asking.state, asking.needs.as_deref()), (RunState::NeedsAnswer, Some("Which branch?")));

    *backend.script.lock().unwrap() = Some(step(RunState::Done, None, Some("All done. The fix is on the branch.")));
    rig.poll().await;
    let done = rig.get(&run).await;
    assert_eq!((done.state, done.result.as_deref(), done.result_complete), (RunState::Done, Some("All done. The fix is on the branch."), true));
    assert!(done.ended_at.is_some() && done.needs.is_none());
    assert_eq!(rig.noticed(), vec![(Attention::Needs, RunState::NeedsAnswer), (Attention::Done, RunState::Done)]);
    assert_eq!(rig.cli.0.lock().unwrap().listings, 0, "claude was never asked");
}

#[tokio::test]
async fn a_held_ask_is_handed_to_the_backend_with_the_run_it_belongs_to() {
    use crate::runs::backend::tests::{Recorder, Seen};
    use crate::runs::rig::{backed_by, ready_with};
    let backend = Arc::new(Recorder::default());
    let rig = ready_with(backed_by(backend.clone())).await;
    let run = rig.launched(1).await;
    *backend.script.lock().unwrap() = Some(Seen { state: RunState::Working, text: None, answer: None });
    let _held = rig.svc.core.asks().open(&run.id, "Which database?").unwrap();
    rig.poll().await;
    let looked = backend.looked_at.lock().unwrap().clone();
    let watched = &looked[0];
    assert_eq!((watched.len(), watched[0].run.id.as_str(), watched[0].ask.as_deref()), (1, run.id.as_str(), Some("Which database?")));
    let held = rig.get(&run).await;
    assert_eq!((held.state, held.needs.as_deref()), (RunState::NeedsAnswer, Some("Which database?")));
}

#[tokio::test]
async fn a_poll_leaves_a_run_on_the_harness_alone_however_long_no_listing_shows_it() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    let run = rig.set(&run, |r| r.state = RunState::Working).await;
    rig.fx.core.bind_run_session(&run.id, "s1").await.unwrap();
    let before = rig.get(&run).await;
    for minutes in [0, 15, 60] {
        rig.svc.poll_at(Utc::now() + Span::minutes(minutes)).await;
    }
    assert_eq!(rig.get(&run).await, before, "its state is its session's events, not the listing's");
}

#[tokio::test]
async fn the_old_passes_leave_a_run_on_the_harness_alone_once_it_ended_and_recovery_does_too() {
    let rig = ready().await;
    let run = rig.queued(1).await;
    let ended = rig
        .set(&run, |r| {
            r.state = RunState::Done;
            r.short_id = Some(ShortId::parse("abcd1234").unwrap());
            r.ended_at = Some(Utc::now());
            r.result_complete = false;
        })
        .await;
    rig.fx.core.bind_run_session(&ended.id, "s1").await.unwrap();
    let now = Utc::now();
    assert!(rig.svc.recently_finished(now).await.is_empty(), "no listing is watched for it");
    assert!(rig.svc.awaiting_answer(now).await.is_empty(), "its answer is its result, not the old backend's");
    let launching = rig.queued(2).await;
    let launching = rig.set(&launching, |r| r.state = RunState::Launching).await;
    rig.fx.core.bind_run_session(&launching.id, "s2").await.unwrap();
    let before = rig.get(&launching).await;
    rig.svc.recover().await;
    assert_eq!(rig.get(&launching).await, before, "recovery does not fail it as an interrupted launch");
}

#[tokio::test]
async fn a_run_bound_to_a_harness_session_after_the_snapshot_is_not_tracked() {
    let rig = ready().await;
    let run = rig.launched(1).await;
    let snapshot = rig.get(&run).await;
    rig.fx.core.bind_run_session(&run.id, "s1").await.unwrap();
    assert!(rig.svc.watched(&[&snapshot]).await.is_empty(), "its reload is the event consumer's");
}

#[tokio::test]
async fn a_run_that_asks_something_new_in_the_same_state_is_told_again() {
    let told = Arc::new(Announced::default());
    let rig = crate::runs::rig::ready_with({
        let told = told.clone();
        move |svc| svc.with_notifier(told)
    })
    .await;
    let run = rig.queued(1).await;
    let ask = |need: &'static str| {
        let rig = &rig;
        let run = run.clone();
        async move {
            rig.set(&run, |r| {
                r.state = RunState::NeedsAnswer;
                r.harness_session = Some("hs-1".into());
                r.needs = Some(need.into());
                r.asking = true;
            })
            .await;
            rig.poll().await;
        }
    };
    rig.poll().await;
    ask("Which database?").await;
    ask("Which database?").await;
    ask("Which port?").await;
    let bodies: Vec<String> = told.0.lock().unwrap().iter().map(|(_, body, _)| body.clone()).collect();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(bodies[0].ends_with("Which database?") && bodies[1].ends_with("Which port?"), "{bodies:?}");
}
