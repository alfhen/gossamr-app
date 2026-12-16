//! agent-pr-pipeline's own simulation (`test/sim-pipeline.mjs` of the pinned submodule) run as a workflow on this host:
//! every `agent()` call its wave makes is a session on `harness serve` with the mock provider, and `parallel()` is the
//! runner's. The simulation decides each answer, as it does under Claude Code; the answer goes in the prompt, and the
//! mock gives it back as the session's result (`result_from_prompt`). The answer the host gives back must equal it; the
//! simulation then goes on with its own copy, since the harness gives an object's keys back in their sorted order.
//! A debug build only: the host's wait after each turn is shortened by a switch a release build does not have.
#![cfg(debug_assertions)]

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const HARNESS: &str = env!("CARGO_BIN_EXE_harness");
/// The commit of agent-pr-pipeline the submodule pins, which this test patches.
const PINNED: &str = "d8a16c90ff822d82725e6bce0400e1892ddaaec0";
const MARK: &str = "<<the simulated answer>>";
/// An agent that runs as the person's definition of its role, and answers what its prompt says.
const MOCK: &str = "{\"capabilities\": {\"holds_roles\": true}}\n{\"prompt\": null}\n{\"result_from_prompt\": \"<<the simulated answer>>\"}\n{\"end\": \"done\"}\n";

/// Each patch is a part of the simulation's source and what takes its place; each part must be there exactly once.
fn patches(pipeline: &Path) -> Vec<(String, String)> {
    let url = |rel: &str| format!("file://{}", pipeline.join(rel).display());
    // The simulation gets each answer at once, as from its own fakes, whose order some cases count on (a review's head
    // is that of its check, which runs beside it); the host's session for it is checked once the run ends.
    let host_agent = format!(
        "const viaHost = async (prompt, o, answer) => {{\n  \
           const opts = {{ label: o.label, agentType: o.agentType, model: o.model, effort: o.effort }}\n  \
           const sent = answer === undefined ? null : JSON.parse(JSON.stringify(answer))\n  \
           const asked = globalThis.simHost.agent(`${{prompt}}\\n\\n{MARK}${{JSON.stringify({{ answer: sent }})}}`, opts)\n  \
           // Kept aside rather than thrown, which the wave could catch as an agent that died.\n  \
           globalThis.simHost.pending.push(asked.then(got => {{ if (!isDeepStrictEqual(got == null ? null : got.answer, sent)) globalThis.simHost.differ.push(o.label) }}, () => globalThis.simHost.differ.push(o.label)))\n  \
           return answer\n\
         }}\n\
         const agent = async (prompt, o) => {{\n"
    );
    vec![
        ("import.meta.url".into(), format!("'{}'", url("test/sim-pipeline.mjs"))),
        ("from './cksum.mjs'".into(), format!("from '{}'", url("test/cksum.mjs"))),
        ("import assert from 'node:assert/strict'".into(), "import assert from 'node:assert/strict'\nimport { isDeepStrictEqual } from 'node:util'".into()),
        ("const agent = async (prompt, o) => {\n".into(), host_agent),
        ("  const out = ioWrap(o.label, await agentRaw(prompt, o))".into(), "  const out = ioWrap(o.label, await viaHost(prompt, o, await agentRaw(prompt, o)))".into()),
        ("const parallel = async thunks => Promise.all(thunks.map(t => t().catch(() => null)))".into(), "const parallel = thunks => globalThis.simHost.parallel(thunks)".into()),
    ]
}

fn patched(pipeline: &Path) -> String {
    let mut source = std::fs::read_to_string(pipeline.join("test/sim-pipeline.mjs")).unwrap();
    for (part, with) in patches(pipeline) {
        let found = source.matches(&part).count();
        // import.meta.url is in many places; the rest are one each.
        assert!(found == 1 || (part == "import.meta.url" && found > 1), "the pinned simulation has {found} of {part:?}");
        source = source.replace(&part, &with);
    }
    source
}

fn pipeline() -> PathBuf {
    let pipeline = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agent-pr-pipeline");
    let head = Command::new("git").args(["-C".as_ref(), pipeline.as_os_str(), "rev-parse".as_ref(), "HEAD".as_ref()]).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        PINNED,
        "agent-pr-pipeline is not checked out at the pinned commit: `git submodule update --init crates/harness/tests/agent-pr-pipeline`"
    );
    pipeline
}

