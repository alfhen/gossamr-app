//! What Pip's agent tools ask of the run service: where a run would go, and to start, message and stop one.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

use super::failure::Failure;
use super::fresh::{remote_default_branch, work_path};
use super::launcher::RunLauncher;
use super::message::Delivery;
use super::service::waiting_words;
use super::repo::{existing_names, new_name, origin_matches, Git};
use super::service::RunService;
use crate::agent::AgentDriver;
use crate::domain::{Actor, ClonePlan, Run};
use crate::error::Result;
use crate::model_choice::ModelChoice;

#[async_trait]
impl AgentDriver for RunService {
    async fn plan(&self, repo: &str, key: &str, title: &str) -> std::result::Result<ClonePlan, String> {
        self.core.require_watched_repo(repo).map_err(|e| e.to_string())?;
        let home = self.fresh_home().ok_or("Gossamr can't find your home folder.")?;
        let path = work_path(&home, repo).map_err(|e| e.to_string())?;
        let git = self.git().await.map_err(|e| e.to_string())?;
        let cloned = path.join(".git").exists() && git.origin(&path).await.is_some_and(|url| origin_matches(&url, repo));
        let clone = cloned.then_some(path.as_path());
        let taken = self.taken_names(&git, clone).await?;
        let base = match clone {
            Some(clone) => git.default_branch(clone).await,
            None => None,
        };
        let base = match base {
            Some(base) => base,
            None => remote_default_branch(&git, repo).await.map_err(|e| e.to_string())?,
        };
        Ok(ClonePlan { path, base, name: new_name(key, title, &taken) })
    }

    async fn unready(&self, workstream_choice: Option<&ModelChoice>) -> Option<String> {
        let (choice, instance) = self.core.agents_target(workstream_choice).ok()?;
        let tc = match self.tools.for_instance(&choice.instance_id).await {
            Ok(tc) => tc,
            Err(e) if waiting_words(&e, &instance.display_name).is_some() => return None,
            Err(e) => return Some(Failure::from(e).to_string()),
        };
        match tc.preflight().await {
            Err(why @ (Failure::NotSignedIn { .. } | Failure::ClaudeMissing { .. })) => Some(why.to_string()),
            _ => None,
        }
    }

    async fn begin(self: Arc<Self>, run_id: String) -> Result<Run> {
        let run = match self.note_slot_wait(&run_id).await {
            Ok(noted) => noted,
            Err(e) => {
                eprintln!("couldn't check the slots for run {run_id}: {e}");
                self.load(&run_id).await?
            }
        };
        (self.changed)(&run.connection_id);
        let launcher = self.clone();
        tokio::spawn(async move {
            // A failed launch is recorded on the run itself; an error here means it couldn't be recorded.
            if let Err(e) = launcher.launch(&run_id).await {
                eprintln!("couldn't start run {run_id}: {e}");
            }
        });
        Ok(run)
    }

    async fn message(&self, run_id: &str, text: &str) -> Result<(Run, Delivery)> {
        self.message_agent(run_id, text, Actor::Pip).await
    }

    async fn stop(self: Arc<Self>, run_id: String) -> Result<Run> {
        let stopped = self.stop_as(&run_id, Actor::Pip).await?;
        tokio::spawn(async move {
            if let Err(e) = self.launch_waiting().await {
                eprintln!("couldn't start the runs waiting for a slot: {e}");
            }
        });
        Ok(stopped)
    }
}

