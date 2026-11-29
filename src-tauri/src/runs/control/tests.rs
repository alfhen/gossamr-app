use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use super::*;
use crate::runs::cli::ShortId;
use crate::domain::{RefusedMode, RunFailure, RunSpec};
use crate::runs::failure::Failure;
use crate::runs::index::Entry;
use crate::runs::rig::{ready, working_on_the_second_account, Rig};
use crate::runs::testing::FakeCli;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gossamr-control-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn working() -> (Rig, Run) {
    let rig = ready().await;
    let run = rig.launched(1).await;
    rig.poll().await;
    let run = rig.get(&run).await;
    assert_eq!(run.state, RunState::Working);
    (rig, run)
}

#[tokio::test]
async fn stop_cancels_a_queued_run_and_is_refused_while_one_launches() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    let cancelled = rig.svc.stop(&queued.id).await.unwrap();
    assert_eq!((cancelled.state, cancelled.error.as_deref(), cancelled.short_id.is_none()), (RunState::Stopped, Some(NOT_STARTED), true));
    assert!(cancelled.ended_at.is_some());
    assert_eq!(rig.get(&queued).await.state, RunState::Stopped);
    assert!(rig.svc.start_now(&queued.id).await.is_err(), "a cancelled run never starts");
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty());
    let launching = rig.launched(2).await;
    assert_eq!(launching.state, RunState::Launching);
    assert!(rig.svc.stop(&launching.id).await.unwrap_err().to_string().contains("once it is working"));
    assert!(rig.cli.0.lock().unwrap().stops.is_empty());
}

#[tokio::test]
async fn stopping_a_run_waiting_for_a_slot_marks_it_stopped_without_asking_claude() {
    let rig = crate::runs::rig::ready_with(|s| s.with_cap(1)).await;
    let (running, ws) = rig.launched_in_workstream(1).await;
    let waiting = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws.clone()), ..rig.spec(2) }, Some(rig.fx.item("CA-1"))).await.unwrap();
    rig.svc.start_now(&waiting.id).await.unwrap();
    assert!(rig.get(&waiting).await.slot_wait_since.is_some());

    let stopped = rig.svc.stop(&waiting.id).await.unwrap();
    assert_eq!((stopped.state, stopped.error.as_deref(), stopped.slot_wait_since), (RunState::Stopped, Some(NOT_STARTED), None));
    assert!(stopped.ended_at.is_some());
    assert!(rig.cli.0.lock().unwrap().stops.is_empty(), "no CLI stop for a run with no session");
    assert_eq!(rig.get(&waiting).await.state, RunState::Stopped);
    assert_eq!(rig.run_actions(&ws).await, [("run_stopped".to_string(), Some(waiting.id.clone()), None)]);
    assert_eq!(rig.get(&running).await.state, RunState::Launching, "the running one goes on");
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "a stopped run never starts");

    let plain = rig.queued(3).await;
    let cancelled = rig.svc.stop(&plain.id).await.unwrap();
    assert_eq!((cancelled.state, cancelled.error.as_deref()), (RunState::Stopped, Some(NOT_STARTED)), "a queued run not waiting for a slot is cancelled the same way");
    assert!(rig.cli.0.lock().unwrap().stops.is_empty(), "and no CLI stop for it either");
}

#[tokio::test]
async fn stopping_a_working_run_stops_its_session_and_keeps_the_worktree() {
    let (rig, run) = working().await;
    let stopped = rig.svc.stop(&run.id).await.unwrap();
    assert_eq!((stopped.state, stopped.error), (RunState::Stopped, None));
    assert!(stopped.ended_at.is_some());
    assert_eq!(rig.cli.0.lock().unwrap().stops, [run.short_id.as_ref().unwrap().to_string()]);
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
    assert!(rig.svc.index.live().is_empty());
    assert!(rig.svc.stop(&run.id).await.unwrap_err().to_string().contains("nothing to stop"));
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::Stopped, "the tracker agrees");
}

#[tokio::test]
async fn stopping_a_workstream_run_is_recorded_in_its_audit_and_a_refused_stop_is_not() {
    let rig = ready().await;
    let (run, ws) = rig.launched_in_workstream(1).await;
    assert!(rig.svc.stop(&run.id).await.is_err(), "still launching");
    assert!(rig.run_actions(&ws).await.is_empty());
    rig.poll().await;
    rig.svc.stop(&run.id).await.unwrap();
    assert_eq!(rig.run_actions(&ws).await, [("run_stopped".to_string(), Some(run.id.clone()), None)]);
}

#[tokio::test]
async fn stopping_a_workstream_holds_it_and_stops_only_its_stoppable_runs() {
    let rig = ready().await;
    let (first, ws) = rig.launched_in_workstream(1).await;
    let (second, same) = rig.launched_in_workstream(2).await;
    assert_eq!(ws, same);
    let outside = rig.launched(3).await;
    rig.poll().await;
    let queued = rig.fx.core.queue_test_run(RunSpec { workstream: Some(ws.clone()), ..rig.spec(4) }, Some(rig.fx.item("CA-1"))).await.unwrap();
    assert_eq!(rig.get(&queued).await.state, RunState::Queued);

    let tally = rig.svc.stop_workstream(&rig.fx.scope, &ws).await.unwrap();
    assert_eq!(tally, StopAll { stopped: 2, failed: 0, waiting: 0 });
    let mut stops = rig.cli.0.lock().unwrap().stops.clone();
    stops.sort();
    let mut expected = [first.short_id.clone().unwrap().to_string(), second.short_id.clone().unwrap().to_string()];
    expected.sort();
    assert_eq!(stops, expected);
    assert_eq!((rig.get(&first).await.state, rig.get(&second).await.state), (RunState::Stopped, RunState::Stopped));
    assert_eq!(rig.get(&outside).await.state, RunState::Working, "a run outside the workstream goes on");
    assert_eq!(rig.get(&queued).await.state, RunState::Queued, "a queued one is left for the pause to keep");
    let view = rig.fx.core.workstream(&rig.fx.scope, &ws).await.unwrap().unwrap();
    assert_eq!(view.workstream.paused_reason, Some(crate::domain::workstream::PauseReason::Person));
    let events = rig.fx.core.workstream_events(&rig.fx.scope, &ws).await.unwrap();
    let paused: Vec<_> = events.iter().filter(|e| e.action == "paused").map(|e| (e.actor, e.detail.as_deref())).collect();
    assert_eq!(paused, [(Actor::Person, Some("person"))]);
    assert_eq!(rig.run_actions(&ws).await.iter().filter(|(a, _, _)| a == "run_stopped").count(), 2);

    assert_eq!(rig.svc.stop_workstream(&rig.fx.scope, &ws).await.unwrap(), StopAll::default(), "nothing is left to stop");
    assert!(rig.svc.stop_workstream(&rig.fx.scope, "nope").await.is_err());
}

