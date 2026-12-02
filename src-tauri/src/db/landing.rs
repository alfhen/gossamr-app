//! Each repo's landing settings: who merges, the review bot whose approval counts, and when the person first landed a
//! wave there themself.

use rusqlite::params;

use super::Db;
use crate::error::Result;
use crate::inbox::landing::{LandingMode, RepoLanding};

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

    /// Records that the person landed a wave in `repo` themself. The first time is kept.
    #[cfg(test)]
    pub fn record_person_landing(&self, connection_id: &str, repo: &str, at: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO landing_repos (connection_id, repo, mode, person_landed_at) VALUES (?1, lower(?2), 'person', ?3)
             ON CONFLICT(connection_id, repo) DO UPDATE SET person_landed_at = coalesce(person_landed_at, ?3)",
            params![connection_id, repo, at],
        )?;
        Ok(())
    }
}
