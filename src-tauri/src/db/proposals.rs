//! Proposals as stored: the whole value in `data`, with the columns lists narrow on kept in step with it.

use chrono::{DateTime, Utc};
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, OptionalExtension};

use super::{stamp, Db};
use crate::domain::{Intent, MaybePosted, Proposal, ProposalQuery, ProposalState, StateKind};
use crate::error::{Error, Result};

/// The error a proposal keeps when Gossamr closed while it was being applied.
pub const INTERRUPTED_NOTE: &str = "Gossamr closed while this was being applied. Check whether it went through before trying again.";

/// The connection a draft is stored under, and so the one whose tracker or code host applies it.
pub fn connection_of(p: &Proposal) -> String {
    match &p.intent {
        Intent::Create { container, .. } => container.connection_id.clone(),
        Intent::StartRun { connection_id, .. } | Intent::FollowUp { connection_id, .. } | Intent::RunAnswer { connection_id, .. } => connection_id.clone(),
        // A review of a ticket's pull request is listed with the ticket's other drafts, so an item's query finds it; one
        // with no ticket goes by the code host's connection.
        Intent::GithubReview { item: Some(item), .. } => item.connection_id.clone(),
        Intent::GithubReview { connection_id, .. } => connection_id.clone(),
        other => other.target().map(|t| t.connection_id.clone()).unwrap_or_default(),
    }
}

/// Whether `p` is made for `connection_id`: it would be applied there, or a review would be posted there.
pub fn is_for(p: &Proposal, connection_id: &str) -> bool {
    match &p.intent {
        Intent::GithubReview { connection_id: host, .. } => host == connection_id,
        _ => connection_of(p) == connection_id,
    }
}

