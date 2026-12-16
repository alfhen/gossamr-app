//! `harness workflow` against `harness serve` on the mock provider, each in its own temp folders. The scripts that kill
//! the workflow host do it with SIGKILL, so nothing of the host's runs after: what a crash leaves.

use std::io::{BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const HARNESS: &str = env!("CARGO_BIN_EXE_harness");

/// An agent that gives `{"ok": true}` as its result on every prompt.
const ANSWERS: &str = "{\"prompt\": null}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";

struct Serving {
    tmp: tempfile::TempDir,
    dir: PathBuf,
    token: String,
    child: std::process::Child,
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A home folder and a shell of its own for a harness under test, so it never reaches `~/Gossamr` nor GitHub: the git
/// settings there have what it would fetch from GitHub come from a folder beside it.
fn own_places(tmp: &tempfile::TempDir) -> [(&'static str, PathBuf); 3] {
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let remote = tmp.path().canonicalize().unwrap().join("remote/github.com");
    let text = format!("[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n[user]\n\tname = Test\n\temail = test@example.invalid\n[commit]\n\tgpgsign = false\n", remote.display());
    std::fs::write(home.join(".gitconfig"), text).unwrap();
    [("HARNESS_WORK_HOME", home.clone()), ("HOME", home), ("SHELL", "/bin/bash".into())]
}

fn serve(script: &str, extra: &[&str]) -> Serving {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, path) = (tmp.path().join("d"), tmp.path().join("script.jsonl"));
    std::fs::write(&path, script).unwrap();
    std::fs::create_dir(tmp.path().join("work")).unwrap();
    std::fs::create_dir(tmp.path().join("scripts")).unwrap();
    let token = harness::auth::Token::random().hex();
    let mut child = Command::new(HARNESS)
        .args(["serve".as_ref(), "--data".as_ref(), dir.as_os_str(), "--mock-script".as_ref(), path.as_os_str()])
        .args(extra)
        .envs(own_places(&tmp))
        .env_remove("HARNESS_DATA")
        .env_remove(harness::cli::TOKEN_VARIABLE)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{token}").unwrap();
    let mut said = String::new();
    std::io::BufReader::new(child.stderr.take().unwrap()).read_line(&mut said).unwrap();
    assert!(said.starts_with("harness: serving "), "serve says where it serves");
    Serving { tmp, dir, token, child }
}

impl Serving {
    /// Stops this harness as the person would and starts it again on the same data folder and script.
    fn restart(&mut self) {
        self.restart_after(|_| {});
    }

    /// As `restart`, with `between` done to the data folder while no harness serves it.
    fn restart_after(&mut self, between: impl FnOnce(&Serving)) {
        let stopped = self.output(&["shutdown"]);
        assert!(stopped.status.success(), "{stopped:?}");
        self.child.wait().unwrap();
        between(self);
        let script = self.tmp.path().join("script.jsonl");
        let mut child = Command::new(HARNESS)
            .args(["serve".as_ref(), "--data".as_ref(), self.dir.as_os_str(), "--mock-script".as_ref(), script.as_os_str()])
            .envs(own_places(&self.tmp))
            .env_remove("HARNESS_DATA")
            .env_remove(harness::cli::TOKEN_VARIABLE)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = String::new();
        std::io::BufReader::new(child.stderr.take().unwrap()).read_line(&mut said).unwrap();
        assert!(said.starts_with("harness: serving "), "{said}");
        self.child = child;
    }
}

impl Serving {
    /// The folder a workflow runs in.
    fn work(&self) -> PathBuf {
        self.tmp.path().join("work")
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.tmp.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    /// A pinned script, in the run's --scripts folder.
    fn script(&self, name: &str, body: &str) {
        let path = self.tmp.path().join("scripts").join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(HARNESS);
        command.args(args).arg("--data").arg(&self.dir).arg("--token-stdin").current_dir(self.work()).env_remove("HARNESS_DATA");
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    fn spawn(&self, args: &[&str]) -> std::process::Child {
        let mut child = self.command(args).spawn().unwrap();
        writeln!(child.stdin.take().unwrap(), "{}", self.token).unwrap();
        child
    }

    fn output(&self, args: &[&str]) -> Output {
        finished(self.spawn(args))
    }

    /// `workflow run` of a script with the run's --scripts folder.
    fn run(&self, workflow: &str, extra: &[&str]) -> Output {
        let script = self.write("workflow.js", workflow);
        let scripts = self.tmp.path().join("scripts");
        let mut args = vec!["workflow", "run", script.to_str().unwrap(), "--provider", "mock", "--scripts", scripts.to_str().unwrap()];
        args.extend(extra);
        self.output(&args)
    }

    fn journal(&self, run: &str) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.join("workflows").join(run).join("journal.jsonl")).unwrap();
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// What the harness says of workflow run `run`, or why it refused.
    fn workflow(&self, run: &str) -> Result<Value, String> {
        self.workflow_with(run, false)
    }

    /// The same, with each agent call's answer when `answers`.
    fn workflow_with(&self, run: &str, answers: bool) -> Result<Value, String> {
        let token = harness::auth::Token::parse(&self.token).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut client = harness::client::Client::connect(&self.dir, &token).await.unwrap();
            client.call(harness::api::Op::Workflow { run: run.into(), answers }).await.map_err(|e| e.to_string())
        })
    }

    fn sessions(&self) -> Vec<Value> {
        let out = self.output(&["sessions"]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    /// Puts the repository `acme/webshop`, with one commit, where the harness finds GitHub.
    fn github(&self) {
        let bare = self.tmp.path().join("remote/github.com/acme/webshop.git");
        std::fs::create_dir_all(&bare).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(dir).envs(own_places(&self.tmp)).output().unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&bare, &["init", "--quiet", "--bare", "--initial-branch=main"]);
        git(self.tmp.path(), &["clone", "--quiet", bare.to_str().unwrap(), "seed"]);
        let seed = self.tmp.path().join("seed");
        git(&seed, &["commit", "--quiet", "--allow-empty", "-m", "first"]);
        git(&seed, &["push", "--quiet", "origin", "HEAD:main"]);
    }

    /// Where the worktrees of `acme/webshop` are.
    fn worktrees(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join("home/Gossamr/agents/acme/webshop+worktrees")
    }

    fn role_clones(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap().join("home/Gossamr/role-clones")
    }

    /// The folder each session works in.
    fn folders(&self) -> Vec<PathBuf> {
        self.sessions().iter().map(|row| PathBuf::from(row["cwd"].as_str().unwrap())).collect()
    }

    /// Makes the run's folder a git repository, as a role's clone needs.
    fn roles_repository(&self) {
        let work = self.work();
        let git = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&work).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "--quiet"]);
        git(&["remote", "add", "origin", "https://example.invalid/o/r.git"]);
    }

    /// Makes the run's folder a git repository and writes a role file. Answers the --roles folder.
    fn roles(&self) -> String {
        self.roles_repository();
        std::fs::create_dir(self.tmp.path().join("roles")).unwrap();
        self.write("roles/reviewer.md", "---\nname: reviewer\ntools: Read\n---\n\nYou review. You change nothing.\n");
        self.tmp.path().join("roles").to_str().unwrap().to_owned()
    }

    /// Waits until a session has had its prompt, and answers its id.
    fn prompted(&self) -> String {
        let started = Instant::now();
        loop {
            assert!(started.elapsed() < Duration::from_secs(60), "no session got its prompt");
            for row in self.sessions() {
                let id = row["id"].as_str().unwrap().to_owned();
                if String::from_utf8_lossy(&self.output(&["events", &id]).stdout).contains("\"type\":\"prompted\"") {
                    return id;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Sends one op to the harness as a client does.
    fn op(&self, op: harness::api::Op) -> Value {
        self.try_op(op).unwrap()
    }

    fn try_op(&self, op: harness::api::Op) -> harness::error::Result<Value> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let token = harness::auth::Token::parse(&self.token).unwrap();
            let mut client = harness::client::Client::connect(&self.dir, &token).await.unwrap();
            client.call(op).await
        })
    }

    fn events(&self, session: &str) -> Vec<Value> {
        let out = self.output(&["events", session]);
        String::from_utf8_lossy(&out.stdout).lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    fn effects(&self) -> usize {
        std::fs::read_to_string(self.work().join("effects")).map_or(0, |text| text.lines().count())
    }
}

/// Waits for a command, and kills it if it runs past two minutes, so a host that hangs fails the test rather than stall
/// the run.
fn finished(child: std::process::Child) -> Output {
    let pid = child.id();
    let (done, deadline) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        let late = deadline.recv_timeout(Duration::from_secs(120)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout);
        if late {
            // SAFETY: a signal to the child this test started, which is not yet reaped: wait_with_output holds it.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        late
    });
    let output = child.wait_with_output().unwrap();
    let _ = done.send(());
    assert!(!watchdog.join().unwrap(), "a harness command ran past two minutes and was killed");
    output
}

/// Waits until the harness has removed `folder`, as it does once the session there has ended.
fn gone(folder: &std::path::Path) {
    let started = Instant::now();
    while folder.exists() {
        assert!(started.elapsed() < Duration::from_secs(60), "{folder:?} is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run_name(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let line = stderr.lines().find_map(|line| line.strip_prefix("harness: workflow ")).unwrap_or_else(|| panic!("no run named: {stderr}"));
    line.split_whitespace().next().unwrap().to_owned()
}

fn printed(out: &Output) -> Value {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap()
}

/// The host is gone by a signal, not by an exit of its own.
fn killed(out: &Output) {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(out.status.signal(), Some(libc::SIGKILL), "{}", String::from_utf8_lossy(&out.stderr));
}

const KILL_ONCE: &str = "if [ ! -e stopped ]; then touch stopped; kill -9 $PPID; exit 0; fi";

#[test]
fn a_killed_workflow_resumes_and_repeats_no_finished_call() {
    let serving = serve(ANSWERS, &[]);
    serving.script("count.sh", "echo counted >> effects");
    serving.script("stop-once.sh", KILL_ONCE);
    let workflow = "
        const first = await agent('first', { label: 'first' })
        const counted = await script('count.sh', [], { label: 'count', safeToRepeat: true })
        await script('stop-once.sh', [], { label: 'stop', safeToRepeat: true })
        const second = await agent('second', { label: 'second' })
        log('both done')
        return { first, counted: counted.exitCode, second }";
    let out = serving.run(workflow, &[]);
    killed(&out);
    let run = run_name(&out);
    assert_eq!((serving.effects(), serving.sessions().len()), (1, 1), "the first agent and the count finished before the kill");

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "first": { "ok": true }, "counted": 0, "second": { "ok": true } }));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("2 calls replayed from its journal") && stderr.contains("harness: log: both done"), "{stderr}");
    assert_eq!(serving.effects(), 1, "the finished script step ran once");
    assert_eq!(serving.sessions().len(), 2, "the finished agent call opened no second session");

    let again = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&again), printed(&out), "a finished run prints what it returned and runs nothing");
    assert_eq!((serving.effects(), serving.sessions().len()), (1, 2));
}

