use std::sync::Arc;

use super::*;
use crate::runs::rig::Rig;

/// A second start of the app: same accounts, none of the first one's memory.
fn restarted(rig: &Rig) -> RunService {
    RunService::new(rig.fx.core.clone(), rig.svc.tools.clone(), Arc::new(|_| {})).with_home(rig.fx.home.clone()).with_settings(rig.svc.settings())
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
    let n = notice_text(&run(RunState::NeedsAnswer, Some(&"Which environment? ".repeat(40)), None), Attention::Needs);
    assert!(n.body.ends_with("environment? Which…") && n.body.chars().count() <= 201, "a long question is cut after a word, marked");
    assert_eq!(notice_text(&run(RunState::NeedsAnswer, None, None), Attention::Needs).body, "It is waiting for you");
    assert_eq!(notice_text(&run(RunState::SystemBlocked, None, None), Attention::Needs).body, "Claude needs you to sign in");
    let n = notice_text(&run(RunState::Done, None, None), Attention::Done);
    assert_eq!((n.title.as_str(), n.body.as_str()), ("CE-806 finished", "Open it to see what it found"));
    let n = notice_text(&run(RunState::Failed, None, Some("Claude isn't signed in.")), Attention::Failed);
    assert_eq!((n.title.as_str(), n.body.as_str()), ("CE-806 couldn't start", "Claude isn't signed in."));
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
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "Shall I build it, or\nplan first?", None).await.unwrap();
    rig.poll().await;
    assert_eq!(notices(), [("CA-1 is waiting on you".to_string(), "Pip asks: Shall I build it, or plan first?".to_string(), None)]);
    rig.poll().await;
    assert_eq!(notices().len(), 1, "a need that keeps waiting is told once");

    assert!(rig.fx.core.clear_pip_ask(&rig.fx.scope, &ws, "answered").await.unwrap());
    rig.poll().await;
    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "And the review?", None).await.unwrap();
    rig.poll().await;
    assert_eq!(notices().len(), 2, "once nothing waited, the next question is news again");
    assert_eq!(notices()[1].1, "Pip asks: And the review?");
}

#[tokio::test]
async fn a_question_pip_passes_on_from_a_run_that_asks_is_not_told_a_second_time_but_any_other_question_is() {
    let told = Arc::new(Announced::default());
    let rig = crate::runs::rig::ready_with({
        let told = told.clone();
        move |svc| svc.with_notifier(told)
    })
    .await;
    let ws = rig.fx.core.open_workstream(&rig.fx.scope, Some(rig.fx.item("CA-1")), None).await.unwrap().id;
    let run = rig.queued(1).await;
    rig.poll().await;
    rig.set(&run, |r| {
        r.spec.workstream = Some(ws.clone());
        r.state = RunState::NeedsAnswer;
        r.harness_session = Some("hs-1".into());
        r.needs = Some("Which database?".into());
        r.asking = true;
    })
    .await;
    rig.poll().await;
    let told_before = told.0.lock().unwrap().len();
    assert!(told_before > 0, "the run's question is told");

    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "Shall I open the pull request after?", None).await.unwrap();
    rig.poll().await;
    assert_eq!(told.0.lock().unwrap().len(), told_before + 1, "a question that names no run is told while the run asks");
    let told_before = told.0.lock().unwrap().len();

    rig.fx.core.pip_asks_person(&rig.fx.scope, &ws, "R1 asks which database to use. What should I tell it?", Some(&run.id)).await.unwrap();
    rig.poll().await;
    assert_eq!(told.0.lock().unwrap().len(), told_before, "Pip's question is the run's, passed on");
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
    rig.fx.core.pip_asks_person(&second, &ws, "Which one?", None).await.unwrap();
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
