//! H22d: a wave on the host lands what it made ready, through `land`, in a repo set to "merge when all five hold", on
//! the mock provider and the fake GitHub. A stand-in run-wave.js makes the calls the real one does, by its labels and
//! roles, and each agent answers what its prompt says after `<<answer>>`. No real merge is made.

use serde_json::{json, Value};

use super::waves::{host_wave, until_wave};
use super::*;
use crate::codehost::github::testserver::{add_route, file_reply, Reply};
use crate::domain::wave::{Wave, WaveState};
use crate::domain::wave_landing::PrLanding;
use crate::inbox::landing::LandingMode;
use crate::runs::waves::WaveAction;

const SHA: &str = "c0ffee0000000000000000000000000000000001";
const BOT: &str = "review-bot[bot]";

/// The prep's answer, then whatever the call's prompt says it answers: the last result is the call's.
const ANSWERS: &str = r#"{"prompt": null}
{"call": {"name": "result", "input": {"prs": [{"id": "T01", "title": "Add the cart", "branch": "feat/cart", "notes": "Build plan entry T01."}], "checks": ["cargo test"], "context": "A shop."}}}
{"result_from_prompt": "<<answer>>"}
{"end": "done"}"#;

/// What a stand-in run-wave.js calls, in order, and what it returns.
#[derive(Clone)]
struct Spec {
    calls: Vec<(&'static str, &'static str, Value)>,
    done: Value,
    /// Waits on a slow step after its calls, until the test lets it go.
    hold: bool,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            calls: vec![
                ("implement:T01", "implementer", json!({ "pushed": true })),
                ("test:T01#1", "tester", json!({ "pass": true, "headSha": SHA, "checks": [{ "name": "ci", "pass": true }] })),
                ("review:T01#1", "reviewer", json!({ "findings": [] })),
                // As run-wave.js does for every code pull request: a docs pass and a bot answer, here changing nothing.
                ("docs:T01", "docs-writer", json!({ "changed": false })),
                ("botanswer:T01", "bot-answerer", json!({ "codeChanged": false, "threadsAddressed": 0 })),
                ("safety:T01#land", "merge-safety", json!({ "verdict": "safe", "why": "A small change." })),
            ],
            done: json!({ "prs": [{ "id": "T01", "ready": true, "landMode": "auto", "land": format!("12:{SHA}:auto") }] }),
            hold: false,
        }
    }
}

fn write_run_wave(root: &std::path::Path, spec: &Spec) {
    for role in ["tester", "reviewer", "merge-safety", "fixer", "docs-writer", "bot-answerer"] {
        std::fs::write(root.join(format!("agents/{role}.md")), format!("---\nname: {role}\n---\n\nYou are the {role}.\n")).unwrap();
    }
    let calls: Vec<Value> = spec.calls.iter().map(|(label, role, answer)| json!({ "label": label, "role": role, "answer": answer })).collect();
    let script = format!(
        "const spec = {}\n\
         for (const c of spec.calls) await agent(`${{c.label}} <<answer>>${{JSON.stringify(c.answer)}}`, {{ label: c.label, agentType: 'agent-pr-pipeline:' + c.role }})\n\
         if (spec.hold) await agentPrPipelineScript({{ command: `PIPELINE_IO_TMP=${{args.tmp}} bash ${{args.pluginRoot}}/scripts/io.sh slow.sh`, label: 'Bot status' }})\n\
         return spec.done\n",
        json!({ "calls": calls, "done": spec.done, "hold": spec.hold })
    );
    std::fs::write(root.join("workflows/run-wave.js"), script).unwrap();
}

/// What GitHub says of pull request 12. Each test breaks what it is about.
#[derive(Clone)]
struct Gh {
    head: &'static str,
    branch: &'static str,
    head_repo: &'static str,
    files: Vec<&'static str>,
    runs: Reply,
    reviews: Reply,
}

