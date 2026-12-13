//! The waves Pip proposed and the person started or declined.

use chrono::{DateTime, Utc};
use rusqlite::{params, OptionalExtension, Row};

use super::Db;
use crate::domain::wave::{Wave, WaveState};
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
    let unsure: Vec<(String, String)> = r.get::<_, Option<String>>(16)?.and_then(|unsure| serde_json::from_str(&unsure).ok()).unwrap_or_default();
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
    })
}

const COLUMNS: &str = "id, connection_id, workstream, repo, plan, entries, why, state, run_id, proposed_at, decided_at, base, prep, workflow, args, said, unsure";

/// How a wave on the host ended, as `ended` keeps it.
fn ended(state: WaveState) -> Option<&'static str> {
    match state {
        WaveState::Done => Some("done"),
        WaveState::Blocked => Some("blocked"),
        WaveState::Failed => Some("failed"),
        _ => None,
    }
}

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

    /// Settles a proposed wave as started on the host, with the name of its prep's run. False when it was no longer
    /// proposed.
    pub fn start_wave_on_host(&self, id: &str, prep: &str, at: DateTime<Utc>) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE waves SET state = 'started', prep = ?2, decided_at = ?3, said = NULL WHERE id = ?1 AND state = 'proposed'",
            params![id, prep, at.to_rfc3339()],
        )?;
        Ok(changed == 1)
    }

    /// Notes the wave workflow's run, and the checked arguments it was started with.
    pub fn note_wave_workflow(&self, id: &str, workflow: &str, args: &serde_json::Value) -> Result<()> {
        self.conn.execute("UPDATE waves SET workflow = ?2, args = ?3, said = NULL WHERE id = ?1", params![id, workflow, args.to_string()])?;
        Ok(())
    }

    /// Notes why a wave on the host stopped, how it ended when it did (`state` done, blocked or failed), and the steps
    /// it left unfinished, as `[key, label]`.
    pub fn note_wave_end(&self, id: &str, state: Option<WaveState>, said: Option<&str>, unsure: &[(String, String)]) -> Result<()> {
        let unsure = serde_json::to_string(unsure)?;
        self.conn.execute("UPDATE waves SET ended = ?2, said = ?3, unsure = ?4 WHERE id = ?1", params![id, state.and_then(ended), said, unsure])?;
        Ok(())
    }

    /// How a wave on the host ended, once it has.
    pub fn wave_ended(&self, id: &str) -> Result<Option<WaveState>> {
        let ended = self.conn.query_row("SELECT ended FROM waves WHERE id = ?1", [id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten();
        Ok(match ended.as_deref() {
            Some("done") => Some(WaveState::Done),
            Some("blocked") => Some(WaveState::Blocked),
            Some("failed") => Some(WaveState::Failed),
            _ => None,
        })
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
