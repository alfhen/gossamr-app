//! Each repo's landing settings: who merges, the review bot whose approval counts, and when the person first landed a
//! wave there themself. Also each pull request a wave asks to land: the commit that was verified and the merge-safety
//! verdict on it.

use rusqlite::{params, OptionalExtension};

use super::Db;
use crate::error::Result;
use crate::inbox::landing::{Candidate, Landed, LandingMode, RepoLanding, Verdict};

/// A stored mode this build doesn't know is "I merge".
fn mode_of(stored: &str) -> LandingMode {
    if stored == "allFive" { LandingMode::AllFive } else { LandingMode::Person }
}

impl Db {
    pub fn landing_settings(&self, connection_id: &str) -> Result<Vec<RepoLanding>> {
        let mut stmt = self.conn.prepare("SELECT repo, mode, review_bot, person_landed_at FROM landing_repos WHERE connection_id = ?1 ORDER BY repo")?;
        let rows = stmt.query_map([connection_id], |r| {
            Ok(RepoLanding { repo: r.get(0)?, mode: mode_of(&r.get::<_, String>(1)?), review_bot: r.get(2)?, person_landed_at: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The settings of one repo: "I merge" with no bot when it has none.
    pub fn repo_landing(&self, connection_id: &str, repo: &str) -> Result<RepoLanding> {
        let found = self.landing_settings(connection_id)?.into_iter().find(|r| r.repo.eq_ignore_ascii_case(repo));
        Ok(found.unwrap_or_else(|| RepoLanding { repo: repo.into(), ..RepoLanding::default() }))
    }

    pub fn set_landing_settings(&self, connection_id: &str, repo: &str, mode: LandingMode, review_bot: Option<&str>) -> Result<()> {
        let mode = match mode {
            LandingMode::AllFive => "allFive",
            LandingMode::Person => "person",
        };
        self.conn.execute(
            "INSERT INTO landing_repos (connection_id, repo, mode, review_bot) VALUES (?1, lower(?2), ?3, ?4)
             ON CONFLICT(connection_id, repo) DO UPDATE SET mode = ?3, review_bot = ?4",
            params![connection_id, repo, mode, review_bot],
        )?;
        Ok(())
    }

    /// Records that the person landed a wave in the repo `landed` names themself. The first time is kept. Only your own
    /// Merge of a wave's pull request in Gossamr makes a `Landed` (`Core::merge_yourself`), once GitHub says it merged.
    pub fn record_person_landing(&self, connection_id: &str, landed: &Landed, at: &str) -> Result<()> {
        let repo = landed.repo();
        self.conn.execute(
            "INSERT INTO landing_repos (connection_id, repo, mode, person_landed_at) VALUES (?1, lower(?2), 'person', ?3)
             ON CONFLICT(connection_id, repo) DO UPDATE SET person_landed_at = coalesce(person_landed_at, ?3)",
            params![connection_id, repo, at],
        )?;
        Ok(())
    }

    /// Makes the next record of your landing fail, as a full disk or a locked file would.
    #[cfg(test)]
    pub fn break_person_landing(&self) {
        self.conn
            .execute_batch(
                "CREATE TRIGGER no_landing_insert BEFORE INSERT ON landing_repos BEGIN SELECT RAISE(FAIL, 'disk I/O error'); END;
                 CREATE TRIGGER no_landing_update BEFORE UPDATE ON landing_repos BEGIN SELECT RAISE(FAIL, 'disk I/O error'); END;",
            )
            .unwrap();
    }

    /// The verified commit and verdict recorded for a pull request, if a wave recorded any.
    pub fn landing_candidate(&self, connection_id: &str, repo: &str, number: u64) -> Result<Option<Candidate>> {
        let row = self
            .conn
            .query_row(
                "SELECT verified_sha, verdict_safe, verdict_sha, verdict_session, built_or_reviewed_by FROM landing_candidates
                 WHERE connection_id = ?1 AND repo = lower(?2) AND number = ?3",
                params![connection_id, repo, number as i64],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<bool>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?)),
            )
            .optional()?;
        let Some((verified_sha, safe, sha, session, by)) = row else { return Ok(None) };
        // A verdict missing a part, or whose list of sessions can't be read, is no verdict.
        let verdict = match (safe, sha, session, serde_json::from_str(&by)) {
            (Some(safe), Some(sha), Some(session), Ok(built_or_reviewed_by)) => Some(Verdict { safe, sha, session, built_or_reviewed_by }),
            _ => None,
        };
        Ok(Some(Candidate { repo: repo.to_lowercase(), number, verified_sha, verdict }))
    }

    /// Records the pull request a wave asks to land, as its workflow's journal says.
    pub fn record_landing_candidate(&self, connection_id: &str, c: &Candidate) -> Result<()> {
        let v = c.verdict.as_ref();
        self.conn.execute(
            "INSERT OR REPLACE INTO landing_candidates (connection_id, repo, number, verified_sha, verdict_safe, verdict_sha, verdict_session, built_or_reviewed_by)
             VALUES (?1, lower(?2), ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                connection_id,
                c.repo,
                c.number as i64,
                c.verified_sha,
                v.map(|v| v.safe),
                v.map(|v| v.sha.as_str()),
                v.map(|v| v.session.as_str()),
                serde_json::to_string(&v.map(|v| v.built_or_reviewed_by.clone()).unwrap_or_default())?,
            ],
        )?;
        Ok(())
    }
}