impl Default for Gh {
    fn default() -> Self {
        Self {
            head: SHA,
            branch: "feat/cart",
            head_repo: "acme/webshop",
            files: vec!["src/cart.rs"],
            runs: Reply::ok(r#"{"total_count": 1, "check_runs": [{"name": "ci", "status": "completed", "conclusion": "success"}]}"#),
            reviews: reviews(BOT, "APPROVED"),
        }
    }
}

fn reviews(who: &str, state: &str) -> Reply {
    Reply::ok(&json!([{ "id": 1, "user": { "login": who }, "state": state, "commit_id": SHA, "submitted_at": "2026-12-01T10:00:00Z" }]).to_string())
}

fn github(rig: &Rig, gh: &Gh) {
    let routes = rig.fx.github_routes.as_ref().unwrap();
    let pull = json!({
        "number": 12, "state": "open", "draft": false, "title": "Add the cart", "body": null,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T09:00:00Z", "merged_at": null,
        "html_url": "https://github.com/acme/webshop/pull/12", "user": { "login": "ann" },
        "head": { "ref": gh.branch, "sha": gh.head, "repo": { "full_name": gh.head_repo } }, "base": { "ref": "main", "sha": "bbb" },
        "changed_files": gh.files.len(),
    });
    let files: Vec<Value> = gh.files.iter().map(|path| json!({ "filename": path, "status": "modified" })).collect();
    add_route(routes, "/repos/acme/webshop/pulls/12", vec![Reply::ok(&pull.to_string())]);
    add_route(routes, "/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain", vec![file_reply(r#"{"gates": ["**/migrations/**"], "ciChecks": ["ci"]}"#)]);
    add_route(routes, "/repos/acme/webshop/pulls/12/files", vec![Reply::ok(&Value::Array(files).to_string())]);
    add_route(routes, &format!("/repos/acme/webshop/commits/{SHA}/check-runs"), vec![gh.runs.clone()]);
    add_route(routes, &format!("/repos/acme/webshop/commits/{SHA}/status"), vec![Reply::ok(r#"{"state": "pending", "total_count": 0, "statuses": []}"#)]);
    add_route(routes, "/repos/acme/webshop/pulls/12/reviews", vec![gh.reviews.clone()]);
    add_route(routes, "PUT /repos/acme/webshop/pulls/12/merge", vec![Reply::ok(r#"{"sha": "5a5a5a", "merged": true, "message": "Pull Request successfully merged"}"#)]);
}

/// The repo set to `mode`, with a wave landed there by you before when `landed`.
async fn settings(rig: &Rig, mode: LandingMode, landed: bool) -> String {
    let (connection, repo) = rig.fx.core.code_connection_for("acme/webshop").unwrap();
    let id = connection.clone();
    rig.fx
        .core
        .with_app_db(move |db| {
            if landed {
                db.record_person_landing(&id, &crate::inbox::landing::Landed::earlier(&repo), "2026-11-30T09:00:00Z")?;
            }
            db.set_landing_settings(&id, &repo, mode, Some(BOT))
        })
        .await
        .unwrap();
    connection
}

fn merges(rig: &Rig) -> Vec<Value> {
    let seen = rig.fx.github.as_ref().unwrap().lock().unwrap();
    seen.iter().filter(|s| s.method == "PUT").map(|s| serde_json::from_str(&s.body).unwrap()).collect()
}

/// A wave on the host whose stand-in pipeline runs `spec`, on a GitHub that says `gh`, in a repo set to `mode`.
async fn wave_with(spec: &Spec, gh: &Gh, mode: LandingMode, landed: bool) -> (Served, Rig, tempfile::TempDir, Wave, std::path::PathBuf, tempfile::TempDir, String) {
    let (served, rig, pipeline, root, wave, tmp, repo) = host_wave(ANSWERS).await;
    write_run_wave(&root, spec);
    github(&rig, gh);
    let connection = settings(&rig, mode, landed).await;
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    (served, rig, pipeline, wave, tmp, repo, connection)
}

/// Whether Gossamr has landed each of the wave's pull requests, or left it to you, and is done.
fn landed_all(wave: &Wave) -> bool {
    !wave.landing.is_empty() && wave.landing.iter().all(|l| !l.said.contains(crate::inbox::landing::UNSURE_LANDING))
}

/// The wave's pull requests once it has landed them, or why each is left to you.
async fn landed(spec: &Spec, gh: &Gh) -> (Vec<PrLanding>, Vec<Value>) {
    let (_served, rig, _pipeline, wave, _tmp, _repo, _) = wave_with(spec, gh, LandingMode::AllFive, true).await;
    let wave = until_wave(&rig, &wave.id, "landed", landed_all).await;
    (wave.landing, merges(&rig))
}

#[tokio::test]
async fn a_host_wave_where_all_five_hold_merges_its_ready_pull_request_at_the_head_its_test_verified() {
    let (_served, rig, _pipeline, wave, _tmp, _repo, connection) = wave_with(&Spec::default(), &Gh::default(), LandingMode::AllFive, true).await;
    let wave = until_wave(&rig, &wave.id, "landed", landed_all).await;
    assert_eq!(wave.state, WaveState::Done);
    assert_eq!(wave.landing, [PrLanding { pr: "T01".into(), number: Some(12), merged: true, said: "Merged as 5a5a5a.".into(), sha: Some(SHA.into()), blocked: None }]);
    let merges = merges(&rig);
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!((merges[0]["sha"].as_str(), merges[0]["merge_method"].as_str()), (Some(SHA), Some("squash")), "at the verified head");
    rig.svc.land_wave(&wave.id, wave.workflow.as_deref().unwrap()).await;
    let again = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!((again.landing, self::merges(&rig).len()), (wave.landing.clone(), 1), "a second settle of the same end lands nothing again");

    let candidate = rig.fx.core.with_app_db(move |db| db.landing_candidate(&connection, "acme/webshop", 12)).await.unwrap().unwrap();
    let verdict = candidate.verdict.unwrap();
    let summary = rig.fx.core.with_app_db({
        let id = wave.id.clone();
        move |db| db.wave_calls(&id)
    });
    assert_eq!(summary.await.unwrap().len(), 7, "the prep and the six calls, each a session of its own");
    assert_eq!(candidate.verified_sha, SHA);
    assert_eq!(verdict.built_or_reviewed_by.len(), 5, "the build, test, review, docs and bot answer sessions: {verdict:?}");
    assert!(!verdict.built_or_reviewed_by.contains(&verdict.session), "the merge-safety call ran in a session of its own");
}

#[tokio::test]
async fn each_condition_failing_alone_through_a_wave_blocks_its_merge_and_leaves_it_to_you() {
    let other = "d00d000000000000000000000000000000000002";
    let mut unsafe_verdict = Spec::default();
    unsafe_verdict.calls[5].2 = json!({ "verdict": "person", "why": "It touches payments." });
    let mut yours = Spec::default();
    yours.done["prs"][0]["land"] = json!(format!("12:{SHA}"));
    let mut other_sha = Spec::default();
    other_sha.done["prs"][0]["land"] = json!(format!("12:{other}:auto"));
    let cases: Vec<(&str, Spec, Gh)> = vec![
        ("the head commit is the one that was verified", Spec::default(), Gh { head: other, ..Gh::default() }),
        ("CI is green", Spec::default(), Gh { runs: Reply::ok(r#"{"total_count": 1, "check_runs": [{"name": "ci", "status": "completed", "conclusion": "failure"}]}"#), ..Gh::default() }),
        ("the named review bot approved this commit", Spec::default(), Gh { reviews: reviews("other-bot[bot]", "APPROVED"), ..Gh::default() }),
        ("the changed paths pass the gates", Spec::default(), Gh { files: vec!["src/cart.rs", "db/migrations/0042.sql"], ..Gh::default() }),
        ("the merge-safety verdict is safe", unsafe_verdict, Gh::default()),
        ("the merge-safety verdict is safe", other_sha, Gh::default()),
        ("the merge-safety verdict is safe", yours, Gh::default()),
    ];
    for (condition, spec, gh) in cases {
        let (landing, merges) = landed(&spec, &gh).await;
        assert!(merges.is_empty(), "{condition}: {merges:?}");
        assert_eq!((landing.len(), landing[0].merged), (1, false));
        assert!(landing[0].said.starts_with("You merge it: ") && landing[0].said.contains(condition), "{condition}: {}", landing[0].said);
    }
}

#[tokio::test]
async fn a_pull_request_number_whose_branch_on_github_isnt_the_waves_is_not_landed() {
    for gh in [Gh { branch: "feat/other", ..Gh::default() }, Gh { head_repo: "someone/webshop", ..Gh::default() }] {
        let (landing, merges) = landed(&Spec::default(), &gh).await;
        assert!(merges.is_empty(), "{merges:?}");
        assert_eq!(landing[0].said, "You merge it: #12 isn't the pull request of feat/cart in acme/webshop.");
    }
}

#[tokio::test]
async fn a_verdict_from_a_session_that_built_or_reviewed_the_change_blocks_the_merge() {
    // On the host every call has a session of its own, so roles sharing one is put to `land_wave` as the journal would say it.
    let (_served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(ANSWERS).await;
    github(&rig, &Gh::default());
    settings(&rig, LandingMode::AllFive, true).await;
    let args = json!({ "prs": [{ "id": "T01", "branch": "feat/cart" }, { "id": "T02", "branch": "feat/pay" }] });
    let call = |label: &str, role: &str, session: &str, answer: Value| json!({ "kind": "agent", "label": label, "role": format!("agent-pr-pipeline:{role}"), "session": session, "answer": answer });
    let summary = json!({
        "calls": [
            call("implement:T01", "implementer", "s-1", json!({})),
            call("test:T01#1", "tester", "s-2", json!({ "headSha": SHA, "checks": [{ "name": "ci", "pass": true }] })),
            call("safety:T01#land", "merge-safety", "s-1", json!({ "verdict": "safe" })),
        ],
        "done": { "prs": [{ "id": "T01", "ready": true, "land": format!("12:{SHA}:auto") }, { "id": "T02", "ready": false, "land": format!("12:{SHA}:auto") }] },
    });
    let found = crate::domain::wave_landing::found(&args, &summary);
    assert!(rig.fx.core.land_wave(&wave, Ok(found)).await.unwrap());
    let wave = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!(wave.landing.iter().map(|l| l.pr.as_str()).collect::<Vec<_>>(), ["T01"], "a pull request the wave didn't make ready is not landed");
    assert!(wave.landing[0].said.contains("the merge-safety verdict is safe"), "{}", wave.landing[0].said);
    assert!(merges(&rig).is_empty());
}

#[tokio::test]
async fn a_pull_request_whose_calls_cant_be_mapped_to_it_doesnt_merge() {
    let mut spec = Spec::default();
    spec.calls.insert(5, ("review", "reviewer", json!({ "findings": [] })));
    let (landing, merges) = landed(&spec, &Gh::default()).await;
    assert!(merges.is_empty(), "{merges:?}");
    assert!(landing[0].said.contains("the merge-safety verdict is safe"), "no verdict was kept: {}", landing[0].said);
    assert_eq!(landing[0].blocked.as_deref(), Some("the merge-safety verdict is safe"), "the condition is kept for your Merge to name");
}

#[tokio::test]
async fn every_wave_waits_for_you_until_you_have_landed_one_there_and_in_a_repo_you_merge_in_you_merge_it_from_gossamr() {
    let (_served, rig, _pipeline, wave, _tmp, _repo, _) = wave_with(&Spec::default(), &Gh::default(), LandingMode::AllFive, false).await;
    let wave = until_wave(&rig, &wave.id, "landed", landed_all).await;
    assert!(!wave.landing[0].merged && wave.landing[0].said.starts_with("You merge it: "), "{}", wave.landing[0].said);
    assert!(merges(&rig).is_empty());

    let (_served, rig, _pipeline, wave, _tmp, _repo, connection) = wave_with(&Spec::default(), &Gh::default(), LandingMode::Person, false).await;
    let wave = until_wave(&rig, &wave.id, "checked", landed_all).await;
    assert_eq!(wave.landing[0].said, "You merge it: acme/webshop is set to “I merge”.");
    assert_eq!((wave.landing[0].merged, wave.landing[0].sha.as_deref()), (false, Some(SHA)), "the verified head is kept for your Merge");
    assert!(merges(&rig).is_empty(), "in a repo you merge in, Gossamr only checks");
    let yours = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert!(yours.merged, "{yours:?}");
    assert_eq!(self::merges(&rig).len(), 1);
    assert!(landed_by_you(&rig, &connection).await.is_some());
}

#[tokio::test]
async fn a_wave_you_stopped_or_that_was_cut_lands_nothing() {
    for stop in [true, false] {
        let spec = Spec { hold: true, ..Spec::default() };
        let (_served, rig, _pipeline, wave, tmp, _repo, connection) = wave_with(&spec, &Gh::default(), LandingMode::AllFive, true).await;
        until_wave(&rig, &wave.id, "reached its slow step", |_| super::waves::runs_of(&tmp.join("slow.sh.count")) == 1).await;
        let ended = if stop {
            crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Stop).await.unwrap();
            until_wave(&rig, &wave.id, "stopped", |w| w.state == WaveState::Stopped).await
        } else {
            rig.fx.core.hosting.lock().unwrap().get(&wave.id).cloned().unwrap().notify_one();
            until_wave(&rig, &wave.id, "was cut", |w| w.state == WaveState::Interrupted).await
        };
        std::fs::write(tmp.join("release"), "").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let wave = rig.fx.core.wave_in(&rig.fx.scope, &ended.id).await.unwrap();
        assert!(wave.landing.is_empty() && merges(&rig).is_empty(), "stopped {stop}: {:?}", wave.landing);
        assert!(rig.fx.core.with_app_db(move |db| db.landing_candidate(&connection, "acme/webshop", 12)).await.unwrap().is_none(), "no candidate kept");
    }
}

#[tokio::test]
async fn a_wave_that_ended_stopped_lands_nothing_though_its_journal_says_its_workflow_finished() {
    // You pressed Stop as its workflow returned: the journal holds its answer, and the wave is stopped for good.
    let (_served, rig, _pipeline, wave, _tmp, _repo, _) = wave_with(&Spec::default(), &Gh::default(), LandingMode::Person, true).await;
    let wave = checked_then_forgotten(&rig, &wave.id).await;
    let id = wave.id.clone();
    rig.fx.core.with_app_db(move |db| db.force_wave_end(&id, crate::domain::wave::HostEnd::Stopped)).await.unwrap();
    settings(&rig, LandingMode::AllFive, true).await;
    rig.svc.land_wave(&wave.id, wave.workflow.as_deref().unwrap()).await;
    let wave = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert!(wave.landing.is_empty() && merges(&rig).is_empty(), "{:?}", wave.landing);
}

/// A wave in a repo you merge in, once its own landing has checked each pull request, with what it kept taken away, so
/// a test can land it again as something else.
async fn checked_then_forgotten(rig: &Rig, id: &str) -> Wave {
    until_wave(rig, id, "checked", landed_all).await;
    let id = id.to_owned();
    rig.fx.core.with_app_db({
        let id = id.clone();
        move |db| db.note_wave_landing(&id, &[])
    })
    .await
    .unwrap();
    rig.fx.core.wave_in(&rig.fx.scope, &id).await.unwrap()
}

#[tokio::test]
async fn a_run_wave_that_names_a_landing_script_starts_no_workflow() {
    let (_served, rig, _pipeline, root, wave, tmp, _repo) = host_wave(ANSWERS).await;
    std::fs::write(root.join("workflows/run-wave.js"), "// land-wave.sh is the person's\nawait agentPrPipelineScript({ command: `bash ${args.pluginRoot}/scripts/merge-pr.sh 12`, label: 'Land' })\nreturn {}\n").unwrap();
    crate::runs::waves::act(&rig.fx.core, &rig.svc, &wave.id, WaveAction::Start).await.unwrap();
    let failed = until_wave(&rig, &wave.id, "failed", |w| w.state == WaveState::Failed).await;
    assert!(failed.said.as_deref().is_some_and(|said| said.contains("runs merge-pr.sh, a landing step no wave runs")), "{:?}", failed.said);
    assert!(failed.workflow.is_none(), "no workflow started");
    assert!(!tmp.join("merge-pr.sh.count").exists());
}

#[tokio::test]
async fn a_wave_whose_journal_cant_be_read_leaves_each_pull_request_to_you_and_says_why() {
    let (_served, rig, _pipeline, wave, _tmp, _repo, _) = wave_with(&Spec::default(), &Gh::default(), LandingMode::Person, true).await;
    let wave = checked_then_forgotten(&rig, &wave.id).await;
    rig.svc.land_wave(&wave.id, "wf-00000000").await;
    let wave = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!(wave.landing.len(), 1, "{:?}", wave.landing);
    assert_eq!((wave.landing[0].pr.as_str(), wave.landing[0].merged), ("T01", false));
    assert!(wave.landing[0].said.starts_with("You merge it: Gossamr couldn't read what the wave did: "), "{}", wave.landing[0].said);
    assert!(merges(&rig).is_empty());
}

#[tokio::test]
async fn each_pull_request_is_listed_before_any_lands_and_each_outcome_as_it_comes() {
    let (_served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(ANSWERS).await;
    github(&rig, &Gh::default());
    let slow = json!({
        "number": 13, "state": "open", "draft": false, "title": "Pay", "body": null,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T09:00:00Z", "merged_at": null,
        "html_url": "https://github.com/acme/webshop/pull/13", "user": { "login": "ann" },
        "head": { "ref": "feat/pay", "sha": SHA, "repo": { "full_name": "acme/webshop" } }, "base": { "ref": "main", "sha": "bbb" }, "changed_files": 1,
    });
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/pulls/13", vec![Reply::ok(&slow.to_string()).after(std::time::Duration::from_secs(3))]);
    let mut first = serde_json::from_str::<Value>(&slow.to_string()).unwrap();
    (first["number"], first["head"]["ref"]) = (json!(12), json!("feat/cart"));
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/pulls/12", vec![Reply::ok(&first.to_string()).after(std::time::Duration::from_secs(1))]);
    settings(&rig, LandingMode::AllFive, true).await;
    let journal = json!({
        "calls": Spec::default().calls.iter().enumerate().map(|(n, (label, role, answer))| json!({ "kind": "agent", "label": label, "role": format!("agent-pr-pipeline:{role}"), "session": format!("s-{n}"), "answer": answer })).collect::<Vec<_>>(),
        "done": Spec::default().done,
    });
    let mut found = crate::domain::wave_landing::found(&json!({ "prs": [{ "id": "T01", "branch": "feat/cart" }] }), &journal);
    found.push(crate::domain::wave_landing::Found { id: "T02".into(), branch: "feat/pay".into(), ready: true, number: Some(13), verified_sha: Some(SHA.into()), verdict: None, unverified: None });
    let core = rig.fx.core.clone();
    let landing = tokio::spawn({
        let wave = wave.clone();
        async move { core.land_wave(&wave, Ok(found)).await.unwrap() }
    });
    let pending = format!("You merge it: {}", crate::inbox::landing::UNSURE_LANDING);
    let listed = until_wave(&rig, &wave.id, "listed both", |w| w.landing.len() == 2).await;
    assert!(listed.landing.iter().all(|l| l.said == pending && !l.merged), "both listed before the first lands: {:?}", listed.landing);
    let midway = until_wave(&rig, &wave.id, "landed its first", |w| w.landing.first().is_some_and(|l| l.merged)).await;
    assert!(!landing.is_finished(), "the second is still being read");
    assert_eq!(midway.landing[1].said, pending, "the first's outcome is kept before the second lands");
    assert!(landing.await.unwrap());
    let done = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert!(done.landing[0].merged && !done.landing[1].merged && done.landing[1].said != midway.landing[1].said, "{:?}", done.landing);
}

#[tokio::test]
async fn a_github_connection_that_cant_be_opened_leaves_each_ready_pull_request_to_you_and_says_why() {
    let (_served, rig, _pipeline, _root, wave, _tmp, _repo) = host_wave(ANSWERS).await;
    github(&rig, &Gh::default());
    let connection = settings(&rig, LandingMode::AllFive, true).await;
    let mut found = journal_found();
    found.push(crate::domain::wave_landing::Found { id: "T02".into(), branch: "feat/pay".into(), ready: true, number: Some(13), verified_sha: Some(SHA.into()), verdict: None, unverified: None });
    rig.fx.core.break_code_host(&connection);
    assert!(rig.fx.core.land_wave(&wave, Ok(found)).await.unwrap());
    let wave = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!(wave.landing.iter().map(|l| (l.pr.as_str(), l.number, l.merged)).collect::<Vec<_>>(), [("T01", Some(12), false), ("T02", Some(13), false)]);
    assert!(wave.landing.iter().all(|l| l.said.starts_with("You merge it: Gossamr couldn't open its GitHub connection: ")), "{:?}", wave.landing);
    assert!(merges(&rig).is_empty());
}

/// What `land_wave` finds in the journal of a wave that ran `Spec::default()`.
fn journal_found() -> Vec<crate::domain::wave_landing::Found> {
    let journal = json!({
        "calls": Spec::default().calls.iter().enumerate().map(|(n, (label, role, answer))| json!({ "kind": "agent", "label": label, "role": format!("agent-pr-pipeline:{role}"), "session": format!("s-{n}"), "answer": answer })).collect::<Vec<_>>(),
        "done": Spec::default().done,
    });
    crate::domain::wave_landing::found(&json!({ "prs": [{ "id": "T01", "branch": "feat/cart" }] }), &journal)
}

/// When you landed a wave in acme/webshop yourself, as Gossamr recorded it.
async fn landed_by_you(rig: &Rig, connection: &str) -> Option<String> {
    let connection = connection.to_owned();
    rig.fx.core.with_app_db(move |db| db.repo_landing(&connection, "acme/webshop")).await.unwrap().person_landed_at
}

/// A wave where all five hold, in a repo set to "merge when all five hold" where you have landed no wave yet: it waits
/// for you, with the head it verified kept for your Merge.
async fn waiting_for_your_first_landing() -> (Served, Rig, tempfile::TempDir, Wave, tempfile::TempDir, String) {
    let (served, rig, pipeline, wave, _tmp, repo, connection) = wave_with(&Spec::default(), &Gh::default(), LandingMode::AllFive, false).await;
    let wave = until_wave(&rig, &wave.id, "landed", landed_all).await;
    assert_eq!(wave.landing[0].said, "You merge it: You haven't landed a wave in acme/webshop yourself yet.");
    assert_eq!((wave.landing[0].number, wave.landing[0].sha.as_deref(), wave.landing[0].merged), (Some(12), Some(SHA), false));
    assert!(merges(&rig).is_empty());
    assert_eq!(landed_by_you(&rig, &connection).await, None);
    (served, rig, pipeline, wave, repo, connection)
}

#[tokio::test]
async fn your_merge_of_a_waves_pull_request_merges_it_at_the_verified_head_records_your_landing_and_the_next_wave_merges_by_itself() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let merged = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert_eq!((merged.merged, merged.said.as_str()), (true, "You merged it as 5a5a5a."));
    let merges = merges(&rig);
    assert_eq!(merges.len(), 1, "{merges:?}");
    assert_eq!(merges[0]["sha"].as_str(), Some(SHA), "at the verified head");
    assert!(landed_by_you(&rig, &connection).await.is_some(), "your landing is recorded");
    let kept = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap();
    assert_eq!(kept.landing, [merged]);
    let again = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
    assert!(again.contains("doesn't wait for your merge"), "{again}");

    let next = rig.fx.core.propose_wave(&rig.fx.scope, &wave.workstream, "acme/webshop", "docs/plan.md", &["T02. Pay".into()], None, "The next one.").await.unwrap();
    assert!(rig.fx.core.land_wave(&next, Ok(journal_found())).await.unwrap());
    let next = rig.fx.core.wave_in(&rig.fx.scope, &next.id).await.unwrap();
    assert_eq!((next.landing[0].merged, next.landing[0].said.as_str()), (true, "Merged as 5a5a5a."), "{:?}", next.landing);
    assert_eq!(self::merges(&rig).len(), 2);
}

#[tokio::test]
async fn a_moved_head_refuses_your_merge_and_records_nothing() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let other = "d00d000000000000000000000000000000000002";
    let wrong = rig.fx.core.merge_yourself(&wave.id, "T01", other).await.unwrap_err().to_string();
    assert!(wrong.contains("isn't the verified head"), "{wrong}");
    github(&rig, &Gh { head: other, ..Gh::default() });
    let moved = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
    assert!(moved.contains(&format!("the head is {other}, not the verified {SHA}")), "{moved}");
    let retargeted = json!({
        "number": 12, "state": "open", "draft": false, "title": "Add the cart", "body": null, "merged_at": null,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T11:00:00Z",
        "html_url": "https://github.com/acme/webshop/pull/12", "user": { "login": "ann" },
        "head": { "ref": "feat/cart", "sha": SHA, "repo": { "full_name": "acme/webshop" } }, "base": { "ref": "release", "sha": "bbb" }, "changed_files": 1,
    });
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/pulls/12", vec![Reply::ok(&retargeted.to_string())]);
    let elsewhere = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
    assert!(elsewhere.contains("it merges into release, not the default branch main"), "{elsewhere}");
    assert!(merges(&rig).is_empty());
    assert_eq!(landed_by_you(&rig, &connection).await, None);
    assert!(!rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing[0].merged);
}

#[tokio::test]
async fn a_merge_github_refuses_records_nothing() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let routes = rig.fx.github_routes.as_ref().unwrap();
    for (status, says) in [(405, "GitHub refused the merge"), (409, "its head moved")] {
        add_route(routes, "PUT /repos/acme/webshop/pulls/12/merge", vec![Reply::status(status, r#"{"message": "Pull Request is not mergeable"}"#)]);
        let refused = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
        assert!(refused.contains(says), "{status}: {refused}");
        assert_eq!(landed_by_you(&rig, &connection).await, None, "{status}");
    }
    assert_eq!(merges(&rig).len(), 2, "both were asked, and neither counted");
    assert!(!rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing[0].merged);
}

#[tokio::test]
async fn a_pull_request_an_agent_merged_with_gh_as_you_records_nothing() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let merged_by_you = json!({
        "number": 12, "state": "closed", "draft": false, "title": "Add the cart", "body": null, "merged": true,
        "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T11:00:00Z", "merged_at": "2026-12-01T11:00:00Z", "merged_by": { "login": "ann" },
        "html_url": "https://github.com/acme/webshop/pull/12", "user": { "login": "ann" },
        "head": { "ref": "feat/cart", "sha": SHA, "repo": { "full_name": "acme/webshop" } }, "base": { "ref": "main", "sha": "bbb" }, "changed_files": 1,
    });
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/pulls/12", vec![Reply::ok(&merged_by_you.to_string())]);
    let _ = rig.fx.core.sync_code(&connection).await;
    assert_eq!(landed_by_you(&rig, &connection).await, None, "a merge seen on GitHub never counts");
    let refused = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
    assert!(refused.contains("isn't open"), "{refused}");
    assert_eq!(landed_by_you(&rig, &connection).await, None);
    assert!(merges(&rig).is_empty());
}

#[tokio::test]
async fn your_merge_and_the_waves_own_landing_never_undo_each_others_outcome() {
    let (_served, rig, _pipeline, wave, _repo, _connection) = waiting_for_your_first_landing().await;
    let pending = PrLanding { pr: "T02".into(), number: Some(13), merged: false, said: format!("You merge it: {}", crate::inbox::landing::UNSURE_LANDING), sha: None, blocked: None };
    let mut both = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing;
    both.push(pending.clone());
    let id = wave.id.clone();
    rig.fx.core.with_app_db(move |db| db.note_wave_landing(&id, &both)).await.unwrap();
    add_route(rig.fx.github_routes.as_ref().unwrap(), "PUT /repos/acme/webshop/pulls/12/merge", vec![Reply::ok(r#"{"sha": "5a5a5a", "merged": true, "message": "Pull Request successfully merged"}"#).after(std::time::Duration::from_secs(1))]);
    let landed = PrLanding { merged: true, said: "Merged as 6b6b6b.".into(), sha: Some(SHA.into()), ..pending };
    let wave_lands_the_other = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (id, landed) = (wave.id.clone(), landed.clone());
        rig.fx.core.with_app_db(move |db| db.note_pr_landing(&id, &landed)).await.unwrap();
    };
    let (yours, ()) = tokio::join!(rig.fx.core.merge_yourself(&wave.id, "T01", SHA), wave_lands_the_other);
    let kept = rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing;
    assert_eq!(kept, [yours.unwrap(), landed]);
}

/// Pull request 12 as GitHub gives it: open at `head` into `base`, or merged as `merged`.
fn pull_12(head: &str, base: &str, merged: Option<&str>) -> Reply {
    Reply::ok(
        &json!({
            "number": 12, "state": if merged.is_some() { "closed" } else { "open" }, "draft": false, "title": "Add the cart", "body": null,
            "created_at": "2026-12-01T08:00:00Z", "updated_at": "2026-12-01T11:00:00Z", "merged_at": merged.map(|_| "2026-12-01T11:00:00Z"), "merge_commit_sha": merged,
            "html_url": "https://github.com/acme/webshop/pull/12", "user": { "login": "ann" },
            "head": { "ref": "feat/cart", "sha": head, "repo": { "full_name": "acme/webshop" } }, "base": { "ref": base, "sha": "bbb" }, "changed_files": 1,
        })
        .to_string(),
    )
}

#[tokio::test]
async fn a_head_or_base_that_changes_just_before_your_merge_refuses_it_and_records_nothing() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let routes = rig.fx.github_routes.as_ref().unwrap();
    let other = "d00d000000000000000000000000000000000002";
    for (then, says) in [(pull_12(SHA, "release", None), "now merges into release, not the default branch main"), (pull_12(other, "main", None), "the head is d00d")] {
        add_route(routes, "/repos/acme/webshop/pulls/12", vec![pull_12(SHA, "main", None), then]);
        let refused = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap_err().to_string();
        assert!(refused.contains(says), "{refused}");
    }
    assert!(merges(&rig).is_empty());
    assert_eq!(landed_by_you(&rig, &connection).await, None);
}

#[tokio::test]
async fn a_merge_whose_answer_was_lost_counts_only_when_github_shows_it_merged_at_the_verified_head() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    let routes = rig.fx.github_routes.as_ref().unwrap();
    add_route(routes, "PUT /repos/acme/webshop/pulls/12/merge", vec![Reply::status(502, r#"{"message": "Bad gateway"}"#)]);
    add_route(routes, "/repos/acme/webshop/pulls/12", vec![pull_12(SHA, "main", None)]);
    let unclear = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert!(!unclear.merged && unclear.said.contains("it may have merged, so check it on GitHub first"), "{unclear:?}");
    assert_eq!(landed_by_you(&rig, &connection).await, None);

    add_route(routes, "/repos/acme/webshop/pulls/12", vec![pull_12(SHA, "main", None), pull_12(SHA, "main", None), pull_12(SHA, "main", Some("7c7c7c7c7c"))]);
    let merged = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert_eq!((merged.merged, merged.said.as_str()), (true, "You merged it as 7c7c7c7."));
    assert!(landed_by_you(&rig, &connection).await.is_some());
}

#[tokio::test]
async fn a_merge_gossamr_couldnt_record_is_kept_as_merged_and_says_it_doesnt_count_yet() {
    let (_served, rig, _pipeline, wave, _repo, connection) = waiting_for_your_first_landing().await;
    rig.fx.core
        .with_app_db(|db| {
            db.break_person_landing();
            Ok(())
        })
        .await
        .unwrap();
    let merged = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert!(merged.merged, "{merged:?}");
    assert!(merged.said.starts_with("You merged it as 5a5a5a, but Gossamr couldn't record that you landed a wave in acme/webshop, so it doesn't count yet: "), "{}", merged.said);
    assert_eq!(rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing, [merged]);
    assert_eq!(landed_by_you(&rig, &connection).await, None);
    assert_eq!(merges(&rig).len(), 1);
}

#[tokio::test]
async fn an_outcome_written_from_an_older_read_never_undoes_a_merge() {
    let (_served, rig, _pipeline, wave, _repo, _connection) = waiting_for_your_first_landing().await;
    let before = wave.landing[0].clone();
    let merged = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    let id = wave.id.clone();
    rig.fx.core.with_app_db(move |db| db.note_pr_landing(&id, &before)).await.unwrap();
    assert_eq!(rig.fx.core.wave_in(&rig.fx.scope, &wave.id).await.unwrap().landing, [merged]);
}

#[tokio::test]
async fn a_pull_request_the_wave_is_still_landing_says_so_and_merges_nothing() {
    let (_served, rig, _pipeline, wave, _repo, _connection) = waiting_for_your_first_landing().await;
    let pending = PrLanding { pr: "T02".into(), number: Some(13), merged: false, said: format!("You merge it: {}", crate::inbox::landing::UNSURE_LANDING), sha: None, blocked: None };
    let id = wave.id.clone();
    rig.fx.core.with_app_db(move |db| db.note_pr_landing(&id, &pending)).await.unwrap();
    let busy = rig.fx.core.merge_yourself(&wave.id, "T02", SHA).await.unwrap_err().to_string();
    assert!(busy.contains("Gossamr hasn't finished landing T02"), "{busy}");
    assert!(merges(&rig).is_empty());
}

#[tokio::test]
async fn your_merge_reads_only_the_default_branchs_name_so_a_gates_file_too_long_to_read_doesnt_stop_it() {
    let (_served, rig, _pipeline, wave, _repo, _connection) = waiting_for_your_first_landing().await;
    let long = format!(r#"{{"gates": [], "note": "{}"}}"#, "x".repeat(70_000));
    add_route(rig.fx.github_routes.as_ref().unwrap(), "/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain", vec![file_reply(&long)]);
    let merged = rig.fx.core.merge_yourself(&wave.id, "T01", SHA).await.unwrap();
    assert_eq!((merged.merged, merged.said.as_str()), (true, "You merged it as 5a5a5a."));
    assert_eq!(merges(&rig).len(), 1);
}