/// Runs `workflow` with `args` on a harness serving the mock, from `cwd`, with `extra` flags of `workflow run`.
fn on_host(workflow: &str, args: &str, cwd: &Path, extra: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, mock, script) = (tmp.path().join("d"), tmp.path().join("mock.jsonl"), tmp.path().join("workflow.js"));
    std::fs::write(&mock, MOCK).unwrap();
    std::fs::write(&script, workflow).unwrap();
    let token = harness::auth::Token::random().hex();
    let mut serving = Command::new(HARNESS)
        .args(["serve".as_ref(), "--data".as_ref(), dir.as_os_str(), "--mock-script".as_ref(), mock.as_os_str()])
        // Never the machine's own `~/Gossamr`.
        .env("HARNESS_WORK_HOME", tmp.path())
        .env_remove("HARNESS_DATA")
        .env_remove(harness::cli::TOKEN_VARIABLE)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(serving.stdin.take().unwrap(), "{token}").unwrap();
    let mut said = String::new();
    std::io::BufReader::new(serving.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.starts_with("harness: serving "), "{said}");

    let mut host = Command::new(HARNESS);
    host.args(["workflow", "run", script.to_str().unwrap(), "--args", args, "--provider", "mock", "--data", dir.to_str().unwrap(), "--token-stdin"])
        .args(extra)
        .current_dir(cwd)
        .env_remove("HARNESS_DATA")
        .env(harness::workflow::SETTLE_VARIABLE, "1")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut host = host.spawn().unwrap();
    writeln!(host.stdin.take().unwrap(), "{token}").unwrap();
    let out = host.wait_with_output().unwrap();
    let _ = serving.kill();
    let _ = serving.wait();
    out
}

/// Runs the simulation's cases whose names hold `filter` on this host, and answers the names of the cases that passed.
fn simulate(filter: &str) -> Vec<String> {
    let pipeline = pipeline();
    let tmp = tempfile::tempdir().unwrap();
    let sim = tmp.path().join("sim.mjs");
    std::fs::write(&sim, patched(&pipeline)).unwrap();
    let workflow = "globalThis.simHost = { agent, parallel, differ: [], pending: [] }\nawait import(args.sim)\nawait Promise.all(globalThis.simHost.pending)\n\
         if (globalThis.simHost.differ.length) throw new Error(`the host answered otherwise than the simulation said: ${globalThis.simHost.differ}`)\n\
         return 'simulated'\n";
    let args = serde_json::json!({ "sim": format!("file://{}", sim.display()) }).to_string();
    // Some cases run the plugin's scripts by their path from its root, as `node test/sim-pipeline.mjs` does.
    let out = on_host(workflow, &args, &pipeline, &[], &[("SIM_CASE_FILTER", filter)]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let status = Command::new("git").args(["-C".as_ref(), pipeline.as_os_str(), "status".as_ref(), "--porcelain".as_ref()]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "", "the simulation left the pinned checkout as it was");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "\"simulated\"");
    stderr.lines().filter_map(|line| line.strip_prefix("ok  ")).map(str::to_owned).collect()
}

/// The names of the simulation's cases that hold `filter`.
fn cases(filter: &str) -> Vec<String> {
    let source = std::fs::read_to_string(pipeline().join("test/sim-pipeline.mjs")).unwrap();
    // As agent-pr-pipeline's own sim-filter test reads them.
    let named = regex::Regex::new(r"(?m)^await check\('((?:[^'\\]|\\.)*)'").unwrap();
    let unescaped = regex::Regex::new(r"\\(.)").unwrap();
    named.captures_iter(&source).map(|found| unescaped.replace_all(&found[1], "$1").into_owned()).filter(|name| name.contains(filter)).collect()
}

#[test]
fn the_pipelines_main_wave_and_its_script_hook_cases_pass_with_every_agent_call_a_session_on_this_host() {
    let filter = "agentPrPipelineScript";
    let passed = simulate(filter);
    let wanted = cases(filter);
    assert!(wanted.len() >= 3, "{wanted:?}");
    assert_eq!(passed, wanted);
}

/// Every case of the simulation, about 28,000 agent calls: `cargo test -p harness --test pipeline_sim -- --ignored`.
#[test]
#[ignore]
fn every_case_of_the_pipelines_simulation_passes_with_every_agent_call_a_session_on_this_host() {
    let passed = simulate("");
    // Some cases name themselves as they run, in loops, so the source's names are a floor.
    let missing: Vec<String> = cases("").into_iter().filter(|name| !passed.contains(name)).collect();
    assert_eq!(missing, Vec::<String>::new());
}

