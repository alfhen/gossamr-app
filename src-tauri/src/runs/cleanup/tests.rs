use super::*;
use crate::runs::cli::ShortId;
use crate::runs::rig::{ready, Rig};

/// A run an earlier release started and that was stopped since, with its worktree and branch on disk.
async fn stopped() -> (Rig, Run) {
    let rig = ready().await;
    let queued = rig.queued(1).await;
    std::fs::create_dir_all(&queued.expected_worktree).unwrap();
    std::fs::write(rig.clone.join(".fake-branches"), format!("worktree-{}\n", queued.spec.name)).unwrap();
    let run = rig
        .set(&queued, |r| {
            r.state = RunState::Stopped;
            r.short_id = ShortId::parse("0123abcd");
            r.branch = Some(format!("worktree-{}", r.spec.name));
        })
        .await;
    (rig, run)
}

fn git_calls(rig: &Rig) -> Vec<String> {
    let log = std::fs::read_to_string(rig.fx.dir.join("git.log")).unwrap_or_default();
    log.lines().filter(|l| l.contains("worktree remove") || l.contains("worktree prune") || l.contains(" branch ")).map(str::to_owned).collect()
}

#[tokio::test]
async fn a_run_an_earlier_release_started_is_cleaned_up_with_git_alone_and_keeps_its_row_and_state() {
    let (rig, run) = stopped().await;
    let asked = |rig: &Rig| {
        let cli = rig.cli.0.lock().unwrap();
        (cli.stops.len(), cli.listings)
    };
    let before = asked(&rig);
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
    assert_eq!(asked(&rig), (before.0, before.1 + 1), "claude is only asked whether its session is still open");
    let after = rig.get(&run).await;
    assert!(after.worktree_removed_at.is_some() && after.sessions_left);
    assert_eq!((after.state, after.last_detail.as_deref()), (RunState::Stopped, Some("Worktree removed")));
    assert!(!run.expected_worktree.exists());
    let calls = git_calls(&rig);
    assert!(calls.iter().any(|c| c.contains(&format!("worktree remove -- {}", run.expected_worktree.display()))), "{calls:?}");
    assert!(calls.iter().any(|c| c.ends_with(&format!("branch -d -- {}", run.branch.as_ref().unwrap()))), "{calls:?}");
    assert!(calls.iter().all(|c| !c.contains("--force") && !c.contains(" -D") && !c.contains(" -f")), "git is never forced: {calls:?}");
    assert!(!cleanable(&after));
    assert!(rig.svc.cleanup(&run.id).await.is_err(), "twice is refused");
}