impl Db {
    pub fn insert_proposal(&self, p: &Proposal) -> Result<()> {
        let item_id = p.target().map(|t| t.external_id.clone());
        self.conn.execute(
            "INSERT INTO proposals (id, connection_id, item_id, state, created_at, updated_at, data, origin_kind, workstream)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                p.id,
                connection_of(p),
                item_id,
                p.state.kind().as_str(),
                stamp(p.created_at),
                stamp(p.updated_at),
                serde_json::to_string(p)?,
                p.origin.kind(),
                p.workstream()
            ],
        )?;
        Ok(())
    }

    /// Replaces a stored proposal. Returns false when there is none with that id.
    pub fn save_proposal(&self, p: &Proposal) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE proposals SET state = ?2, updated_at = ?3, data = ?4, origin_kind = ?5, workstream = ?6 WHERE id = ?1",
            params![p.id, p.state.kind().as_str(), stamp(p.updated_at), serde_json::to_string(p)?, p.origin.kind(), p.workstream()],
        )?;
        Ok(n > 0)
    }

    pub fn proposal(&self, id: &str) -> Result<Option<Proposal>> {
        let mut sql = String::from("SELECT data FROM proposals WHERE id = ?");
        let mut args: Vec<Sql> = vec![Sql::Text(id.into())];
        self.visible(&mut sql, &mut args);
        let data: Option<String> = self.conn.query_row(&sql, params_from_iter(args), |r| r.get(0)).optional()?;
        Ok(data.map(|d| serde_json::from_str(&d)).transpose()?)
    }

    /// Proposals matching the query, newest first.
    pub fn proposals(&self, q: &ProposalQuery) -> Result<Vec<Proposal>> {
        let mut sql = String::from("SELECT data FROM proposals WHERE 1 = 1");
        let mut args: Vec<Sql> = Vec::new();
        if let Some(states) = &q.states {
            let marks = vec!["?"; states.len()].join(",");
            sql.push_str(&format!(" AND state IN ({marks})"));
            args.extend(states.iter().map(|s| Sql::Text(s.as_str().into())));
        }
        if let Some(item) = &q.item {
            sql.push_str(" AND connection_id = ? AND item_id = ?");
            args.push(Sql::Text(item.connection_id.clone()));
            args.push(Sql::Text(item.external_id.clone()));
        }
        if let Some(c) = &q.connection_id {
            sql.push_str(" AND connection_id = ?");
            args.push(Sql::Text(c.clone()));
        }
        if let Some(w) = &q.workstream {
            sql.push_str(" AND workstream = ?");
            args.push(Sql::Text(w.clone()));
        }
        self.visible(&mut sql, &mut args);
        sql.push_str(" ORDER BY created_at DESC, id");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// Moves a pending proposal to `Applying` and returns it, or `None` when it wasn't pending. The state column is
    /// the guard, so two callers can't both start the same proposal. The stored copy has no `error` while it applies;
    /// the one returned keeps the last attempt's, so the write can tell a retry after a lost answer from a first try.
    pub fn begin_applying(&self, id: &str, at: DateTime<Utc>) -> Result<Option<Proposal>> {
        if self.proposal(id)?.is_none() {
            return Ok(None);
        }
        let tx = self.conn.unchecked_transaction()?;
        let claimed = tx.execute(
            "UPDATE proposals SET state = 'applying' WHERE id = ?1 AND state = 'pending'",
            params![id],
        )?;
        if claimed == 0 {
            return Ok(None);
        }
        let data: String = tx.query_row("SELECT data FROM proposals WHERE id = ?1", params![id], |r| r.get(0))?;
        let mut p: Proposal = serde_json::from_str(&data)?;
        if let Some(reason) = crate::proposals::untracked_reason(&p.intent) {
            return Err(Error::Proposal(reason.into()));
        }
        p.state = ProposalState::Applying;
        p.updated_at = at;
        let last = p.error.take();
        tx.execute(
            "UPDATE proposals SET updated_at = ?2, data = ?3 WHERE id = ?1",
            params![id, stamp(at), serde_json::to_string(&p)?],
        )?;
        tx.commit()?;
        p.error = last;
        Ok(Some(p))
    }

    /// Moves a pending `GithubReview` to `Applying` and returns it, or `None` when it wasn't pending. Like
    /// `begin_applying`, the state column is the guard, so a review is posted at most once however often it is approved.
    /// Any other kind is refused and left as it was. `sending` is the post about to go out, stored with the claim as maybe
    /// posted, so a close before its answer comes leaves it to be looked for on GitHub; `None` keeps what the draft has.
    pub fn begin_posting_review(&self, id: &str, at: DateTime<Utc>, sending: Option<MaybePosted>) -> Result<Option<Proposal>> {
        if self.proposal(id)?.is_none() {
            return Ok(None);
        }
        let tx = self.conn.unchecked_transaction()?;
        let claimed = tx.execute("UPDATE proposals SET state = 'applying' WHERE id = ?1 AND state = 'pending'", params![id])?;
        if claimed == 0 {
            return Ok(None);
        }
        let data: String = tx.query_row("SELECT data FROM proposals WHERE id = ?1", params![id], |r| r.get(0))?;
        let mut p: Proposal = serde_json::from_str(&data)?;
        if !matches!(p.intent, Intent::GithubReview { .. }) {
            return Err(Error::Proposal("only a review draft is posted to GitHub".into()));
        }
        if sending.is_some() {
            p.maybe_posted = sending;
        }
        p.state = ProposalState::Applying;
        p.updated_at = at;
        p.error = None;
        tx.execute("UPDATE proposals SET updated_at = ?2, data = ?3 WHERE id = ?1", params![id, stamp(at), serde_json::to_string(&p)?])?;
        tx.commit()?;
        Ok(Some(p))
    }

    /// Puts proposals left `Applying` by a run that never finished back to pending, with a note that the write may
    /// have gone through.
    pub fn release_interrupted(&self, at: DateTime<Utc>) -> Result<usize> {
        let stuck = self.proposals(&ProposalQuery { states: Some(vec![StateKind::Applying]), ..Default::default() })?;
        self.release(stuck, at)
    }

    /// `release_interrupted` for drafts just copied in from a cache file. Not the others: an `Applying` draft of this
    /// launch may be posting right now.
    pub(super) fn release_copied(&self, ids: &[String], at: DateTime<Utc>) -> Result<usize> {
        let mut stuck = Vec::new();
        for id in ids {
            stuck.extend(self.proposal(id)?.filter(|p| p.state == ProposalState::Applying));
        }
        self.release(stuck, at)
    }

    fn release(&self, stuck: Vec<Proposal>, at: DateTime<Utc>) -> Result<usize> {
        let released = stuck.len();
        for mut p in stuck {
            p.state = ProposalState::Pending;
            p.updated_at = at;
            p.error = Some(INTERRUPTED_NOTE.into());
            self.save_proposal(&p)?;
        }
        Ok(released)
    }
}