#[tokio::test]
async fn a_run_waiting_on_the_person_can_be_stopped() {
    let (rig, run) = working().await;
    rig.session(&run, |e| {
        e.state = Some("blocked".into());
        e.pid = None;
    });
    rig.poll().await;
    assert_eq!(rig.get(&run).await.state, RunState::NeedsAnswer);
    assert_eq!(rig.svc.stop(&run.id).await.unwrap().state, RunState::Stopped);
}

fn other_account(run_id: &str, id: &str) -> Entry {
    Entry { run_id: run_id.into(), expected_worktree: format!("/elsewhere/{run_id}").into(), short_id: ShortId::parse(id), terminal: false, instance_id: "claude".into(), process: None }
}

#[tokio::test]
async fn stop_all_stops_only_runs_in_the_index_of_any_account_and_never_a_foreign_session() {
    let (rig, mine) = working().await;
    rig.cli.with(|s| {
        s.sessions.push(FakeCli::session("f0f0f0f0", Path::new("/tmp/foreign")));
        s.sessions.push(FakeCli::session("0ddba11e", Path::new("/elsewhere/other-1")));
    });
    rig.svc.index.record(other_account("other-1", "0ddba11e")).unwrap();

    let tally = rig.svc.stop_all().await.unwrap();
    assert_eq!(tally, StopAll { stopped: 2, failed: 0, waiting: 0 });
    let stops = rig.cli.0.lock().unwrap().stops.clone();
    let mut expected = vec![mine.short_id.as_ref().unwrap().to_string(), "0ddba11e".to_string()];
    expected.sort();
    let mut stops_sorted = stops.clone();
    stops_sorted.sort();
    assert_eq!(stops_sorted, expected);
    assert!(!stops.contains(&"f0f0f0f0".to_string()));
    assert_eq!(rig.get(&mine).await.state, RunState::Stopped);
    assert!(rig.svc.index.live().is_empty());
    let sessions = rig.cli.0.lock().unwrap().sessions.clone();
    let foreign = sessions.iter().find(|e| e.id.as_deref() == Some("f0f0f0f0")).unwrap();
    assert_eq!(foreign.state.as_deref(), Some("working"));
}

#[tokio::test]
async fn stop_all_counts_what_it_could_not_stop_and_skips_finished_runs() {
    let rig = ready().await;
    let launching = rig.launched(1).await;
    let (working_run, done_run) = (rig.launched(2).await, rig.launched(3).await);
    rig.session(&working_run, |_| {});
    rig.set(&working_run, |r| r.state = RunState::Working).await;
    rig.set(&done_run, |r| r.state = RunState::Done).await;
    rig.svc.index.record(other_account("other-no-id", "00000000")).unwrap();
    rig.svc.index.record(Entry { short_id: None, ..other_account("other-unlaunched", "00000000") }).unwrap();

    let tally = rig.svc.stop_all().await.unwrap();
    assert_eq!(tally, StopAll { stopped: 2, failed: 2, waiting: 0 }, "the launching run and the unlaunched one count as failed");
    assert_eq!(rig.get(&launching).await.state, RunState::Launching);
    assert_eq!(rig.get(&done_run).await.state, RunState::Done);
    assert!(!rig.svc.index.live().iter().any(|e| e.run_id == done_run.id));
}

#[tokio::test]
async fn stop_all_records_each_stop_in_the_run_s_workstream_as_the_person_s() {
    let rig = ready().await;
    let (run, ws) = rig.launched_in_workstream(1).await;
    rig.poll().await;
    rig.svc.stop_all().await.unwrap();
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
    assert_eq!(rig.run_actions(&ws).await, [("run_stopped".to_string(), Some(run.id.clone()), None)]);
}

#[tokio::test]
async fn stop_all_stops_the_runs_waiting_for_a_slot_so_none_takes_a_freed_one() {
    let rig = crate::runs::rig::ready_with(|s| s.with_cap(1)).await;
    let running = rig.launched(1).await;
    rig.poll().await;
    let (loose, plain) = (rig.queued(2).await, rig.queued(4).await);
    rig.svc.start_now(&loose.id).await.unwrap();
    let (in_ws, ws) = rig.launched_in_workstream(3).await;
    for waiting in [&loose, &in_ws] {
        assert!(rig.get(waiting).await.slot_wait_since.is_some(), "{} waits for a slot", waiting.id);
    }
    let launches = rig.cli.launches();

    let tally = rig.svc.stop_all().await.unwrap();
    assert_eq!((tally.stopped, tally.waiting), (1, 2), "{tally:?}");
    assert_eq!(rig.get(&running).await.state, RunState::Stopped);
    for waiting in [&loose, &in_ws] {
        let run = rig.get(waiting).await;
        assert_eq!((run.state, run.error.as_deref(), run.slot_wait_since), (RunState::Stopped, Some(NOT_STARTED), None), "{}", run.id);
    }
    assert!(rig.svc.launch_waiting().await.unwrap().is_empty(), "nothing is left to take the freed slot");
    rig.poll().await;
    assert_eq!(rig.cli.launches(), launches, "Stop all launched nothing");
    assert_eq!(rig.get(&plain).await.state, RunState::Queued, "a queued run not waiting for a slot doesn't start on its own, so it is left");
    assert!(rig.run_actions(&ws).await.iter().any(|(a, run, _)| a == "run_stopped" && run.as_deref() == Some(in_ws.id.as_str())));
}

fn attach_words(id: &ShortId) -> Vec<String> {
    vec!["attach".into(), id.to_string()]
}