#[tokio::test]
async fn a_second_request_for_a_run_being_cleaned_up_is_refused() {
    let (rig, run) = stopped().await;
    let (first, second) = tokio::join!(rig.svc.cleanup(&run.id), rig.svc.cleanup(&run.id));
    assert_eq!(first.unwrap(), Cleanup::Removed);
    assert!(second.unwrap_err().to_string().contains("already being cleaned up"));
    assert!(rig.svc.cleaning.lock().unwrap().is_empty(), "the mark is gone after every way out");
    assert!(rig.svc.cleanup(&run.id).await.is_err());
    assert!(rig.svc.cleaning.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_finished_runs_with_a_session_can_be_cleaned_up() {
    let rig = ready().await;
    let working = rig.set(&rig.queued(1).await, |r| (r.state, r.short_id) = (RunState::Working, ShortId::parse("0123abcd"))).await;
    assert!(rig.svc.cleanup(&working.id).await.unwrap_err().to_string().contains("Stop it first"));
    let queued = rig.queued(2).await;
    assert!(rig.svc.cleanup(&queued.id).await.is_err());
    let failed = rig.set(&queued, |r| r.state = RunState::Failed).await;
    assert!(rig.svc.cleanup(&failed.id).await.unwrap_err().to_string().contains("no session"));
    assert!(git_calls(&rig).is_empty());
}

#[tokio::test]
async fn a_git_clean_up_waits_for_the_repo_lock() {
    let (rig, run) = stopped().await;
    let held = crate::runs::fresh::lock_repo(&rig.fx.home, &run.spec.repo).await.unwrap();
    assert!(tokio::time::timeout(std::time::Duration::from_millis(500), rig.svc.cleanup(&run.id)).await.is_err(), "it waits while another holds the lock");
    assert!(run.expected_worktree.exists() && git_calls(&rig).is_empty(), "and has done nothing");
    drop(held);
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
}

#[tokio::test]
async fn git_keeps_a_worktree_with_uncommitted_work_and_says_so_without_forcing() {
    let (rig, run) = stopped().await;
    std::fs::write(rig.clone.join(".fake-worktree-dirty"), "").unwrap();
    let Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("expected a refusal") };
    assert!(message.contains("untracked files"), "{message}");
    assert!(run.expected_worktree.exists());
    assert_eq!(rig.get(&run).await.worktree_removed_at, None);
    assert!(git_calls(&rig).iter().all(|c| !c.contains(" branch -d")), "the branch is left while its worktree is");
}

#[tokio::test]
async fn git_keeps_a_branch_with_unpushed_commits_and_the_run_can_be_cleaned_up_again() {
    let (rig, run) = stopped().await;
    std::fs::write(rig.clone.join(".fake-branch-unmerged"), "").unwrap();
    let Cleanup::Refused { message } = rig.svc.cleanup(&run.id).await.unwrap() else { panic!("expected a refusal") };
    assert!(message.contains("not fully merged"), "{message}");
    assert!(run.expected_worktree.exists(), "the worktree stays when its branch is refused");
    assert_eq!(rig.get(&run).await.worktree_removed_at, None);
    std::fs::remove_file(rig.clone.join(".fake-branch-unmerged")).unwrap();
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
    assert!(!run.expected_worktree.exists());
}

#[tokio::test]
async fn git_does_not_touch_a_worktree_outside_the_work_folder() {
    let (rig, run) = stopped().await;
    let elsewhere = rig.fx.home.join("Code/webshop/.claude/worktrees/x");
    std::fs::create_dir_all(&elsewhere).unwrap();
    rig.set(&run, |r| r.expected_worktree = elsewhere.clone()).await;
    assert!(rig.svc.cleanup(&run.id).await.unwrap_err().to_string().contains("isn't in ~/Gossamr/agents"));
    assert!(elsewhere.exists() && git_calls(&rig).is_empty());
}

#[tokio::test]
async fn git_does_not_touch_a_clone_outside_the_work_folder_when_the_worktree_is_gone() {
    let (rig, run) = stopped().await;
    let legacy = rig.fx.home.join("Code/webshop");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::remove_dir_all(&run.expected_worktree).unwrap();
    rig.set(&run, |r| r.spec.clone_path = legacy.clone()).await;
    assert!(rig.svc.cleanup(&run.id).await.unwrap_err().to_string().contains("clone isn't in ~/Gossamr/agents"));
    assert!(git_calls(&rig).is_empty());
}

#[tokio::test]
async fn earlier_sessions_of_a_run_an_earlier_release_started_are_left_in_its_folder_and_not_offered_again() {
    let (rig, run) = stopped().await;
    let run = rig
        .set(&run, |r| r.earlier_sessions.push(crate::domain::EarlierSession { short_id: ShortId::parse("e1e1e1e1").unwrap(), session_id: None, removed: false }))
        .await;
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
    let after = rig.get(&run).await;
    assert!(after.leftover_sessions().is_empty() && !cleanable(&after));
}

#[tokio::test]
async fn a_run_the_move_to_the_harness_interrupted_is_cleaned_up_with_git_alone() {
    let (rig, run) = stopped().await;
    let interrupted = rig
        .set(&run, |r| {
            r.state = RunState::Failed;
            r.failure = Some(crate::domain::RunFailure::Interrupted);
        })
        .await;
    assert!(cleanable(&interrupted));
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
    assert!(rig.cli.0.lock().unwrap().stops.is_empty());
    let log = std::fs::read_to_string(rig.fx.dir.join("git.log")).unwrap_or_default();
    assert!(log.lines().any(|l| l.contains("worktree remove")), "{log}");
}

#[tokio::test]
async fn a_finished_run_whose_session_is_still_open_is_stopped_before_its_worktree_is_removed() {
    let (rig, run) = stopped().await;
    let run = rig.set(&run, |r| r.state = RunState::Done).await;
    let mut own = crate::runs::testing::FakeCli::session("0123abcd", &rig.fx.home);
    own.state = Some("done".into());
    // A session that works in its worktree under an id the run never stored, and one of yours there.
    let in_worktree = crate::runs::testing::FakeCli::session("d0d0d0d0", &run.expected_worktree);
    let mut yours = crate::runs::testing::FakeCli::session("1e1e1e1e", &run.expected_worktree);
    yours.kind = Some("interactive".into());
    let mut over = crate::runs::testing::FakeCli::session("0f0f0f0f", &run.expected_worktree);
    (over.state, over.pid) = (Some("done".into()), None);
    rig.cli.with(|s| s.sessions = vec![own, in_worktree, yours, over]);
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed);
    assert_eq!(rig.cli.0.lock().unwrap().stops, vec!["0123abcd".to_owned(), "d0d0d0d0".to_owned()]);
    assert!(!run.expected_worktree.exists());
}

#[tokio::test]
async fn a_session_that_cant_be_stopped_keeps_the_worktree_and_says_why() {
    let (rig, run) = stopped().await;
    rig.cli.with(|s| {
        s.sessions = vec![crate::runs::testing::FakeCli::session("0123abcd", &run.expected_worktree)];
        s.stop_fails = true;
    });
    let refused = rig.svc.cleanup(&run.id).await.unwrap_err().to_string();
    assert!(refused.contains("couldn't stop this run's agent"), "{refused}");
    assert!(run.expected_worktree.exists() && git_calls(&rig).is_empty());
    assert_eq!(rig.get(&run).await.worktree_removed_at, None);
    rig.cli.with(|s| s.stop_says = Some("No job matching 0123abcd".into()));
    assert_eq!(rig.svc.cleanup(&run.id).await.unwrap(), Cleanup::Removed, "a job claude no longer has is stopped");
}
