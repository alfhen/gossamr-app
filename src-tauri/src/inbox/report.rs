//! A run's stored report, which Pip and the run's drafts read.

use super::Core;
use crate::error::Result;
use crate::runs::report::StoredReport;

impl Core {
    /// The run's report row; `None` when it was never offered the tools.
    pub async fn report_stored(&self, run_id: &str) -> Result<Option<StoredReport>> {
        self.with_app_db(|db| db.report(run_id)).await
    }
}

#[cfg(test)]
impl Core {
    /// Keeps `note` as the run's report, as a harness session's `result` does.
    pub async fn keep_test_report(&self, run_id: &str, status: crate::runs::report::ReportStatus, note: &str) {
        let report = crate::runs::report::Report { status, note: Some(note.to_owned()) };
        self.with_app_db(|db| db.keep_result(run_id, report, chrono::Utc::now())).await.unwrap();
    }
}
