//! What a wave on the host says of each pull request it may land, read from its workflow's journal alone: the head a
//! test or verify call reported, the merge-safety call's session and answer, and the sessions that built or reviewed
//! the change. A call belongs to a pull request by the label run-wave.js gives it (`test:T01#2`), never by what an
//! agent wrote. When that isn't clear, no verdict is kept, so the merge fails closed.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::inbox::landing::Verdict;

/// Roles whose answer says which head passed the checks.
const CHECKERS: [&str; 2] = ["tester", "verifier"];
const SAFETY: &str = "merge-safety";
/// Roles whose every call is about one pull request: one that names none, or another wave's, makes every verdict unclear.
const OF_A_PULL_REQUEST: [&str; 15] = [
    "implementer",
    "fixer",
    "docs-writer",
    "bot-answerer",
    "land-fixer",
    "tester",
    "verifier",
    "reviewer",
    "docs-reviewer",
    "arch-reviewer",
    "product-reviewer",
    "qa",
    "merge-safety",
    "pr-opener",
    "bot-waiter",
];

/// What the journal says of one pull request of the wave.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// The plan entry's id and branch, as the app checked them before the workflow started.
    pub id: String,
    pub branch: String,
    /// Whether the workflow's answer says it is ready.
    pub ready: bool,
    /// The pull request number and the commit the merge-safety step checked, from the workflow's `land` value.
    pub number: Option<u64>,
    pub verified_sha: Option<String>,
    pub verdict: Option<Verdict>,
    /// Why it has no verified head, when it has none.
    pub unverified: Option<String>,
}

/// How a pull request of a wave landed, or why it didn't, as its card says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrLanding {
    pub pr: String,
    pub number: Option<u64>,
    pub merged: bool,
    pub said: String,
    /// The head the wave verified and Gossamr kept for it: the only commit your own Merge merges at.
    #[serde(default)]
    pub sha: Option<String>,
    /// The landing condition that didn't hold, when one didn't: what your Merge goes past.
    #[serde(default)]
    pub blocked: Option<String>,
}

/// The pull request id a call's label names: `review:T01#2` is T01's.
fn pr_of(label: &str) -> Option<&str> {
    let (_, rest) = label.split_once(':')?;
    Some(rest.split('#').next().unwrap_or(rest))
}

fn role_of(call: &Value) -> &str {
    let role = call["role"].as_str().unwrap_or_default();
    role.rsplit(':').next().unwrap_or(role)
}