impl RunService {
    /// The names a new run's worktree and branch must not take: the clone's, and every stored run's. A run's branch is
    /// in git only once its session opens, and a run stays stored after its worktree is gone.
    async fn taken_names(&self, git: &Git, clone: Option<&Path>) -> std::result::Result<HashSet<String>, String> {
        let mut taken = match clone {
            Some(clone) => existing_names(git, clone).await,
            None => HashSet::new(),
        };
        taken.extend(self.core.run_names().await.map_err(|e| e.to_string())?);
        Ok(taken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runs::fresh::agents_root;
    use crate::runs::repo::testing::clone_with_origin;
    use crate::runs::rig::{legacy_clone, ready};

    #[tokio::test]
    async fn the_plan_is_the_work_folder_clone_its_default_branch_and_a_new_worktree_name() {
        let rig = ready().await;
        std::fs::write(rig.clone.join(".fake-branches"), "worktree-ca-1-fix-the-cart-0001\n").unwrap();
        let plan = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        assert_eq!(plan.path, rig.clone);
        assert!(plan.name.starts_with("ca-1-fix-the-cart-") && plan.name != "ca-1-fix-the-cart-0001", "{}", plan.name);
        assert_eq!(plan.base, "main");
    }

    async fn stored(rig: &crate::runs::rig::Rig, name: &str) -> Run {
        let spec = crate::domain::RunSpec { name: name.into(), ..rig.spec(1) };
        rig.fx.core.queue_test_run(spec, Some(rig.fx.item("CA-1"))).await.unwrap()
    }

    async fn taken(rig: &crate::runs::rig::Rig) -> HashSet<String> {
        rig.svc.taken_names(&rig.svc.git().await.unwrap(), Some(&rig.clone)).await.unwrap()
    }

    #[tokio::test]
    async fn a_second_run_on_a_ticket_whose_first_is_stored_but_gone_from_git_gets_another_name() {
        let rig = ready().await;
        let first = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        stored(&rig, &first.name).await;
        assert!(taken(&rig).await.contains(&first.name), "git has no branch or worktree for it, but the run is stored");
        let second = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        assert!(second.name.starts_with("ca-1-fix-the-cart-") && second.name != first.name, "{} {}", first.name, second.name);
    }

    #[tokio::test]
    async fn names_a_ticket_already_has_in_git_and_in_its_stored_runs_are_all_avoided() {
        let rig = ready().await;
        let clone = rig.clone.display();
        let worktrees = format!("worktree {clone}\nHEAD abc\n\nworktree {clone}/.claude/worktrees/ca-1-fix-the-cart-0001\nHEAD def\n");
        std::fs::write(rig.clone.join(".fake-worktrees"), worktrees).unwrap();
        // A harness run's branch is its bare name, as a deleted run's unmerged branch is left.
        std::fs::write(rig.clone.join(".fake-branches"), "worktree-ca-1-fix-the-cart-0001\nworktree-ca-1-fix-the-cart-0002\nca-1-fix-the-cart-0005\n").unwrap();
        stored(&rig, "ca-1-fix-the-cart-0001").await;
        let moved = stored(&rig, "ca-1-fix-the-cart-0002").await;
        rig.set(&moved, |r| (r.branch, r.expected_worktree) = (Some("ca-1-fix-the-cart-0003".into()), rig.clone.join("ca-1-fix-the-cart-0004"))).await;
        let taken = taken(&rig).await;
        for n in 1..=5 {
            assert!(taken.contains(&format!("ca-1-fix-the-cart-{n:04}")), "{n}: {taken:?}");
        }
        let plan = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        assert!(!taken.contains(&plan.name), "{}", plan.name);
    }

    #[tokio::test]
    async fn two_runs_planned_before_either_is_stored_onto_one_name_are_both_stored_and_only_the_second_is_renamed() {
        let rig = ready().await;
        let first = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        let second = rig.svc.plan("acme/webshop", "CA-1", "Fix the cart").await.unwrap();
        // Both planned on an empty taken set; force the draw that clashes.
        let second = crate::domain::ClonePlan { name: first.name.clone(), ..second };
        let one = stored(&rig, &first.name).await;
        let one = rig.set(&one, |r| r.branch = Some(first.name.clone())).await;
        let two = stored(&rig, &second.name).await;
        assert!(two.spec.name.starts_with("ca-1-fix-the-cart-") && two.spec.name != first.name, "{}", two.spec.name);
        assert_eq!((two.expected_worktree.clone(), two.digest.clone()), (two.spec.worktree(), two.spec.digest()), "the worktree and digest follow the new name");
        let kept = rig.get(&one).await;
        assert_eq!((kept.spec.name.as_str(), kept.branch.as_deref(), &kept.expected_worktree), (first.name.as_str(), Some(first.name.as_str()), &one.expected_worktree));
        assert_eq!(rig.get(&two).await.spec.name, two.spec.name);
    }

    #[tokio::test]
    async fn a_clone_in_code_is_ignored_even_when_it_is_the_only_one() {
        let rig = ready().await;
        std::fs::remove_dir_all(&rig.clone).unwrap();
        let legacy = legacy_clone(&rig.fx);
        let plan = rig.svc.plan("acme/webshop", "CA-1", "x").await.unwrap();
        assert_ne!(plan.path, legacy);
        assert_eq!(plan.path, agents_root(&rig.fx.home).join("acme/webshop"));
        assert_eq!(plan.base, "main", "the base comes from the remote when there is no clone yet");
        let log = std::fs::read_to_string(rig.fx.dir.join("git.log")).unwrap_or_default();
        assert!(!log.contains(&legacy.display().to_string()), "git never looked in ~/Code: {log}");
    }

    #[tokio::test]
    async fn a_repository_with_no_clone_yet_plans_the_path_and_makes_nothing() {
        let rig = ready().await;
        std::fs::remove_dir_all(&rig.clone).unwrap();
        let plan = rig.svc.plan("Acme/WebShop", "CA-1", "x").await.unwrap();
        assert_eq!(plan.path, rig.clone);
        assert!(!plan.path.exists());
    }

    #[tokio::test]
    async fn an_unwatched_repository_comes_back_as_words_for_pip() {
        let rig = ready().await;
        let unwatched = rig.svc.plan("acme/other", "CA-1", "x").await.unwrap_err();
        assert!(unwatched.contains("isn't a repository you watch"), "{unwatched}");
        clone_with_origin(&rig.fx.home.join("Code/other"), "https://github.com/acme/other.git");
    }

    fn second_claude(rig: &crate::runs::rig::Rig) {
        crate::config::AppConfig::update(&rig.fx.core.data_dir(), |config| {
            config.providers.push(crate::connections::ProviderInstance { id: "claude_2".into(), display_name: "Claude personal".into(), ..crate::connections::default_claude() })
        })
        .unwrap();
    }

    fn on_claude_2() -> ModelChoice {
        ModelChoice { instance_id: "claude_2".into(), model: "default".into(), effort: None }
    }

    #[tokio::test]
    async fn pip_can_start_an_agent_on_a_workstream_choice_that_is_ready_while_the_default_login_is_signed_out() {
        let rig = ready().await;
        second_claude(&rig);
        let (svc, _) = crate::runs::rig::with_second_login(&rig.fx, &rig.cli);
        rig.cli.with(|s| s.logged_in = false);
        assert_eq!(svc.unready(Some(&on_claude_2())).await, None);
        assert!(svc.unready(None).await.is_some_and(|why| why.contains("sign")), "the default is the one that is signed out");
    }

    #[tokio::test]
    async fn pip_is_told_when_the_workstream_choice_is_signed_out_though_the_default_is_ready() {
        let rig = ready().await;
        second_claude(&rig);
        let (svc, second) = crate::runs::rig::with_second_login(&rig.fx, &rig.cli);
        second.with(|s| s.logged_in = false);
        assert!(svc.unready(Some(&on_claude_2())).await.is_some());
        assert_eq!(svc.unready(None).await, None);
    }
}
