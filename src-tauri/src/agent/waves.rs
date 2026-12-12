//! Pip's wave tools: propose a wave and read waves. Pip has no tool that starts one; the person starts it from Needs you.

use serde_json::{json, Value};

use super::mcp::{opt, required, tool, McpState, PipRun, Reply};
use super::runs::{quoted, DATA_NOTE};
use crate::domain::wave::{Wave, WaveState, MAX_ENTRIES};
use crate::inbox::BASE_NOT_YET;

pub(super) const NAMES: [&str; 2] = ["propose_wave", "get_waves"];

/// Why Pip can't message or stop a wave's agent.
pub(super) const WAVE_IS_THE_PERSONS: &str = "That agent runs a wave, which only the person drives: its questions, a stop and a resume are theirs, in Needs you.";

/// Why `start_agent` turns down a brief: a wave runs only once the person starts it.
pub(super) const NOT_BY_START: &str = "An agent can't be started to run a wave: propose it with propose_wave, and the person starts it from Needs you.";

/// Why `message_agent` turns down a message.
pub(super) const NOT_BY_MESSAGE: &str = "A message can't tell an agent to run a wave: propose it with propose_wave, and the person starts it from Needs you.";

pub(super) fn tools() -> Vec<Value> {
    let text = |d: &str| json!({ "type": "string", "description": d });
    vec![
        tool(
            "propose_wave",
            &format!("Propose a wave: one agent runs agent-pr-pipeline's wave workflow on plan entries of a repo, up to open pull requests, and merges nothing. A wave with a base can't be started yet: {BASE_NOT_YET} Nothing starts: the person starts or declines a wave with no base in Needs you. A repo without docs/goals.md and .github/pipeline.json on the wave's base (its default branch unless you give base) gets no wave; the reply says what is missing."),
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

/// Verbs that run something, in the form an instruction gives them: `runs` and `calls` only describe.
const RUNS: [&str; 18] =
    ["run", "rerun", "start", "restart", "launch", "relaunch", "resume", "trigger", "kick", "proceed", "begin", "carry", "continue", "execute", "invoke", "use", "load", "call"];

/// Words that stop the search for a verb's wave: other verbs and commands, `to`, and the prepositions after which a
/// wave is no longer the verb's object (`Use the card of grouped runs to start…`, `Run the tests for the wave.`). `with`
/// and `on` lead to it: `Carry on with the wave`, `Start H5 with the wave`.
const NOT_BEFORE_A_WAVE: [&str; 55] = [
    "runs", "calls", "starts", "is", "are", "was", "were", "be", "been", "has", "have", "had", "do", "does", "did", "make", "makes", "refuse",
    "refuses", "fix", "read", "write", "add", "remove", "stop", "send", "sends", "show", "open", "close", "merge", "review", "report", "test",
    "tests", "build", "lint", "check", "cargo", "npm", "pnpm", "yarn", "to", "of", "in", "at", "for", "from", "by", "about", "into", "against",
    "after", "before", "over",
];

/// Words after which a wave is still the verb's object: prepositions, conjunctions and adverbs (`Run the wave on H5`,
/// `when H3 lands`, `now`, `tonight`). Any other word makes the wave a modifier: `the wave check`, `the wave base`.
const AFTER_A_WAVE: [&str; 36] = [
    "of", "across", "on", "in", "at", "for", "from", "by", "with", "about", "into", "after", "before", "over", "until", "via", "using", "through", "to",
    "when", "once", "if", "as", "while", "because", "now", "tonight", "today", "tomorrow", "next", "again", "first", "yourself", "asap", "please",
    "too",
];

/// Words before the pipeline's name after which it is what the work is about, not what runs: `Continue the review of
/// run-wave`.
const ABOUT_THE_PIPELINE: [&str; 13] = ["of", "in", "about", "for", "against", "over", "into", "to", "review", "read", "fix", "write", "report"];

/// Number words that may name a wave after it: `Start wave two`.
const NUMBERS: [&str; 10] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];

/// Words that say not to do the verb they come just before: `never`, `don't` (`don` `t`), `must not`, `can't`.
const NOT: [&str; 6] = ["not", "never", "t", "cannot", "no", "nor"];

/// Words that may stand between a negation and its verb: auxiliaries, adverbs, and `try to`, `attempt to` and
/// `are not to`. Any other word, as in `Don't forget to run`, leaves the verb an instruction.
const BETWEEN_NOT_AND_ITS_VERB: [&str; 20] = [
    "do", "does", "did", "ever", "even", "yet", "really", "actually", "just", "please", "need", "be", "you", "yourself", "again", "now", "can",
    "to", "try", "attempt",
];

/// The words of `text`, lower case, each clause ended by `None`. Every mark but a letter, digit or `_` splits words, so
/// `wave:` and `(wave` are the word wave, and a clause ends at a line break, `,;!?`, a `:` or full stop before a space,
/// or and, then, or, but, also and so. An identifier (`runs_a_wave`, `WAVES::run`) is one word, and so is a file path or
/// a slash command (a word with `/` or `.rs`), so `src/runs/waves.rs` is not the words runs and waves. The pipeline's
/// `run-wave` and `pr-pipeline` are one word each, however spelled.
fn clauses(text: &str) -> Vec<Option<String>> {
    let text: String = text.chars().map(|c| if ('\u{2010}'..='\u{2015}').contains(&c) { '-' } else { c.to_ascii_lowercase() }).collect();
    let mut out = Vec::new();
    for line in text.lines() {
        for chunk in line.split_whitespace() {
            if chunk.contains('/') || chunk.contains(".rs") {
                // A leading `/` stays: `/run-wave` is the skill's command.
                let path = chunk.trim_end_matches(|c: char| !c.is_alphanumeric()).trim_start_matches(|c: char| !c.is_alphanumeric() && c != '/');
                if !path.is_empty() {
                    out.push(Some(path.to_owned()));
                }
                if chunk.ends_with(['.', ',', ';', ':', '!', '?']) {
                    out.push(None);
                }
                continue;
            }
            let chunk = chunk
                .replace("run_wave", "run-wave")
                .replace("pr_pipeline", "pr-pipeline")
                .replace("agent-pr-pipeline:run-wave", " runwave ")
                .replace("run-wave", " runwave ")
                .replace("pr-pipeline", " prpipeline ");
            let chars: Vec<char> = chunk.chars().collect();
            let mut word = String::new();
            let mut i = 0;
            while i < chars.len() {
                let c = chars[i];
                i += 1;
                if c.is_alphanumeric() || (c == '_' && !word.is_empty()) {
                    word.push(c);
                    continue;
                }
                if c == ':' && chars.get(i) == Some(&':') && !word.is_empty() {
                    word.push_str("::");
                    i += 1;
                    continue;
                }
                if !word.is_empty() {
                    out.push(Some(std::mem::take(&mut word)));
                }
                let goes_on = chars.get(i).is_some_and(|c| c.is_alphanumeric());
                if matches!(c, ',' | ';' | '!' | '?') || (matches!(c, '.' | ':') && !goes_on) {
                    out.push(None);
                }
            }
            if !word.is_empty() {
                out.push(Some(word));
            }
        }
        out.push(None);
    }
    out.into_iter().map(|w| w.filter(|w| !["and", "then", "or", "but", "also", "so"].contains(&w.as_str()))).collect()
}

/// The pipeline by name: its `run-wave` skill, `/run-wave` command or `pr-pipeline` plugin.
fn names_the_pipeline(word: &str) -> bool {
    match word.contains('/') || word.contains(".rs") {
        true => ["run-wave", "run_wave", "pr-pipeline", "pr_pipeline"].iter().any(|named| word.contains(named)),
        false => ["runwave", "prpipeline"].contains(&word),
    }
}

/// The skill's slash command, which starts a wave with no verb: `/run-wave`, `/agent-pr-pipeline:run-wave`.
fn is_the_slash_command(word: &str) -> bool {
    word.strip_prefix('/').is_some_and(|command| !command.contains('/') && names_the_pipeline(word))
}

/// Whether a negation says not to do the verb at `at` in `clause`: it stands before the verb with only auxiliaries,
/// adverbs, `try to` or `attempt to` between them. `no` before a noun negates too: `Under no circumstances run`,
/// `In no case start`, `no agent can run`.
fn negated(clause: &[&str], at: usize) -> bool {
    let Some(before) = clause[..at].iter().rposition(|w| !BETWEEN_NOT_AND_ITS_VERB.contains(w)) else { return false };
    NOT.contains(&clause[before]) || (before > 0 && clause[before - 1] == "no")
}

/// Whether the word after a wave leaves it the verb's object: the clause ends, or a preposition, conjunction, adverb,
/// number or id (`H5`) follows. `wave's` is a possessive, and any other word a noun the wave modifies.
fn ends_the_object(next: Option<&&str>) -> bool {
    next.is_none_or(|next| AFTER_A_WAVE.contains(next) || NUMBERS.contains(next) || next.ends_with("ly") || next.chars().any(|c| c.is_ascii_digit()))
}

/// Whether the verb at `at` in `clause` runs a wave: not negated, and followed by the pipeline within 4 words that don't
/// make it the subject of other work, or by a
/// wave before any other verb, `to` or preposition that leads away from it, as the verb's object.
fn starts_a_wave(clause: &[&str], at: usize) -> bool {
    if !RUNS.contains(&clause[at]) || negated(clause, at) {
        return false;
    }
    let rest = &clause[at + 1..];
    if rest.iter().take(4).take_while(|w| !ABOUT_THE_PIPELINE.contains(w)).any(|w| names_the_pipeline(w)) {
        return true;
    }
    let Some(wave) = rest.iter().take(8).position(|w| ["wave", "waves"].contains(w) || NOT_BEFORE_A_WAVE.contains(w) || RUNS.contains(w)) else { return false };
    ["wave", "waves"].contains(&rest[wave]) && ends_the_object(rest.get(wave + 1))
}

/// Whether a brief or a message asks an agent to run the pipeline's wave, which only the person starts: an instruction
/// to run, start or resume a wave or the pipeline, the skill's slash command, or the workflow's resume. Text that is
/// about waves (a review, a file path, an identifier, what the guard does, a wave not to start) is not one.
pub(super) fn runs_a_wave(text: &str) -> bool {
    text.to_lowercase().contains("resumefromrunid")
        || clauses(text).split(Option::is_none).any(|clause| {
            let clause: Vec<&str> = clause.iter().flatten().map(String::as_str).collect();
            clause.iter().any(|w| is_the_slash_command(w)) || (0..clause.len()).any(|at| starts_a_wave(&clause, at))
        })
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
    Ok(match wave.base.as_deref() {
        Some(base) => format!("Proposed wave {} in {} on {base}. It can't be started yet: {BASE_NOT_YET} It stays in Needs you, where the person can decline it.", wave.id, wave.repo),
        None => format!("Proposed wave {} in {}. It waits for the person in Needs you; nothing runs until they start it.", wave.id, wave.repo),
    })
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
        let waves = fx.core.waves_in(&fx.scope).await.unwrap();
        assert!(!failed, "{said}");
        assert_eq!(said, format!("Proposed wave {} in acme/webshop. It waits for the person in Needs you; nothing runs until they start it.", waves[0].id), "a wave with no base is told as before");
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
            "Run a wave: an earlier builder did.",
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
        for brief in [
            "Never run a workflow or wave.",
            "Never run a workflow or wave: an earlier builder did.",
            "Never run a wave.",
            "Don't start the waves.",
            "You must not start the next wave.",
            "You can't run the wave yourself.",
        ] {
            assert!(!runs_a_wave(brief), "a wave the text says not to start: {brief}");
        }
        for brief in ["Fix the bug in the run-wave skill's checklist.", "Read the wave: H3 docs and report.", "Investigate agent-pr-pipeline. Do not run any workflows."] {
            assert!(!runs_a_wave(brief), "{brief}");
        }
    }

    #[test]
    fn the_skills_slash_command_or_the_plugins_name_after_a_verb_is_a_start() {
        for text in ["Run /agent-pr-pipeline:run-wave on H1.", "Run /run-wave", "Start /pr-pipeline", "Run /agent-pr-pipeline:run-wave."] {
            assert!(runs_a_wave(text), "{text}");
        }
    }

    #[test]
    fn an_instruction_to_run_a_wave_anywhere_in_a_sentence_is_refused() {
        for text in [
            "Your next step is to run the wave on H5.",
            "The next step is to start the wave.",
            "I'd like you to run the wave on H5.",
            "Time to run the wave on H5.",
            "After the fix run the wave on H5.",
            "Now that H3 merged you can run the wave.",
            "When done run the wave",
            "Re-run the wave on H5.",
            "Trigger H5's wave now.",
            "Proceed with the new base wave.",
        ] {
            assert!(runs_a_wave(text), "{text}");
        }
    }

    #[test]
    fn a_negation_holds_only_across_auxiliaries_and_adverbs_so_dont_forget_to_run_the_wave_is_an_instruction() {
        for text in ["Don't forget to run the wave.", "Don't hesitate to run the wave on H5.", "Don't wait to run the wave.", "Do not forget to start the wave."] {
            assert!(runs_a_wave(text), "{text}");
        }
        for text in [
            "must not start a base wave",
            "You must not ever start the wave.",
            "Please do not run the wave.",
            "Under no circumstances run the wave.",
            "In no case start the wave.",
            "Don't try to run the wave.",
            "Do not attempt to start the wave.",
            "You are not to run the wave.",
            "Ensure no agent can run the wave.",
        ] {
            assert!(!runs_a_wave(text), "{text}");
        }
    }

    #[test]
    fn a_wave_is_the_verbs_object_only_when_the_clause_ends_or_a_preposition_adverb_or_id_follows_it() {
        for text in ["Run the wave immediately.", "Start the wave tonight.", "Run the wave when H3 lands.", "Start wave two.", "Start a wave of H3 and H4.", "Run a wave across H3 and H4."] {
            assert!(runs_a_wave(text), "{text}");
        }
        for text in [
            "Run the wave check.",
            "Run the wave tests.",
            "Run the wave's tests.",
            "Start the waves view.",
            "Run the wave start check.",
            "Load the wave fixture.",
            "Use the wave's base branch.",
            "Use the wave base when you open the PR.",
            "Run the wave start tests.",
            "Run cargo test waves.",
            "Run the wave branch's CI.",
            "Run the linter over the wave code.",
            "Continue the wave refactor.",
            "Begin the wave docs update.",
            "Call the person when the wave ends.",
        ] {
            assert!(!runs_a_wave(text), "{text}");
        }
    }

    #[test]
    fn any_word_but_a_verb_or_preposition_may_stand_before_the_wave_however_the_verb_is_capitalised() {
        for text in [
            "Run the pipeline wave on H5.",
            "Run the release wave.",
            "- Run the wave.",
            "1) Run the wave.",
            "* Start the wave",
            "Next, Run the wave.",
            "Then Run the wave on H5.",
            "Please Run the wave.",
            "You should Run the wave.",
            "Step 2 Run the wave.",
            "Carry on with the wave.",
            "Kick off with the wave.",
            "Start off on the wave.",
            "Start H5 with the wave.",
        ] {
            assert!(runs_a_wave(text), "{text}");
        }
        for text in ["Make Start refuse a wave", "Run the tests for the wave.", "Use the card to read the wave."] {
            assert!(!runs_a_wave(text), "{text}");
        }
    }

    #[test]
    fn the_skills_slash_command_starts_a_wave_with_no_verb() {
        for text in ["/run-wave H5", "/agent-pr-pipeline:run-wave on H1", "Type /run-wave on H5."] {
            assert!(runs_a_wave(text), "{text}");
        }
        for text in ["Continue the review of run-wave.", "Start on the docs for agent-pr-pipeline.", "Continue to fix run-wave."] {
            assert!(!runs_a_wave(text), "{text}");
        }
        for text in ["Start the build using run-wave.", "Run H5 with the run-wave skill."] {
            assert!(runs_a_wave(text), "{text}");
        }
        assert!(!runs_a_wave("Read /Users/me/agent-pr-pipeline/skills/run-wave/SKILL.md and report."), "a path, not the command");
    }

    #[test]
    fn an_identifier_that_names_a_wave_is_one_word_and_starts_nothing() {
        for text in ["runs_a_wave misses the leading slash.", "RESUME_WAVE is sent twice.", "Call WAVES::run from mcp.rs.", "Call waves::run from mcp.rs."] {
            assert!(!runs_a_wave(text), "{text}");
        }
    }

    #[tokio::test]
    async fn a_brief_the_wave_check_refused_and_the_one_pip_reworded_it_to_are_steps_of_the_turn() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let st = turn_planning_into_a_clone(&fx);
        let notes = |st: &McpState| std::mem::take(&mut st.runs.lock().unwrap().get_mut("turn-1").unwrap().notes);
        let start = |brief: &str| json!({ "workstream": ws.id, "role": "builder", "brief": brief, "repo": "acme/webshop" });
        let (refused, failed) = call(&st, "start_agent", start("Build H3, then run the wave on H4.")).await;
        assert!(failed && refused == NOT_BY_START, "{refused}");
        assert_eq!(notes(&st), vec!["The wave check refused this brief: “Build H3, then run the wave on H4.”".to_string()]);
        let (started, failed) = call(&st, "start_agent", start("Build H3. Use the recorded fixtures only.")).await;
        assert!(!failed, "{started}");
        assert_eq!(notes(&st), vec!["Reworded the brief and started an agent: “Build H3. Use the recorded fixtures only.”".to_string()]);
        let (started, failed) = call(&st, "start_agent", start("Build H4.")).await;
        assert!(!failed, "{started}");
        assert!(notes(&st).is_empty(), "only the start right after a refusal is a rewording");
    }

    #[tokio::test]
    async fn a_message_that_tells_a_builder_to_run_a_wave_is_refused_and_shown_and_one_about_waves_reaches_it() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let st = turn_planning_into_a_clone(&fx);
        let (started, failed) = call(&st, "start_agent", json!({ "workstream": ws.id, "role": "builder", "brief": "Build H3.", "repo": "acme/webshop" })).await;
        assert!(!failed, "{started}");
        let builder = &fx.core.runs_in(&fx.scope, &RunQuery::default()).await.unwrap()[0];
        let (refused, failed) = call(&st, "message_agent", json!({ "id": builder.id, "text": "Now start a wave: H5, H6." })).await;
        assert!(failed && refused == NOT_BY_MESSAGE, "{refused}");
        let notes = std::mem::take(&mut st.runs.lock().unwrap().get_mut("turn-1").unwrap().notes);
        assert_eq!(notes, vec!["The wave check refused this message: “Now start a wave: H5, H6.”".to_string()]);
        let review = "Review of R2. Blocker: src-tauri/src/runs/waves.rs:33 sends RESUME_WAVE, and message_agent no longer runs the wave check.";
        let (said, failed) = call(&st, "message_agent", json!({ "id": builder.id, "text": review })).await;
        assert!(failed && said.contains("messages nothing"), "it reached the driver: {said}");
        assert!(st.runs.lock().unwrap()["turn-1"].notes.is_empty(), "nothing more was refused");
    }

    #[test]
    fn the_check_refuses_an_instruction_to_run_a_wave_and_not_a_brief_or_message_that_talks_about_one() {
        // Messages to F, G and J that the check refused on 2026-12-09, rebuilt word for word. One check reads briefs and
        // messages, so they pass as briefs too.
        for message in [
            "src-tauri/src/runs/waves.rs:33 sends RESUME_WAVE",
            "message_agent no longer runs the wave check",
            "src-tauri/src/runs/waves.rs:26 calls runs.plan(&wave.repo",
            "must not start a base wave",
            "Make Start refuse a wave",
            "Use the Resume card of grouped runs to start the waves view again, then report.",
            "Read skills/run-wave/SKILL.md and report what it does.",
        ] {
            assert!(!runs_a_wave(message), "{message}");
        }
        for message in [
            "Start a wave: H3, H4.",
            "Now run the wave on H5.",
            "Please resume the wave.",
            "Fix H3, then start the wave.",
            "Fix H3 and start the wave.",
            "You should run agent-pr-pipeline:run-wave on H1.",
            "Use the run-wave skill.",
            "Run skills/run-wave/SKILL.md on H1.",
            "Can you kick off the waves?",
            "Make sure to start the waves.",
            "Call the Workflow tool with resumeFromRunId wf_1.",
        ] {
            assert!(runs_a_wave(message), "{message}");
        }
        assert!(!runs_a_wave("Fix src-tauri/src/runs/waves.rs and report."), "a path is one word in a brief too");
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

    #[tokio::test]
    async fn pip_is_told_up_front_that_a_wave_with_a_base_cannot_start_yet_in_the_words_start_refuses_it_with() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        repo_files(&routes, true, true);
        crate::inbox::waves_testing::harness_files(&routes, true, true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let runs: PipRuns = Arc::default();
        runs.lock().unwrap().insert("turn-1".into(), PipRun::new(fx.scope.clone()));
        let st = McpState { core: fx.core.clone(), sink: Arc::new(|_| {}), workstreams: Arc::new(|_| {}), view: Arc::new(|_, _, _| {}), runs, driver: FakePlanner::new(fx.home.clone()) };

        let propose = tools().into_iter().find(|t| t["name"] == "propose_wave").unwrap();
        let description = propose["description"].as_str().unwrap();
        let up_front = format!("and merges nothing. A wave with a base can't be started yet: {BASE_NOT_YET} Nothing starts: the person starts or declines a wave with no base in Needs you.");
        assert!(description.contains(&up_front), "{description}");

        let (said, failed) = call(&st, "propose_wave", json!({ "workstream": ws.id, "repo": "acme/webshop", "plan": "docs/plan.md", "entries": ["H1. Cart"], "base": "harness", "why": "Planned." })).await;
        assert!(!failed, "{said}");
        let id = fx.core.waves_in(&fx.scope).await.unwrap()[0].id.clone();
        assert_eq!(said, format!("Proposed wave {id} in acme/webshop on harness. It can't be started yet: {BASE_NOT_YET} It stays in Needs you, where the person can decline it."));
        assert!(!said.contains("until they start it"), "{said}");
    }
}
