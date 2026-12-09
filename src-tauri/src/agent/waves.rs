//! Pip's wave tools: propose a wave and read waves. Pip has no tool that starts one; the person starts it from Needs you.

use serde_json::{json, Value};

use super::mcp::{opt, required, tool, McpState, PipRun, Reply};
use super::runs::{quoted, DATA_NOTE};
use crate::domain::wave::{Wave, WaveState, MAX_ENTRIES};

pub(super) const NAMES: [&str; 2] = ["propose_wave", "get_waves"];

/// Why Pip can't message or stop a wave's agent.
pub(super) const WAVE_IS_THE_PERSONS: &str = "That agent runs a wave, which only the person drives: its questions, a stop and a resume are theirs, in Needs you.";

/// Why `start_agent` turns down a brief: a wave runs only once the person starts it.
pub(super) const NOT_BY_START: &str = "An agent can't be started to run a wave: propose it with propose_wave, and the person starts it from Needs you.";

pub(super) fn tools() -> Vec<Value> {
    let text = |d: &str| json!({ "type": "string", "description": d });
    vec![
        tool(
            "propose_wave",
            "Propose a wave: one agent runs agent-pr-pipeline's wave workflow on plan entries of a repo, up to open pull requests, and merges nothing. Nothing starts: the person starts or declines it in Needs you. A repo without docs/goals.md and .github/pipeline.json on the wave's base (its default branch unless you give base) gets no wave; the reply says what is missing.",
            json!({
                "workstream": text("A workstream id from list_workstreams"),
                "repo": text("owner/name from list_watched_repos"),
                "plan": text("The plan document's path in the repo, such as docs/plan.md"),
                "entries": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": MAX_ENTRIES, "description": "The plan entries to build, by their names in the plan" },
                "base": text("The branch the wave builds on and opens its pull requests against, when the repo's work lands on a branch other than its default one. Leave out for the default branch"),
                "why": text("One or two sentences for the person: why this wave, now")
            }),
            &["workstream", "repo", "plan", "entries", "why"],
        ),
        tool(
            "get_waves",
            "Read the waves: each one's repo, entries and state (proposed, declined, running, interrupted, done, failed), and the agent run that runs it, which get_run reads. Read-only. Give id for one wave with its agent's result.",
            json!({ "id": text("A wave id; leave out for all") }),
            &[],
        ),
    ]
}

pub(super) fn label(name: &str) -> Option<String> {
    Some(
        match name {
            "propose_wave" => "Proposed a wave",
            "get_waves" => "Looked at the waves",
            _ => return None,
        }
        .into(),
    )
}

/// Whether a brief asks an agent to run the pipeline's wave, which only the person starts: a verb that runs something
/// shortly before a wave or the pipeline, or the workflow's resume. A brief that only names the pipeline, to read or fix
/// its code, is not one.
pub(super) fn runs_a_wave(brief: &str) -> bool {
    let brief: String = brief.chars().map(|c| if ('\u{2010}'..='\u{2015}').contains(&c) { '-' } else { c.to_ascii_lowercase() }).collect();
    let words: Vec<&str> = brief.split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | ':'))).filter(|w| !w.is_empty()).collect();
    let target = |w: &str| ["wave", "waves"].contains(&w) || ["run-wave", "run_wave", "pr-pipeline", "pr_pipeline"].iter().any(|named| w.contains(named));
    let runs = ["run", "runs", "start", "launch", "resume", "execute", "use", "load", "invoke", "call"];
    brief.contains("resumefromrunid") || words.iter().enumerate().any(|(i, w)| runs.contains(w) && words[i + 1..].iter().take(4).any(|w| target(w)))
}

pub(super) async fn run(st: &McpState, pip: &PipRun, name: &str, args: &Value) -> Option<Reply> {
    if !NAMES.contains(&name) {
        return None;
    }
    Some(match name {
        "propose_wave" => propose(st, pip, args).await,
        _ => read(st, pip, args).await,
    })
}