#[test]
fn the_io_commands_run_wave_builds_with_its_folder_shell_quoted_run_the_pinned_io_sh_through_the_hook_one_script_or_a_batch() {
    let pipeline = pipeline();
    let wave = std::fs::read_to_string(pipeline.join("workflows/run-wave.js")).unwrap();
    // ioCall's own quoting and command line, taken from the pinned script rather than written again here.
    let line = |pattern: &str| {
        let found: Vec<&str> = regex::Regex::new(pattern).unwrap().find_iter(&wave).map(|found| found.as_str()).collect();
        assert_eq!(found.len(), 1, "{pattern}");
        found[0].to_owned()
    };
    let shq = line(r"(?m)^const shq = .*$");
    let command = format!("const command = {}", line(r"`PIPELINE_IO_TMP=[^`]*/scripts/io\.sh \$\{script\} \$\{args\}`"));
    let batch = line(r"(?m)^ *const command = `PIPELINE_IO_TMP=.*--batch.*`$");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("plugin");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::copy(pipeline.join("scripts/io.sh"), root.join("scripts/io.sh")).unwrap();
    std::fs::write(root.join("scripts/say-args.sh"), "for word in \"$@\"; do printf '<%s>' \"$word\"; done\necho\n").unwrap();
    let io_tmp = tmp.path().canonicalize().unwrap().join("io tmp'x");
    std::fs::create_dir(&io_tmp).unwrap();
    let workflow = format!(
        "{shq}\nconst ioCommand = (TMP, PLUGIN_ROOT, script, args) => {{\n{command}\nreturn command\n}}\n\
         const command = ioCommand(args.tmp, args.root, 'say-args.sh', `${{shq('o/r')}} ${{shq(\"it's 41\")}}`)\n\
         const printed = await agentPrPipelineScript({{ command, label: 'io:Q1#put', phase: 'Open', write: {{ path: `${{args.tmp}}/brief.md`, text: 'the brief' }} }})\n\
         const ioBatch = (TMP, PLUGIN_ROOT, steps) => {{\n{batch}\nreturn command\n}}\n\
         const batched = await agentPrPipelineScript({{ command: ioBatch(args.tmp, args.root, [{{ script: 'say-args.sh', args: shq('o/r') }}, {{ script: 'say-args.sh', args: `${{shq(\"it's\")}} 7` }}]), label: 'io:Q1#end', phase: 'Bots' }})\n\
         return {{ command, printed, batched }}\n"
    );
    let args = serde_json::json!({ "tmp": io_tmp, "root": root }).to_string();
    let scripts = root.join("scripts");
    let out = on_host(&workflow, &args, tmp.path(), &["--scripts", scripts.to_str().unwrap()], &[]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let answered: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(answered["command"].as_str().unwrap().starts_with("PIPELINE_IO_TMP='"), "{answered}");
    assert_eq!(answered["printed"], "pipeline-io: begin\n<o/r><it's 41>\npipeline-io: exit 0\n");
    assert_eq!(std::fs::read_to_string(io_tmp.join("brief.md")).unwrap(), "the brief");
    assert_eq!(answered["batched"], "pipeline-io: begin 1/2\n<o/r>\npipeline-io: exit 1/2 0\npipeline-io: begin 2/2\n<it's><7>\npipeline-io: exit 2/2 0\n", "{answered}");
}

/// A new field in a role there fails here first, rather than in a wave.
#[test]
fn pipeline_sim_each_role_of_agent_pr_pipeline_can_run_as_its_definition_and_most_list_their_tools() {
    use harness::claude::role::{Places, definition};
    let (pipeline, tmp) = (pipeline(), tempfile::tempdir().unwrap());
    let listed = tmp.path().join("plugins.json");
    std::fs::write(&listed, serde_json::json!([{"id": "agent-pr-pipeline@market", "enabled": true, "installPath": pipeline}]).to_string()).unwrap();
    let claude = harness::testing::fake_cli(&tmp.path().join("claude"), &format!("exec cat '{}'", listed.display()));
    let env = [("PATH".into(), "/usr/bin:/bin".into())];
    let given: Vec<bool> = std::fs::read_dir(pipeline.join("agents"))
        .unwrap()
        .map(|file| {
            let role = format!("agent-pr-pipeline:{}", file.unwrap().path().file_stem().unwrap().to_str().unwrap());
            definition(&role, &["mcp__e1__result".into()], &Places { claude: &claude, env: &env, cwd: tmp.path() }).unwrap_or_else(|why| panic!("{why}")).is_some()
        })
        .collect();
    assert_eq!((given.len(), given.iter().filter(|given| **given).count()), (21, 20), "every role but qa lists its tools");
}
