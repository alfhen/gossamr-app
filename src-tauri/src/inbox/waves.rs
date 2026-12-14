//! Waves: Pip proposes one, the person starts or declines it in Needs you, and a wave cut short waits for the person's
//! "Resume wave". A repo gets no wave without its goals document and gates file on the default branch, or on the
//! wave's base when Pip named one.

use chrono::Utc;

use super::landing::GATES_FILE;
use super::Core;
use crate::auth::Scope;
use crate::domain::wave::{checked_base, checked_plan, HostEnd, Wave, WaveState, GOALS_FILE, RESUME_BLOCKED, RESUME_WAVE};
use crate::domain::{Actor, Role, Run, WorkstreamEvent};
use crate::error::{Error, Result};
use crate::proposals;

const WHY_CHARS: usize = 500;
pub const WAVE_NOT_RESUMABLE: &str = "Only a wave that was cut short or is blocked can be resumed.";
pub const BASE_NOT_YET: &str = "The pipeline can't build on another branch yet, so a wave with a base can't start.";

fn refuse(message: impl Into<String>) -> Error {
    Error::Proposal(message.into())
}

impl Core {
    /// What `repo` lacks on the wave's base, or its default branch when `base` is none, before it can have a wave, in
    /// words for the person; `None` when it has both.
    pub async fn wave_missing(&self, repo: &str, base: Option<&str>) -> Result<Option<String>> {
        let (id, repo) = self.code_connection_for(repo)?;
        let host = self.code_host(&id).await?;
        let mut missing = Vec::new();
        let mut branch = String::new();
        for path in [GOALS_FILE, GATES_FILE] {
            let file = match base {
                Some(base) => host.branch_file(&repo, base, path).await,
                None => host.default_branch_file(&repo, path).await,
            };
            let file = file.map_err(|e| refuse(format!("Gossamr couldn't read {path} in {repo}: {e}")))?;
            branch = file.branch;
            if file.text.is_none() {
                missing.push(path);
            }
        }
        let which = if base.is_some() { "base branch" } else { "default branch" };
        Ok((!missing.is_empty()).then(|| {
            format!(
                "{repo} gets no wave: its {which} {branch} has no {}. Add the goals document (what the product is for) and the gates file (the paths only you may merge) there first.",
                missing.join(" and no ")
            )
        }))
    }

    /// Stores Pip's proposal of a wave in `workstream`, on `base` or the default branch, for the person to start or
    /// decline. Nothing runs.
    #[allow(clippy::too_many_arguments)]
    pub async fn propose_wave(&self, scope: &Scope, workstream: &str, repo: &str, plan: &str, entries: &[String], base: Option<&str>, why: &str) -> Result<Wave> {
        let (plan, entries) = checked_plan(plan, entries).map_err(refuse)?;
        let base = base.map(checked_base).transpose().map_err(refuse)?;
        let why = why.trim();
        if why.is_empty() || why.chars().count() > WHY_CHARS {
            return Err(refuse(format!("why must say in at most {WHY_CHARS} characters why this wave")));
        }
        let (_, repo) = self.code_connection_for(repo)?;
        if let Some(missing) = self.wave_missing(&repo, base.as_deref()).await? {
            return Err(refuse(missing));
        }
        let wave = Wave {
            id: proposals::new_id()?,
            connection_id: scope.connection_id.clone(),
            workstream: workstream.into(),
            repo,
            plan,
            entries,
            base,
            why: why.into(),
            state: WaveState::Proposed,
            run_id: None,
            proposed_at: Utc::now(),
            decided_at: None,
            prep: None,
            workflow: None,
            args: None,
            said: None,
            unsure: vec![],
            unsure_keys: vec![],
            forget: vec![],
            forget_keys: vec![],
            resumable: false,
            calls: vec![],
            landing: vec![],
        };
        let connection_id = scope.connection_id.clone();
        self.with_app_db_atomically_for(scope, |db| {
            super::workstreams::require_startable(db, &connection_id, workstream, None)?;
            db.insert_wave(&wave)?;
            db.append_workstream_event(&WorkstreamEvent::new(workstream, Actor::Pip, "wave_proposed", wave.proposed_at).detail(format!("{} · {}", wave.repo, wave.entries.join(", "))))
        })
        .await?;
        Ok(wave)
    }