fn state(s: WaveState) -> &'static str {
    match s {
        WaveState::Proposed => "proposed, waiting for the person",
        WaveState::Declined => "declined",
        WaveState::Running => "running",
        WaveState::Interrupted => "interrupted, waiting for the person to resume it",
        WaveState::Stopped => "stopped",
        WaveState::Blocked => "blocked, waiting for the person to clear it and resume it",
        WaveState::Done => "done",
        WaveState::Failed => "failed",
    }
}

fn line(w: &Wave) -> String {
    let run = w.run_id.as_deref().map(|r| format!(", agent run {r}")).unwrap_or_default();
    let base = w.base.as_deref().map(|b| format!(" on {b}")).unwrap_or_default();
    format!("- wave {} in {}{base} ({} of {}): {}{run}", w.id, w.repo, w.entries.join(", "), w.plan, state(w.state))
}

async fn propose(st: &McpState, pip: &PipRun, args: &Value) -> Reply {
    let ws = required(args, "workstream")?;
    super::runs::in_reach_of_conversation(pip, Some(ws))?;
    let entries: Vec<String> = match &args["entries"] {
        Value::Array(list) => list.iter().map(|e| e.as_str().map(str::to_owned).ok_or("each entry must be a string")).collect::<Result<_, _>>()?,
        _ => return Err("entries must be a list of plan entry names".into()),
    };
    let wave = st
        .core
        .propose_wave(&pip.scope, ws, required(args, "repo")?, required(args, "plan")?, &entries, opt(args, "base"), required(args, "why")?)
        .await
        .map_err(|e| e.to_string())?;
    (st.workstreams)(&pip.scope.connection_id);
    let base = wave.base.as_deref().map(|b| format!(" on {b}")).unwrap_or_default();
    Ok(format!("Proposed wave {} in {}{base}. It waits for the person in Needs you; nothing runs until they start it.", wave.id, wave.repo))
}

