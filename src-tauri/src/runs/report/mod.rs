//! The prose report an agent hands Gossamr as data, in its harness session's `result`.
//!
//! A result only ever produces a validated, sanitised `Report` stored on the run. It writes nothing to Jira, to the
//! repository or to any other run. Pip reads it and drafts what follows.

mod resolve;
mod tool;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use resolve::{resolve, Resolved};
pub use tool::{check, result_schema};

/// What an agent says about how its run ended. It never changes the run's state: the session listing decides that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReportStatus {
    Done,
    Blocked,
}

/// A validated report. Every string in it has been through `result::sanitize`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub status: ReportStatus,
    /// Absent in older reports that supplied only structured fields.
    #[serde(default)]
    pub note: Option<String>,
}

/// A run's stored report with how it came about.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredReport {
    pub report: Option<Report>,
    pub revision: u32,
    pub calls: u32,
    pub rejections: u32,
    /// The person answered or carried on after the report was made, so what it says may be out of date.
    pub stale: bool,
    pub first_at: Option<DateTime<Utc>>,
    pub last_at: Option<DateTime<Utc>>,
}

impl StoredReport {
    /// The report a run's drafts and sheet may rely on.
    pub fn current(&self) -> Option<&Report> {
        self.report.as_ref().filter(|_| !self.stale)
    }
}

/// How the result a run shows was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultSource {
    /// The agent reported it through the tool.
    Structured,
    /// The agent marked no section, so this is its whole answer, shortened.
    Whole,
    /// Only Claude's one-line summary could be read.
    SummaryOnly,
}

#[cfg(test)]
mod tests;