#[test]
fn a_host_stopped_between_a_scripts_effect_and_its_journal_entry_does_not_repeat_the_effect() {
    let serving = serve(ANSWERS, &[]);
    serving.script("comment.sh", &format!("echo posted >> effects\n{KILL_ONCE}"));
    let out = serving.run("return (await script('comment.sh', ['42'], { label: 'post the comment' })).exitCode", &[]);
    killed(&out);
    let run = run_name(&out);
    assert_eq!(serving.effects(), 1);

    // Asked about even with its file gone.
    std::fs::remove_file(serving.tmp.path().join("scripts/comment.sh")).unwrap();
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("the step post the comment (script comment.sh) started in an earlier start of this run and did not finish, so it may already have written to GitHub"), "{stderr}");
    assert_eq!(serving.effects(), 1, "not run again by itself");

    let key = stderr.split("--repeat ").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap().to_owned();
    serving.script("comment.sh", &format!("echo edited >> effects\n{KILL_ONCE}"));
    let out = serving.output(&["workflow", "resume", &run, "--repeat", &key]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("the file of the step post the comment (script comment.sh) changed since it started"));
    assert_eq!(serving.effects(), 1, "a changed file is not the step that started");
    let stopped = &serving.workflow(&run).unwrap()["stopped"];
    assert_eq!((&stopped["failed"], &stopped["forget"]), (&json!(false), &json!([key])), "the journal says which call to go on without: {stopped}");

    serving.script("comment.sh", &format!("echo posted >> effects\n{KILL_ONCE}"));
    serving.write("workflow.js", "return (await script('comment.sh', ['43'], { label: 'post the comment' })).exitCode");
    let out = serving.output(&["workflow", "resume", &run, "--repeat", &key]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("it no longer asks post the comment"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.effects(), 1, "--repeat runs again the step that started, not one asked in its place");
    serving.write("workflow.js", "return (await script('comment.sh', ['42'], { label: 'post the comment' })).exitCode");
    let out = serving.output(&["workflow", "resume", &run, "--repeat", &key]);
    assert_eq!(printed(&out), json!(0));
    assert_eq!(serving.effects(), 2, "run again on the person's word");
}

#[test]
fn a_step_runs_again_by_itself_only_while_its_start_and_the_workflow_both_mark_it_safe_and_an_older_journal_keeps_the_workflows_word() {
    let serving = serve(ANSWERS, &[]);
    let once = |marker: &str| format!("echo posted >> effects\nif [ ! -e {marker} ]; then touch {marker}; kill -9 $PPID; exit 0; fi");
    let asks = |safe: bool| format!("return (await script('post.sh', [], {{ label: 'post', safeToRepeat: {safe} }})).exitCode");
    let journal_of = |run: &str| serving.dir.join("workflows").join(run).join("journal.jsonl");
    let start_of = |run: &str| serving.journal(run).into_iter().find_map(|record| record.get("start").cloned()).unwrap();

    // Marked safe when it started, and no longer.
    serving.script("post.sh", &once("m1"));
    let out = serving.run(&asks(true), &[]);
    killed(&out);
    let run = run_name(&out);
    let start = start_of(&run);
    assert_eq!(start["safe"], json!(true), "{start}");
    serving.write("workflow.js", &asks(false));
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("may already have written to GitHub"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.effects(), 1, "the workflow no longer says it is safe");
    let key = start["key"].as_str().unwrap().to_owned();
    assert_eq!(serving.workflow(&run).unwrap()["stopped"]["repeat"], json!([key]), "the journal says which step waits for the person's word");
    serving.write("workflow.js", &asks(true));
    assert_eq!(printed(&serving.output(&["workflow", "resume", &run])), json!(0));
    assert_eq!(serving.effects(), 2, "safe again, by both, so run again by itself");

    // Not marked safe when it started, and marked so now.
    serving.script("post.sh", &once("m2"));
    let out = serving.run(&asks(false), &[]);
    killed(&out);
    let run = run_name(&out);
    assert_eq!(start_of(&run)["safe"], json!(false));
    serving.write("workflow.js", &asks(true));
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(serving.effects(), 3, "the step that ran was not said to be safe");

    // An older harness's journal has no `safe`: the workflow's word holds, as it did then.
    serving.script("post.sh", &once("m3"));
    let out = serving.run(&asks(true), &[]);
    killed(&out);
    let run = run_name(&out);
    let text = std::fs::read_to_string(journal_of(&run)).unwrap();
    assert_eq!(text.matches(",\"safe\":true").count(), 1, "{text}");
    std::fs::write(journal_of(&run), text.replace(",\"safe\":true", "")).unwrap();
    assert_eq!(serving.workflow(&run).unwrap()["calls"][0]["safe_to_repeat"], Value::Null);
    assert_eq!(printed(&serving.output(&["workflow", "resume", &run])), json!(0));
    assert_eq!(serving.effects(), 5, "run again by itself");
}

#[test]
fn an_agent_call_that_had_started_is_followed_in_its_own_session_after_the_host_is_killed() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 1500}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(slow, &[]);
    let roles = serving.roles();
    let script = serving.write("workflow.js", "return await agent('slow', { label: 'slow', agentType: 'reviewer' })");
    let mut child = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock", "--roles", &roles]);
    let runs = serving.dir.join("workflows");
    let started = Instant::now();
    let run = loop {
        assert!(started.elapsed() < Duration::from_secs(60), "the host wrote no session");
        let journals = std::fs::read_dir(&runs).into_iter().flatten().flatten().map(|run| run.path().join("journal.jsonl"));
        if let Some(run) = journals.into_iter().find(|journal| std::fs::read_to_string(journal).is_ok_and(|text| text.contains("{\"session\":"))) {
            assert!(!std::fs::read_to_string(&run).unwrap().contains("{\"end\":"), "killed before the call ended");
            break run.parent().unwrap().file_name().unwrap().to_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    child.kill().unwrap();
    child.wait().unwrap();

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    assert!(String::from_utf8_lossy(&out.stderr).contains("limits not enforced"), "said again when the session is followed");
    assert_eq!(serving.sessions().len(), 1, "no second session");
    let sessions: Vec<Value> = serving.journal(&run).into_iter().filter_map(|record| record.get("session").cloned()).collect();
    assert_eq!(sessions.len(), 1, "followed, not opened again");
    gone(&serving.folders().remove(0));
}

#[test]
fn a_role_on_a_provider_that_cannot_hold_it_to_its_limits_works_in_a_clone_in_the_work_home_marked_so() {
    let serving = serve(ANSWERS, &[]);
    let roles = serving.roles();
    let out = serving.run("return await agent('review the branch', { agentType: 'agent-pr-pipeline:reviewer', label: 'review' })", &["--roles", &roles]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    assert!(String::from_utf8_lossy(&out.stderr).contains("limits not enforced"));

    let session = serving.journal(&run_name(&out)).into_iter().find_map(|record| record.get("session").cloned()).unwrap();
    assert_eq!(session["limits_not_enforced"], true);
    let clone = serving.folders().remove(0);
    assert!(clone.starts_with(serving.role_clones()), "{clone:?}");
    gone(&clone);

    let id = session["id"].as_str().unwrap();
    let events = serving.output(&["events", id]);
    let prompted: Value = String::from_utf8_lossy(&events.stdout).lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).find(|event| event["type"] == "prompted").unwrap();
    assert_eq!(prompted["text"], "You review. You change nothing.\n\n---\n\nreview the branch", "the role's text without its front matter, then the task");
}

#[test]
fn a_fan_out_waits_for_the_harnesss_limit_on_turns() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 1500}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(slow, &["--turn-limit", "1"]);
    let out = serving.run("return await parallel(['a', 'b', 'c'].map(name => () => agent(name, { label: name })))", &[]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }, { "ok": true }]));
    let waited = serving.sessions().iter().filter(|row| {
        let events = serving.output(&["events", row["id"].as_str().unwrap()]);
        String::from_utf8_lossy(&events.stdout).contains("\"type\":\"waiting\"")
    }).count();
    assert!(waited >= 1, "one turn at a time, so the others waited");
}