fn ids() -> (ShortId, PathBuf) {
    (ShortId::parse("1a2b3c4d").unwrap(), PathBuf::from("/opt/fake/bin/claude"))
}

#[test]
fn the_attach_file_is_exactly_three_lines_and_private() {
    let dir = tmp("attach-file");
    let (id, claude) = ids();
    let worktree = Path::new("/Users/me/My Code/webshop/.claude/worktrees/ce-1-fix-cart-0a1b");
    let file = write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    assert_eq!(file.parent(), Some(dir.as_path()));
    let name = file.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("1a2b3c4d-") && name.ends_with(".command"), "{name}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#!/bin/zsh\ncd '/Users/me/My Code/webshop/.claude/worktrees/ce-1-fix-cart-0a1b'\nexec '/opt/fake/bin/claude' attach 1a2b3c4d\n"
    );
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fix_file_clears_the_gh_overrides_before_it_runs_the_command() {
    let dir = tmp("fix-file");
    let file = write_fix_file(&dir, "gh auth login -h github.com").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "#!/bin/zsh\nunset GH_TOKEN GITHUB_TOKEN GH_HOST\ngh auth login -h github.com\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_path_that_could_reach_the_shell_is_refused_and_nothing_is_written() {
    let dir = tmp("attach-hostile");
    let (id, claude) = ids();
    for bad in [
        "/work/it's",
        "/work/line\nbreak",
        "/work/carriage\rreturn",
        "/work/nul\0byte",
        "/work/tab\there",
        "relative/path",
        "",
        "/work/'; touch /tmp/pwned; echo '",
        "/work/esc\u{1b}[31m",
    ] {
        let refused = write_attach_file(&dir, None, &claude, Path::new(bad), &attach_words(&id));
        assert!(refused.is_err(), "{bad:?}");
        let refused = write_attach_file(&dir, None, Path::new(bad), Path::new("/work/ok"), &attach_words(&id));
        assert!(refused.is_err(), "{bad:?} as the claude path");
    }
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()));
}