async fn read(st: &McpState, pip: &PipRun, args: &Value) -> Reply {
    let waves = st.core.waves_in(&pip.scope).await.map_err(|e| e.to_string())?;
    let Some(id) = opt(args, "id") else {
        return Ok(match waves.is_empty() {
            true => "No waves yet.".into(),
            false => waves.iter().take(20).map(line).collect::<Vec<_>>().join("\n"),
        });
    };
    let wave = waves.into_iter().find(|w| w.id == id).ok_or_else(|| format!("There is no wave {id}."))?;
    let mut out = line(&wave);
    if let Some(run) = &wave.run_id {
        let run = st.core.run_in(&pip.scope, run).await.map_err(|e| e.to_string())?;
        if let Some(result) = run.and_then(|r| r.result).and_then(|r| quoted(&r, 3_000, false)) {
            out.push_str(&format!("\n{DATA_NOTE}\n{result}"));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::agent::mcp::{call_tool, PipRuns};
    use crate::agent::runs::testing::FakePlanner;
    use crate::domain::RunQuery;
    use crate::inbox::testing::fixture_watching;
    use crate::inbox::waves_testing::repo_files;

    async fn call(st: &McpState, name: &str, args: Value) -> (String, bool) {
        let r = call_tool(st, "turn-1", &json!({ "name": name, "arguments": args })).await;
        (r["content"][0]["text"].as_str().unwrap().to_string(), r["isError"].as_bool().unwrap())
    }

    #[tokio::test]
    async fn pip_can_propose_a_wave_but_has_no_way_to_start_one() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let runs: PipRuns = Arc::default();
        runs.lock().unwrap().insert("turn-1".into(), PipRun::new(fx.scope.clone()));
        let st = McpState { core: fx.core.clone(), sink: Arc::new(|_| {}), workstreams: Arc::new(|_| {}), view: Arc::new(|_, _, _| {}), runs, driver: FakePlanner::new(fx.home.clone()) };
        let wave = json!({ "workstream": ws.id, "repo": "acme/webshop", "plan": "docs/plan.md", "entries": ["H1. Cart", "H2. Pay"], "why": "Both entries are planned." });
        let (said, failed) = call(&st, "propose_wave", wave).await;
        println!("{said}");
        assert!(!failed && said.contains("nothing runs until they start it"), "{said}");
        let waves = fx.core.waves_in(&fx.scope).await.unwrap();
        assert_eq!((waves.len(), waves[0].state, waves[0].run_id.clone()), (1, WaveState::Proposed, None));
        assert!(fx.core.runs_in(&fx.scope, &RunQuery::default()).await.unwrap().is_empty(), "proposing started no agent");
        let (listed, _) = call(&st, "get_waves", json!({})).await;
        assert!(listed.contains("proposed, waiting for the person"), "{listed}");
        let investigates = "Investigate the error handling in agent-pr-pipeline. Do not run any workflows.";
        assert!(!runs_a_wave(investigates) && !runs_a_wave("Fix the bug in the run-wave skill's checklist."), "naming the pipeline asks for no wave");
        for brief in ["Load agent-pr-pipeline:run-wave and run the wave on H1.", "Use the PR-pipeline skill.", "Call the Workflow tool with resumeFromRunId wf_1.", "Start a wave on H2."] {
            let start = json!({ "workstream": ws.id, "role": "builder", "brief": brief, "repo": "acme/webshop" });
            let (refused, failed) = call(&st, "start_agent", start).await;
            println!("start_agent refused: {refused}");
            assert!(failed && refused == NOT_BY_START, "{refused}");
        }
        let (refused, failed) = call(&st, "start_agent", json!({ "workstream": ws.id, "role": "Wave", "brief": "Build the cart.", "repo": "acme/webshop" })).await;
        assert!(failed && refused == NOT_BY_START, "the wave role is the app's alone: {refused}");
        assert!(fx.core.runs_in(&fx.scope, &RunQuery::default()).await.unwrap().is_empty());
        let wave = &fx.core.waves_in(&fx.scope).await.unwrap()[0];
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = crate::domain::ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let run = fx.core.start_wave(&fx.scope, wave, plan).await.unwrap();
        for (tool, args) in [("message_agent", json!({ "id": run.id, "text": "Do H3 and H4 the same way." })), ("stop_agent", json!({ "id": run.id }))] {
            let (refused, failed) = call(&st, tool, args).await;
            println!("{tool} refused: {refused}");
            assert!(failed && refused == WAVE_IS_THE_PERSONS, "{tool}: {refused}");
        }
        let names: Vec<String> = super::super::mcp::tool_names();
        for (name, starts) in names.iter().map(|n| (n, n.contains("wave") && n != "propose_wave" && n != "get_waves")) {
            assert!(!starts, "no Pip tool starts, resumes or answers for a wave: {name}");
        }
    }

    #[tokio::test]
    async fn pip_can_name_a_waves_base_branch_and_reads_it_back() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        repo_files(&routes, true, true);
        crate::inbox::waves_testing::harness_files(&routes, true, true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let runs: PipRuns = Arc::default();
        runs.lock().unwrap().insert("turn-1".into(), PipRun::new(fx.scope.clone()));
        let st = McpState { core: fx.core.clone(), sink: Arc::new(|_| {}), workstreams: Arc::new(|_| {}), view: Arc::new(|_, _, _| {}), runs, driver: FakePlanner::new(fx.home.clone()) };
        let wave = |base: &str| json!({ "workstream": ws.id, "repo": "acme/webshop", "plan": "docs/plan.md", "entries": ["H1. Cart"], "base": base, "why": "Planned." });
        let (refused, failed) = call(&st, "propose_wave", wave("--force")).await;
        assert!(failed && refused.contains("base must be a branch name"), "{refused}");
        let (said, failed) = call(&st, "propose_wave", wave("harness")).await;
        assert!(!failed && said.contains("in acme/webshop on harness."), "{said}");
        let (said, failed) = call(&st, "propose_wave", wave("")).await;
        assert!(!failed && !said.contains(" on "), "an empty base is the default branch: {said}");
        let (listed, _) = call(&st, "get_waves", json!({})).await;
        assert!(listed.contains("in acme/webshop on harness (H1. Cart"), "{listed}");
        let bases: Vec<_> = fx.core.waves_in(&fx.scope).await.unwrap().into_iter().map(|w| w.base).collect();
        assert_eq!(bases, [None, Some("harness".to_string())]);
    }
}