#[test]
fn a_workflow_is_refused_what_would_break_its_replay_and_a_script_outside_its_folder() {
    let serving = serve(ANSWERS, &[]);
    serving.write("outside.sh", "#!/bin/sh\necho outside >> effects\n");
    std::fs::set_permissions(serving.tmp.path().join("outside.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    serving.write("scripts/plain.sh", "#!/bin/sh\necho plain >> effects\n");
    let workflow = "
        const said = []
        for (const step of [() => Date.now(), () => Math.random(), () => new Date(), () => script('../outside.sh'), () => script('plain.sh')]) {
          try { await step(); said.push('ran') } catch (e) { said.push(e.message) }
        }
        said.push(new Date(0).toISOString())
        return said";
    let out = serving.run(workflow, &[]);
    let forbidden = "is forbidden in a workflow";
    assert_eq!(printed(&out), json!([
        format!("Date.now {forbidden}"), format!("Math.random {forbidden}"), format!("argless new Date {forbidden}"),
        "refused: script() runs only a program inside the run's --scripts folder",
        "refused: script() runs only a program inside the run's --scripts folder", "1970-01-01T00:00:00.000Z",
    ]));
    assert_eq!(serving.effects(), 0);
    assert!(!serving.journal(&run_name(&out)).iter().any(|record| record.get("start").is_some()), "a refused step is never written down as started");
}

#[test]
fn a_scripts_output_is_masked_before_the_workflow_or_the_journal_gets_it() {
    let serving = serve(ANSWERS, &[]);
    let token = format!("ghp_{}", "a1B2".repeat(9));
    serving.script("print.sh", &format!("echo \"token {token}\""));
    let out = serving.run("return (await script('print.sh')).output", &[]);
    assert_eq!(printed(&out), json!("token <redacted>\n"));
    let journal = std::fs::read_to_string(serving.dir.join("workflows").join(run_name(&out)).join("journal.jsonl")).unwrap();
    assert!(!journal.contains(&token) && journal.contains("token <redacted>"));
}

#[test]
fn a_step_whose_agent_leaves_a_background_command_running_settles_with_its_result() {
    let serves = "{\"prompt\": null}\n{\"background_command\": true}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n{\"sleep\": 600000}\n";
    let serving = serve(serves, &[]);
    let began = Instant::now();
    let out = serving.run("return await agent('start the dev server', { label: 'serve' })", &[]);
    assert_eq!(printed(&out), json!({"ok": true}), "a dev server that never ends holds no step");
    assert!(began.elapsed() < Duration::from_secs(60), "{:?}", began.elapsed());
}

#[test]
fn a_step_waits_for_its_background_workflow_though_a_command_beside_it_ends_first() {
    let script = [
        r#"{"prompt": null}"#,
        r#"{"background": true}"#,
        r#"{"background_command": true}"#,
        r#"{"call": {"name": "result", "input": {"ok": false}}}"#,
        r#"{"end": "done"}"#,
        r#"{"background_command": false}"#,
        r#"{"sleep": 3000}"#,
        r#"{"background": false}"#,
        r#""turn""#,
        r#"{"call": {"name": "result", "input": {"ok": true}}}"#,
        r#"{"end": "done"}"#,
        r#"{"sleep": 600000}"#,
    ]
    .join("\n");
    let serving = serve(&script, &[]);
    let out = serving.run("return await agent('build and test', { label: 'build' })", &[]);
    assert_eq!(printed(&out), json!({"ok": true}), "the step's result is the turn after its workflow, not the one the command's end left");
}

#[test]
fn a_workflow_that_throws_fails_and_once_changed_resumes_from_what_finished() {
    let serving = serve(ANSWERS, &[]);
    serving.script("count.sh", "echo counted >> effects");
    let out = serving.run("await script('count.sh')\nthrow new Error('not yet')", &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Error: not yet"));
    serving.write("workflow.js", "const counted = await script('count.sh')\nreturn counted.exitCode");
    let out = serving.output(&["workflow", "resume", &run_name(&out)]);
    assert_eq!(printed(&out), json!(0));
    assert_eq!(serving.effects(), 1, "the step that finished before the failure is replayed");
}

#[test]
fn a_turn_the_harness_cut_is_no_answer_and_the_resume_carries_on_in_the_same_session() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 3000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let mut serving = serve(slow, &[]);
    let script = serving.write("workflow.js", "return await agent('slow', { label: 'slow' })");
    let host = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
    serving.prompted();
    serving.restart();
    let out = finished(host);
    assert_eq!(out.status.code(), Some(1), "the call failed, so the workflow did: {}", String::from_utf8_lossy(&out.stderr));
    let run = run_name(&out);
    assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some()), "a cut turn is not written down as the call's end");

    // The mock keeps its plays in memory, so a harness started again cannot resume one: the resume's "carry on"
    // reaches that session and the mock refuses it, which shows the call went on in its own session.
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("the mock has no session"), "{stderr}");
    assert_eq!(serving.sessions().len(), 1, "no second session");
    assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some()));
}

#[test]
fn two_branches_that_ask_the_same_each_get_their_own_answer_back_on_resume() {
    let serving = serve(ANSWERS, &[]);
    // The first branch waits for the second's `next.sh`, so the second asks it first.
    serving.script("wait.sh", "[ \"$1\" = a ] && while [ ! -e counter ]; do sleep 0.05; done; true");
    serving.script("next.sh", "n=$(($(cat counter 2>/dev/null || echo 0) + 1)); echo $n > counter.new; mv counter.new counter; echo $n");
    serving.script("stop-once.sh", KILL_ONCE);
    let workflow = "
        const [a, b] = await parallel([
          async () => { await script('wait.sh', ['a']); return (await script('next.sh')).output.trim() },
          async () => { await script('wait.sh', ['b']); return (await script('next.sh')).output.trim() },
        ])
        await script('stop-once.sh', [], { safeToRepeat: true })
        return [a, b]";
    let out = serving.run(workflow, &[]);
    killed(&out);
    let out = serving.output(&["workflow", "resume", &run_name(&out)]);
    assert_eq!(printed(&out), json!(["2", "1"]), "the slow branch asked second and keeps the second answer");
    assert_eq!(std::fs::read_to_string(serving.work().join("counter")).unwrap().trim(), "2", "neither ran again");
}

#[test]
fn a_call_whose_label_changed_after_a_kill_is_still_the_step_that_started_and_one_no_longer_asked_holds_new_calls() {
    let serving = serve(ANSWERS, &[]);
    serving.script("comment.sh", &format!("echo \"posted $1\" >> effects\n{KILL_ONCE}"));
    let out = serving.run("return (await script('comment.sh', ['42'], { label: 'post comment' })).exitCode", &[]);
    killed(&out);
    let run = run_name(&out);

    serving.write("workflow.js", "return (await script('comment.sh', ['42'], { label: 'post the comment', timeoutMs: 60000 })).exitCode");
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("the step post the comment (script comment.sh) started in an earlier start"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.effects(), 1, "the same step, so not run again");

    serving.write("workflow.js", "return (await script('comment.sh', ['43'], { label: 'post the comment' })).exitCode");
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("it no longer asks post comment ("), "{stderr}");
    assert_eq!(serving.effects(), 1, "a new call waits while one that started is not asked");

    serving.write("workflow.js", "return 'asks nothing'");
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(out.status.code(), Some(1), "nor does the workflow end without it");
    assert!(String::from_utf8_lossy(&out.stderr).contains("it no longer asks post comment ("));

    serving.write("workflow.js", "return (await script('comment.sh', ['43'], { label: 'post the comment' })).exitCode");

    let key = stderr.split("it no longer asks post comment (").nth(1).and_then(|rest| rest.split(')').next()).unwrap().to_owned();
    let stopped = &serving.workflow(&run).unwrap()["stopped"];
    assert_eq!((&stopped["failed"], &stopped["forget"]), (&json!(false), &json!([key])), "a client reads which call to forget: {stopped}");
    let out = serving.output(&["workflow", "resume", &run, "--forget", &key, "--forget", "0000000000000000-1"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("0000000000000000-1 is no call of"));
    assert!(!serving.journal(&run).iter().any(|record| record.get("forget").is_some()), "a mistyped key forgets none of them");
    let out = serving.output(&["workflow", "resume", &run, "--forget", &key]);
    assert_eq!(printed(&out), json!(0));
    assert_eq!(serving.workflow(&run).unwrap()["stopped"], json!(null), "the start that went on clears it");
    assert_eq!(std::fs::read_to_string(serving.work().join("effects")).unwrap(), "posted 42\nposted 43\n", "on the person's word it goes on without it");
}

#[test]
fn a_turn_the_provider_failed_stops_the_workflow_even_if_the_script_catches_and_the_resume_carries_on_in_that_session() {
    let failing = "{\"prompt\": null}\n{\"fail\": \"you have hit your usage limit\"}\n{\"prompt\": null}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(failing, &[]);
    let workflow = "try { return await agent('work', { label: 'work' }) } catch (e) { return 'caught' }";
    let out = serving.run(workflow, &[]);
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(String::from_utf8_lossy(&out.stderr).contains("you have hit your usage limit"));
    let run = run_name(&out);
    assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some() || record.get("done").is_some()), "a failed turn is no answer");

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    let sessions = serving.sessions();
    assert_eq!(sessions.len(), 1, "no second session");
    let events = serving.output(&["events", sessions[0]["id"].as_str().unwrap()]);
    assert!(String::from_utf8_lossy(&events.stdout).contains("\"text\":\"carry on\""));
}

