//! The waves Pip proposed and the person started or declined.

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Row};

use super::Db;
use crate::domain::wave::{HostEnd, Wave, WaveState};
use crate::error::Result;

/// A started wave's state is read from its run, so it is stored as `started`.
fn stored(state: WaveState) -> &'static str {
    match state {
        WaveState::Proposed => "proposed",
        WaveState::Declined => "declined",
        _ => "started",
    }
}

fn parse_at(at: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(at).map(|d| d.with_timezone(&Utc)).unwrap_or_default()
}

fn wave(r: &Row<'_>) -> rusqlite::Result<Wave> {
    let state = match r.get::<_, String>(7)?.as_str() {
        "proposed" => WaveState::Proposed,
        "declined" => WaveState::Declined,
        _ => WaveState::Running,
    };
    let pairs = |at: usize| -> rusqlite::Result<Vec<(String, String)>> { Ok(r.get::<_, Option<String>>(at)?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()) };
    let (unsure, forget) = (pairs(16)?, pairs(17)?);
    Ok(Wave {
        id: r.get(0)?,
        connection_id: r.get(1)?,
        workstream: r.get(2)?,
        repo: r.get(3)?,
        plan: r.get(4)?,
        entries: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        why: r.get(6)?,
        state,
        run_id: r.get(8)?,
        proposed_at: parse_at(&r.get::<_, String>(9)?),
        decided_at: r.get::<_, Option<String>>(10)?.as_deref().map(parse_at),
        base: r.get(11)?,
        prep: r.get(12)?,
        workflow: r.get(13)?,
        args: r.get::<_, Option<String>>(14)?.and_then(|args| serde_json::from_str(&args).ok()),
        said: r.get(15)?,
        unsure: unsure.iter().map(|(_, label)| label.clone()).collect(),
        unsure_keys: unsure.into_iter().map(|(key, _)| key).collect(),
        forget: forget.iter().map(|(_, label)| label.clone()).collect(),
        forget_keys: forget.into_iter().map(|(key, _)| key).collect(),
        resumable: false,
        calls: r.get::<_, Option<String>>(18)?.and_then(|calls| serde_json::from_str(&calls).ok()).unwrap_or_default(),
        landing: r.get::<_, Option<String>>(19)?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default(),
    })
}

const COLUMNS: &str = "id, connection_id, workstream, repo, plan, entries, why, state, run_id, proposed_at, decided_at, base, prep, workflow, args, said, unsure, forget, calls, landing";

impl Db {
    pub fn insert_wave(&self, w: &Wave) -> Result<()> {
        self.conn.execute(
            "INSERT INTO waves (id, connection_id, workstream, repo, plan, entries, why, state, run_id, proposed_at, decided_at, base)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![w.id, w.connection_id, w.workstream, w.repo, w.plan, serde_json::to_string(&w.entries)?, w.why, stored(w.state), w.run_id, w.proposed_at.to_rfc3339(), w.decided_at.map(|d| d.to_rfc3339()), w.base],
        )?;
        Ok(())
    }

    /// The account's waves, newest first. A started one reads `Running` here; its run says more.
    pub fn waves(&self, connection_id: &str) -> Result<Vec<Wave>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {COLUMNS} FROM waves WHERE connection_id = ?1 ORDER BY proposed_at DESC, id"))?;
        let rows = stmt.query_map([connection_id], wave)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn wave(&self, id: &str) -> Result<Option<Wave>> {
        Ok(self.conn.query_row(&format!("SELECT {COLUMNS} FROM waves WHERE id = ?1"), [id], wave).optional()?)
    }

    /// Notes the default branch a wave with a base was started beside, so its agent's pushes there are refused too.
    pub fn note_wave_default_branch(&self, id: &str, branch: &str) -> Result<()> {
        self.conn.execute("UPDATE waves SET default_branch = ?2 WHERE id = ?1", params![id, branch])?;
        Ok(())
    }