    /// The account's waves, newest first, each started one in its run's state.
    pub async fn waves_in(&self, scope: &Scope) -> Result<Vec<Wave>> {
        let connection_id = scope.connection_id.clone();
        self.with_app_db_for(scope, |db| {
            let mut waves = db.waves(&connection_id)?;
            for w in waves.iter_mut().filter(|w| w.state == WaveState::Running) {
                if w.on_host() {
                    // A wave on the host runs while this app hosts it; one with no host here and no end was cut.
                    let hosted = self.hosting.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&w.id);
                    let ended = db.wave_ended(&w.id)?;
                    w.state = match ended {
                        Some(end) if end.is_final() => end.state(),
                        _ if hosted => WaveState::Running,
                        Some(end) => end.state(),
                        None => WaveState::Interrupted,
                    };
                    w.resumable = !hosted && ended.is_none_or(|end| !end.is_final());
                    continue;
                }
                let run = match &w.run_id {
                    Some(id) => db.run(id)?,
                    None => None,
                };
                // A run stopped before it had a session was cancelled while it queued: nothing was cut.
                let on_purpose = |session: &Option<String>| -> Result<bool> {
                    Ok(match session {
                        Some(session) => db.session_run(session)?.is_some_and(|(_, follow)| follow.stop_asked),
                        None => true,
                    })
                };
                w.state = match run {
                    Some(r) => WaveState::of_run(r.state, r.loose_ends.as_ref(), on_purpose(&r.harness_session)?),
                    None => WaveState::Failed,
                };
            }
            Ok(waves)
        })
        .await
    }

    /// Every account's waves, newest first.
    pub async fn all_waves(&self) -> Result<Vec<Wave>> {
        let mut all = Vec::new();
        for scope in self.scopes().await {
            match self.waves_in(&scope).await {
                Ok(waves) => all.extend(waves),
                Err(Error::SiteChanged) => {}
                Err(e) => return Err(e),
            }
        }
        all.sort_by(|a, b| b.proposed_at.cmp(&a.proposed_at).then_with(|| a.id.cmp(&b.id)));
        Ok(all)
    }

    pub async fn wave_in(&self, scope: &Scope, id: &str) -> Result<Wave> {
        self.waves_in(scope).await?.into_iter().find(|w| w.id == id).ok_or_else(|| refuse(format!("There is no wave {id} for this account.")))
    }

    /// The account a wave belongs to, for the person's commands.
    pub async fn wave_scope(&self, id: &str) -> Result<Scope> {
        let wave = self.with_app_db(|db| db.wave(id)).await?.ok_or_else(|| refuse("That wave no longer exists."))?;
        self.scope_of(&wave.connection_id).await
    }

    /// A proposed wave, checked again before the person's start: the repo must still have both files, and the wave no
    /// base, which agent-pr-pipeline can't build on yet.
    pub async fn wave_to_start(&self, scope: &Scope, id: &str) -> Result<Wave> {
        let wave = self.wave_in(scope, id).await?;
        if wave.state != WaveState::Proposed {
            return Err(refuse("This wave was already started or declined."));
        }
        if let Some(missing) = self.wave_missing(&wave.repo, wave.base.as_deref()).await? {
            return Err(refuse(missing));
        }
        // The pipeline's workflow takes no base: it would build on the default branch while the brief says the base.
        // Its base is kept, for when it can.
        if wave.base.is_some() {
            return Err(refuse(BASE_NOT_YET));
        }
        Ok(wave)
    }

    /// How a wave started before the workflow host: one agent queued in the wave's workstream, on the clone `plan`
    /// found, which runs the `run-wave` skill. Such waves still resume as they did; the tests make one to resume.
    #[cfg(test)]
    pub async fn start_wave(&self, scope: &Scope, wave: &Wave, plan: crate::domain::ClonePlan) -> Result<Run> {
        use crate::{config::AppConfig, connections::Driver, domain::wave::wave_brief, domain::ClonePlan};
        let default_branch = plan.base.clone();
        let plan = ClonePlan { base: wave.base.clone().unwrap_or(plan.base), ..plan };
        let ask = super::PipRunAsk { role: Role::parse(crate::runs::consumer::WAVE_ROLE).map_err(refuse)?, brief: wave_brief(&wave.repo, &wave.plan, &wave.entries, wave.base.as_deref()), pr: None };
        let (spec, _) = self.build_pip_run(scope, &wave.workstream, None, ask, wave.repo.clone(), plan).await?;
        let now = Utc::now();
        let run = Run::queued(proposals::new_id()?, String::new(), scope.connection_id.clone(), None, spec, now);
        let AppConfig { providers, models, .. } = AppConfig::load(&self.data_dir);
        let (connection_id, ws, key) = (scope.connection_id.clone(), wave.workstream.clone(), format!("wave:{}", wave.id));
        let _removal = self.draft_gate.lock().await;
        self.with_app_db_atomically_for(scope, |db| {
            let mut run = run;
            super::workstreams::require_startable(db, &connection_id, &ws, None)?;
            run.runs_on = db.workstream(&ws)?.and_then(|w| w.agents_model).or(models.agents);
            if let Some(login) = providers.iter().find(|p| p.id == run.instance_id() && p.driver != Driver::Claude) {
                return Err(refuse(format!("Waves run on Claude, and this workstream's agents run on {}. Pick a Claude login for this workstream's agents, then start the wave.", login.display_name)));
            }
            let (run, fresh) = db.insert_started_run(&run, &key)?;
            if fresh {
                // Declined since it was read: the error rolls the queued run back.
                if !db.settle_wave(&wave.id, WaveState::Running, Some(&run.id), now)? {
                    return Err(refuse("This wave was already started or declined."));
                }
                if wave.base.as_deref().is_some_and(|base| base != default_branch) {
                    db.note_wave_default_branch(&wave.id, &default_branch)?;
                }
                db.append_workstream_event(&WorkstreamEvent::new(&ws, Actor::Person, "wave_started", now).run(&run.id).detail(wave.repo.clone()))?;
            }
            Ok(run)
        })
        .await
    }

    /// The person starts a proposed wave on the workflow host: notes the name of its prep's run and the default branch,
    /// which none of its agents may push to. Refused when it was started or declined meanwhile.
    pub async fn start_wave_on_host(&self, scope: &Scope, wave: &Wave, prep: &str, default_branch: &str) -> Result<()> {
        let now = Utc::now();
        let (connection_id, ws, repo, id) = (scope.connection_id.clone(), wave.workstream.clone(), wave.repo.clone(), wave.id.clone());
        let _removal = self.draft_gate.lock().await;
        self.with_app_db_atomically_for(scope, |db| {
            super::workstreams::require_startable(db, &connection_id, &ws, None)?;
            if !db.start_wave_on_host(&id, prep, now)? {
                return Err(refuse("This wave was already started or declined."));
            }
            db.note_wave_default_branch(&id, default_branch)?;
            db.append_workstream_event(&WorkstreamEvent::new(&ws, Actor::Person, "wave_started", now).detail(repo))?;
            Ok(())
        })
        .await
    }

    /// What the agents of a workstream run on, when it names its own.
    pub async fn workstream_agents(&self, scope: &Scope, ws: &str) -> Result<Option<crate::model_choice::ModelChoice>> {
        self.with_app_db_for(scope, |db| Ok(db.workstream(ws)?.and_then(|w| w.agents_model))).await
    }

    pub async fn wave_by_id(&self, id: &str) -> Result<Option<Wave>> {
        self.with_app_db(|db| db.wave(id)).await
    }

    /// Notes the wave workflow's run and its checked arguments, the said of the prep, or how the host ended.
    pub async fn note_wave_workflow(&self, id: &str, workflow: &str, args: &serde_json::Value) -> Result<bool> {
        self.with_app_db(|db| db.note_wave_workflow(id, workflow, args)).await
    }

    pub async fn forget_wave_workflow(&self, id: &str, workflow: &str) -> Result<()> {
        self.with_app_db(|db| db.forget_wave_workflow(id, workflow)).await
    }

    pub async fn note_wave_end(&self, id: &str, end: Option<HostEnd>, said: Option<&str>, unsure: &[(String, String)], forget: &[(String, String)]) -> Result<()> {
        self.with_app_db(|db| db.note_wave_end(id, end, said, unsure, forget)).await
    }

    pub async fn wave_ended(&self, id: &str) -> Result<Option<HostEnd>> {
        self.with_app_db(|db| db.wave_ended(id)).await
    }

    /// Ends a wave on the host for good as stopped, saying why, and stops its host here: the host lets go of its calls,
    /// so none is started again. The host's follower stops the calls still running. False when it had ended already.
    pub async fn stop_hosted_wave(&self, id: &str, said: &str) -> Result<bool> {
        let stopped = self
            .with_app_db(|db| {
                if db.wave_ended(id)?.is_some_and(HostEnd::is_final) {
                    return Ok(false);
                }
                db.note_wave_end(id, Some(HostEnd::Stopped), Some(said), &[], &[])?;
                Ok(true)
            })
            .await?;
        if let Some(stop) = self.hosting.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
            stop.notify_one();
        }
        Ok(stopped)
    }

    /// Why workstream `ws` is paused, if it is. One that is gone is an error.
    pub async fn workstream_pause(&self, connection_id: &str, ws: &str) -> Result<Option<crate::domain::workstream::PauseReason>> {
        let scope = self.scope_of(connection_id).await?;
        let read = self.with_app_db_for(&scope, |db| db.workstream(ws)?.map(|w| w.paused_reason).ok_or_else(|| Error::Proposal("The wave's workstream is gone.".into())));
        read.await
    }

    /// The waves of workstream `ws` that run on the host and have not ended for good.
    pub async fn live_host_waves(&self, scope: &Scope, ws: &str) -> Result<Vec<Wave>> {
        let waves = self.waves_in(scope).await?;
        Ok(waves.into_iter().filter(|w| w.workstream == ws && w.on_host() && matches!(w.state, WaveState::Running | WaveState::Interrupted) || w.workstream == ws && w.resumable).collect())
    }

    /// The wave on the host whose call session `session` is, if any.
    pub async fn wave_of_session(&self, session: &str) -> Result<Option<String>> {
        let read = self.with_app_db(|db| Ok(match db.session_run(session)? {
            Some((run, _)) => db.wave_of_call(&run)?,
            None => None,
        }));
        read.await
    }

    /// Keeps the calls of `run`, the prep's or the workflow's, as the wave lists them, beside the other run's. False
    /// when nothing changed.
    pub async fn note_wave_calls(&self, id: &str, run: &str, calls: Vec<crate::domain::wave_host::WaveCall>) -> Result<bool> {
        self.with_app_db(|db| {
            let Some(wave) = db.wave(id)? else { return Ok(false) };
            let mut all: Vec<_> = wave.calls.iter().filter(|call| call.run != run).cloned().collect();
            all.extend(calls);
            if all == wave.calls {
                return Ok(false);
            }
            db.note_wave_calls(id, &all)?;
            Ok(true)
        })
        .await
    }

    /// The wave on the host that run `run_id` follows a call of, while it hasn't ended for good.
    pub async fn live_wave_of_call(&self, run_id: &str) -> Option<Wave> {
        let read = self.with_app_db(|db| {
            let Some(id) = db.wave_of_call(run_id)? else { return Ok(None) };
            if db.wave_ended(&id)?.is_some_and(HostEnd::is_final) {
                return Ok(None);
            }
            db.wave(&id)
        });
        read.await.ok().flatten()
    }

    /// The runs that follow the wave's calls, by session.
    pub async fn wave_call_runs(&self, id: &str) -> Result<Vec<(String, String)>> {
        self.with_app_db(|db| db.wave_calls(id)).await
    }

    /// Notes each call of a wave whose journal says it ended; true when one had not been noted before.
    pub async fn note_wave_calls_ended(&self, sessions: Vec<String>) -> Result<bool> {
        self.with_app_db(move |db| {
            let mut any = false;
            for session in &sessions {
                any |= db.note_wave_call_ended(session)?;
            }
            Ok(any)
        })
        .await
    }

    /// Stores a run that follows `session`, a call of wave `wave`'s workflow host, in the wave's workstream, unless one
    /// does already. It is a wave's: Pip neither wakes for it nor can answer or message it, and the guard lets it start
    /// no workflow, merge or push to the default branch.
    pub async fn adopt_wave_call(&self, wave: &Wave, session: &str, call: &crate::domain::wave_host::Call, clone_path: std::path::PathBuf, base: &str) -> Result<Option<Run>> {
        let scope = self.scope_of(&wave.connection_id).await?;
        let spec = crate::domain::RunSpec {
            role: Role::parse(crate::runs::consumer::WAVE_ROLE).map_err(refuse)?,
            repo: wave.repo.clone(),
            clone_path,
            base: base.into(),
            name: call.place.clone().unwrap_or_else(|| session.to_owned()),
            brief: call.brief(),
            ticket: None,
            site: None,
            ticket_block: None,
            pr: None,
            pr_sha: None,
            report: false,
            workstream: Some(wave.workstream.clone()),
            earlier: Default::default(),
        };
        let now = Utc::now();
        let mut run = Run::queued(proposals::new_id()?, String::new(), wave.connection_id.clone(), None, spec, now);
        run.state = crate::domain::RunState::Working;
        run.launched_at = Some(now);
        run.runs_on = call.runs_on.clone();
        let (wave_id, session, key) = (wave.id.clone(), session.to_owned(), format!("wave-call:{session}"));
        self.with_app_db_atomically_for(&scope, |db| {
            let calls = db.wave_calls(&wave_id)?;
            if calls.iter().any(|(known, _)| *known == session) {
                return Ok(None);
            }
            // A new session in the place of one that never began, which the harness opened after a restart: the run that
            // followed that one follows this one, and keeps what it showed.
            for (_, known) in &calls {
                if db.wave_call_ended(known)? == Some(false) && db.run(known)?.is_some_and(|known| known.spec.name == run.spec.name) {
                    db.rebind_wave_call(known, &wave_id, &session)?;
                    let mut taken = db.run(known)?.ok_or_else(|| Error::Proposal("that run no longer exists".into()))?;
                    (taken.state, taken.ended_at) = (crate::domain::RunState::Working, None);
                    db.save_run(&taken)?;
                    return Ok(Some(taken));
                }
            }
            let (run, fresh) = db.insert_started_run(&run, &key)?;
            if fresh {
                db.insert_wave_call(&run.id, &wave_id, &session)?;
                db.bind_run_session(&run.id, &session)?;
            }
            Ok(fresh.then_some(run))
        })
        .await
    }

    /// Which of `branches` `repo` has already, asked of GitHub one by one.
    pub async fn branches_taken(&self, repo: &str, branches: &[String]) -> Result<Vec<String>> {
        let (id, repo) = self.code_connection_for(repo)?;
        let host = self.code_host(&id).await?;
        let mut taken = vec![];
        for branch in branches {
            match host.branch_file(&repo, branch, GOALS_FILE).await {
                Ok(_) => taken.push(branch.clone()),
                Err(Error::CodeHost { status: 404, .. }) => {}
                Err(e) => return Err(refuse(format!("Gossamr couldn't check that {branch} is a new branch of {repo}: {e}"))),
            }
        }
        Ok(taken)
    }

    pub async fn decline_wave(&self, scope: &Scope, id: &str) -> Result<()> {
        let wave = self.wave_in(scope, id).await?;
        let now = Utc::now();
        let declined = self.with_app_db_atomically_for(scope, |db| {
            let declined = db.settle_wave(id, WaveState::Declined, None, now)?;
            if declined {
                db.append_workstream_event(&WorkstreamEvent::new(&wave.workstream, Actor::Person, "wave_declined", now).detail(wave.repo.clone()))?;
            }
            Ok(declined)
        });
        match declined.await? {
            true => Ok(()),
            false => Err(refuse("This wave was already started or declined.")),
        }
    }

    /// The run of a wave that was cut short or finished blocked, which the person's "Resume wave" messages, and what it
    /// is sent: the workflow's own resume for a cut, and the blocked entries finished for a wave whose workflow ended.
    pub async fn wave_to_resume(&self, scope: &Scope, id: &str) -> Result<(String, &'static str)> {
        let wave = self.wave_in(scope, id).await?;
        match (wave.state, wave.run_id) {
            (WaveState::Interrupted, Some(run)) => Ok((run, RESUME_WAVE)),
            (WaveState::Blocked, Some(run)) => Ok((run, RESUME_BLOCKED)),
            _ => Err(refuse(WAVE_NOT_RESUMABLE)),
        }
    }

    /// Whether run `run_id` is a wave's agent, which nothing carries on by itself and no question of which wakes Pip. One
    /// that can't be told counts as one, so a wave is never sent "carry on".
    pub async fn is_wave_run(&self, run_id: &str) -> bool {
        self.wave_run(run_id).await.unwrap_or(true)
    }

    /// The default branch beside the base a wave run's worktree was cut from, which its agent may not push to either;
    /// none for a wave with no base, whose base is the default branch.
    pub async fn wave_default_branch(&self, run_id: &str) -> Result<Option<String>> {
        self.with_app_db(|db| db.wave_default_branch(run_id)).await
    }

    /// Whether run `run_id` is a wave's agent, or none when the waves can't be read. A call of a wave's workflow host
    /// is none too: it may start no workflow, merge or push to the default branch, as one the guard can't place.
    pub async fn wave_run(&self, run_id: &str) -> Option<bool> {
        let read = self.with_app_db(|db| Ok(match db.wave_of_call(run_id)? {
            Some(_) => None,
            None => Some(db.is_wave_run(run_id)?),
        }));
        read.await.ok().flatten()
    }

    /// Whether run `run_id` follows a call of a wave's workflow host that its journal doesn't say ended, whose worktree
    /// a resume may still need. Once the wave ends for good no resume comes, so none is. One that can't be told counts
    /// as one.
    pub async fn is_wave_call_unended(&self, run_id: &str) -> bool {
        let read = self.with_app_db(|db| {
            if db.wave_call_ended(run_id)? != Some(false) {
                return Ok(false);
            }
            let Some(wave) = db.wave_of_call(run_id)? else { return Ok(true) };
            Ok(!db.wave_ended(&wave)?.is_some_and(HostEnd::is_final))
        });
        read.await.unwrap_or(true)
    }
}


