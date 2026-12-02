//! Landing against the fake GitHub server. Each test prints what blocked the merge, or why it waits.

use std::sync::{Arc, Mutex};

use super::*;
use crate::codehost::github::testserver::{serve, Reply, Server};
use crate::codehost::github::GithubHost;
use crate::db::Db;

const REPO: &str = "acme/webshop";
const HEAD: &str = "c0ffee0000000000000000000000000000000001";
const OWNER: &str = "ann";
const BOT: &str = "review-bot[bot]";

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn file_reply(text: &str) -> Reply {
    Reply::ok(&serde_json::json!({ "type": "file", "size": text.len(), "encoding": "base64", "content": base64(text.as_bytes()) }).to_string())
}

/// A pull request where all five hold. Each test breaks what it is about.
#[derive(Clone)]
struct Fake {
    head: String,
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

async fn server(f: &Fake) -> Server {
    let pull = serde_json::json!({
        "number": 7, "state": "open", "draft": false, "title": "Fix the cart", "body": null,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T09:00:00Z", "merged_at": null,
        "html_url": "https://github.com/acme/webshop/pull/7", "user": { "login": "ann" },
        "head": { "ref": "fix-cart", "sha": f.head, "repo": { "full_name": REPO } }, "base": { "ref": "main", "sha": "bbb" },
        "changed_files": f.changed_files,
    });
    let files: Vec<_> = f.files.iter().map(|p| serde_json::json!({ "filename": p, "status": "modified" })).collect();
    let gates = match &f.gates {
        Some(text) => file_reply(text),
        None => Reply::status(404, r#"{"message": "Not Found"}"#),
    };
    serve(vec![
        ("/repos/acme/webshop/pulls/7", vec![Reply::ok(&pull.to_string())]),
        ("/repos/acme/webshop", vec![Reply::ok(r#"{"full_name": "acme/webshop", "name": "webshop", "default_branch": "main"}"#)]),
        ("/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain", vec![gates]),
        ("/repos/acme/webshop/pulls/7/files", vec![Reply::ok(&serde_json::Value::Array(files).to_string())]),
        (&format!("/repos/acme/webshop/commits/{HEAD}/check-runs"), vec![f.runs.clone()]),
        (&format!("/repos/acme/webshop/commits/{HEAD}/check-runs?per_page=100&page=2"), vec![Reply::ok(r#"{"total_count": 3, "check_runs": []}"#)]),
        (&format!("/repos/acme/webshop/commits/{HEAD}/status"), vec![f.status.clone()]),
        ("/repos/acme/webshop/pulls/7/reviews", vec![f.reviews.clone()]),
        ("PUT /repos/acme/webshop/pulls/7/merge", vec![f.merge.clone()]),
    ])
    .await
}

fn host(server: &Server) -> GithubHost {
    GithubHost::new(reqwest::Client::new(), &server.base, Arc::new(crate::auth::FixedToken("tok")), "github:ann", OWNER, Arc::new(Mutex::new(Db::in_memory().unwrap())))
}

fn merges_sent(server: &Server) -> usize {
    server.seen.lock().unwrap().iter().filter(|s| s.method == "PUT").count()
}

/// Lands `c` on a server made from `f` and prints the outcome.
async fn run(f: &Fake, settings: &RepoLanding, c: &Candidate) -> (Outcome, Server) {
    let server = server(f).await;
    let outcome = land(&host(&server), OWNER, settings, c).await;
    match &outcome {
        Outcome::Blocked { condition, why } => println!("blocked: {condition} does not hold: {why}"),
        Outcome::WaitsForYou(why) => println!("waits for you: {why}"),
        Outcome::Merged { sha } => println!("merged as {sha}"),
        Outcome::Refused(why) => println!("refused by GitHub: {why}"),
    }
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
    assert!(matches!(&outcome, Outcome::WaitsForYou(why) if why.contains("You merge")), "{outcome:?}");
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
    assert!(why.contains("no checks"));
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
    db.record_person_landing("github:ann", REPO, "2026-12-01T00:00:00Z").unwrap();
    db.record_person_landing("github:ann", REPO, "2026-12-02T00:00:00Z").unwrap();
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
}
