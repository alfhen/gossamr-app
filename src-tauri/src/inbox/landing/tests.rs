//! Landing against the fake GitHub server. Each test prints what blocked the merge, or why it waits.

use std::sync::{Arc, Mutex};

use super::*;
use crate::codehost::github::testserver::{file_reply, serve, Reply, Server};
use crate::codehost::github::GithubHost;
use crate::db::Db;

const REPO: &str = "acme/webshop";
const HEAD: &str = "c0ffee0000000000000000000000000000000001";
const OWNER: &str = "ann";
const BOT: &str = "review-bot[bot]";

/// A pull request where all five hold. Each test breaks what it is about.
#[derive(Clone)]
struct Fake {
    head: String,
    base: &'static str,
    changed_files: u64,
    files: Vec<&'static str>,
    gates: Option<String>,
    runs: Reply,
    status: Reply,
    reviews: Reply,
    merge: Reply,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            head: HEAD.into(),
            base: "main",
            changed_files: 2,
            files: vec!["src/cart.rs", "src/pay.rs"],
            gates: Some(r#"{"gates": ["**/migrations/**", "docs/plan-*.md"], "ciChecks": ["ci"]}"#.into()),
            runs: Reply::ok(r#"{"total_count": 2, "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}, {"name": "lint", "status": "completed", "conclusion": "skipped"}]}"#),
            status: Reply::ok(r#"{"state": "pending", "total_count": 0, "statuses": []}"#),
            reviews: reviews(&[(BOT, "APPROVED", HEAD)]),
            merge: Reply::ok(r#"{"sha": "5a5a5a", "merged": true, "message": "Pull Request successfully merged"}"#),
        }
    }
}

fn reviews(list: &[(&str, &str, &str)]) -> Reply {
    let items: Vec<_> = list
        .iter()
        .enumerate()
        .map(|(n, (who, state, sha))| serde_json::json!({ "id": n + 1, "user": { "login": who }, "state": state, "commit_id": sha, "submitted_at": "2026-12-01T10:00:00Z" }))
        .collect();
    Reply::ok(&serde_json::Value::Array(items).to_string())
}

fn safe() -> Option<Verdict> {
    Some(Verdict { safe: true, sha: HEAD.into(), session: "merge-safety-1".into(), built_or_reviewed_by: vec!["build-1".into(), "review-1".into()] })
}

fn candidate() -> Candidate {
    Candidate { repo: REPO.into(), number: 7, verified_sha: HEAD.into(), verdict: safe() }
}

fn landed_before() -> RepoLanding {
    RepoLanding { repo: REPO.into(), mode: LandingMode::AllFive, review_bot: Some(BOT.into()), person_landed_at: Some("2026-11-30T09:00:00Z".into()) }
}

fn routes(f: &Fake) -> Vec<(String, Vec<Reply>)> {
    let pull = serde_json::json!({
        "number": 7, "state": "open", "draft": false, "title": "Fix the cart", "body": null,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T09:00:00Z", "merged_at": null,
        "html_url": "https://github.com/acme/webshop/pull/7", "user": { "login": "ann" },
        "head": { "ref": "fix-cart", "sha": f.head, "repo": { "full_name": REPO } }, "base": { "ref": f.base, "sha": "bbb" },
        "changed_files": f.changed_files,
    });
    let files: Vec<_> = f.files.iter().map(|p| serde_json::json!({ "filename": p, "status": "modified" })).collect();
    let gates = match &f.gates {
        Some(text) => file_reply(text),
        None => Reply::status(404, r#"{"message": "Not Found"}"#),
    };
    vec![
        ("/repos/acme/webshop/pulls/7".into(), vec![Reply::ok(&pull.to_string())]),
        ("/repos/acme/webshop".into(), vec![Reply::ok(r#"{"full_name": "acme/webshop", "name": "webshop", "default_branch": "main"}"#)]),
        ("/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain".into(), vec![gates]),
        ("/repos/acme/webshop/pulls/7/files".into(), vec![Reply::ok(&serde_json::Value::Array(files).to_string())]),
        (format!("/repos/acme/webshop/commits/{HEAD}/check-runs"), vec![f.runs.clone()]),
        (format!("/repos/acme/webshop/commits/{HEAD}/check-runs?per_page=100&page=2"), vec![Reply::ok(r#"{"total_count": 3, "check_runs": []}"#)]),
        (format!("/repos/acme/webshop/commits/{HEAD}/status"), vec![f.status.clone()]),
        ("/repos/acme/webshop/pulls/7/reviews".into(), vec![f.reviews.clone()]),
        ("PUT /repos/acme/webshop/pulls/7/merge".into(), vec![f.merge.clone()]),
    ]
}

async fn server(f: &Fake) -> Server {
    let routes = routes(f);
    serve(routes.iter().map(|(t, r)| (t.as_str(), r.clone())).collect()).await
}

fn host(server: &Server) -> GithubHost {
    GithubHost::new(reqwest::Client::new(), &server.base, Arc::new(crate::auth::FixedToken("tok")), "github:ann", OWNER, Arc::new(Mutex::new(Db::in_memory().unwrap())))
}

fn merges_sent(server: &Server) -> usize {
    server.seen.lock().unwrap().iter().filter(|s| s.method == "PUT").count()
}

fn print(outcome: &Outcome) {
    match outcome {
        Outcome::Blocked { condition, why } => println!("blocked: {condition} does not hold: {why}"),
        Outcome::WaitsForYou(why) => println!("waits for you: {why}"),
        Outcome::Merged { sha } => println!("merged as {sha}"),
        Outcome::Refused(why) => println!("refused by GitHub: {why}"),
        Outcome::Unsure(why) => println!("may have merged: {why}"),
    }
}

/// Lands `c` on a server made from `f` and prints the outcome.
async fn run(f: &Fake, settings: &RepoLanding, c: &Candidate) -> (Outcome, Server) {
    let server = server(f).await;
    let outcome = land(&host(&server), OWNER, settings, c).await;
    print(&outcome);
    (outcome, server)
}

/// Asserts the merge was blocked by `expected`, with no merge sent, and returns why.
async fn blocked_by(f: &Fake, settings: &RepoLanding, c: &Candidate, expected: Condition) -> String {
    let (outcome, server) = run(f, settings, c).await;
    assert_eq!(merges_sent(&server), 0, "nothing is merged");
    match outcome {
        Outcome::Blocked { condition, why } => {
            assert_eq!(condition, expected, "{why}");
            why
        }
        other => panic!("expected {expected:?} to block the merge, got {other:?}"),
    }
}

#[tokio::test]
async fn landing_merges_at_the_verified_commit_when_all_five_hold_and_you_have_landed_a_wave_before() {
    let (outcome, server) = run(&Fake::default(), &landed_before(), &candidate()).await;
    assert_eq!(outcome, Outcome::Merged { sha: "5a5a5a".into() });
    let seen = server.seen.lock().unwrap();
    let put = seen.iter().find(|s| s.method == "PUT").expect("one merge");
    let body: serde_json::Value = serde_json::from_str(&put.body).unwrap();
    assert_eq!((body["sha"].as_str(), body["merge_method"].as_str()), (Some(HEAD), Some("squash")));
}

#[tokio::test]
async fn landing_waits_for_you_in_a_repo_where_you_have_landed_no_wave_even_when_all_five_hold() {
    let settings = RepoLanding { person_landed_at: None, ..landed_before() };
    let (outcome, server) = run(&Fake::default(), &settings, &candidate()).await;
    assert!(matches!(&outcome, Outcome::WaitsForYou(why) if why.contains("haven't landed a wave")), "{outcome:?}");
    assert_eq!(merges_sent(&server), 0);
}

#[tokio::test]
async fn landing_waits_for_you_in_a_repo_set_to_i_merge_even_when_all_five_hold() {
    let settings = RepoLanding { mode: LandingMode::Person, ..landed_before() };
    let (outcome, server) = run(&Fake::default(), &settings, &candidate()).await;
    assert!(matches!(&outcome, Outcome::WaitsForYou(why) if why.contains("is set to “I merge”")), "{outcome:?}");
    assert_eq!(merges_sent(&server), 0);
}

#[tokio::test]
async fn landing_each_condition_failing_alone_blocks_the_merge() {
    let good = Fake::default();
    let cases: Vec<(Condition, Fake, Candidate)> = vec![
        (Condition::Head, Fake { head: "d00d".into(), ..good.clone() }, candidate()),
        (Condition::Gates, Fake { files: vec!["src/cart.rs", "db/migrations/0042.sql"], ..good.clone() }, candidate()),
        (Condition::Ci, Fake { runs: Reply::ok(r#"{"total_count": 1, "check_runs": [{"name": "ci", "status": "completed", "conclusion": "failure"}]}"#), ..good.clone() }, candidate()),
        (Condition::Review, Fake { reviews: reviews(&[(BOT, "CHANGES_REQUESTED", HEAD)]), ..good.clone() }, candidate()),
        (Condition::Safety, good.clone(), Candidate { verdict: Some(Verdict { safe: false, ..safe().unwrap() }), ..candidate() }),
    ];
    for (condition, fake, c) in cases {
        let why = blocked_by(&fake, &landed_before(), &c, condition).await;
        assert!(!why.is_empty());
    }
}

#[tokio::test]
async fn landing_is_blocked_by_a_head_that_moved_since_it_was_verified() {
    let why = blocked_by(&Fake { head: "feedface".into(), ..Fake::default() }, &landed_before(), &candidate(), Condition::Head).await;
    assert!(why.contains("feedface") && why.contains(HEAD));
}

#[tokio::test]
async fn landing_is_blocked_by_a_head_that_moves_between_the_checks_and_the_merge() {
    let f = Fake { merge: Reply::status(409, r#"{"message": "Head branch was modified. Review and try the merge again."}"#), ..Fake::default() };
    let (outcome, server) = run(&f, &landed_before(), &candidate()).await;
    assert!(matches!(&outcome, Outcome::Blocked { condition: Condition::Head, why } if why.contains("head moved")), "{outcome:?}");
    assert_eq!(merges_sent(&server), 1, "the one merge, refused by GitHub because it named the verified commit");
}

#[tokio::test]
async fn landing_is_blocked_by_a_pull_request_retargeted_between_the_checks_and_the_merge() {
    let retargeted = routes(&Fake { base: "release", ..Fake::default() }).remove(0).1.remove(0);
    let mut table = routes(&Fake::default());
    table[0].1.push(retargeted);
    let server = serve(table.iter().map(|(t, r)| (t.as_str(), r.clone())).collect()).await;
    let outcome = land(&host(&server), OWNER, &landed_before(), &candidate()).await;
    print(&outcome);
    assert!(matches!(&outcome, Outcome::Blocked { condition: Condition::Head, why } if why.contains("now merges into release")), "{outcome:?}");
    assert_eq!(merges_sent(&server), 0, "nothing is merged");
}

#[tokio::test]
async fn landing_says_a_merge_whose_answer_was_lost_may_have_merged_and_never_sends_it_again() {
    let answers = [Reply::hang_up(), Reply::status(502, "Bad Gateway"), Reply::ok(r#"{"message": "accepted"}"#)];
    for merge in answers {
        let (outcome, server) = run(&Fake { merge, ..Fake::default() }, &landed_before(), &candidate()).await;
        assert!(matches!(&outcome, Outcome::Unsure(why) if why.contains("may have merged") && why.contains("acme/webshop#7")), "{outcome:?}");
        assert_eq!(merges_sent(&server), 1, "sent once");
    }
}

#[tokio::test]
async fn landing_is_blocked_by_a_403_on_checks() {
    let f = Fake { runs: Reply::status(403, r#"{"message": "Resource not accessible by integration"}"#), ..Fake::default() };
    let why = blocked_by(&f, &landed_before(), &candidate(), Condition::Ci).await;
    assert!(why.contains("couldn't be read"));
}

#[tokio::test]
async fn landing_is_blocked_by_a_403_on_commit_statuses() {
    let f = Fake { status: Reply::status(403, r#"{"message": "Resource not accessible by integration"}"#), ..Fake::default() };
    blocked_by(&f, &landed_before(), &candidate(), Condition::Ci).await;
}

#[tokio::test]
async fn landing_is_blocked_by_no_checks_at_all() {
    let f = Fake { runs: Reply::ok(r#"{"total_count": 0, "check_runs": []}"#), ..Fake::default() };
    let why = blocked_by(&f, &landed_before(), &candidate(), Condition::Ci).await;
    assert!(why.contains("no check runs"));
}

#[tokio::test]
async fn landing_does_not_count_a_commit_status_as_ci_since_agents_can_post_one_as_you() {
    let no_runs = r#"{"total_count": 0, "check_runs": []}"#;
    let ci_status = r#"{"state": "success", "total_count": 1, "statuses": [{"context": "ci", "state": "success"}]}"#;
    let status_only = Fake { runs: Reply::ok(no_runs), status: Reply::ok(ci_status), ..Fake::default() };
    blocked_by(&status_only, &landed_before(), &candidate(), Condition::Ci).await;
    let nothing_required = Fake { gates: Some(r#"{"gates": [], "ciChecks": []}"#.into()), ..status_only };
    let why = blocked_by(&nothing_required, &landed_before(), &candidate(), Condition::Ci).await;
    assert!(why.contains("no check runs"), "{why}");
    let lint_run = r#"{"total_count": 1, "check_runs": [{"name": "lint", "status": "completed", "conclusion": "success"}]}"#;
    let required_by_status = Fake { runs: Reply::ok(lint_run), status: Reply::ok(ci_status), ..Fake::default() };
    let why = blocked_by(&required_by_status, &landed_before(), &candidate(), Condition::Ci).await;
    assert!(why.contains("required check ci"), "{why}");
}

#[tokio::test]
async fn landing_is_blocked_by_a_required_check_that_was_skipped_or_neutral() {
    for conclusion in ["skipped", "neutral"] {
        let runs = format!(r#"{{"total_count": 1, "check_runs": [{{"name": "ci", "status": "completed", "conclusion": "{conclusion}"}}]}}"#);
        let why = blocked_by(&Fake { runs: Reply::ok(&runs), ..Fake::default() }, &landed_before(), &candidate(), Condition::Ci).await;
        assert!(why.contains("required check ci"), "{why}");
    }
}

#[tokio::test]
async fn landing_is_blocked_by_a_pull_request_that_merges_into_another_branch_than_the_default() {
    let why = blocked_by(&Fake { base: "release", ..Fake::default() }, &landed_before(), &candidate(), Condition::Head).await;
    assert!(why.contains("release") && why.contains("main"), "{why}");
}

#[tokio::test]
async fn landing_is_blocked_by_checks_still_running_or_more_than_were_listed() {
    let running = Fake { runs: Reply::ok(r#"{"total_count": 1, "check_runs": [{"name": "ci", "status": "in_progress", "conclusion": null}]}"#), ..Fake::default() };
    blocked_by(&running, &landed_before(), &candidate(), Condition::Ci).await;
    let cut = Fake { runs: Reply::ok(r#"{"total_count": 3, "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}]}"#), ..Fake::default() };
    blocked_by(&cut, &landed_before(), &candidate(), Condition::Ci).await;
}

#[tokio::test]
async fn landing_is_blocked_by_a_failing_commit_status_or_a_required_check_that_never_ran() {
    let failing = Fake { status: Reply::ok(r#"{"state": "failure", "total_count": 1, "statuses": [{"context": "deploy", "state": "failure"}]}"#), ..Fake::default() };
    blocked_by(&failing, &landed_before(), &candidate(), Condition::Ci).await;
    let lint_only = Fake { runs: Reply::ok(r#"{"total_count": 1, "check_runs": [{"name": "lint", "status": "completed", "conclusion": "success"}]}"#), ..Fake::default() };
    let why = blocked_by(&lint_only, &landed_before(), &candidate(), Condition::Ci).await;
    assert!(why.contains("required check ci"));
}

#[tokio::test]
async fn landing_is_blocked_by_more_changed_files_than_were_listed() {
    let why = blocked_by(&Fake { changed_files: 3, ..Fake::default() }, &landed_before(), &candidate(), Condition::Gates).await;
    assert!(why.contains("2 of 3"));
}

#[tokio::test]
async fn landing_is_blocked_by_a_repo_with_no_gates_file_on_its_default_branch() {
    let why = blocked_by(&Fake { gates: None, ..Fake::default() }, &landed_before(), &candidate(), Condition::Gates).await;
    assert!(why.contains("main has no .github/pipeline.json"));
}

#[tokio::test]
async fn landing_is_blocked_by_a_gates_file_that_is_not_a_list_of_gates() {
    blocked_by(&Fake { gates: Some(r#"{"gates": "everything"}"#.into()), ..Fake::default() }, &landed_before(), &candidate(), Condition::Gates).await;
}

#[tokio::test]
async fn landing_reads_a_gates_file_the_pull_request_changes_from_the_default_branch() {
    // The pull request empties the gates in its own copy; the default branch still gates `src/**`.
    let f = Fake { files: vec![".github/pipeline.json", "src/cart.rs"], gates: Some(r#"{"gates": ["src/**"]}"#.into()), ..Fake::default() };
    let why = blocked_by(&f, &landed_before(), &candidate(), Condition::Gates).await;
    assert!(why.contains("src/cart.rs") && why.contains(".github/pipeline.json"), "{why}");
    let server = server(&f).await;
    let _ = land(&host(&server), OWNER, &landed_before(), &candidate()).await;
    let reads: Vec<String> = server.targets().into_iter().filter(|t| t.contains("/contents/")).collect();
    assert_eq!(reads, ["/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain"], "read at the default branch, never at the head");
}

#[tokio::test]
async fn landing_gates_what_steers_agents_whatever_the_gates_file_says() {
    for path in ["AGENTS.md", "app/CLAUDE.md", "docs/goals.md", ".claude/settings.json", ".GitHub/workflows/ci.yml"] {
        let f = Fake { files: vec![path, "src/cart.rs"], gates: Some(r#"{"gates": []}"#.into()), ..Fake::default() };
        let why = blocked_by(&f, &landed_before(), &candidate(), Condition::Gates).await;
        assert!(why.contains(path), "{why}");
    }
}

#[tokio::test]
async fn landing_does_not_count_a_reply_or_a_resolved_thread_from_your_account_as_an_approval() {
    // Agents act as you, so what your account says is no review bot's word: a reply, a resolved thread, an approval.
    let f = Fake { reviews: reviews(&[(OWNER, "COMMENTED", HEAD), (OWNER, "APPROVED", HEAD)]), ..Fake::default() };
    let why = blocked_by(&f, &landed_before(), &candidate(), Condition::Review).await;
    assert!(why.contains("hasn't reviewed"));
    let as_bot = RepoLanding { review_bot: Some("Ann".into()), ..landed_before() };
    let why = blocked_by(&f, &as_bot, &candidate(), Condition::Review).await;
    assert!(why.contains("your own account"));
}

#[tokio::test]
async fn landing_does_not_count_a_review_bot_that_is_no_app_or_is_any_workflow() {
    for bot in ["review-bot", "github-actions[bot]"] {
        let f = Fake { reviews: reviews(&[(bot, "APPROVED", HEAD)]), ..Fake::default() };
        let named = RepoLanding { review_bot: Some(bot.into()), ..landed_before() };
        blocked_by(&f, &named, &candidate(), Condition::Review).await;
    }
}

#[tokio::test]
async fn landing_does_not_count_an_approval_from_a_bot_that_is_not_the_named_one() {
    let f = Fake { reviews: reviews(&[("other-bot[bot]", "APPROVED", HEAD), ("review-bot", "APPROVED", HEAD)]), ..Fake::default() };
    blocked_by(&f, &landed_before(), &candidate(), Condition::Review).await;
}

#[tokio::test]
async fn landing_is_blocked_by_an_approval_of_another_commit_or_a_later_review_that_is_not_one() {
    let older = Fake { reviews: reviews(&[(BOT, "APPROVED", "0ld")]), ..Fake::default() };
    blocked_by(&older, &landed_before(), &candidate(), Condition::Review).await;
    let then_commented = Fake { reviews: reviews(&[(BOT, "APPROVED", HEAD), (BOT, "COMMENTED", HEAD)]), ..Fake::default() };
    blocked_by(&then_commented, &landed_before(), &candidate(), Condition::Review).await;
}

#[tokio::test]
async fn landing_is_blocked_with_no_review_bot_named_or_reviews_it_cannot_read() {
    blocked_by(&Fake::default(), &RepoLanding { review_bot: None, ..landed_before() }, &candidate(), Condition::Review).await;
    let f = Fake { reviews: Reply::status(403, r#"{"message": "Forbidden"}"#), ..Fake::default() };
    blocked_by(&f, &landed_before(), &candidate(), Condition::Review).await;
}

#[tokio::test]
async fn landing_is_blocked_without_a_safe_verdict_on_this_commit_from_a_session_that_did_not_build_or_review_it() {
    let verdicts = [
        None,
        Some(Verdict { sha: "0ld".into(), ..safe().unwrap() }),
        Some(Verdict { session: "review-1".into(), ..safe().unwrap() }),
        Some(Verdict { session: " ".into(), ..safe().unwrap() }),
    ];
    for verdict in verdicts {
        blocked_by(&Fake::default(), &landed_before(), &Candidate { verdict, ..candidate() }, Condition::Safety).await;
    }
}

#[tokio::test]
async fn landing_refused_by_github_after_all_five_held_is_not_a_merge() {
    let f = Fake { merge: Reply::status(405, r#"{"message": "Pull Request is not mergeable"}"#), ..Fake::default() };
    let (outcome, _) = run(&f, &landed_before(), &candidate()).await;
    assert!(matches!(&outcome, Outcome::Refused(why) if why.contains("can't be merged")), "{outcome:?}");
}

#[test]
fn landing_gates_match_as_the_pipeline_writes_them() {
    let hit = |gate: &str, path: &str| glob(gate, false).unwrap().is_match(path);
    assert!(hit("**/migrations/**", "db/migrations/1.sql") && hit("**/migrations/**", "migrations/1.sql"));
    assert!(hit("docs/plan-*.md", "docs/plan-harness.md") && !hit("docs/plan-*.md", "docs/sub/plan-x.md"));
    assert!(hit("scripts/", "scripts/a/b.sh") && hit("**/Dockerfile*", "Dockerfile.dev"));
    assert!(!hit("src/a.rs", "src/a+rs") && !hit("**/.env*", "src/env"), "everything but the wildcards is literal");
    assert!(!hit("AGENTS.md", "agents.md") && glob("**/AGENTS.md", true).unwrap().is_match("x/agents.md"));
}

#[test]
fn landing_settings_store_each_repo_and_read_an_unknown_mode_as_i_merge() {
    let db = Db::in_memory().unwrap();
    assert_eq!(db.repo_landing("github:ann", REPO).unwrap(), RepoLanding { repo: REPO.into(), ..RepoLanding::default() }, "I merge by default");
    db.set_landing_settings("github:ann", "Acme/Webshop", LandingMode::AllFive, Some(BOT)).unwrap();
    db.record_person_landing("github:ann", &Landed::earlier(REPO), "2026-12-01T00:00:00Z").unwrap();
    db.record_person_landing("github:ann", &Landed::earlier(REPO), "2026-12-02T00:00:00Z").unwrap();
    assert_eq!(db.repo_landing("github:ann", REPO).unwrap(), landed_before_on("2026-12-01T00:00:00Z"));
    assert_eq!(db.landing_settings("github:bob").unwrap(), [], "settings are per connection");
    db.execute_batch("UPDATE landing_repos SET mode = 'yolo'").unwrap();
    assert_eq!(db.repo_landing("github:ann", REPO).unwrap().mode, LandingMode::Person);
}

fn landed_before_on(at: &str) -> RepoLanding {
    RepoLanding { person_landed_at: Some(at.into()), ..landed_before() }
}

#[test]
fn landing_review_bots_must_be_github_logins() {
    assert!(is_login("coderabbitai[bot]") && is_login("review-bot") && is_login("a"));
    assert!(!is_login("") && !is_login("-bot") && !is_login("bot-") && !is_login("a b") && !is_login("x[bot][bot]") && !is_login(&"a".repeat(40)));
    assert_eq!(bot_problem("coderabbitai[bot]"), None);
    assert!(bot_problem("coderabbitai").is_some_and(|p| p.contains("isn't an app's login")));
    assert!(bot_problem("GitHub-Actions[bot]").is_some_and(|p| p.contains("Any workflow")));
}

#[test]
fn landing_candidates_are_kept_per_pull_request_and_a_verdict_with_an_unreadable_list_is_none() {
    let db = Db::in_memory().unwrap();
    assert_eq!(db.landing_candidate("github:ann", REPO, 7).unwrap().map(|c| c.verified_sha), None);
    db.record_landing_candidate("github:ann", &candidate()).unwrap();
    let read = db.landing_candidate("github:ann", "Acme/Webshop", 7).unwrap().unwrap();
    assert_eq!((read.verified_sha.as_str(), read.verdict), (HEAD, safe()));
    assert!(db.landing_candidate("github:bob", REPO, 7).unwrap().is_none(), "per connection");
    db.execute_batch("UPDATE landing_candidates SET built_or_reviewed_by = 'nope'").unwrap();
    assert_eq!(db.landing_candidate("github:ann", REPO, 7).unwrap().unwrap().verdict, None);
}

/// The attributes just above an item, its doc comment aside.
fn attributes_of(source: &str, item: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let at = lines.iter().position(|l| l.starts_with(item)).unwrap_or_else(|| panic!("{item} not found"));
    let above = lines[..at].iter().rev().take_while(|l| l.starts_with("#[") || l.starts_with("///"));
    above.filter(|l| l.starts_with("#[")).copied().collect::<Vec<_>>().join(" ")
}

#[test]
fn landing_is_reached_only_through_core_land_which_reads_what_it_trusts_itself() {
    let source = include_str!("../landing.rs");
    assert!(source.contains("\nasync fn land(host: &dyn CodeHost"), "the free land is private, so no other module calls it");
    for public in ["pub async fn land(host", "pub(crate) async fn land(host", "pub(super) async fn land(host"] {
        assert!(!source.contains(public), "{public}");
    }
    assert!(source.contains("pub async fn land(&self, connection_id: &str, repo: &str, number: u64)"), "Core::land takes no settings, login or verdict");
    for item in ["pub struct RepoLanding", "pub struct Candidate", "pub struct Verdict", "pub struct Cleared", "pub struct Landed"] {
        assert!(!attributes_of(source, item).contains("Deserialize"), "{item} can't come from the page or a tool");
    }
    assert_eq!(source.matches("Cleared { repo").count(), 2, "Core::land and your own Merge make a Cleared, and nothing else");
    let yours = &source[source.find("pub async fn merge_yourself(").unwrap()..];
    assert!(yours[..yours.find("\n    }\n").unwrap()].contains("Cleared { repo"), "the second is your Merge's");
    assert_eq!(source.matches("Landed { repo").count(), 1, "only your Merge makes proof of a landing");
    assert!(yours[..yours.find("\n    }\n").unwrap()].contains("Landed { repo"));
}

/// Every source file of the app outside its tests, with its path under `src`.
fn app_sources() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "tests" {
                    dirs.push(path);
                }
            } else if name.ends_with(".rs") && !name.starts_with("tests") && !name.ends_with("_tests.rs") {
                out.push((path.strip_prefix(&root).unwrap().to_string_lossy().into_owned(), std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    out
}

#[test]
fn only_your_merge_records_your_landing_and_only_the_wave_merge_command_reaches_it() {
    let calls = |needle: &str| -> Vec<(String, usize)> {
        app_sources().into_iter().map(|(path, text)| (path, text.matches(needle).count())).filter(|(_, n)| *n > 0).collect::<Vec<_>>()
    };
    let mut recorded = calls("record_person_landing(");
    recorded.sort();
    assert_eq!(recorded, [("db/landing.rs".to_owned(), 1), ("inbox/landing.rs".to_owned(), 1)], "its definition, and Core::merge_yourself");
    assert_eq!(calls(".merge_yourself("), [("lib.rs".to_owned(), 1)], "the person's wave_merge command alone");
    let source = include_str!("../landing.rs");
    let yours = &source[source.find("pub async fn merge_yourself(").unwrap()..];
    let body = &yours[..yours.find("\n    }\n").unwrap()];
    let merged = body.find("Ok(Merge::Merged(").unwrap();
    assert!(body.find("record_person_landing(").unwrap() > merged, "recorded only once GitHub says it merged");
}

#[tokio::test]
async fn landing_from_the_app_reads_the_settings_and_the_verdict_from_its_own_store() {
    let lx = crate::inbox::code::tests::linked(routes(&Fake::default()), Some("repo")).await;
    let core = &lx.fx.core;
    let land = || async { core.land("github:ann", REPO, 7).await.unwrap() };
    let outcome = land().await;
    print(&outcome);
    assert!(matches!(&outcome, Outcome::Blocked { condition: Condition::Head, why } if why.contains("no wave verified")), "{outcome:?}");
    core.with_app_db(|db| {
        db.set_landing_settings("github:ann", REPO, LandingMode::AllFive, Some(BOT))?;
        db.record_person_landing("github:ann", &Landed::earlier(REPO), "2026-11-30T09:00:00Z")?;
        db.record_landing_candidate("github:ann", &Candidate { verdict: Some(Verdict { safe: false, ..safe().unwrap() }), ..candidate() })
    })
    .await
    .unwrap();
    let outcome = land().await;
    print(&outcome);
    assert!(matches!(outcome, Outcome::Blocked { condition: Condition::Safety, .. }), "{outcome:?}");
    core.with_app_db(|db| db.record_landing_candidate("github:ann", &candidate())).await.unwrap();
    let outcome = land().await;
    print(&outcome);
    assert_eq!(outcome, Outcome::Merged { sha: "5a5a5a".into() });
    assert_eq!(lx.server.seen.lock().unwrap().iter().filter(|s| s.method == "PUT").count(), 1);
}

#[tokio::test]
async fn landing_settings_refuse_a_bot_that_is_no_app_any_workflow_or_an_account_gh_holds() {
    let lx = crate::inbox::code::tests::linked(vec![], Some("repo")).await;
    let core = &lx.fx.core;
    let gh = core.code.auth.gh_dirs()[0].join("gh");
    let hosts = r#"{"hosts":{"github.com":[{"state":"success","login":"ann","active":true},{"state":"success","login":"helper-app[bot]","active":false}]}}"#;
    std::fs::write(&gh, format!("#!/bin/sh\ncase \"$1 $2\" in\n\"auth token\") echo ghp_x ;;\n\"auth status\") echo '{hosts}' ;;\n*) exit 1 ;;\nesac\n")).unwrap();
    let set = |bot: &'static str| core.set_landing_settings("github:ann", REPO, LandingMode::AllFive, Some(bot));
    let refused = |r: Result<()>| match r {
        Err(Error::Input(why)) => why,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert!(refused(set("coderabbitai").await).contains("isn't an app's login"));
    assert!(refused(set("github-actions[bot]").await).contains("Any workflow"));
    assert!(refused(set("Helper-App[bot]").await).contains("gh holds on this Mac"));
    set("coderabbitai[bot]").await.unwrap();
    std::fs::write(&gh, "#!/bin/sh\nexit 1\n").unwrap();
    assert!(refused(set("coderabbitai[bot]").await).contains("couldn't ask gh"), "a gh that can't answer refuses every bot");
    core.set_landing_settings("github:ann", REPO, LandingMode::Person, None).await.unwrap();
}