    /// The default branch noted for the wave run `run_id` is the agent or a session of, when it has a base.
    pub fn wave_default_branch(&self, run_id: &str) -> Result<Option<String>> {
        let query = "SELECT default_branch FROM waves WHERE run_id = ?1 OR id = (SELECT wave_id FROM wave_calls WHERE run_id = ?1)";
        Ok(self.conn.query_row(query, [run_id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    /// Whether run `run_id` is a wave's agent, or one of the sessions of a wave on the host.
    pub fn is_wave_run(&self, run_id: &str) -> Result<bool> {
        let wave = self.conn.query_row("SELECT 1 FROM waves WHERE run_id = ?1", [run_id], |_| Ok(())).optional()?.is_some();
        Ok(wave || self.wave_of_call(run_id)?.is_some())
    }

    /// The wave on the host whose session run `run_id` follows.
    pub fn wave_of_call(&self, run_id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT wave_id FROM wave_calls WHERE run_id = ?1", [run_id], |r| r.get(0)).optional()?)
    }

    /// The sessions of a wave on the host that a run follows, and their runs.
    pub fn wave_calls(&self, wave_id: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare("SELECT session, run_id FROM wave_calls WHERE wave_id = ?1")?;
        let rows = stmt.query_map([wave_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn insert_wave_call(&self, run_id: &str, wave_id: &str, session: &str) -> Result<()> {
        self.conn.execute("INSERT INTO wave_calls (run_id, wave_id, session) VALUES (?1, ?2, ?3)", params![run_id, wave_id, session])?;
        Ok(())
    }

    /// Moves run `run_id` from the session it followed to `session`, the call's new one, as a call of `wave_id`.
    pub fn rebind_wave_call(&self, run_id: &str, wave_id: &str, session: &str) -> Result<()> {
        self.atomically(|db| {
            db.conn.execute("DELETE FROM wave_calls WHERE run_id = ?1", [run_id])?;
            db.conn.execute("DELETE FROM run_sessions WHERE run_id = ?1", [run_id])?;
            db.insert_wave_call(run_id, wave_id, session)?;
            db.bind_run_session(run_id, session)
        })
    }

    /// Notes that the call whose session is `session` ended, as its journal says.
    pub fn note_wave_call_ended(&self, session: &str) -> Result<bool> {
        Ok(self.conn.execute("UPDATE wave_calls SET ended = 1 WHERE session = ?1 AND ended = 0", [session])? == 1)
    }

    /// Whether the call run `run_id` follows has ended, as its journal said; None when it follows no wave's call.
    pub fn wave_call_ended(&self, run_id: &str) -> Result<Option<bool>> {
        Ok(self.conn.query_row("SELECT ended FROM wave_calls WHERE run_id = ?1", [run_id], |r| r.get::<_, bool>(0)).optional()?)
    }

    /// Settles a proposed wave as started on the host, with the name of its prep's run. False when it was no longer
    /// proposed.
    pub fn start_wave_on_host(&self, id: &str, prep: &str, at: DateTime<Utc>) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE waves SET state = 'started', prep = ?2, decided_at = ?3, said = NULL WHERE id = ?1 AND state = 'proposed'",
            params![id, prep, at.to_rfc3339()],
        )?;
        Ok(changed == 1)
    }

    /// Notes the wave workflow's run, and the checked arguments it was started with. False when the wave ended for good,
    /// so no workflow starts.
    pub fn note_wave_workflow(&self, id: &str, workflow: &str, args: &serde_json::Value) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE waves SET workflow = ?2, args = ?3, said = NULL WHERE id = ?1 AND (ended IS NULL OR ended = 'host_failed')",
            params![id, workflow, args.to_string()],
        )?;
        Ok(changed == 1)
    }

    /// Takes back the wave workflow's run `workflow`, whose host never started.
    pub fn forget_wave_workflow(&self, id: &str, workflow: &str) -> Result<()> {
        self.conn.execute("UPDATE waves SET workflow = NULL, args = NULL WHERE id = ?1 AND workflow = ?2", params![id, workflow])?;
        Ok(())
    }

    /// Notes why a wave on the host stopped, how it ended when it did, the steps it left unfinished and the calls it
    /// can go on only without, each as `[key, label]`. Nothing changes a wave that ended for good.
    pub fn note_wave_end(&self, id: &str, end: Option<HostEnd>, said: Option<&str>, unsure: &[(String, String)], forget: &[(String, String)]) -> Result<()> {
        let (unsure, forget) = (serde_json::to_string(unsure)?, serde_json::to_string(forget)?);
        self.conn.execute(
            "UPDATE waves SET ended = ?2, said = ?3, unsure = ?4, forget = ?5 WHERE id = ?1 AND (ended IS NULL OR ended = 'host_failed')",
            params![id, end.map(HostEnd::as_str), said, unsure, forget],
        )?;
        Ok(())
    }

    /// Keeps what the journals list of the wave's calls.
    pub fn note_wave_calls(&self, id: &str, calls: &[crate::domain::wave_host::WaveCall]) -> Result<()> {
        self.conn.execute("UPDATE waves SET calls = ?2 WHERE id = ?1", params![id, serde_json::to_string(calls)?])?;
        Ok(())
    }

    /// Sets how the wave ended, over any end it had, for a test of an end that raced another.
    #[cfg(test)]
    pub fn force_wave_end(&self, id: &str, end: HostEnd) -> Result<()> {
        self.conn.execute("UPDATE waves SET ended = ?2 WHERE id = ?1", params![id, end.as_str()])?;
        Ok(())
    }

    /// How each pull request of the wave landed.
    pub fn note_wave_landing(&self, id: &str, landing: &[crate::domain::wave_landing::PrLanding]) -> Result<()> {
        self.conn.execute("UPDATE waves SET landing = ?2 WHERE id = ?1", params![id, serde_json::to_string(landing)?])?;
        Ok(())
    }

    /// How one pull request of the wave landed, replacing what was kept for it and leaving the others as they are, so
    /// the wave's own landing and your Merge never undo each other's outcome.
    pub fn note_pr_landing(&self, id: &str, entry: &crate::domain::wave_landing::PrLanding) -> Result<()> {
        // Read and written under the write lock, so another app process's outcome is never written over from an older read.
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)?;
        let kept: Option<String> = tx.query_row("SELECT landing FROM waves WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten();
        let mut landing: Vec<crate::domain::wave_landing::PrLanding> = kept.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        match landing.iter_mut().find(|l| l.pr == entry.pr) {
            // A merge is for good: an outcome written from an older read never undoes it.
            Some(kept) if kept.merged && !entry.merged => {}
            Some(kept) => *kept = entry.clone(),
            None => landing.push(entry.clone()),
        }
        self.note_wave_landing(id, &landing)?;
        tx.commit()?;
        Ok(())
    }

    /// How a wave on the host ended, or why its last host stopped when its workflow failed.
    pub fn wave_ended(&self, id: &str) -> Result<Option<HostEnd>> {
        let ended = self.conn.query_row("SELECT ended FROM waves WHERE id = ?1", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten();
        Ok(ended.as_deref().and_then(HostEnd::parse))
    }

    /// Settles a proposed wave as declined, or as started on `run_id`. False when it was no longer proposed.
    pub fn settle_wave(&self, id: &str, state: WaveState, run_id: Option<&str>, at: DateTime<Utc>) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE waves SET state = ?2, run_id = ?3, decided_at = ?4 WHERE id = ?1 AND state = 'proposed'",
            params![id, stored(state), run_id, at.to_rfc3339()],
        )?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
impl Db {
    /// Drops the waves table, so a test can see what a read that fails gives.
    pub fn lose_waves(&self) -> Result<()> {
        self.conn.execute_batch("DROP TABLE waves")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::wave_landing::PrLanding;

    fn landed(pr: &str, merged: bool) -> PrLanding {
        PrLanding { pr: pr.into(), number: Some(41), merged, said: if merged { "Merged.".into() } else { "You merge it.".into() }, sha: None, blocked: None }
    }

    #[test]
    fn a_landing_noted_while_another_process_writes_one_keeps_both() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        let db = Db::open_app(&path).unwrap();
        db.conn
            .execute("INSERT INTO waves (id, connection_id, workstream, repo, plan, entries, why, state, proposed_at) VALUES ('w', 'c', 'ws', 'acme/shop', 'p.md', '[]', '', 'done', '')", [])
            .unwrap();
        // The other process holds the write lock while this one notes its outcome.
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let noting = std::thread::spawn(move || db.note_pr_landing("w", &landed("H1", true)).map(|()| db));
        std::thread::sleep(std::time::Duration::from_millis(400));
        other.execute("UPDATE waves SET landing = ?1 WHERE id = 'w'", [serde_json::to_string(&[landed("H2", true)]).unwrap()]).unwrap();
        other.execute_batch("COMMIT").unwrap();
        let db = noting.join().unwrap().unwrap();
        let mut kept: Vec<_> = db.wave("w").unwrap().unwrap().landing.into_iter().map(|l| (l.pr, l.merged)).collect();
        kept.sort();
        assert_eq!(kept, [("H1".to_owned(), true), ("H2".to_owned(), true)], "the other process's merge is kept");
    }
}