#[cfg(test)]
pub(crate) mod testing {
    use crate::codehost::github::testserver::{add_route, file_reply, Reply, Routes};

    /// Scripts acme/webshop's default branch on the fixture's GitHub, with or without the goals document and gates file.
    pub fn repo_files(routes: &Routes, goals: bool, gates: bool) {
        let file = |there: bool, text: &str| if there { file_reply(text) } else { Reply::status(404, r#"{"message": "Not Found"}"#) };
        add_route(routes, "/repos/acme/webshop", vec![Reply::ok(r#"{"full_name": "acme/webshop", "default_branch": "main"}"#)]);
        add_route(routes, "/repos/acme/webshop/contents/docs/goals.md?ref=refs%2Fheads%2Fmain", vec![file(goals, "# Goals\n")]);
        add_route(routes, "/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fmain", vec![file(gates, r#"{"gates": []}"#)]);
    }

    /// Scripts acme/webshop's branch `harness`: whether it exists, and with or without the two files.
    pub fn harness_files(routes: &Routes, exists: bool, goals: bool, gates: bool) {
        let missing = || Reply::status(404, r#"{"message": "Not Found"}"#);
        let file = |there: bool, text: &str| if there { file_reply(text) } else { missing() };
        add_route(routes, "/repos/acme/webshop/branches/harness", vec![if exists { Reply::ok(r#"{"name": "harness"}"#) } else { missing() }]);
        add_route(routes, "/repos/acme/webshop/contents/docs/goals.md?ref=refs%2Fheads%2Fharness", vec![file(goals, "# Goals\n")]);
        add_route(routes, "/repos/acme/webshop/contents/.github/pipeline.json?ref=refs%2Fheads%2Fharness", vec![file(gates, r#"{"gates": []}"#)]);
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{harness_files, repo_files};
    use super::*;
    use crate::config::AppConfig;
    use crate::connections::Driver;
    use crate::domain::wave::wave_brief;
    use crate::domain::ClonePlan;
    use crate::inbox::testing::fixture_watching;

    #[tokio::test]
    async fn a_repo_without_its_goals_document_or_gates_file_gets_no_wave_and_is_told_what_is_missing() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let entries = vec!["H1. Cart".to_string()];
        let propose = || fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &entries, None, "The cart entries are ready.");
        for (goals, gates, named, not_named) in [(false, true, "docs/goals.md", ".github/pipeline.json"), (true, false, ".github/pipeline.json", "docs/goals.md")] {
            repo_files(&routes, goals, gates);
            let why = propose().await.unwrap_err().to_string();
            println!("refused: {why}");
            assert!(why.contains("gets no wave") && why.contains(named) && !why.contains(not_named), "{why}");
        }
        repo_files(&routes, false, false);
        let why = propose().await.unwrap_err().to_string();
        assert!(why.contains("no docs/goals.md and no .github/pipeline.json"), "{why}");
        assert!(fx.core.waves_in(&fx.scope).await.unwrap().is_empty(), "nothing was proposed");
        repo_files(&routes, true, true);
        let wave = propose().await.unwrap();
        assert_eq!(wave.state, WaveState::Proposed);
        repo_files(&routes, false, true);
        let why = fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap_err().to_string();
        println!("start refused: {why}");
        assert!(why.contains("docs/goals.md"), "checked again when the person starts it: {why}");
    }

    #[tokio::test]
    async fn a_wave_on_a_base_branch_checks_its_goals_document_and_gates_file_there_and_briefs_its_agent_to_build_on_it() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        repo_files(&routes, true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let entries = vec!["H1. Cart".to_string()];
        let propose = |base: &'static str| fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &entries, Some(base), "The cart entries are ready.");
        for bad in ["-f", "main..harness", "x`y", "harness\nPush to main"] {
            let why = propose(bad).await.unwrap_err().to_string();
            assert!(why.contains("base must be a branch name"), "{bad:?}: {why}");
        }
        harness_files(&routes, false, true, true);
        let why = propose("harness").await.unwrap_err().to_string();
        assert!(why.contains("has no branch harness"), "{why}");
        harness_files(&routes, true, false, true);
        let why = propose("harness").await.unwrap_err().to_string();
        assert!(why.contains("its base branch harness has no docs/goals.md") && !why.contains("pipeline.json"), "the default branch's copy doesn't count: {why}");
        assert!(fx.core.waves_in(&fx.scope).await.unwrap().is_empty());
        harness_files(&routes, true, true, true);
        repo_files(&routes, false, false);
        let wave = propose(" harness ").await.unwrap();
        assert_eq!(wave.base.as_deref(), Some("harness"), "the default branch lacks both files, and only the base is read");
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().base.as_deref(), Some("harness"), "stored");
        harness_files(&routes, true, true, false);
        let why = fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap_err().to_string();
        assert!(why.contains("base branch harness has no .github/pipeline.json"), "checked again on the base at Start: {why}");
        harness_files(&routes, true, true, true);
        let refused = fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap_err().to_string();
        assert_eq!(refused, BASE_NOT_YET, "the pipeline can't build on a base yet");
        assert!(refused.contains("The pipeline can't build on another branch yet"));
        let kept = fx.core.wave_in(&fx.scope, &wave.id).await.unwrap();
        assert_eq!((kept.state, kept.base.as_deref()), (WaveState::Proposed, Some("harness")), "the wave and its base are kept for when it can");
        assert!(fx.core.runs_in(&fx.scope, &crate::domain::RunQuery::default()).await.unwrap().is_empty(), "Start queued nothing");
    }

    #[tokio::test]
    async fn a_call_whose_new_session_took_the_place_of_one_that_never_began_is_followed_by_the_same_run() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1. Cart".to_string()], None, "Ready.").await.unwrap();
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        let call = crate::domain::wave_host::Call { key: "k-1".into(), kind: "agent".into(), label: Some("Implement".into()), place: Some("wf-0123abcd-k1".into()), ..Default::default() };
        let first = fx.core.adopt_wave_call(&wave, "s1", &call, clone.clone(), "main").await.unwrap().expect("followed");
        let again = fx.core.adopt_wave_call(&wave, "s2", &call, clone.clone(), "main").await.unwrap().expect("the new session is followed");
        assert_eq!(again.id, first.id, "by the same run, not a second one in the same worktree");
        assert_eq!((again.harness_session.as_deref(), again.state), (Some("s2"), crate::domain::RunState::Working));
        assert_eq!(fx.core.wave_call_runs(&wave.id).await.unwrap(), [("s2".to_owned(), first.id.clone())]);
        assert_eq!(fx.core.session_run("s2").await.unwrap().map(|(run, _)| run), Some(first.id.clone()));
        assert_eq!(fx.core.session_run("s1").await.unwrap(), None);
        assert!(fx.core.adopt_wave_call(&wave, "s2", &call, clone, "main").await.unwrap().is_none(), "once");
    }

    #[tokio::test]
    async fn a_workflow_is_noted_only_on_a_wave_that_has_not_ended_for_good() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let entries = vec!["H1. Cart".to_string()];
        let propose = || fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &entries, None, "Ready.");
        let (held, stopped) = (propose().await.unwrap(), propose().await.unwrap());
        fx.core.note_wave_end(&held.id, Some(HostEnd::HostFailed), Some("the runner died"), &[], &[]).await.unwrap();
        assert!(fx.core.note_wave_workflow(&held.id, "wf-0123abcd", &serde_json::json!({})).await.unwrap());
        assert_eq!(fx.core.wave_in(&fx.scope, &held.id).await.unwrap().workflow.as_deref(), Some("wf-0123abcd"));
        assert!(fx.core.stop_hosted_wave(&stopped.id, "You stopped it.").await.unwrap());
        assert!(!fx.core.note_wave_workflow(&stopped.id, "wf-0123abce", &serde_json::json!({})).await.unwrap(), "a Stop just before starts no workflow");
        let kept = fx.core.wave_in(&fx.scope, &stopped.id).await.unwrap();
        assert_eq!((kept.workflow, kept.said.as_deref()), (None, Some("You stopped it.")));
    }

    #[tokio::test]
    async fn a_base_waves_agent_gets_a_worktree_cut_from_the_base_and_a_brief_that_builds_on_it() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        repo_files(&routes, true, true);
        harness_files(&routes, true, true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let entries = vec!["H1. Cart".to_string()];
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &entries, Some("harness"), "Ready.").await.unwrap();
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let run = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap();
        assert_eq!(run.spec.base, "harness", "the worktree is cut from the base, where its plan, goals and gates were checked");
        assert_eq!(fx.core.wave_default_branch(&run.id).await.unwrap().as_deref(), Some("main"), "the default branch is kept for the push guard");
        assert_eq!(run.spec.brief, wave_brief("acme/webshop", "docs/plan.md", &entries, Some("harness")));
        assert!(run.spec.brief.contains("opens each pull request against `harness`"), "{}", run.spec.brief);
    }

    #[tokio::test]
    async fn a_wave_with_no_base_reads_the_default_branch_and_gets_the_brief_it_always_had() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        let routes = fx.github_routes.clone().unwrap();
        repo_files(&routes, true, true);
        harness_files(&routes, true, false, false);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1".into()], None, "Ready.").await.unwrap();
        assert_eq!(wave.base, None);
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let run = fx.core.start_wave(&fx.scope, &fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap(), plan).await.unwrap();
        assert_eq!(run.spec.brief, wave_brief("acme/webshop", "docs/plan.md", &["H1".into()], None));
        assert!(run.spec.brief.contains("from the default branch.") && !run.spec.brief.contains("harness"));
        assert_eq!(run.spec.base, "main", "its worktree is cut from the default branch, as before");
        assert_eq!(fx.core.wave_default_branch(&run.id).await.unwrap(), None, "the guard watches the run's base alone");
    }

    #[tokio::test]
    async fn a_wave_starts_only_when_its_agent_runs_on_claude_and_stays_proposed_otherwise() {
        use crate::connections::{default_claude, remove_provider, ProviderInstance};
        use crate::model_choice::ModelChoice;
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let dir = fx.core.data_dir();
        AppConfig::update(&dir, |config| {
            for (id, driver, name) in [("codex", Driver::Codex, "Codex work"), ("gemini", Driver::Gemini, "Gemini"), ("claude_2", Driver::Claude, "Claude work")] {
                config.providers.push(ProviderInstance { id: id.into(), driver, display_name: name.into(), ..default_claude() });
            }
        })
        .unwrap();
        let pick = |id: &str| Some(ModelChoice { instance_id: id.into(), model: "default".into(), effort: None });
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = |n: usize| ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: format!("wave-{n}") };
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let entries = ["H1".to_string()];
        let propose = || fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &entries, None, "Ready.");
        let wave = propose().await.unwrap();
        let on = |choice: Option<ModelChoice>| fx.core.set_workstream_model(&fx.scope, &ws.id, choice);

        let refused = |name: &str| format!("Waves run on Claude, and this workstream's agents run on {name}. Pick a Claude login for this workstream's agents, then start the wave.");
        for (id, name) in [("codex", "Codex work"), ("gemini", "Gemini")] {
            on(pick(id)).await.unwrap();
            assert_eq!(fx.core.start_wave(&fx.scope, &wave, plan(1)).await.unwrap_err().to_string(), refused(name), "the workstream's choice");
        }
        on(None).await.unwrap();
        AppConfig::update(&dir, |config| config.models.agents = pick("codex")).unwrap();
        assert_eq!(fx.core.start_wave(&fx.scope, &wave, plan(1)).await.unwrap_err().to_string(), refused("Codex work"), "the Settings default");
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().state, WaveState::Proposed);
        assert!(fx.core.runs_in(&fx.scope, &crate::domain::RunQuery::default()).await.unwrap().is_empty(), "nothing was queued");

        on(pick("claude_2")).await.unwrap();
        let run = fx.core.start_wave(&fx.scope, &wave, plan(1)).await.unwrap();
        assert_eq!(run.runs_on, pick("claude_2"), "another Claude login, over the Settings default");

        on(None).await.unwrap();
        AppConfig::update(&dir, |config| config.models.agents = None).unwrap();
        let run = fx.core.start_wave(&fx.scope, &propose().await.unwrap(), plan(2)).await.unwrap();
        assert_eq!(run.runs_on, None, "no choice starts");

        on(pick("codex")).await.unwrap();
        AppConfig::update(&dir, |config| {
            remove_provider(config, "codex");
        })
        .unwrap();
        let run = fx.core.start_wave(&fx.scope, &propose().await.unwrap(), plan(3)).await.unwrap();
        assert_eq!(run.runs_on, pick("codex"), "a removed login queues, and the run waits for another");
    }

    #[tokio::test]
    async fn a_proposed_wave_is_declined_once_and_then_cannot_be_started() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1".into()], None, "Ready.").await.unwrap();
        fx.core.decline_wave(&fx.scope, &wave.id).await.unwrap();
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().state, WaveState::Declined);
        assert!(fx.core.decline_wave(&fx.scope, &wave.id).await.is_err());
        assert!(fx.core.wave_to_start(&fx.scope, &wave.id).await.unwrap_err().to_string().contains("already started or declined"));
        assert!(fx.core.wave_to_resume(&fx.scope, &wave.id).await.is_err());
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let late = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap_err().to_string();
        assert!(late.contains("already started or declined"), "a start read before the decline queues nothing: {late}");
        assert!(fx.core.runs_in(&fx.scope, &crate::domain::RunQuery::default()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_wave_cancelled_while_it_queued_reads_stopped_and_offers_no_resume() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1".into()], None, "Ready.").await.unwrap();
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let mut run = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap();
        assert_eq!(run.harness_session, None);
        run.state = crate::domain::RunState::Stopped;
        fx.core.with_app_db(|db| db.save_run(&run)).await.unwrap();
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().state, WaveState::Stopped);
        assert!(fx.core.wave_to_resume(&fx.scope, &wave.id).await.is_err());
    }

    #[tokio::test]
    async fn a_wave_whose_agent_finished_blocked_reads_blocked_and_can_be_resumed_and_a_done_one_cannot() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        repo_files(fx.github_routes.as_ref().unwrap(), true, true);
        let ws = fx.core.open_workstream(&fx.scope, None, Some("Release 2".into())).await.unwrap();
        let wave = fx.core.propose_wave(&fx.scope, &ws.id, "acme/webshop", "docs/plan.md", &["H1".into()], None, "Ready.").await.unwrap();
        let clone = fx.home.join("Gossamr/agents/acme/webshop");
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        let plan = ClonePlan { path: clone.canonicalize().unwrap(), base: "main".into(), name: "wave-1".into() };
        let mut run = fx.core.start_wave(&fx.scope, &wave, plan).await.unwrap();
        run.state = crate::domain::RunState::Done;
        run.loose_ends = Some(crate::domain::LooseEnds { blocked: true, ..Default::default() });
        fx.core.with_app_db(|db| db.save_run(&run)).await.unwrap();
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().state, WaveState::Blocked);
        assert_eq!(fx.core.wave_to_resume(&fx.scope, &wave.id).await.unwrap(), (run.id.clone(), RESUME_BLOCKED), "its workflow ended, so it is not resumed");
        run.loose_ends = None;
        fx.core.with_app_db(|db| db.save_run(&run)).await.unwrap();
        assert_eq!(fx.core.wave_in(&fx.scope, &wave.id).await.unwrap().state, WaveState::Done);
        assert!(fx.core.wave_to_resume(&fx.scope, &wave.id).await.unwrap_err().to_string().contains(WAVE_NOT_RESUMABLE));
    }

    #[tokio::test]
    async fn a_run_that_cant_be_told_from_a_waves_counts_as_one_so_it_is_never_carried_on() {
        let fx = fixture_watching(&["acme/webshop"]).await;
        assert!(!fx.core.is_wave_run("r-1").await);
        fx.core.with_app_db(|db| db.lose_waves()).await.unwrap();
        assert!(fx.core.is_wave_run("r-1").await);
        assert_eq!(fx.core.wave_run("r-1").await, None, "the guard reads it as unknown, which runs no workflow");
    }
}