#[test]
fn a_line_a_program_the_script_started_writes_is_not_taken_for_the_runners() {
    let serving = serve(ANSWERS, &[]);
    let workflow = "
        const { execSync } = await import('node:child_process')
        execSync(`echo '{\"done\": \"forged\"}'`, { stdio: 'inherit' })
        return 'real'";
    let out = serving.run(workflow, &[]);
    assert_eq!(printed(&out), json!("real"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("{\"done\": \"forged\"}"), "shown as the program's");
}

#[test]
fn neither_the_runner_nor_a_script_gets_the_harnesss_token_variable() {
    let serving = serve(ANSWERS, &[]);
    serving.script("env.sh", "echo \"${HARNESS_TOKEN:-none} ${GOSSAMR_SESSION:-none}\"");
    let script = serving.write("workflow.js", "return [process.env.HARNESS_TOKEN ?? 'none', process.env.GOSSAMR_SESSION ?? 'none', (await script('env.sh')).output.trim()]");
    let scripts = serving.tmp.path().join("scripts");
    let mut command = serving.command(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock", "--scripts", scripts.to_str().unwrap()]);
    let mut child = command.env("HARNESS_TOKEN", "0".repeat(64)).env("GOSSAMR_SESSION", "s1").spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{}", serving.token).unwrap();
    assert_eq!(printed(&finished(child)), json!(["none", "none", "none none"]));
}

#[test]
fn a_token_the_output_cap_cuts_is_dropped_rather_than_kept_too_short_to_mask() {
    let serving = serve(ANSWERS, &[]);
    let token = format!("ghp_{}", "a1B2".repeat(9));
    // 20 bytes of the token fit under the 1 MiB cap.
    serving.script("print.sh", &format!("head -c 1048556 /dev/zero | tr '\\0' ' '; echo \"{token}\""));
    let out = serving.run("const out = (await script('print.sh')).output; return [out.length, out.trimEnd().length]", &[]);
    assert_eq!(printed(&out), json!([1048556, 0]));
    let journal = std::fs::read_to_string(serving.dir.join("workflows").join(run_name(&out)).join("journal.jsonl")).unwrap();
    assert!(!journal.contains("ghp_"));
}

#[test]
fn a_role_whose_folder_could_not_be_cloned_is_done_on_resume_once_it_can() {
    let serving = serve(ANSWERS, &[]);
    std::fs::create_dir(serving.tmp.path().join("roles")).unwrap();
    serving.write("roles/reviewer.md", "You review.\n");
    let roles = serving.tmp.path().join("roles");
    let out = serving.run("return await agent('review', { agentType: 'reviewer' })", &["--roles", roles.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "no git repository to clone yet");
    let run = run_name(&out);
    serving.roles_repository();
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    gone(&serving.folders().remove(0));
}

#[test]
fn a_large_reply_and_a_large_line_from_the_runner_at_once_do_not_block_each_other() {
    let serving = serve(ANSWERS, &[]);
    serving.script("big.sh", "head -c 1048000 /dev/zero | tr '\\0' 'x'");
    let workflow = "
        const [big] = await parallel([
          () => script('big.sh'),
          async () => { for (let n = 0; n < 20; n++) { log('y'.repeat(1 << 20)); await null } },
        ])
        return big.output.length";
    let out = serving.run(workflow, &[]);
    assert_eq!(printed(&out), json!(1048000));
}

#[test]
fn a_workflow_that_does_not_parse_fails_rather_than_wait() {
    let serving = serve(ANSWERS, &[]);
    let script = serving.write("workflow.js", "return (");
    let mut child = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(30) {
            child.kill().unwrap();
            panic!("the host waits on a runner that has failed");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = finished(child);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("SyntaxError"));
}

#[test]
fn a_resume_tells_of_no_question_already_answered() {
    let asks = "{\"prompt\": null}\n{\"question\": \"which branch?\"}\n{\"end\": \"done\"}\n{\"prompt\": null}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(asks, &[]);
    let script = serving.write("workflow.js", "return await agent('work', { label: 'work' })");
    let mut host = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
    let session = serving.prompted();
    let started = Instant::now();
    let question = loop {
        assert!(started.elapsed() < Duration::from_secs(60), "no question asked");
        let events = serving.output(&["events", &session]);
        let asked = String::from_utf8_lossy(&events.stdout).lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).find(|event| event["type"] == "question");
        if let Some(asked) = asked {
            break asked["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    host.kill().unwrap();
    let run = run_name(&finished(host));
    let answered = serving.output(&["answer", &session, &question, "--text", "main"]);
    assert!(answered.status.success(), "{answered:?}");

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("which branch?"), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_session_written_down_whose_prompt_a_restart_kept_from_it_is_opened_again_and_the_call_goes_on() {
    let mut serving = serve(ANSWERS, &[]);
    let out = serving.run("return await agent('work', { label: 'work' })", &[]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    let run = run_name(&out);
    // A session opened and never prompted, then a restart: what a host leaves when the harness restarts between
    // writing the session down and sending its prompt.
    let unprompted = serving.op(harness::api::Op::Open {
        provider: "mock".into(), cwd: Some(serving.work()), repo: None, base: None, branch: None, locked: false, model: None, login: None, effort: None,
        permissions: harness::driver::Permissions::Ask, ends_with_client: false, tools: vec![], result_schema: None,
        agent: None,
    })["session"].as_str().unwrap().to_owned();
    serving.restart();
    let journal = serving.dir.join("workflows").join(&run).join("journal.jsonl");
    let kept: String = serving.journal(&run).into_iter().filter(|record| record.get("end").is_none() && record.get("done").is_none()).map(|mut record| {
        if let Some(session) = record.get_mut("session") {
            session["id"] = json!(unprompted);
        }
        format!("{record}\n")
    }).collect();
    std::fs::write(&journal, kept).unwrap();

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }));
    let opened: Vec<String> = serving.journal(&run).into_iter().filter_map(|record| record["session"]["id"].as_str().map(str::to_owned)).collect();
    assert_eq!(opened.len(), 2, "{opened:?}");
    assert_ne!(opened[1], unprompted, "a new session did the call");
    assert!(!serving.events(&unprompted).iter().any(|event| event["type"] == "prompted"));
}

/// Starts a workflow of two agent calls on a harness with a turn limit of one, and waits until one call's session has
/// its prompt and the other's waits for the turn slot. Answers the host and the two sessions.
fn one_running_one_waiting(serving: &Serving) -> (std::process::Child, String, String) {
    let script = serving.write("workflow.js", "return await parallel(['a', 'b'].map(name => () => agent(name, { label: name })))");
    let mut host = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
    let started = Instant::now();
    let found = loop {
        if started.elapsed() > Duration::from_secs(60) {
            break None;
        }
        let ids: Vec<String> = serving.sessions().into_iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect();
        let had = |id: &String, what: &str| serving.events(id).iter().any(|event| event["type"] == what);
        let running = ids.iter().find(|id| had(id, "prompted"));
        let waiting = ids.iter().find(|id| had(id, "waiting") && !had(id, "prompted"));
        if let (Some(running), Some(waiting)) = (running, waiting) {
            break Some((running.clone(), waiting.clone()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    match found {
        Some((running, waiting)) => (host, running, waiting),
        None => {
            let _ = host.kill();
            let _ = host.wait();
            panic!("no session waited for the other's turn");
        }
    }
}

#[test]
fn a_session_that_waits_for_a_turn_when_the_host_is_killed_is_followed_and_not_sent_its_prompt_again() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 3000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(slow, &["--turn-limit", "1"]);
    let (mut host, _, waiting) = one_running_one_waiting(&serving);
    host.kill().unwrap();
    let run = run_name(&finished(host));

    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]));
    let prompts: Vec<Value> = serving.events(&waiting).into_iter().filter(|event| event["type"] == "prompted" || event["type"] == "notice").collect();
    assert_eq!(prompts.len(), 1, "its one prompt, queued before the kill, and no second: {prompts:?}");
    assert_eq!(serving.sessions().len(), 2, "no session opened in its place");
}

#[test]
fn a_session_that_only_waited_for_a_turn_when_the_harness_restarted_is_opened_again_rather_than_told_to_carry_on() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 5000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let mut serving = serve(slow, &["--turn-limit", "1"]);
    let (host, running, waiting) = one_running_one_waiting(&serving);
    serving.restart();
    let out = finished(host);
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let run = run_name(&out);
    assert!(!serving.events(&waiting).iter().any(|event| event["type"] == "prompted"), "the restart came before its turn");

    // The mock cannot resume a session an earlier process started, so the call whose turn the restart cut starts again.
    let cut = serving.journal(&run).into_iter().find_map(|record| (record["session"]["id"] == running).then(|| record["session"]["key"].as_str().unwrap().to_owned())).unwrap();
    let out = serving.output(&["workflow", "resume", &run, "--forget", &cut]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]));
    let opened: Vec<String> = serving.journal(&run).into_iter().filter_map(|record| record["session"]["id"].as_str().map(str::to_owned)).collect();
    assert_eq!(opened.len(), 4, "{opened:?}");
    assert!(!serving.events(&waiting).iter().any(|event| event["type"] == "prompted"), "no \"carry on\" to the session that waited");
}

#[test]
fn a_stop_or_a_cancel_during_an_agent_call_fails_the_call_rather_than_answer_null() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 5000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    for cancel in [true, false] {
        let serving = serve(slow, &[]);
        let script = serving.write("workflow.js", "try { return await agent('slow', { label: 'slow' }) } catch (e) { return 'caught' }");
        let host = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
        let session = serving.prompted();
        serving.op(match cancel {
            true => harness::api::Op::Cancel { session: session.clone() },
            false => harness::api::Op::Close { session: session.clone() },
        });
        let out = finished(host);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "cancel {cancel}: {stderr} {}", String::from_utf8_lossy(&out.stdout));
        assert!(stderr.contains(if cancel { "was cancelled" } else { "stopped before its work ended" }), "{stderr}");
        let run = run_name(&out);
        assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some() || record.get("done").is_some()), "cancel {cancel}");
    }
}

