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
            "Propose a wave: one agent runs agent-pr-pipeline's wave workflow on plan entries of a repo, up to open pull requests, and merges nothing. Nothing starts: the person starts or declines it in Needs you. A repo without docs/goals.md and .github/pipeline.json on its default branch gets no wave; the reply says what is missing.",
            json!({
                "workstream": text("A workstream id from list_workstreams"),
                "repo": text("owner/name from list_watched_repos"),
                "plan": text("The plan document's path in the repo, such as docs/plan.md"),
                "entries": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": MAX_ENTRIES, "description": "The plan entries to build, by their names in the plan" },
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
/// its code, is not one. Every mark but a letter or digit splits words, so `wave:` and `(wave` are the word wave. It
/// reads no negation on purpose: one would be easy to word past, and a refusal shows in the turn instead.
pub(super) fn runs_a_wave(brief: &str) -> bool {
    let brief: String = brief.chars().map(|c| if ('\u{2010}'..='\u{2015}').contains(&c) || c == '_' { '-' } else { c.to_ascii_lowercase() }).collect();
    let brief = brief.replace("run-wave", " runwave ").replace("pr-pipeline", " prpipeline ");
    let words: Vec<&str> = brief.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let target = |w: &str| ["wave", "waves", "runwave", "prpipeline"].contains(&w);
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
    format!("- wave {} in {} ({} of {}): {}{run}", w.id, w.repo, w.entries.join(", "), w.plan, state(w.state))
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
        .propose_wave(&pip.scope, ws, required(args, "repo")?, required(args, "plan")?, &entries, required(args, "why")?)
        .await
        .map_err(|e| e.to_string())?;
    (st.workstreams)(&pip.scope.connection_id);
    Ok(format!("Proposed wave {} in {}. It waits for the person in Needs you; nothing runs until they start it.", wave.id, wave.repo))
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

    /// Pip's turn `turn-1` on `fx`, whose starts are planned into a clone of acme/webshop.
    fn turn_planning_into_a_clone(fx: &crate::inbox::testing::Fixture) -> McpState {
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let runs: PipRuns = Arc::default();
        runs.lock().unwrap().insert("turn-1".into(), PipRun::new(fx.scope.clone()));
        let driver = FakePlanner::new(clone.canonicalize().unwrap());
        McpState { core: fx.core.clone(), sink: Arc::new(|_| {}), workstreams: Arc::new(|_| {}), view: Arc::new(|_, _, _| {}), runs, driver }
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

    #[test]
    fn punctuation_around_the_word_wave_splits_it_off_as_a_plain_space_would() {
        for brief in [
            "Never run a workflow or wave: an earlier builder did.",
            "Start a wave: H3, H4.",
            "Start a wave, then report.",
            "Start a wave.",
            "Start the next (wave) now.",
            "Start a \"wave\" on H3.",
            "Start a ‘wave’ on H3.",
            "Start a wave-H3 run.",
            "Start a wave—H3 first.",
            "Start a --wave on H3.",
            "Start:wave H3.",
            "Use agent-pr-pipeline:run_wave on H1.",
        ] {
            assert!(runs_a_wave(brief), "{brief}");
        }
        for brief in ["Never run a workflow or wave.", "Never run a wave.", "Don't start the waves."] {
            assert!(runs_a_wave(brief), "negation is not read, so it can't be worded past: a refusal shows instead. {brief}");
        }
        for brief in ["Fix the bug in the run-wave skill's checklist.", "Read the wave: H3 docs and report.", "Investigate agent-pr-pipeline. Do not run any workflows."] {
            assert!(!runs_a_wave(brief), "{brief}");
        }
    }

    #[tokio::test]
    async fn a_brief_the_wave_check_refused_and_the_one_pip_reworded_it_to_are_steps_of_the_turn() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let st = turn_planning_into_a_clone(&fx);
        let notes = |st: &McpState| std::mem::take(&mut st.runs.lock().unwrap().get_mut("turn-1").unwrap().notes);
        let start = |brief: &str| json!({ "workstream": ws.id, "role": "builder", "brief": brief, "repo": "acme/webshop" });
        let (refused, failed) = call(&st, "start_agent", start("Build H3. Never run a workflow or wave.")).await;
        assert!(failed && refused == NOT_BY_START, "{refused}");
        assert_eq!(notes(&st), vec!["The wave check refused this brief: “Build H3. Never run a workflow or wave.”".to_string()]);
        let (started, failed) = call(&st, "start_agent", start("Build H3. Use the recorded fixtures only.")).await;
        assert!(!failed, "{started}");
        assert_eq!(notes(&st), vec!["Reworded the brief and started an agent: “Build H3. Use the recorded fixtures only.”".to_string()]);
        let (started, failed) = call(&st, "start_agent", start("Build H4.")).await;
        assert!(!failed, "{started}");
        assert!(notes(&st).is_empty(), "only the start right after a refusal is a rewording");
    }

    #[tokio::test]
    async fn a_message_to_a_builder_is_not_held_to_the_wave_check_since_the_run_guard_stops_any_wave_it_begins() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let st = turn_planning_into_a_clone(&fx);
        let (started, failed) = call(&st, "start_agent", json!({ "workstream": ws.id, "role": "builder", "brief": "Build H3.", "repo": "acme/webshop" })).await;
        assert!(!failed, "{started}");
        let builder = &fx.core.runs_in(&fx.scope, &RunQuery::default()).await.unwrap()[0];
        let text = "Use the Resume card of grouped runs to start the waves view again, then report.";
        assert!(runs_a_wave(text), "the start check would have refused it");
        let (said, failed) = call(&st, "message_agent", json!({ "id": builder.id, "text": text })).await;
        assert!(failed && said.contains("messages nothing"), "it reached the driver: {said}");
        assert!(st.runs.lock().unwrap()["turn-1"].notes.is_empty(), "nothing was refused");
        assert_eq!(crate::runs::guard::refusal(crate::runs::guard::Seen::Workflow, Some(false)), Some(crate::runs::guard::NOT_A_WAVE), "a builder that begins one is stopped");
    }
}