/// Whether a test or verify call's answer passed, read as run-wave.js reads it: never by its own `pass`, but by its
/// checks, at least one run and none failed. Stricter than the pipeline, a refused check, a verifier's own `extra`
/// check that failed or an eval that neither passed nor was left to CI fails it. It is still the agent's report: green
/// CI on the same commit is what backs it.
fn passed(answer: &Value) -> bool {
    let list = |key: &str| answer[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let (checks, extra, evals) = (list("checks"), list("extra"), list("evals"));
    !checks.is_empty()
        && checks.iter().chain(extra).all(|check| check["pass"] == true && check["refused"] != true)
        && evals.iter().all(|e| e["result"] == "pass" || e["result"] == "ci")
}

fn is_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// run-wave.js's `land` value for a pull request it checked for landing: its number, the commit, and whether it said
/// an agent may merge it (`n:sha:auto`). Anything after the commit but `auto`, or nothing, leaves it to you.
fn land_pair(value: &Value) -> Option<(u64, String, bool)> {
    let parts: Vec<&str> = value.as_str()?.split(':').collect();
    let number = parts.first()?.parse().ok()?;
    let sha = parts.get(1).filter(|sha| is_sha(sha))?.to_string();
    Some((number, sha, parts.len() == 3 && parts[2] == "auto"))
}

/// Each pull request of `args` (the wave's checked arguments), as `summary`, the workflow's journal with each agent
/// call's answer, says.
pub fn found(args: &Value, summary: &Value) -> Vec<Found> {
    let ids: Vec<&str> = args["prs"].as_array().into_iter().flatten().filter_map(|pr| pr["id"].as_str()).collect();
    let calls: Vec<&Value> = summary["calls"].as_array().into_iter().flatten().filter(|call| call["kind"] == "agent").collect();
    let belongs = |call: &Value| call["label"].as_str().and_then(pr_of).filter(|pr| ids.contains(pr)).map(str::to_owned);
    // A call of a pull request's role that names none of the wave's, or a call of no role, which run-wave.js never makes:
    // any pull request's verdict could be its.
    let unclear = calls.iter().any(|call| (OF_A_PULL_REQUEST.contains(&role_of(call)) && belongs(call).is_none()) || role_of(call).is_empty());
    let done = &summary["done"];
    args["prs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pr| Some((pr["id"].as_str()?, pr["branch"].as_str()?)))
        .map(|(id, branch)| {
            let own: Vec<&Value> = calls.iter().copied().filter(|call| belongs(call).as_deref() == Some(id)).collect();
            let answer = done["prs"].as_array().into_iter().flatten().find(|pr| pr["id"] == id);
            let ready = answer.is_some_and(|pr| pr["ready"] == true);
            let pair = answer.and_then(|pr| land_pair(&pr["land"]));
            // A push after it leaves the head it reported behind, which `land` finds: the head must be this one.
            let checked = own.iter().rev().find(|call| CHECKERS.contains(&role_of(call)));
            let (verified_sha, unverified) = match checked {
                None => (None, Some("no test or verify call checked it".to_owned())),
                Some(call) => match call["answer"]["headSha"].as_str().filter(|sha| is_sha(sha)) {
                    Some(sha) if passed(&call["answer"]) => (Some(sha.to_owned()), None),
                    _ => (None, Some("its last check didn't pass on a full commit".to_owned())),
                },
            };
            let safety = own.iter().rposition(|call| role_of(call) == SAFETY);
            let every_session = own.iter().all(|call| call["session"].is_string());
            let verdict = match (safety, &pair) {
                (Some(at), Some((_, sha, true))) if !unclear && every_session => {
                    let safety = own[at];
                    let session = safety["session"].as_str().unwrap_or_default().to_owned();
                    let others = own.iter().enumerate().filter(|(i, _)| *i != at);
                    let built_or_reviewed_by = others.filter_map(|(_, call)| call["session"].as_str().map(str::to_owned)).collect();
                    safety["answer"]["verdict"].as_str().map(|verdict| Verdict { safe: verdict == "safe", sha: sha.clone(), session, built_or_reviewed_by })
                }
                _ => None,
            };
            Found { id: id.to_owned(), branch: branch.to_owned(), ready, number: pair.map(|(n, _, _)| n), verified_sha, verdict, unverified }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SHA: &str = "c0ffee0000000000000000000000000000000001";

    fn call(label: &str, role: &str, session: &str, answer: Value) -> Value {
        json!({ "kind": "agent", "label": label, "role": format!("agent-pr-pipeline:{role}"), "session": session, "ended": true, "answer": answer })
    }

    fn args() -> Value {
        json!({ "prs": [{ "id": "T01", "branch": "feat/cart" }, { "id": "T02", "branch": "feat/pay" }] })
    }

    fn summary(calls: Vec<Value>) -> Value {
        json!({ "calls": calls, "done": { "prs": [{ "id": "T01", "ready": true, "land": format!("12:{SHA}:auto") }, { "id": "T02", "ready": false }] } })
    }

    fn built() -> Vec<Value> {
        vec![
            call("implement:T01", "implementer", "s-build", json!({})),
            call("test:T01#1", "tester", "s-test", json!({ "pass": true, "headSha": SHA, "checks": [{ "name": "unit", "pass": true }] })),
            call("review:T01#1", "reviewer", "s-review", json!({})),
            call("safety:T01#land", "merge-safety", "s-safety", json!({ "verdict": "safe", "why": "small" })),
            call("implement:T02", "implementer", "s-build-2", json!({})),
        ]
    }

    #[test]
    fn a_pull_request_is_verified_by_its_last_check_and_judged_by_its_own_merge_safety_session() {
        let found = found(&args(), &summary(built()));
        let t01 = &found[0];
        assert_eq!((t01.ready, t01.number, t01.verified_sha.as_deref()), (true, Some(12), Some(SHA)));
        let verdict = t01.verdict.clone().unwrap();
        assert_eq!((verdict.safe, verdict.sha.as_str(), verdict.session.as_str()), (true, SHA, "s-safety"));
        assert_eq!(verdict.built_or_reviewed_by, ["s-build", "s-test", "s-review"], "every other call of T01, and none of T02's");
        assert_eq!((found[1].ready, found[1].number, &found[1].verdict), (false, None, &None));
    }

    #[test]
    fn a_call_of_no_role_or_of_a_pull_requests_role_that_names_none_of_the_waves_leaves_every_verdict_out() {
        for label in ["review", "review:T09#1", "review:#1"] {
            let mut calls = built();
            calls.push(call(label, "reviewer", "s-other", json!({})));
            assert_eq!(found(&args(), &summary(calls))[0].verdict, None, "{label}");
        }
        let mut calls = built();
        calls.push(json!({ "kind": "agent", "label": "implement:T02", "session": "s-plain", "answer": {} }));
        assert_eq!(found(&args(), &summary(calls))[0].verdict, None, "a call of no role");
        let mut calls = built();
        calls.push(call("preflight", "goals-preflight", "s-pre", json!({})));
        assert!(found(&args(), &summary(calls))[0].verdict.is_some(), "a call of the whole wave is no pull request's");
    }

    #[test]
    fn a_writer_after_the_last_check_leaves_its_head_verified_for_land_to_compare_with_githubs() {
        let mut calls = built();
        calls.insert(3, call("docs:T01", "docs-writer", "s-docs", json!({ "changed": false })));
        calls.insert(4, call("botanswer:T01#1", "bot-answerer", "s-bot", json!({ "codeChanged": false })));
        let t01 = &found(&args(), &summary(calls))[0];
        assert_eq!(t01.verified_sha.as_deref(), Some(SHA), "a later push shows as a head that moved, at land");
        assert_eq!(t01.verdict.clone().unwrap().built_or_reviewed_by, ["s-build", "s-test", "s-review", "s-docs", "s-bot"]);
    }

    #[test]
    fn a_check_that_failed_verifies_nothing() {
        let mut calls = built();
        calls[1] = call("test:T01#1", "tester", "s-test", json!({ "pass": true, "headSha": SHA, "checks": [{ "name": "unit", "pass": true }, { "name": "e2e", "pass": false }] }));
        assert_eq!(found(&args(), &summary(calls))[0].verified_sha, None);
        let mut calls = built();
        calls[1] = call("test:T01#1", "tester", "s-test", json!({ "pass": true, "headSha": "c0ffee", "checks": [{ "name": "unit", "pass": true }] }));
        assert_eq!(found(&args(), &summary(calls))[0].verified_sha, None, "a short sha is no commit");
        for answer in [json!({ "pass": true, "headSha": SHA }), json!({ "pass": true, "headSha": SHA, "checks": [{ "name": "unit", "pass": true, "refused": true }] })] {
            let mut calls = built();
            calls[1] = call("test:T01#1", "tester", "s-test", answer.clone());
            assert_eq!(found(&args(), &summary(calls))[0].verified_sha, None, "the agent's own pass is not a check: {answer}");
        }
        let mut calls = built();
        calls[1] = call("verify:T01#1", "verifier", "s-test", json!({ "headSha": SHA, "checks": [{ "name": "unit", "pass": true }], "evals": [{ "id": "E1", "result": "fail" }] }));
        assert_eq!(found(&args(), &summary(calls))[0].verified_sha, None, "an eval that failed");
        let mut calls = built();
        calls[1] = call("verify:T01#1", "verifier", "s-test", json!({ "headSha": SHA, "checks": [{ "name": "unit", "pass": true }], "extra": [{ "name": "own", "pass": false }] }));
        assert_eq!(found(&args(), &summary(calls))[0].verified_sha, None, "a verifier's own check that failed");
        let mut calls = built();
        calls[1] = call("verify:T01#1", "verifier", "s-test", json!({ "headSha": SHA, "checks": [{ "name": "unit", "pass": true }], "extra": [{ "name": "own", "pass": true }], "evals": [{ "id": "E1", "result": "ci" }] }));
        assert_eq!(found(&args(), &summary(calls))[0].verified_sha.as_deref(), Some(SHA));
    }

    #[test]
    fn a_verdict_keeps_its_answer_and_the_checked_commit_and_none_without_either_or_a_session() {
        let mut calls = built();
        calls[3] = call("safety:T01#land", "merge-safety", "s-safety", json!({ "verdict": "person", "why": "risky" }));
        assert!(!found(&args(), &summary(calls))[0].verdict.clone().unwrap().safe);
        let mut no_pair = summary(built());
        no_pair["done"]["prs"][0]["land"] = json!(null);
        assert_eq!(found(&args(), &no_pair)[0].verdict, None);
        for land in [format!("12:{SHA}"), format!("12:{SHA}:person"), format!("12:{SHA}:auto:more")] {
            let mut yours = summary(built());
            yours["done"]["prs"][0]["land"] = json!(land);
            let t01 = &found(&args(), &yours)[0];
            assert_eq!((t01.number, &t01.verdict), (Some(12), &None), "the pipeline didn't say an agent may merge it: {land}");
        }
        let mut calls = built();
        calls[2]["session"] = json!(null);
        assert_eq!(found(&args(), &summary(calls))[0].verdict, None, "a call whose session the journal doesn't name");
    }
}
