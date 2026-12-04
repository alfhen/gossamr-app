//! Reports an agent made in its result, and those an earlier release stored from its report tool.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

use super::{stamp, Db};
use crate::error::Result;
use crate::runs::report::{Report, StoredReport};

fn parsed(at: Option<String>) -> Option<DateTime<Utc>> {
    at.and_then(|a| DateTime::parse_from_rfc3339(&a).ok()).map(|d| d.with_timezone(&Utc))
}

fn row_of(tx: &Connection, run_id: &str) -> Result<Option<StoredReport>> {
    let row = tx
        .query_row("SELECT report, revision, calls, rejections, stale, first_at, last_at FROM run_reports WHERE run_id = ?1", params![run_id], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, u32>(1)?, r.get::<_, u32>(2)?, r.get::<_, u32>(3)?, r.get::<_, i64>(4)?, r.get::<_, Option<String>>(5)?, r.get::<_, Option<String>>(6)?))
        })
        .optional()?;
    Ok(row.map(|(report, revision, calls, rejections, stale, first_at, last_at)| StoredReport {
        // A stored report that no longer parses reads as none, as a run blob that does not does elsewhere.
        report: report.and_then(|r| serde_json::from_str(&r).ok()),
        revision,
        calls,
        rejections,
        stale: stale != 0,
        first_at: parsed(first_at),
        last_at: parsed(last_at),
    }))
}

fn save(tx: &Connection, run_id: &str, row: &StoredReport) -> Result<()> {
    let report = row.report.as_ref().map(serde_json::to_string).transpose()?;
    tx.execute(
        "INSERT INTO run_reports (run_id, report, revision, calls, rejections, stale, first_at, last_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(run_id) DO UPDATE SET report = ?2, revision = ?3, calls = ?4, rejections = ?5, stale = ?6, first_at = ?7, last_at = ?8",
        params![run_id, report, row.revision, row.calls, row.rejections, i64::from(row.stale), row.first_at.map(stamp), row.last_at.map(stamp)],
    )?;
    Ok(())
}

impl Db {
    /// Keeps a harness session's `result` as the run's report, a revision of any it had. The caller holds the
    /// transaction that applies the event, so the report is kept once, with the event.
    pub(crate) fn keep_result(&self, run_id: &str, report: Report, now: DateTime<Utc>) -> Result<()> {
        let mut row = row_of(&self.conn, run_id)?.unwrap_or(StoredReport { report: None, revision: 0, calls: 0, rejections: 0, stale: false, first_at: None, last_at: None });
        row.revision += 1;
        row.stale = false;
        row.first_at.get_or_insert(now);
        row.last_at = Some(now);
        row.report = Some(report);
        save(&self.conn, run_id, &row)
    }

    /// The run's report row, or `None` when the run was never offered the tool.
    pub fn report(&self, run_id: &str) -> Result<Option<StoredReport>> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)?;
        row_of(&tx, run_id)
    }
}
