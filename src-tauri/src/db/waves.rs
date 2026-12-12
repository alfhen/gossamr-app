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
    })
}

const COLUMNS: &str = "id, connection_id, workstream, repo, plan, entries, why, state, run_id, proposed_at, decided_at, base";

impl Db {
    pub fn insert_wave(&self, w: &Wave) -> Result<()> {
        self.conn.execute(
            &format!("INSERT INTO waves ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)"),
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

    /// The default branch noted for the wave run `run_id` is the agent of, when it has a base.
    pub fn wave_default_branch(&self, run_id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT default_branch FROM waves WHERE run_id = ?1", [run_id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    /// Whether run `run_id` is a wave's agent.
    pub fn is_wave_run(&self, run_id: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT 1 FROM waves WHERE run_id = ?1", [run_id], |_| Ok(())).optional()?.is_some())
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