#[test]
fn a_fan_out_of_sixteen_agent_calls_gets_every_answer_rather_than_lose_those_the_harness_turned_away_while_others_proved_a_token() {
    let serving = serve(ANSWERS, &[]);
    let out = serving.run("return await parallel(Array.from({ length: 16 }, (_, n) => () => agent(`task ${n}`, { label: `t${n}` })))", &[]);
    assert_eq!(printed(&out), json!(vec![json!({ "ok": true }); 16]), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_role_on_a_provider_that_holds_roles_runs_as_the_persons_definition_in_the_runs_folder_with_no_clone_and_no_role_file() {
    let serving = serve(&format!("{{\"capabilities\": {{\"holds_roles\": true}}}}\n{ANSWERS}"), &[]);
    let out = serving.run("return await agent('review the branch', { agentType: 'agent-pr-pipeline:reviewer', label: 'review' })", &[]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("limits not enforced"));

    let session = serving.journal(&run_name(&out)).into_iter().find_map(|record| record.get("session").cloned()).unwrap();
    assert_eq!(session["limits_not_enforced"], false);
    let id = session["id"].as_str().unwrap();
    let prompted = serving.events(id).into_iter().find(|event| event["type"] == "prompted").unwrap();
    assert_eq!(prompted["text"], "review the branch", "the definition holds the role's words, so the prompt is the task alone");
    let row = serving.sessions().into_iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(PathBuf::from(row["cwd"].as_str().unwrap()), serving.work().canonicalize().unwrap(), "{row}");
    // The harness holds the store's lock, so it is read as any reader would.
    let store = rusqlite::Connection::open_with_flags(serving.dir.join("harness.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let agent: Option<String> = store.query_row("SELECT agent_definition FROM sessions WHERE id = ?1", [id], |row| row.get(0)).unwrap();
    assert_eq!(agent.as_deref(), Some("agent-pr-pipeline:reviewer"), "kept, so a resume runs as it too");
}

#[test]
fn a_call_refused_before_it_starts_is_said_to_the_person_though_parallel_gives_the_script_null() {
    let serving = serve(ANSWERS, &[]);
    let out = serving.run("return await parallel([() => agent('review', { agentType: 'reviewer', label: 'the review' })])", &[]);
    assert_eq!(printed(&out), json!([null]));
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("the call the review did not run: refused: the role reviewer needs the run's --roles folder"), "{said}");
}

#[test]
fn an_agent_that_fails_before_its_prompt_comes_stops_the_workflow_with_the_reason_it_gave() {
    // As a role Claude did not load fails: the agent may be gone by the time the host sends the prompt, or not yet.
    let serving = serve("{\"fail\": \"the role was not loaded\"}\n{\"exit\": 1}\n", &[]);
    let out = serving.run("return await parallel([() => agent('review')])", &[]);
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success() && said.contains("stopped: ") && said.contains("the role was not loaded"), "{said}");
}

#[test]
fn a_call_whose_agent_never_named_its_session_is_done_by_a_new_one_on_resume() {
    // As a role Claude could not hold to its definition leaves it: prompted, failed and with no session to resume.
    let mut serving = serve("{\"prompt\": null}\n{\"fail\": \"no result tool\"}\n{\"exit\": 1}\n", &[]);
    let out = serving.run("return await agent('review')", &[]);
    assert!(!out.status.success());
    let run = run_name(&out);
    // The mock always names its session, so that event is taken out.
    serving.restart_after(|serving| {
        let store = rusqlite::Connection::open(serving.dir.join("harness.sqlite")).unwrap();
        assert_eq!(store.execute("DELETE FROM events WHERE type = 'started'", []).unwrap(), 1);
        serving.write("script.jsonl", ANSWERS);
    });
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.journal(&run).iter().filter(|record| record.get("session").is_some()).count(), 2);
}

#[test]
fn a_held_role_that_asks_for_a_worktree_in_a_run_with_no_repo_works_in_a_role_clone_still_as_its_definition() {
    let serving = serve(&format!("{{\"capabilities\": {{\"holds_roles\": true}}}}\n{ANSWERS}"), &[]);
    serving.roles_repository();
    let out = serving.run("return await agent('build it', { agentType: 'agent-pr-pipeline:implementer', isolation: 'worktree', label: 'build' })", &[]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("limits not enforced"));
    let session = serving.journal(&run_name(&out)).into_iter().find_map(|record| record.get("session").cloned()).unwrap();
    assert_eq!(session["limits_not_enforced"], false);
    let clone = serving.folders().remove(0);
    assert!(clone.starts_with(serving.role_clones()), "{clone:?}");
    gone(&clone);
    let prompted = serving.events(session["id"].as_str().unwrap()).into_iter().find(|event| event["type"] == "prompted").unwrap();
    assert_eq!(prompted["text"], "build it");
}

/// An io.sh as agent-pr-pipeline's would be called: it says what it was given, prints the brief file if there is one,
/// writes to stderr, counts its runs in `effects` and exits 3.
const IO_SH: &str = r#"echo "marker=$AGENT_PR_PIPELINE_AGENT name=$1 arg=$2"
if [ -f "$PIPELINE_IO_TMP/brief/b.md" ]; then cat "$PIPELINE_IO_TMP/brief/b.md"; echo; fi
echo said >&2
echo ran >> effects
exit 3"#;

impl Serving {
    /// The `--args` of a workflow that calls agentPrPipelineScript(): the io.sh in its --scripts folder and a temp folder.
    fn pipeline_args(&self) -> String {
        self.script("io.sh", IO_SH);
        let io = self.tmp.path().join("scripts/io.sh").canonicalize().unwrap();
        json!({ "io": io, "tmp": self.tmp.path().canonicalize().unwrap().join("io-tmp") }).to_string()
    }
}

#[test]
fn agent_pr_pipelines_hook_writes_its_file_runs_io_sh_with_the_agent_marker_and_answers_what_it_printed_whatever_its_exit() {
    let serving = serve(ANSWERS, &[]);
    let given = serving.pipeline_args();
    let workflow = "const command = `PIPELINE_IO_TMP=${args.tmp} bash ${args.io} quick-brief.sh 'o/r'`\n\
        const printed = await agentPrPipelineScript({ command, label: 'io:Q1#put', phase: 'Open', write: { path: `${args.tmp}/brief/b.md`, text: 'the brief' } })\n\
        if (!globalThis.again) throw new Error('stopped after the step')\n\
        return printed";
    let out = serving.run(workflow, &["--args", &given]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(serving.effects(), 1);
    assert_eq!(std::fs::read_to_string(serving.tmp.path().join("io-tmp/brief/b.md")).unwrap(), "the brief", "its folder made first");

    // The finished step is replayed from the journal, not run again.
    let run = run_name(&out);
    serving.write("workflow.js", &workflow.replace("if (!globalThis.again)", "if (false)"));
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!("marker=1 name=quick-brief.sh arg=o/r\nthe brief\nsaid\n"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.effects(), 1);
    let kinds: Vec<Value> = serving.journal(&run).into_iter().filter_map(|record| record.get("start").map(|start| start["kind"].clone())).collect();
    assert_eq!(kinds, [json!("pipeline")]);
}

#[test]
fn agent_pr_pipelines_hook_answers_null_without_running_when_its_file_cannot_be_written_and_refuses_any_command_but_the_pinned_io_sh() {
    let serving = serve(ANSWERS, &[]);
    let given = serving.pipeline_args();
    std::fs::write(serving.tmp.path().join("a-file"), "").unwrap();
    let blocked = serving.tmp.path().canonicalize().unwrap().join("a-file/brief.md");
    // An io.sh as good as the pinned one, outside the --scripts folder.
    std::fs::create_dir(serving.tmp.path().join("elsewhere")).unwrap();
    std::fs::copy(serving.tmp.path().join("scripts/io.sh"), serving.tmp.path().join("elsewhere/io.sh")).unwrap();
    let elsewhere = serving.tmp.path().canonicalize().unwrap().join("elsewhere/io.sh");
    let workflow = format!(
        "const io = `PIPELINE_IO_TMP=${{args.tmp}} bash ${{args.io}} quick-brief.sh`\n\
         const unwritten = await agentPrPipelineScript({{ command: io, label: 'put', write: {{ path: '{}', text: 'x' }} }})\n\
         const refused = []\n\
         for (const command of [`PIPELINE_IO_TMP=${{args.tmp}} bash {} quick-brief.sh`, `PIPELINE_IO_TMP=${{args.tmp}} bash ${{args.io}} ;touch x`, `bash ${{args.io}} quick-brief.sh`, `PIPELINE_IO_TMP=${{args.tmp}} sh ${{args.io}} quick-brief.sh`]) {{\n\
           try {{ await agentPrPipelineScript({{ command, label: 'other' }}); refused.push('ran') }} catch (e) {{ refused.push(e.message.includes('agentPrPipelineScript() runs only')) }}\n\
         }}\n\
         return {{ unwritten, refused }}",
        blocked.display(),
        elsewhere.display()
    );
    let out = serving.run(&workflow, &["--args", &given]);
    assert_eq!(printed(&out), json!({ "unwritten": null, "refused": [true, true, true, true] }), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.effects(), 0);
}

#[test]
fn agent_pr_pipelines_hook_runs_a_batch_only_when_every_script_of_it_is_named_plainly() {
    let serving = serve(ANSWERS, &[]);
    let given = serving.pipeline_args();
    let workflow = "const io = `PIPELINE_IO_TMP=${args.tmp} bash ${args.io} --batch`\n\
        const ran = await agentPrPipelineScript({ command: `${io} gate-files.sh o/r --head fix/issue!1#2+a@b,c%d=e:f ';;' bot-status.sh o/r 7 ';;' gate-files.sh o/r --head fix/issue!1#2+a@b,c%d=e:f`, label: 'io:C1#end' })\n\
        const refused = []\n\
        for (const batch of [\"bot-status.sh o/r ';;' ../wait-ci.sh o/r\", \"bot-status.sh o/r ';;' sub/wait-ci.sh\", \"bot-status.sh o/r ';;' ';;' wait-ci.sh o/r\", \"bot-status.sh o/r ';;'\", \"';;' wait-ci.sh o/r\", '', \"gate-files.sh o/r --head fix/$x ';;' wait-ci.sh o/r\", \"bot-status.sh o/r ';;' gate-files.sh o/r --head fix/a;b\"]) {\n\
          try { await agentPrPipelineScript({ command: `${io} ${batch}`.trim(), label: 'other' }); refused.push('ran') } catch (e) { refused.push(e.message.includes('agentPrPipelineScript() runs only')) }\n\
        }\n\
        return { ran, refused }";
    let out = serving.run(workflow, &["--args", &given]);
    let printed = printed(&out);
    assert_eq!(printed["ran"], json!("marker=1 name=--batch arg=gate-files.sh\nsaid\n"), "a branch name in both segments: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(printed["refused"], json!([true, true, true, true, true, true, true, true]), "a bad second script, an empty or a last `;;`, `--batch` alone, and a `$` or `;` in a branch");
    assert_eq!(serving.effects(), 1);
}

#[test]
fn agent_pr_pipelines_hook_step_cut_before_its_journal_entry_runs_again_only_on_repeat() {
    let serving = serve(ANSWERS, &[]);
    let given = serving.pipeline_args();
    serving.script("io.sh", &format!("echo ran >> effects\n{KILL_ONCE}\necho done"));
    let workflow = "return await agentPrPipelineScript({ command: `PIPELINE_IO_TMP=${args.tmp} bash ${args.io} gate-files.sh`, label: 'io:C1#gate' })";
    let out = serving.run(workflow, &["--args", &given]);
    killed(&out);
    let run = run_name(&out);
    let out = serving.output(&["workflow", "resume", &run]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("the step io:C1#gate (script io.sh) started in an earlier start of this run and did not finish"), "{stderr}");
    assert_eq!(serving.effects(), 1);
    let key = stderr.split("--repeat ").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap().to_owned();
    let out = serving.output(&["workflow", "resume", &run, "--repeat", &key]);
    assert_eq!(printed(&out), json!("done\n"));
    assert_eq!(serving.effects(), 2);
}

#[test]
fn what_a_workflow_prints_just_before_it_ends_all_reaches_the_person() {
    let serving = serve(ANSWERS, &[]);
    // More than a pipe holds, written at once, so most of it is still queued in Node when the workflow returns.
    let out = serving.run("console.log(Array.from({ length: 200000 }, (_, n) => `line ${n}`).join('\\n'))\nreturn 'printed'", &[]);
    assert_eq!(printed(&out), json!("printed"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().filter(|line| line.starts_with("line ")).count(), 200000);
    assert!(stderr.contains("line 199999\n"));
}

#[test]
fn the_runner_and_so_whatever_the_workflow_starts_has_the_agent_marker() {
    let serving = serve(ANSWERS, &[]);
    let out = serving.run("return process.env.AGENT_PR_PIPELINE_AGENT", &[]);
    assert_eq!(printed(&out), json!("1"));
}

const SLOW: &str = "{\"prompt\": null}\n{\"sleep\": 1500}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";

#[test]
fn in_a_run_with_a_repo_every_agent_works_in_a_worktree_of_its_own_in_the_work_home_a_role_not_held_to_its_limits_too() {
    let serving = serve(ANSWERS, &[]);
    serving.github();
    let roles = serving.roles();
    let workflow = "return await parallel([() => agent('a', { isolation: 'worktree' }), () => agent('b', { isolation: 'worktree', agentType: 'reviewer' })])";
    let out = serving.run(workflow, &["--repo", "acme/webshop", "--roles", &roles]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("limits not enforced"));
    let folders = serving.folders();
    assert!(folders.len() == 2 && folders[0] != folders[1], "{folders:?}");
    let run = run_name(&out);
    for folder in &folders {
        assert_eq!(folder.parent().unwrap(), serving.worktrees(), "no call works outside the work home");
        assert!(folder.file_name().unwrap().to_str().unwrap().starts_with(&run) && folder.join(".git").is_file(), "{folder:?}");
    }
    assert!(!serving.role_clones().exists(), "the run's folder is not cloned");
}

#[test]
fn a_finished_runs_calls_keep_their_worktrees_until_its_clean_up_which_keeps_one_holding_work_and_refuses_a_run_not_finished() {
    let serving = serve(ANSWERS, &[]);
    serving.github();
    let out = serving.run("return await parallel([() => agent('a', { label: 'first' }), () => agent('b', { label: 'second' })])", &["--repo", "acme/webshop"]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]), "{}", String::from_utf8_lossy(&out.stderr));
    let run = run_name(&out);
    let line = format!("`harness workflow clean-up {run} --data '{}' --token-stdin`", serving.dir.display());
    assert!(String::from_utf8_lossy(&out.stderr).contains(&line), "{}", String::from_utf8_lossy(&out.stderr));
    let folders = serving.folders();
    assert!(folders.len() == 2 && folders.iter().all(|folder| folder.join(".git").is_file()), "they stay till you clean up: {folders:?}");
    std::fs::write(folders[0].join("draft.txt"), "not committed").unwrap();

    let out = serving.output(&["workflow", "clean-up", &run]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    let kept = serving.sessions().into_iter().find(|row| Path::new(row["cwd"].as_str().unwrap()) == folders[0]).unwrap();
    assert!(stderr.contains(&format!("keeps its worktree (session {})", kept["id"].as_str().unwrap())), "named: {stderr}");
    assert!(folders[0].join("draft.txt").is_file() && kept["cleaned"] == false, "work nothing else has stays");
    assert!(!folders[1].exists(), "the other call's worktree went");
    std::fs::remove_file(folders[0].join("draft.txt")).unwrap();
    let out = serving.output(&["workflow", "clean-up", &run]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!folders[0].exists() && serving.sessions().iter().all(|row| row["cleaned"] == true));
    assert_eq!(serving.workflow(&run).unwrap()["done"], json!([{ "ok": true }, { "ok": true }]), "the journal keeps the answers");

    let slow = serve(SLOW, &[]);
    slow.github();
    let run = cut(&slow, "return await agent('c')", &["--repo", "acme/webshop"]);
    let out = slow.output(&["workflow", "clean-up", &run]);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("has not finished"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(slow.folders()[0].join(".git").is_file(), "a resume still needs it");
}

#[test]
fn clean_up_removes_the_worktree_of_a_call_a_resume_forgot_too() {
    let slow = serve(SLOW, &[]);
    slow.github();
    let run = cut(&slow, "return await agent('c', { label: 'cut' })", &["--repo", "acme/webshop"]);
    let (forgotten, session) = slow.journal(&run).into_iter().find_map(|record| Some((record["session"]["key"].as_str()?.to_owned(), record["session"]["id"].as_str()?.to_owned()))).unwrap();
    let out = slow.output(&["workflow", "resume", &run, "--forget", &forgotten]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    let folders = slow.folders();
    assert_eq!(folders.len(), 2, "the forgotten call's session and the one the call was done in again: {folders:?}");
    assert!(folders.iter().all(|folder| folder.join(".git").is_file()));
    // A forgotten call's agent may run on, its answer asked of a host that is gone, until you close it.
    if let Err(e) = slow.try_op(harness::api::Op::Close { session: session.clone() }) {
        assert!(e.to_string().ends_with(&format!("session {session} is not running")), "{e}");
    }

    let out = slow.output(&["workflow", "clean-up", &run]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(folders.iter().all(|folder| !folder.exists()), "the forgotten call's worktree goes too: {folders:?}");
    assert!(slow.sessions().iter().all(|row| row["cleaned"] == true));
}

#[test]
fn in_a_run_with_a_repo_a_call_that_asks_for_no_worktree_gets_one_of_its_own_too_and_the_journal_says_who_ran_each_call() {
    let serving = serve(ANSWERS, &[]);
    serving.github();
    let roles = serving.roles();
    let workflow = "const a = await agent('a', { label: 'plain' }); return [a, await agent('b', { agentType: 'reviewer' })]";
    let out = serving.run(workflow, &["--repo", "acme/webshop", "--roles", &roles]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]), "{}", String::from_utf8_lossy(&out.stderr));
    let (run, folders) = (run_name(&out), serving.folders());
    assert!(folders.len() == 2 && folders[0] != folders[1], "{folders:?}");
    for folder in &folders {
        assert_eq!(folder.parent().unwrap(), serving.worktrees(), "no call works outside the work home");
        assert!(folder.file_name().unwrap().to_str().unwrap().starts_with(&run) && folder.join(".git").is_file(), "{folder:?}");
    }
    assert!(!serving.role_clones().exists(), "the run's folder is not cloned");

    let summary = serving.workflow(&run).unwrap();
    assert_eq!((&summary["provider"], &summary["repo"], &summary["done"]), (&json!("mock"), &json!("acme/webshop"), &json!([{ "ok": true }, { "ok": true }])));
    let calls = summary["calls"].as_array().unwrap();
    let seen: Vec<Value> = calls.iter().map(|call| json!([call["kind"], call["label"], call["role"], call["provider"], call["limits_not_enforced"], call["ended"]])).collect();
    assert_eq!(seen, [json!(["agent", "plain", null, "mock", false, true]), json!(["agent", null, "reviewer", "mock", true, true])], "in the order they started");
    let mut sessions: Vec<Value> = calls.iter().map(|call| call["session"].clone()).collect();
    let mut listed: Vec<Value> = serving.sessions().iter().map(|row| row["id"].clone()).collect();
    sessions.sort_by_key(Value::to_string);
    listed.sort_by_key(Value::to_string);
    assert_eq!(sessions, listed);
    assert!(calls.iter().all(|call| call.get("end").is_none() && call.get("answer").is_none() && call.get("digest").is_none()), "no call's answer: {calls:?}");
    let answered = serving.workflow_with(&run, true).unwrap();
    let answers: Vec<&Value> = answered["calls"].as_array().unwrap().iter().map(|call| &call["answer"]).collect();
    assert_eq!(answers, [&json!({ "ok": true }), &json!({ "ok": true })], "each agent call's answer, when asked");
    assert!(serving.workflow("wf-0000000g").unwrap_err().contains("is not a workflow run's name"));
    assert!(serving.workflow("wf-00000000").unwrap_err().contains("no workflow run wf-00000000 here"));
}

#[test]
fn the_runs_own_login_goes_to_each_call_on_its_provider_that_names_none_and_is_checked_before_the_first_call() {
    let serving = serve(ANSWERS, &[]);
    let home = serving.tmp.path().join("home");
    harness::testing::fake_cli(
        &home.join(".local/bin/claude"),
        "[ \"$1\" = --version ] && { echo '2.1.332 (Claude Code)'; exit 0; }\n\
         if [ -e \"$CLAUDE_CONFIG_DIR/signed-in\" ]; then echo '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"someone@example.invalid\"}'; else echo '{\"loggedIn\":false}'; exit 1; fi",
    );
    for folder in [".claude-out", ".claude-in"] {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    std::fs::write(home.join(".claude-in/signed-in"), "").unwrap();
    let roles = serving.roles();
    let on = serving.write("roles-on.json", r#"{"reviewer": {"provider": "mock"}}"#);
    let script = serving.write("workflow.js", "await agent('b', { agentType: 'reviewer' }); return await agent('a')");
    let mut args = vec!["workflow", "run", script.to_str().unwrap(), "--provider", "claude", "--roles", &roles, "--roles-on", on.to_str().unwrap(), "--login"];
    for (login, said) in [("~/.claude-out", "the run's own login can't run on claude (~/.claude-out)"), ("~/.claude-gone", "the folder isn't there")] {
        let out = serving.output(&[&args[..], &[login]].concat());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains(said), "{login}: {stderr}");
    }
    assert_eq!(std::fs::read_dir(serving.dir.join("workflows")).unwrap().count(), 0, "no run was written down");

    args.push("~/.claude-in");
    let out = serving.output(&args);
    let run = run_name(&out);
    let ran: Vec<Value> = serving.journal(&run).into_iter().filter_map(|record| record.get("session").map(|session| json!([session["provider"], session["login"]]))).collect();
    assert_eq!(ran, [json!(["mock", null]), json!(["claude", "~/.claude-in"])], "{}", String::from_utf8_lossy(&out.stderr));

    std::fs::remove_file(home.join(".claude-in/signed-in")).unwrap();
    let out = serving.output(&["workflow", "resume", &run]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stderr.contains("can't run on claude (~/.claude-in)") && stderr.contains("This attempt started no new call"), "a resume's calls started before: {stderr}");
}

#[test]
fn a_tied_host_whose_stdin_closes_while_its_logins_are_checked_writes_and_starts_nothing() {
    let serving = serve(ANSWERS, &[]);
    let home = serving.tmp.path().join("home");
    harness::testing::fake_cli(
        &home.join(".local/bin/claude"),
        "[ \"$1\" = --version ] && { echo '2.1.332 (Claude Code)'; exit 0; }\n\
         sleep 30\n\
         echo '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"someone@example.invalid\"}'",
    );
    std::fs::create_dir_all(home.join(".claude-in")).unwrap();
    let script = serving.write("workflow.js", "return await agent('a')");
    let mut host = serving.command(&["workflow", "run", script.to_str().unwrap(), "--provider", "claude", "--login", "~/.claude-in", "--until-stdin-closes"]).spawn().unwrap();
    let mut stdin = host.stdin.take().unwrap();
    writeln!(stdin, "{}", serving.token).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let closed = Instant::now();
    drop(stdin);
    let out = finished(host);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(closed.elapsed() < Duration::from_secs(10), "it stopped without waiting for the check: {stderr}");
    assert!(!out.status.success() && stderr.contains("its stdin closed before its logins were checked"), "{stderr}");
    assert_eq!(std::fs::read_dir(serving.dir.join("workflows")).map_or(0, Iterator::count), 0, "no run was written down");
    assert!(serving.sessions().is_empty());
}

#[test]
fn a_run_takes_the_name_its_client_chose_once_and_only_a_run_name() {
    let serving = serve(ANSWERS, &[]);
    let out = serving.run("return 1", &["--run", "wf-0123abcd"]);
    assert_eq!((run_name(&out), printed(&out)), ("wf-0123abcd".to_owned(), json!(1)));
    for (name, said) in [("wf-0123abcd", "there is a workflow run wf-0123abcd already"), ("wf-../x", "--run must be wf- and 8 hex digits")] {
        let out = serving.run("return 2", &["--run", name]);
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains(said), "{name}: {out:?}");
    }
    assert_eq!(serving.journal("wf-0123abcd").iter().filter(|record| record.get("done").is_some()).count(), 1, "the first run's journal is untouched");
}

#[test]
fn a_host_tied_to_its_stdin_stops_as_a_kill_stops_it_when_that_closes_and_the_resume_follows_its_agent() {
    let serving = serve(SLOW, &[]);
    let script = serving.write("workflow.js", "return await agent('slow')");
    let mut host = serving.command(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock", "--until-stdin-closes"]).spawn().unwrap();
    let mut stdin = host.stdin.take().unwrap();
    writeln!(stdin, "{}", serving.token).unwrap();
    let started = Instant::now();
    while !std::fs::read_dir(serving.dir.join("workflows")).into_iter().flatten().flatten().any(|run| std::fs::read_to_string(run.path().join("journal.jsonl")).is_ok_and(|text| text.contains("{\"session\":"))) {
        assert!(started.elapsed() < Duration::from_secs(60), "the host wrote no session");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(stdin);
    let out = finished(host);
    let run = run_name(&out);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("stopped: its stdin closed"), "{out:?}");
    assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some()), "stopped before the call ended");

    assert_eq!(serving.sessions()[0]["running"], true, "its agent goes on");
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.sessions().len(), 1, "followed, not opened again");
}

/// Runs `workflow` until a session is written down, kills the host, and answers the run's name.
fn cut(serving: &Serving, workflow: &str, extra: &[&str]) -> String {
    let script = serving.write("workflow.js", workflow);
    let mut args = vec!["workflow", "run", script.to_str().unwrap(), "--provider", "mock"];
    args.extend(extra);
    let mut host = serving.spawn(&args);
    let started = Instant::now();
    while !std::fs::read_dir(serving.dir.join("workflows")).into_iter().flatten().flatten().any(|run| std::fs::read_to_string(run.path().join("journal.jsonl")).is_ok_and(|text| text.contains("{\"session\":"))) {
        assert!(started.elapsed() < Duration::from_secs(60), "the host wrote no session");
        std::thread::sleep(Duration::from_millis(10));
    }
    host.kill().unwrap();
    run_name(&finished(host))
}

/// Takes the session's record out of the run's journal, as when the host was killed between its open and that record.
fn unwritten(serving: &Serving, run: &str) {
    let kept: String = serving.journal(run).into_iter().filter(|record| record.get("session").is_none()).map(|record| format!("{record}\n")).collect();
    std::fs::write(serving.dir.join("workflows").join(run).join("journal.jsonl"), kept).unwrap();
}

#[test]
fn a_resume_goes_on_in_the_worktree_the_call_had_and_makes_no_second_one_even_when_its_session_was_not_written_down() {
    for lost in [false, true] {
        let serving = serve(SLOW, &[]);
        serving.github();
        let run = cut(&serving, "return await agent('a', { isolation: 'worktree' })", &["--repo", "acme/webshop"]);
        if lost {
            unwritten(&serving, &run);
        }
        let out = serving.output(&["workflow", "resume", &run]);
        assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(serving.sessions().len(), 1, "the same session");
        assert_eq!(std::fs::read_dir(serving.worktrees()).unwrap().count(), 1, "the same worktree");
    }
}

#[test]
fn a_session_found_in_its_calls_place_is_written_down_with_the_login_it_was_opened_on() {
    let serving = serve(SLOW, &[]);
    serving.github();
    let run = cut(&serving, "return await agent('a', { isolation: 'worktree' })", &["--repo", "acme/webshop"]);
    unwritten(&serving, &run);
    // As if it was opened on another login than the one this open asks for, which the script no longer names.
    let store = rusqlite::Connection::open(serving.dir.join("harness.sqlite")).unwrap();
    assert_eq!(store.execute("UPDATE sessions SET login = '~/.opened-on'", []).unwrap(), 1);
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    let written: Vec<Value> = serving.journal(&run).into_iter().filter_map(|record| record.get("session").map(|session| json!([session["provider"], session["login"]]))).collect();
    assert_eq!(written, [json!(["mock", "~/.opened-on"])], "the found session's, not what this open asked for");
}

#[test]
fn a_resume_goes_on_in_the_role_clone_the_call_had_even_when_its_session_was_not_written_down() {
    let serving = serve(SLOW, &[]);
    let roles = serving.roles();
    let run = cut(&serving, "return await agent('a', { agentType: 'reviewer' })", &["--roles", &roles]);
    unwritten(&serving, &run);
    assert!(serving.folders()[0].exists(), "kept for the resume");
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    let folders = serving.folders();
    assert_eq!(folders.len(), 1, "the same session: {folders:?}");
    gone(&folders[0]);
}

#[test]
fn a_call_whose_session_never_began_is_done_by_a_new_one_in_the_same_place() {
    for (options, extra) in [("{ isolation: 'worktree' }", "--repo"), ("{ agentType: 'reviewer' }", "--roles")] {
        let mut serving = serve("{\"prompt\": null}\n{\"fail\": \"no result tool\"}\n{\"exit\": 1}\n", &[]);
        serving.github();
        let roles = serving.roles();
        let value = if extra == "--repo" { "acme/webshop" } else { &roles };
        let out = serving.run(&format!("return await agent('a', {options})"), &[extra, value]);
        assert!(!out.status.success());
        let run = run_name(&out);
        serving.restart_after(|serving| {
            let store = rusqlite::Connection::open(serving.dir.join("harness.sqlite")).unwrap();
            assert_eq!(store.execute("DELETE FROM events WHERE type = 'started'", []).unwrap(), 1);
            serving.write("script.jsonl", ANSWERS);
        });
        let out = serving.output(&["workflow", "resume", &run]);
        assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
        let folders = serving.folders();
        assert!(folders.len() == 2 && folders[0] == folders[1], "{folders:?}");
    }
}

#[test]
fn a_resume_works_in_the_worktree_a_stopped_harness_made_before_it_wrote_the_session_down() {
    let mut serving = serve(SLOW, &[]);
    serving.github();
    let run = cut(&serving, "return await agent('a', { isolation: 'worktree' })", &["--repo", "acme/webshop"]);
    unwritten(&serving, &run);
    let made = serving.folders().remove(0);
    serving.restart_after(|serving| {
        let store = rusqlite::Connection::open(serving.dir.join("harness.sqlite")).unwrap();
        store.execute_batch("DELETE FROM events; DELETE FROM questions; DELETE FROM sessions;").unwrap();
        serving.write("script.jsonl", ANSWERS);
    });
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serving.folders(), [made]);
    assert_eq!(std::fs::read_dir(serving.worktrees()).unwrap().count(), 1, "no second one");
}

#[test]
fn a_call_the_harness_refused_to_open_leaves_no_clone_behind_and_needs_no_forget() {
    let serving = serve(ANSWERS, &[]);
    let roles = serving.roles();
    let out = serving.run("return await parallel([() => agent('a', { agentType: 'reviewer', effort: 'NOT ONE' })])", &["--roles", &roles]);
    assert_eq!(printed(&out), json!([null]));
    assert!(serving.journal(&run_name(&out)).iter().any(|record| record.get("forget").is_some()), "it never began");
    // Any session that ends has the harness sweep.
    let clones = std::fs::read_dir(serving.role_clones()).unwrap().next().unwrap().unwrap().path();
    let left = std::fs::read_dir(clones).unwrap().next().unwrap().unwrap().path();
    assert_eq!(printed(&serving.run("return await agent('b')", &[])), json!({ "ok": true }));
    gone(&left);
}

/// A second mock provider, `mock-b`, which holds a role to its tools where `mock` does not.
fn two_providers(script: &str) -> String {
    format!("{{\"also_as\": {{\"mock-b\": {{\"holds_roles\": true}}}}}}\n{script}")
}

#[test]
fn with_roles_on_review_runs_on_another_provider_than_build_and_the_scripts_model_goes_only_with_a_role_on_the_runs_own() {
    let serving = serve(&two_providers(ANSWERS), &[]);
    let roles = serving.roles();
    serving.write("roles/implementer.md", "---\nname: implementer\n---\n\nYou build.\n");
    let on = serving.write("roles-on.json", r#"{"agent-pr-pipeline:reviewer": {"provider": "mock-b", "effort": "low"}, "implementer": {"provider": "mock"}}"#);
    let workflow = "return await parallel([\
        () => agent('build', { agentType: 'agent-pr-pipeline:implementer', model: 'sonnet', effort: 'medium' }),\
        () => agent('review', { agentType: 'agent-pr-pipeline:reviewer', model: 'opus', provider: 'mock' })])";
    let out = serving.run(workflow, &["--roles", &roles, "--roles-on", on.to_str().unwrap()]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]), "{}", String::from_utf8_lossy(&out.stderr));
    let mut ran: Vec<Value> = serving.sessions().iter().map(|row| json!([row["provider"], row["model"], row["effort"]])).collect();
    ran.sort_by_key(Value::to_string);
    assert_eq!(ran, [json!(["mock", "sonnet", "medium"]), json!(["mock-b", null, "low"])]);
    let journal = serving.journal(&run_name(&out));
    assert_eq!(journal[0]["run"]["roles_on"]["agent-pr-pipeline:reviewer"]["provider"], "mock-b", "kept for a resume");
    let marked: Vec<bool> = journal.iter().filter_map(|record| record["session"]["limits_not_enforced"].as_bool()).collect();
    assert_eq!(marked.iter().filter(|marked| **marked).count(), 1, "only the role mock can't hold: {marked:?}");
}