#[test]
fn spaces_dollars_and_backticks_stay_inert_inside_single_quotes() {
    let dir = tmp("attach-inert");
    let (id, claude) = ids();
    let worktree = "/work/with space/$(touch /tmp/pwned)/`id`/${HOME}/a\"b/c\\d";
    let file = write_attach_file(&dir, None, &claude, Path::new(worktree), &attach_words(&id)).unwrap();
    let script = std::fs::read_to_string(&file).unwrap();
    assert_eq!(script.lines().nth(1).unwrap(), format!("cd '{worktree}'"));

    // The shell reads the quoted text back as the same path and runs nothing in it.
    let echoed = std::process::Command::new("/bin/zsh").arg("-c").arg(format!("printf %s '{worktree}'")).output().unwrap();
    assert_eq!(String::from_utf8(echoed.stdout).unwrap(), worktree);
    assert!(!Path::new("/tmp/pwned").exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_session_id_that_is_not_eight_hex_never_gets_a_file() {
    // The type refuses it first; the writer checks again, so a loosened type couldn't let one through.
    for bad in ["../../x", "1A2B3C4D", "1a2b3c4", "1a2b3c4d; ls"] {
        assert!(ShortId::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn terminal_is_opened_with_the_file_as_its_own_argument() {
    let file = Path::new("/data/attach/1a2b3c4d.command");
    assert_eq!(open_args(file, TerminalChoice::Terminal), [OsString::from("-a"), "Terminal".into(), file.as_os_str().to_owned()]);
}

#[tokio::test]
async fn attach_writes_the_file_for_the_stored_run_and_opens_it() {
    let (rig, run) = working().await;
    rig.svc.attach(&run.id).await.unwrap();
    let opened = rig.opened.0.lock().unwrap().clone();
    let [expected] = opened.as_slice() else { panic!("{opened:?}") };
    assert_eq!(expected.parent(), Some(rig.fx.core.data_dir().join("attach").as_path()));
    assert!(expected.file_name().unwrap().to_str().unwrap().starts_with(&format!("{}-", run.short_id.as_ref().unwrap())));
    let script = std::fs::read_to_string(expected).unwrap();
    assert_eq!(script, format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude' attach {}\n", run.expected_worktree.display(), run.short_id.as_ref().unwrap()));
}

#[tokio::test]
async fn a_fix_opens_in_the_terminal_the_person_chose_from_a_private_script_with_no_apple_events() {
    let rig = ready().await;
    rig.svc.set_settings(crate::config::AgentSettings { terminal: TerminalChoice::ITerm, ..Default::default() }).unwrap();
    rig.svc.open_fix("gh auth login -h github.com").unwrap();
    let opened = rig.opened.0.lock().unwrap().clone();
    assert_eq!(*rig.opened.1.lock().unwrap(), [TerminalChoice::ITerm]);
    assert_eq!(opened.len(), 1);
    assert_eq!(std::fs::read_to_string(&opened[0]).unwrap(), "#!/bin/zsh\nunset GH_TOKEN GITHUB_TOKEN GH_HOST\ngh auth login -h github.com\n");
    assert_eq!(std::fs::metadata(&opened[0]).unwrap().permissions().mode() & 0o777, 0o700);
}

#[tokio::test]
async fn a_fix_with_anything_but_plain_words_is_never_written_or_opened() {
    let rig = ready().await;
    for bad in ["", "  ", "gh auth login -h x; rm -rf ~", "gh auth login -h $(id)", "gh auth login -h `id`", "gh -h 'x'", "gh\nrm x", "gh auth login -h a|b", "gh auth login -h a&b", "gh -h a>b"] {
        assert!(rig.svc.open_fix(bad).is_err(), "{bad:?}");
    }
    assert!(rig.opened.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn attach_refuses_a_run_without_a_session_or_with_a_hostile_stored_path() {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    assert!(rig.svc.attach(&queued.id).await.unwrap_err().to_string().contains("no session"));
    let run = rig.launched(2).await;
    rig.set(&run, |r| r.expected_worktree = PathBuf::from("/work/it's; rm -rf ~")).await;
    assert!(rig.svc.attach(&run.id).await.is_err());
    assert!(rig.opened.0.lock().unwrap().is_empty());
    assert!(rig.svc.attach("no-such-run").await.is_err());
}

#[test]
fn old_attach_files_are_removed_and_recent_ones_and_other_files_stay() {
    let dir = tmp("attach-clean");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["old.command", "new.command", "notes.txt"] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60);
    for name in ["old.command", "notes.txt"] {
        std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(long_ago).unwrap();
    }
    clean_attach_dir(&dir, Duration::from_secs(24 * 60 * 60));
    assert!(!dir.join("old.command").exists());
    assert!(dir.join("new.command").exists() && dir.join("notes.txt").exists());
    clean_attach_dir(&dir.join("missing"), Duration::ZERO);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn disk_counts_the_runs_own_job_folder_only() {
    let (rig, run) = working().await;
    let jobs = rig.fx.dir.join("claude-config/jobs");
    let mine = jobs.join(run.short_id.as_ref().unwrap().as_str());
    std::fs::create_dir_all(mine.join("tmp/deep")).unwrap();
    std::fs::write(mine.join("state.json"), vec![0u8; 1_000]).unwrap();
    std::fs::write(mine.join("tmp/deep/big"), vec![0u8; 24_000]).unwrap();
    std::fs::create_dir_all(jobs.join("someone-else")).unwrap();
    std::fs::write(jobs.join("someone-else/huge"), vec![0u8; 500_000]).unwrap();
    std::os::unix::fs::symlink(jobs.join("someone-else"), mine.join("link")).unwrap();
    assert_eq!(rig.svc.disk(&run.id).await.unwrap(), 25_000);
}

#[test]
fn the_disk_count_stops_at_its_time_limit_on_a_large_tree() {
    let dir = tmp("disk-big");
    for d in 0..40 {
        let sub = dir.join(format!("d{d}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..50 {
            std::fs::write(sub.join(format!("f{f}")), [0u8; 10]).unwrap();
        }
    }
    assert_eq!(size_within(&dir, Duration::from_secs(10)), 20_000);
    let started = std::time::Instant::now();
    let partial = size_within(&dir, Duration::ZERO);
    assert!(partial < 20_000 && started.elapsed() < Duration::from_secs(1));
    assert_eq!(size_within(&dir.join("missing"), Duration::from_secs(1)), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn keep_running_counts_live_runs_of_every_account() {
    let (rig, _run) = working().await;
    rig.svc.index.record(other_account("other-1", "0ddba11e")).unwrap();
    assert_eq!(rig.svc.keep_running(), 2);
    rig.svc.stop_all().await.unwrap();
    assert_eq!(rig.svc.keep_running(), 0);
}

fn home(tag: &str) -> PathBuf {
    let home = tmp(&format!("home-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    home.canonicalize().unwrap()
}

fn clone_in(home: &Path, name: &str) -> PathBuf {
    let clone = home.join(name);
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    clone.canonicalize().unwrap()
}

#[test]
fn the_trust_and_sign_in_files_are_exactly_three_lines_named_by_a_digest_and_private() {
    let (dir, home) = (tmp("trust-file"), home("file"));
    let clone = clone_in(&home, "My Code");
    let claude = Path::new("/opt/fake/bin/claude");
    let script = format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude'\n", clone.display());
    for (purpose, prefix) in [(Purpose::Trust, "trust-"), (Purpose::SignIn, "signin-")] {
        let file = write_claude_file(&dir, None, purpose, claude, &[], &clone, Some(&home)).unwrap();
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        let digest = name.strip_prefix(prefix).and_then(|n| n.strip_suffix(".command")).unwrap();
        assert!(digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), script);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(write_claude_file(&dir, None, purpose, claude, &[], &clone, Some(&home)).unwrap(), file, "writing again replaces it");
    }
    assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn zsh_reads_a_hostile_but_quotable_folder_back_as_the_same_path_and_runs_nothing_in_it() {
    let (dir, home) = (tmp("trust-zsh"), home("zsh"));
    let clone = clone_in(&home, "with space/$(touch pwned)/`id`/${HOME}/a\"b/c\\d/*?[x]");
    let bin = home.join("fake-claude");
    std::fs::write(&bin, "#!/bin/zsh\nprint -rn -- \"$PWD|$#\" > \"$GOSSAMR_OUT\"\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = write_claude_file(&dir, None, Purpose::Trust, &bin, &[], &clone, Some(&home)).unwrap();

    let out = home.join("out.txt");
    let status = std::process::Command::new("/bin/zsh").arg(&file).env("GOSSAMR_OUT", &out).status().unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("{}|0", clone.display()), "claude runs in the folder with no arguments");
    assert!(!clone.join("pwned").exists() && !Path::new("pwned").exists());
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_folder_that_is_not_a_plain_clone_inside_home_gets_no_file() {
    let (dir, home) = (tmp("trust-refuse"), home("refuse"));
    let outside = tmp("trust-outside");
    std::fs::create_dir_all(outside.join("repo/.git")).unwrap();
    let outside = outside.canonicalize().unwrap().join("repo");
    let real = clone_in(&home, "real");
    std::os::unix::fs::symlink(&real, home.join("link")).unwrap();
    std::fs::create_dir_all(home.join("plain")).unwrap();
    let quoted = clone_in(&home, "it's");
    let newline = clone_in(&home, "line\nbreak");
    let escape = clone_in(&home, "esc\u{1b}[31m");
    let claude = Path::new("/opt/fake/bin/claude");
    let cases: [(&Path, &str); 9] = [
        (&quoted, "a single quote"),
        (&newline, "a newline"),
        (&escape, "a control character"),
        (&outside, "outside home"),
        (&home, "home itself"),
        (&home.join("link"), "a symlink"),
        (&home.join("plain"), "not a clone"),
        (&home.join("missing"), "missing"),
        (Path::new("relative/path"), "relative"),
    ];
    for (folder, why) in cases {
        assert!(write_claude_file(&dir, None, Purpose::Trust, claude, &[], folder, Some(&home)).is_err(), "{why}");
    }
    assert!(write_claude_file(&dir, None, Purpose::Trust, claude, &[], &real, None).is_err(), "no home to compare with");
    assert!(write_claude_file(&dir, None, Purpose::Trust, Path::new("/opt/it's/claude"), &[], &real, Some(&home)).is_err(), "a hostile claude path");
    assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none(), "nothing was written");
    let _ = std::fs::remove_dir_all(outside.parent().unwrap());
    let _ = std::fs::remove_dir_all(home);
}

async fn untrusted() -> (Rig, Run) {
    let rig = ready().await;
    rig.cli.with(|s| s.outcome = crate::runs::testing::Outcome::Untrusted);
    let run = rig.queued(1).await;
    rig.svc.start_now(&run.id).await.unwrap();
    let run = rig.get(&run).await;
    assert_eq!((run.state, run.failure.clone()), (RunState::Failed, Some(RunFailure::UntrustedFolder { path: rig.clone.clone() })));
    (rig, run)
}

fn nothing_opened(rig: &Rig) {
    assert!(rig.opened.0.lock().unwrap().is_empty());
    assert!(!rig.fx.core.data_dir().join("attach").exists() || std::fs::read_dir(rig.fx.core.data_dir().join("attach")).unwrap().next().is_none());
}

#[tokio::test]
async fn trusting_a_folder_opens_terminal_in_the_clone_of_the_stored_run_with_plain_claude() {
    let (rig, run) = untrusted().await;
    rig.svc.open_claude(&run.id, Purpose::Trust).await.unwrap();
    let opened = rig.opened.0.lock().unwrap().clone();
    assert_eq!(opened.len(), 1);
    assert!(opened[0].starts_with(rig.fx.core.data_dir().join("attach")));
    assert_eq!(std::fs::read_to_string(&opened[0]).unwrap(), format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude'\n", rig.clone.display()));
    assert_eq!(rig.get(&run).await, run, "opening Terminal changes nothing about the run");
    assert!(rig.svc.open_claude(&run.id, Purpose::SignIn).await.is_err(), "this run isn't about signing in");
}

#[tokio::test]
async fn a_permission_mode_claude_refuses_is_reported_in_its_words_and_opens_claude_in_that_mode_in_terminal() {
    let rig = ready().await;
    rig.cli.with(|s| s.outcome = crate::runs::testing::Outcome::AutoRefused);
    let run = rig.queued(1).await;
    rig.svc.start_now(&run.id).await.unwrap();
    let run = rig.get(&run).await;
    let said = "--bg with auto mode requires opting in first. Run `claude --permission-mode auto` once interactively.";
    assert_eq!((run.state, run.failure.clone(), run.error.as_deref()), (RunState::Failed, Some(RunFailure::ModeRefused { mode: RefusedMode::Auto }), Some(said)));

    assert!(rig.svc.open_claude(&run.id, Purpose::Trust).await.is_err() && rig.svc.open_claude(&run.id, Purpose::Mode(RefusedMode::Bypass)).await.is_err());
    nothing_opened(&rig);
    rig.svc.open_claude(&run.id, Purpose::Mode(RefusedMode::Auto)).await.unwrap();
    let opened = rig.opened.0.lock().unwrap().clone();
    assert_eq!(std::fs::read_to_string(&opened[0]).unwrap(), format!("#!/bin/zsh\ncd '{}'\nexec '/opt/fake/bin/claude' --permission-mode auto\n", rig.clone.display()));
    assert_eq!(rig.get(&run).await, run, "opening Terminal changes nothing about the run");
}

#[tokio::test]
async fn trusting_is_refused_unless_the_run_failed_because_the_folder_is_untrusted() {
    let rig = ready().await;
    let untrusted = RunFailure::UntrustedFolder { path: rig.clone.clone() };
    let mut n = 0;
    let mut run_in = |state: RunState, failure: Option<RunFailure>| {
        n += 1;
        (rig.queued(n), state, failure)
    };
    let cases = [
        run_in(RunState::Queued, Some(untrusted.clone())),
        run_in(RunState::Launching, Some(untrusted.clone())),
        run_in(RunState::Working, Some(untrusted.clone())),
        run_in(RunState::Done, Some(untrusted.clone())),
        run_in(RunState::Stopped, Some(untrusted.clone())),
        run_in(RunState::Failed, None),
        run_in(RunState::Failed, Some(RunFailure::Other)),
        run_in(RunState::Failed, Some(RunFailure::NotSignedIn)),
        run_in(RunState::Failed, Some(RunFailure::ClaudeMissing)),
        run_in(RunState::Failed, Some(RunFailure::NoClone)),
        run_in(RunState::Failed, Some(RunFailure::CapReached)),
        run_in(RunState::Failed, Some(RunFailure::ModeRefused { mode: RefusedMode::Auto })),
    ];
    for (run, state, failure) in cases {
        let run = rig.set(&run.await, |r| {
            r.state = state;
            r.failure = failure.clone();
        }).await;
        assert!(rig.svc.open_claude(&run.id, Purpose::Trust).await.is_err(), "{state:?} {failure:?}");
        let may_sign_in = state == RunState::Failed && failure == Some(RunFailure::NotSignedIn);
        assert_eq!(rig.svc.open_claude(&run.id, Purpose::SignIn).await.is_ok(), may_sign_in, "{state:?} {failure:?}");
    }
    assert!(rig.svc.open_claude("no-such-run", Purpose::Trust).await.is_err());
    assert_eq!(rig.opened.0.lock().unwrap().len(), 1, "only the one sign-in for a run that needs it");
}

#[tokio::test]
async fn the_folder_comes_from_the_stored_spec_and_a_hostile_one_is_refused() {
    let (rig, run) = untrusted().await;
    let home = rig.fx.home.canonicalize().unwrap();
    let outside = tmp("trust-svc-outside");
    std::fs::create_dir_all(outside.join(".git")).unwrap();
    let link = home.join("link");
    std::os::unix::fs::symlink(&rig.clone, &link).unwrap();
    std::fs::create_dir_all(home.join("not-a-clone")).unwrap();
    let quoted = clone_in(&home, "it's; rm -rf ~");
    for bad in [outside.canonicalize().unwrap(), link, home.join("not-a-clone"), quoted, home.join("gone"), PathBuf::from("relative")] {
        rig.set(&run, |r| r.spec.clone_path = bad.clone()).await;
        let refused = rig.svc.open_claude(&run.id, Purpose::Trust).await;
        assert!(refused.is_err(), "{}", bad.display());
    }
    nothing_opened(&rig);
    let _ = std::fs::remove_dir_all(outside);
}

#[tokio::test]
async fn nothing_opens_when_agents_are_off() {
    let (rig, run) = untrusted().await;
    let off = RunService::new(rig.fx.core.clone(), Arc::new(crate::runs::toolchain::FixedToolchain(Err(crate::runs::toolchain::ToolchainError::NoEnvironment("agents are off".into())))), crate::runs::index::RunIndex::load(&tmp("off-trust")), Arc::new(|_| {}));
    assert!(off.open_claude(&run.id, Purpose::Trust).await.is_err());
}

#[test]
fn iterm_is_opened_the_same_way_with_its_own_name() {
    let file = Path::new("/data/attach/1a2b3c4d.command");
    assert_eq!(open_args(file, TerminalChoice::ITerm), [OsString::from("-a"), "iTerm".into(), file.as_os_str().to_owned()]);
}

#[tokio::test]
async fn attach_opens_the_terminal_the_person_chose() {
    let (rig, run) = working().await;
    rig.svc.attach(&run.id).await.unwrap();
    rig.svc.set_settings(crate::config::AgentSettings { terminal: TerminalChoice::ITerm, ..Default::default() }).unwrap();
    rig.svc.attach(&run.id).await.unwrap();
    assert_eq!(*rig.opened.1.lock().unwrap(), [TerminalChoice::Terminal, TerminalChoice::ITerm]);
}

#[tokio::test]
async fn a_run_of_a_connection_that_was_turned_off_can_still_be_seen_and_stopped() {
    let (rig, run, second) = working_on_the_second_account().await;
    rig.fx.core.set_instance_enabled("jira_2", false).await.unwrap();
    let listed = rig.fx.core.runs_list(&RunQuery::default()).await.unwrap();
    assert_eq!(listed.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), [run.id.as_str()]);

    let stopped = rig.svc.stop(&run.id).await.unwrap();
    assert_eq!((stopped.state, stopped.connection_id), (RunState::Stopped, second.connection_id));
    assert_eq!(rig.cli.0.lock().unwrap().stops.len(), 1);
    assert_eq!(rig.get(&run).await.state, RunState::Stopped);
}

fn folder_login() -> crate::runs::provider_env::ProviderEnv {
    login_in(crate::connections::Driver::Claude, "/Users/me/.claude-work")
}

fn login_in(driver: crate::connections::Driver, folder: &str) -> crate::runs::provider_env::ProviderEnv {
    use crate::connections::{ProviderConfig, ProviderInstance};
    use crate::runs::provider_env::{states, ProviderState};
    use crate::runs::provider_folder::Places;
    let instance = ProviderInstance {
        id: "claude_2".into(),
        driver,
        display_name: "Claude personal".into(),
        enabled: true,
        config: ProviderConfig { config_dir: Some(folder.into()), ..Default::default() },
        extra: Default::default(),
    };
    let places = Places { home: Some(Path::new("/Users/me")), data_dir: Path::new("/Users/me/data") };
    match states(&[instance.login()], &places, Some(&crate::runs::env::RunEnv::from_pairs([("PATH", "/bin")]))).remove(0).1 {
        ProviderState::Ready(login) => login,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_script_for_an_instance_with_a_folder_removes_the_other_logins_and_sets_the_folder_before_anything_runs() {
    let dir = tmp("login-lines");
    let (id, claude) = ids();
    let login = folder_login();
    let attach = std::fs::read_to_string(write_attach_file(&dir, Some(&login), &claude, Path::new("/work/ok"), &attach_words(&id)).unwrap()).unwrap();
    let lines: Vec<_> = attach.lines().collect();
    assert_eq!(lines[0], "#!/bin/zsh");
    let unset: Vec<_> = lines[1].strip_prefix("unset ").expect("an unset line").split(' ').collect();
    assert_eq!(unset, crate::connections::Driver::Claude.login_variables()[1..], "every login variable but the folder's");
    assert_eq!(lines[2..], ["export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'", "cd '/work/ok'", "exec '/opt/fake/bin/claude' attach 1a2b3c4d"]);

    let home = dir.join("home");
    let clone = clone_in(&home, "webshop");
    let trust = std::fs::read_to_string(write_claude_file(&dir, Some(&login), Purpose::Trust, &claude, &[], &clone, Some(&home)).unwrap()).unwrap();
    assert!(trust.starts_with(&format!("#!/bin/zsh\n{}\nexport CLAUDE_CONFIG_DIR='/Users/me/.claude-work'\ncd '", lines[1])), "{trust}");
    assert!(trust.ends_with("exec '/opt/fake/bin/claude'\n"), "{trust}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The rig's toolchain, as the instance `folder_login` describes.
struct AsFolderInstance(Arc<dyn crate::runs::toolchain::ToolchainSource>);

#[async_trait::async_trait]
impl crate::runs::toolchain::ToolchainSource for AsFolderInstance {
    async fn get(&self) -> std::result::Result<Toolchain, crate::runs::toolchain::ToolchainError> {
        let tc = self.0.get().await?;
        let (id, name) = (tc.instance_id.clone(), tc.instance_name.clone());
        Ok(tc.into_instance(&id, &name, Some(folder_login())))
    }

    async fn for_instance(&self, _: &str) -> std::result::Result<Toolchain, crate::runs::toolchain::ToolchainError> {
        self.get().await
    }
}

#[tokio::test]
async fn terminal_opens_as_the_login_of_the_toolchain_the_run_goes_through() {
    let rig = crate::runs::rig::ready_with(|mut svc| {
        svc.tools = Arc::new(AsFolderInstance(svc.tools.clone()));
        svc
    })
    .await;
    let run = rig.launched(1).await;
    rig.poll().await;
    rig.svc.attach(&run.id).await.unwrap();
    let file = rig.opened.0.lock().unwrap().last().cloned().unwrap();
    let script = std::fs::read_to_string(file).unwrap();
    assert!(script.contains("export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'\ncd '"), "{script}");
}

#[test]
fn the_same_clone_opened_as_two_instances_gets_two_files_so_one_cannot_replace_the_other() {
    let (dir, home) = (tmp("two-logins"), home("two-logins"));
    let clone = clone_in(&home, "webshop");
    let (id, claude) = ids();
    let login = folder_login();
    for purpose in [Purpose::Trust, Purpose::SignIn, Purpose::Mode(RefusedMode::Auto)] {
        let plain = write_claude_file(&dir, None, purpose, &claude, &[], &clone, Some(&home)).unwrap();
        let personal = write_claude_file(&dir, Some(&login), purpose, &claude, &[], &clone, Some(&home)).unwrap();
        assert_ne!(plain, personal, "{purpose:?}");
        assert!(!std::fs::read_to_string(&plain).unwrap().contains("CLAUDE_CONFIG_DIR"));
        assert!(std::fs::read_to_string(&personal).unwrap().contains("export CLAUDE_CONFIG_DIR="));
    }
    let worktree = Path::new("/work/ok");
    let plain = write_attach_file(&dir, None, &claude, worktree, &attach_words(&id)).unwrap();
    let personal = write_attach_file(&dir, Some(&login), &claude, worktree, &attach_words(&id)).unwrap();
    assert_ne!(plain, personal, "two daemons can hand out the same short id");
    assert!(!std::fs::read_to_string(&plain).unwrap().contains("CLAUDE_CONFIG_DIR"));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn a_failed_call_as_an_instance_with_a_folder_says_so_and_one_without_does_not() {
    let plain = Toolchain::new(Arc::new(FakeCli::new()), Arc::new(crate::runs::env::RunEnv::from_pairs([("PATH", "/bin")])));
    let personal = plain.clone().into_instance("claude", "Claude personal", Some(folder_login()));
    let folder = Path::new("/Users/me/Code/webshop");
    let untrusted = || crate::runs::cli::CliError::Failed { code: Some(1), stderr: "Workspace not trusted".into() };
    assert!(matches!(Failure::from_cli(untrusted(), folder, &plain.instance_name, plain.has_own_folder()), Failure::NeedsTrust { own_folder: false, .. }));
    assert!(matches!(Failure::from_cli(untrusted(), folder, &personal.instance_name, personal.has_own_folder()), Failure::NeedsTrust { own_folder: true, .. }));
    assert!(personal.has_own_folder() && !plain.has_own_folder());
}

#[test]
fn the_sign_in_script_of_an_instance_with_a_folder_removes_the_other_logins_sets_the_folder_and_runs_the_drivers_login() {
    use crate::connections::Driver;
    let dir = tmp("signin-folder");
    let claude = write_provider_signin(&dir, Driver::Claude, Path::new("/opt/fake/bin/claude"), Some(&folder_login())).unwrap();
    let text = std::fs::read_to_string(&claude).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], "#!/bin/zsh");
    assert_eq!(lines[1], format!("unset {}", Driver::Claude.login_variables()[1..].join(" ")));
    assert_eq!(lines[2..], ["export CLAUDE_CONFIG_DIR='/Users/me/.claude-work'", "exec '/opt/fake/bin/claude' auth login"]);

    let codex = write_provider_signin(&dir, Driver::Codex, Path::new("/opt/fake/bin/codex"), Some(&login_in(Driver::Codex, "/Users/me/.codex-work"))).unwrap();
    assert_eq!(
        std::fs::read_to_string(codex).unwrap(),
        "#!/bin/zsh\nunset CODEX_API_KEY OPENAI_API_KEY OPENAI_BASE_URL\nexport CODEX_HOME='/Users/me/.codex-work'\nexec '/opt/fake/bin/codex' login\n"
    );
    let name = claude.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(name.starts_with("provider-signin-") && name.ends_with(".command") && name.len() == "provider-signin-.command".len() + 16, "{name}");
    assert_eq!(std::fs::metadata(&claude).unwrap().permissions().mode() & 0o777, 0o700);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_sign_in_script_of_an_instance_without_a_folder_is_only_the_exec_line() {
    use crate::connections::Driver;
    let dir = tmp("signin-plain");
    for (driver, binary, line) in [(Driver::Claude, "/opt/fake/bin/claude", "exec '/opt/fake/bin/claude' auth login"), (Driver::Codex, "/opt/fake/bin/codex", "exec '/opt/fake/bin/codex' login"), (Driver::Gemini, "/opt/fake/bin/agy", "exec '/opt/fake/bin/agy'")] {
        let file = write_provider_signin(&dir, driver, Path::new(binary), None).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), format!("#!/bin/zsh\n{line}\n"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_sign_in_script_is_refused_for_a_binary_path_that_could_break_out_of_its_quotes() {
    use crate::connections::Driver;
    let dir = tmp("signin-hostile");
    for binary in ["/opt/it's/claude", "/opt/a\nb/claude", "relative/claude"] {
        assert!(write_provider_signin(&dir, Driver::Claude, Path::new(binary), None).is_err(), "{binary:?}");
    }
    assert!(!dir.exists() || std::fs::read_dir(&dir).unwrap().next().is_none(), "no file was written");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn zsh_runs_the_sign_in_script_with_the_folder_set_and_the_shells_keys_gone() {
    use crate::connections::Driver;
    let (dir, home) = (tmp("signin-zsh"), home("signin-zsh"));
    let bin = home.join("fake claude");
    std::fs::write(&bin, "#!/bin/zsh\nprint -rn -- \"$CLAUDE_CONFIG_DIR|${ANTHROPIC_API_KEY-unset}|$*\" > \"$GOSSAMR_OUT\"\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let out = home.join("out.txt");
    let run = |login: Option<&crate::runs::provider_env::ProviderEnv>| {
        let file = write_provider_signin(&dir, Driver::Claude, &bin, login).unwrap();
        let status = std::process::Command::new("/bin/zsh").arg(&file).env("GOSSAMR_OUT", &out).env("ANTHROPIC_API_KEY", "sk-shell").env("CLAUDE_CONFIG_DIR", "/shell/folder").status().unwrap();
        assert!(status.success());
        std::fs::read_to_string(&out).unwrap()
    };
    assert_eq!(run(Some(&folder_login())), "/Users/me/.claude-work|unset|auth login");
    assert_eq!(run(None), "/shell/folder|sk-shell|auth login", "without a folder Terminal's own environment picks the login");
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(home);
}

#[tokio::test]
async fn opening_a_providers_sign_in_writes_its_script_and_opens_it_in_terminal() {
    use crate::config::AppConfig;
    use crate::runs::env::ShellCapture;
    let dir = tmp("signin-open");
    std::fs::create_dir_all(&dir).unwrap();
    let shell = dir.join("fakeshell");
    std::fs::write(&shell, "#!/bin/sh\nprintf '\\0GOSSAMR_ENV_BEGIN\\0PATH=/usr/bin:/bin\\0'\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let rig = crate::runs::rig::ready_on(crate::inbox::testing::fixture_with_shell(ShellCapture::with_shell(&shell.display().to_string())).await, |s| s).await;
    let claude = rig.fx.home.join(".local/bin/claude");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(&claude, "#!/bin/sh\n[ \"$1\" = \"--version\" ] && { echo '2.1.316 (Claude Code)'; exit 0; }\necho '{\"loggedIn\":false}'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    AppConfig::update(&rig.fx.core.data_dir(), |config| config.providers = vec![crate::connections::default_claude()]).unwrap();

    assert!(rig.svc.open_provider_signin("claude").await.is_err(), "not checked yet");
    rig.fx.core.probe_providers(crate::inbox::Probe::Launch).await;
    rig.svc.open_provider_signin("claude").await.unwrap();
    let file = rig.opened.0.lock().unwrap().last().cloned().unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), format!("#!/bin/zsh\nexec '{}' auth login\n", claude.display()));
    assert!(rig.svc.open_provider_signin("github").await.is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn stopping_a_run_on_the_second_login_calls_only_that_logins_claude() {
    let rig = ready().await;
    let (svc, second, run) = crate::runs::rig::working_on_second_login(&rig, false).await;

    let stopped = svc.stop_as(&run.id, Actor::Person).await.unwrap();
    assert_eq!(stopped.state, RunState::Stopped);
    assert_eq!(second.0.lock().unwrap().stops, ["abc12345"]);
    assert!(rig.cli.0.lock().unwrap().stops.is_empty());
}

#[tokio::test]
async fn a_run_on_a_login_that_is_off_can_still_be_stopped() {
    let rig = ready().await;
    let (svc, second, run) = crate::runs::rig::working_on_second_login(&rig, true).await;

    assert_eq!(svc.stop_as(&run.id, Actor::Person).await.unwrap().state, RunState::Stopped);
    assert_eq!(second.0.lock().unwrap().stops, ["abc12345"]);
}

#[tokio::test]
async fn stop_all_stops_each_run_through_its_own_logins_claude() {
    let rig = ready().await;
    let (svc, second, _) = crate::runs::rig::working_on_second_login(&rig, false).await;
    let first = rig.launched(2).await;
    rig.poll().await;
    let first = rig.get(&first).await;
    assert_eq!(first.state, RunState::Working);
    svc.remember(&first);
    rig.cli.with(|s| s.sessions.push(FakeCli::session("abc12345", std::path::Path::new("/elsewhere"))));

    let tally = svc.stop_all().await.unwrap();
    assert_eq!((tally.stopped, tally.failed), (2, 0));
    assert_eq!(second.0.lock().unwrap().stops, ["abc12345"]);
    assert_eq!(rig.cli.0.lock().unwrap().stops, [first.short_id.unwrap().to_string()]);
}

#[tokio::test]
async fn the_disk_of_a_run_on_the_second_login_is_read_from_that_logins_folder() {
    let rig = ready().await;
    let (svc, _, run) = crate::runs::rig::working_on_second_login(&rig, false).await;
    let jobs = rig.fx.dir.join("claude-config-2/jobs/abc12345");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(jobs.join("big"), vec![0u8; 4096]).unwrap();

    assert!(svc.disk(&run.id).await.unwrap() >= 4096);
}

#[test]
fn an_attach_word_with_a_quote_or_a_space_is_refused_before_a_script_is_written() {
    let dir = tmp("attach-words");
    let (_, claude) = ids();
    for bad in ["it's", "two words", "$(touch pwned)", "a;b", "a`b`", "line\nbreak", "", "--flag=value", "../x"] {
        for words in [vec!["attach".to_owned(), bad.to_owned()], vec![bad.to_owned()]] {
            assert!(write_attach_file(&dir, None, &claude, Path::new("/work/ok"), &words).is_err(), "{bad:?}");
        }
    }
    assert!(write_attach_file(&dir, None, &claude, Path::new("/work/ok"), &[]).is_err(), "no words, no session");
    assert!(std::fs::read_dir(&dir).map_or(true, |mut entries| entries.next().is_none()));
    let (dir2, home) = (tmp("claude-words"), home("claude-words"));
    let clone = clone_in(&home, "webshop");
    assert!(write_claude_file(&dir2, None, Purpose::Trust, &claude, &["it's".to_owned()], &clone, Some(&home)).is_err());
    assert!(std::fs::read_dir(&dir2).map_or(true, |mut entries| entries.next().is_none()));
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn hand_over_resume_line_is_the_attach_files_command_with_each_word_quoted_on_the_runs_login() {
    let words = ["--resume".to_owned(), "1b2c3d4e-0000-4000-8000-000000000001".to_owned()];
    let line = resume_line(Some(&folder_login()), Path::new("/opt/bin/claude"), Path::new("/work/it's here"), &words).unwrap();
    let (cd, rest) = line.split_once(" && ").unwrap();
    assert_eq!(cd, "cd '/work/it'\\''s here'", "a quote in the path stays one word");
    assert!(rest.ends_with("'/opt/bin/claude' '--resume' '1b2c3d4e-0000-4000-8000-000000000001'"), "{line}");
    assert!(line.contains("CLAUDE_CONFIG_DIR='/Users/me/.claude-work' '/opt/bin/claude'"), "on the run's own login folder: {line}");
    let plain = resume_line(None, Path::new("/opt/bin/claude"), Path::new("/work/w"), &words).unwrap();
    assert_eq!(plain, "cd '/work/w' && '/opt/bin/claude' '--resume' '1b2c3d4e-0000-4000-8000-000000000001'", "the usual login sets nothing");
    assert_eq!(crate::runs::shell::commands(&plain), [vec!["cd", "/work/w"], vec!["/opt/bin/claude", "--resume", "1b2c3d4e-0000-4000-8000-000000000001"]], "a shell reads it as two commands, each word whole");
}