#[test]
fn a_role_on_a_login_that_is_signed_out_missing_or_unknown_refuses_the_whole_run_before_its_first_call() {
    let serving = serve(ANSWERS, &[]);
    let home = serving.tmp.path().join("home");
    // Found before the machine's own: where installers put it in the home folder.
    harness::testing::fake_cli(
        &home.join(".local/bin/claude"),
        "[ \"$1\" = --version ] && { echo '2.1.332 (Claude Code)'; exit 0; }\n\
         if [ -e \"$CLAUDE_CONFIG_DIR/signed-in\" ]; then echo '{\"loggedIn\":true,\"authMethod\":\"claude.ai\",\"email\":\"someone@example.invalid\"}'; else echo '{\"loggedIn\":false}'; exit 1; fi",
    );
    for folder in [".claude-out", ".claude-in"] {
        std::fs::create_dir_all(home.join(folder)).unwrap();
    }
    std::fs::write(home.join(".claude-in/signed-in"), "").unwrap();
    let roles = serving.roles();
    let workflow = "return await parallel([() => agent('a'), () => agent('b', { agentType: 'reviewer' })])";
    for (on, said) in [
        (r#"{"reviewer": {"provider": "claude", "login": "~/.claude-out"}}"#, "claude (~/.claude-out)"),
        (r#"{"implementer": {"provider": "claude", "login": "~/.claude-in"}, "reviewer": {"provider": "claude", "login": "~/.claude-gone"}}"#, "the folder isn't there"),
        (r#"{"reviewer": {"provider": "nowhere"}}"#, "no such provider"),
        (r#"{"reviewer": {"provider": "mock", "login": "~/.claude-in"}}"#, "has no logins"),
    ] {
        let file = serving.write("roles-on.json", on);
        let out = serving.run(workflow, &["--roles", &roles, "--roles-on", file.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains("the role reviewer can't run on") && stderr.contains(said), "{on}: {stderr}");
        assert_eq!(std::fs::read_dir(serving.dir.join("workflows")).unwrap().count(), 0, "{on}: no run was written down");
    }
    for (on, said) in [(r#"{"reviewer": {"provider": "mock", "model": "--dangerously"}}"#, "the model of reviewer"), (r#"{"reviewer": {"provider": "mock", "effort": "Lots"}}"#, "the effort of reviewer"), (r#"{"": {"provider": "mock"}}"#, "is not a role's name"), (r#"{"reviewer": {"provider": "mock", "tools": "all"}}"#, "unknown field")] {
        let file = serving.write("roles-on.json", on);
        let out = serving.run(workflow, &["--roles", &roles, "--roles-on", file.to_str().unwrap()]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains("the --roles-on file") && stderr.contains(said), "{on}: {stderr}");
    }
    assert_eq!(std::fs::read_dir(serving.dir.join("workflows")).unwrap().count(), 0, "no run was written down");
    assert!(serving.sessions().is_empty(), "no call started");

    let file = serving.write("roles-on.json", r#"{"implementer": {"provider": "claude", "login": "~/.claude-in"}}"#);
    let out = serving.run(workflow, &["--roles", &roles, "--roles-on", file.to_str().unwrap()]);
    assert_eq!(printed(&out), json!([{ "ok": true }, { "ok": true }]), "a signed-in login, of a role no call names: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_resume_runs_each_role_on_the_provider_it_first_ran_on_whatever_the_file_says_now() {
    let serving = serve(&two_providers(SLOW), &[]);
    let roles = serving.roles();
    let on = serving.write("roles-on.json", r#"{"reviewer": {"provider": "mock-b"}}"#);
    let workflow = "await agent('a', { agentType: 'reviewer' }); return await agent('b', { agentType: 'reviewer' })";
    let run = cut(&serving, workflow, &["--roles", &roles, "--roles-on", on.to_str().unwrap()]);
    std::fs::write(&on, r#"{"reviewer": {"provider": "mock"}}"#).unwrap();
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!({ "ok": true }), "{}", String::from_utf8_lossy(&out.stderr));
    let providers: Vec<Value> = serving.sessions().iter().map(|row| row["provider"].clone()).collect();
    assert_eq!(providers, [json!("mock-b"), json!("mock-b")]);
}

#[test]
fn a_workflow_that_fails_says_so_in_its_journal_and_a_resume_clears_it() {
    let serving = serve(ANSWERS, &[]);
    std::fs::write(serving.work().join("gate"), "").unwrap();
    let out = serving.run("const fs = await import('node:fs'); if (fs.existsSync('gate')) throw new Error('no prs'); return 'went on'", &[]);
    assert_eq!(out.status.code(), Some(1));
    let run = run_name(&out);
    let stopped = &serving.workflow(&run).unwrap()["stopped"];
    assert_eq!((&stopped["failed"], stopped["why"].as_str().is_some_and(|why| why.contains("no prs"))), (&json!(true), true), "{stopped}");

    // A resume refused before it began says why in the journal, and the run is still one that failed.
    let refused = serving.output(&["workflow", "resume", &run, "--forget", "agent-9"]);
    assert!(!refused.status.success());
    let stopped = &serving.workflow(&run).unwrap()["stopped"];
    assert_eq!((&stopped["failed"], stopped["why"].as_str().is_some_and(|why| why.contains("agent-9 is no call"))), (&json!(true), true), "{stopped}");

    std::fs::remove_file(serving.work().join("gate")).unwrap();
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!("went on"));
    let summary = serving.workflow(&run).unwrap();
    assert_eq!((&summary["stopped"], &summary["done"]), (&json!(null), &json!("went on")));
}

#[test]
fn a_runner_that_dies_stops_the_workflow_as_failed_in_its_journal_and_a_resume_goes_on() {
    let serving = serve(ANSWERS, &[]);
    std::fs::write(serving.work().join("gate"), "").unwrap();
    let out = serving.run("const fs = await import('node:fs'); if (fs.existsSync('gate')) process.exit(3); return 'went on'", &[]);
    assert_eq!(out.status.code(), Some(1));
    let run = run_name(&out);
    let stopped = &serving.workflow(&run).unwrap()["stopped"];
    assert_eq!((&stopped["failed"], stopped["why"].as_str().is_some_and(|why| why.contains("runner stopped before the workflow ended"))), (&json!(true), true), "{stopped}");

    std::fs::remove_file(serving.work().join("gate")).unwrap();
    let out = serving.output(&["workflow", "resume", &run]);
    assert_eq!(printed(&out), json!("went on"));
}

#[test]
fn a_call_carried_over_from_an_earlier_start_whose_session_someone_stopped_is_never_resumed() {
    let long = "{\"prompt\": null}\n{\"sleep\": 8000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(long, &[]);
    let script = serving.write("workflow.js", "return await agent('slow')");
    let mut host = serving.spawn(&["workflow", "run", script.to_str().unwrap(), "--provider", "mock"]);
    let session = serving.prompted();
    host.kill().unwrap();
    let run = run_name(&finished(host));

    // The resume follows the session, whose turn still runs, and then someone stops it.
    let resumed = serving.spawn(&["workflow", "resume", &run]);
    let started = Instant::now();
    while !serving.journal(&run).contains(&json!("resumed")) {
        assert!(started.elapsed() < Duration::from_secs(60), "the host never resumed");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(1500));
    serving.op(harness::api::Op::Close { session: session.clone() });
    let out = finished(resumed);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stderr.contains("was stopped before its work ended, so it is not carried on"), "{stderr}");
    assert!(!serving.events(&session).iter().any(|event| event["type"] == "prompted" && event["text"] == "carry on"), "the stopped agent was not told to carry on");
    assert_eq!(serving.sessions()[0]["running"], false);
    assert_eq!(serving.sessions().len(), 1, "nor asked again in a new session");
    assert!(!serving.journal(&run).iter().any(|record| record.get("end").is_some()));
}

#[test]
fn a_call_whose_session_someone_stopped_before_its_prompt_is_not_asked_again_in_a_new_session() {
    let slow = "{\"prompt\": null}\n{\"sleep\": 3000}\n{\"call\": {\"name\": \"result\", \"input\": {\"ok\": true}}}\n{\"end\": \"done\"}\n";
    let serving = serve(slow, &["--turn-limit", "1"]);
    let (mut host, _, waiting) = one_running_one_waiting(&serving);
    host.kill().unwrap();
    let run = run_name(&finished(host));
    serving.op(harness::api::Op::Close { session: waiting.clone() });

    let out = serving.output(&["workflow", "resume", &run]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && stderr.contains(&format!("session {waiting} was stopped before its work ended, so it is not carried on")), "{stderr}");
    assert_eq!(serving.sessions().len(), 2, "no session opened in its place");
}

#[test]
fn a_summary_with_answers_gives_each_agent_calls_answer_and_never_a_script_steps_output() {
    let serving = serve(ANSWERS, &[]);
    serving.script("say.sh", "echo printed");
    let out = serving.run("await script('say.sh', [], { label: 'say' }); return await agent('a', { label: 'ask' })", &[]);
    let run = run_name(&out);
    let summary = serving.workflow_with(&run, true).unwrap();
    let calls = summary["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls.iter().any(|call| call["kind"] == "agent" && call["answer"] == json!({ "ok": true })), "{calls:?}");
    assert!(calls.iter().filter(|call| call["kind"] != "agent").all(|call| call.get("answer").is_none()), "{calls:?}");
}
