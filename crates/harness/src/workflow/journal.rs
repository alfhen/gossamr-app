//! A workflow run's journal: one JSON line per record, each written and synced before the host goes on. A call is
//! written down before it starts and again when it ends, so a later start knows which calls finished, which started
//! and may have done something, and which never began.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::Result;

pub const FILE: &str = "journal.jsonl";

/// What a run was started with, kept so a resume needs only the run's name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub script: PathBuf,
    pub args: Value,
    pub cwd: PathBuf,
    pub provider: String,
    /// Who settles each session's permission prompts first, as `open` takes it.
    #[serde(default)]
    pub permissions: crate::driver::Permissions,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub roles: Option<PathBuf>,
    #[serde(default)]
    pub scripts: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Record {
    Run(Header),
    Start { key: String, kind: String, #[serde(default)] label: Option<String> },
    /// The session an agent call opened, once its prompt was sent, and the throwaway clone it works in, if any.
    Session { key: String, id: String, #[serde(default)] clone: Option<PathBuf>, #[serde(default)] limits_not_enforced: bool },
    End { key: String, value: Value },
    Done { value: Value },
}

/// What the journal says of one call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub started: bool,
    pub session: Option<String>,
    pub clone: Option<PathBuf>,
    pub end: Option<Value>,
}

pub struct Journal {
    file: Mutex<File>,
    pub header: Header,
    pub calls: HashMap<String, Call>,
    pub done: Option<Value>,
}

impl Journal {
    pub fn create(dir: &Path, header: Header) -> Result<Journal> {
        let file = locked(OpenOptions::new().create_new(true).append(true).mode(0o600).open(dir.join(FILE))?)?;
        let journal = Journal { file: Mutex::new(file), header: header.clone(), calls: HashMap::new(), done: None };
        journal.write(&Record::Run(header))?;
        Ok(journal)
    }

    /// A line cut short by a kill is read as never written, and the next record starts on a line of its own.
    pub fn open(dir: &Path) -> Result<Journal> {
        let path = dir.join(FILE);
        // Read under the lock, so a host that held it until now has written all it will.
        let file = locked(OpenOptions::new().append(true).open(&path)?)?;
        let text = std::fs::read_to_string(&path)?;
        let mut records = text.lines().filter_map(|line| serde_json::from_str::<Record>(line).ok());
        let Some(Record::Run(header)) = records.next() else {
            return Err(crate::error::Error::Refused(format!("{} does not start with its run", path.display())));
        };
        let (mut calls, mut done) = (HashMap::<String, Call>::new(), None);
        for record in records {
            match record {
                Record::Run(_) => {}
                Record::Start { key, .. } => calls.entry(key).or_default().started = true,
                Record::Session { key, id, clone, .. } => {
                    let call = calls.entry(key).or_default();
                    (call.session, call.clone) = (Some(id), clone);
                }
                Record::End { key, value } => calls.entry(key).or_default().end = Some(value),
                Record::Done { value } => done = Some(value),
            }
        }
        if !text.is_empty() && !text.ends_with('\n') {
            (&file).write_all(b"\n")?;
        }
        Ok(Journal { file: Mutex::new(file), header, calls, done })
    }

    pub fn write(&self, record: &Record) -> Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        let file = self.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (&*file).write_all(&line)?;
        file.sync_data()?;
        Ok(())
    }
}

/// One host at a time writes a run's journal: a second would run again every call the first started.
fn locked(file: File) -> Result<File> {
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&file), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(crate::error::Error::Refused("another `harness workflow` runs this run now".into()));
    }
    Ok(file)
}

/// A call's key: a digest of what it asks, and how many times the run asked the same before it. Calls are matched by
/// what they ask rather than by their place, since the calls a `parallel()` makes after its first answers come in the
/// order those answers came.
#[derive(Default)]
pub struct Keys(HashMap<String, usize>);

impl Keys {
    pub fn next(&mut self, request: &Value) -> String {
        let digest = Sha256::digest(request.to_string().as_bytes());
        let hex: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let nth = self.0.entry(hex.clone()).or_default();
        *nth += 1;
        format!("{hex}-{nth}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn header() -> Header {
        Header { script: "/w.js".into(), args: json!({"a": 1}), cwd: "/c".into(), provider: "mock".into(), permissions: Default::default(), repo: None, roles: None, scripts: None }
    }

    #[test]
    fn the_same_request_asked_again_gets_the_next_key_and_another_request_its_own() {
        let mut keys = Keys::default();
        let (a, b) = (json!({"kind": "agent", "prompt": "x"}), json!({"kind": "agent", "prompt": "y"}));
        let (first, other, second) = (keys.next(&a), keys.next(&b), keys.next(&a));
        assert!(first.ends_with("-1") && second.ends_with("-2") && first[..16] == second[..16], "{first} {second}");
        assert_ne!(first[..16], other[..16]);
    }

    #[test]
    fn a_journal_read_back_knows_each_calls_start_session_and_end_and_ignores_a_line_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(dir.path(), header()).unwrap();
        journal.write(&Record::Start { key: "k-1".into(), kind: "agent".into(), label: None }).unwrap();
        journal.write(&Record::Session { key: "k-1".into(), id: "s1".into(), clone: None, limits_not_enforced: false }).unwrap();
        journal.write(&Record::Start { key: "k-2".into(), kind: "script".into(), label: None }).unwrap();
        journal.write(&Record::End { key: "k-2".into(), value: json!({"exitCode": 0}) }).unwrap();
        drop(journal);
        OpenOptions::new().append(true).open(dir.path().join(FILE)).unwrap().write_all(b"{\"end\": {\"key\": \"k-1\", \"val").unwrap();
        let read = Journal::open(dir.path()).unwrap();
        assert_eq!(read.header, header());
        assert_eq!(read.calls["k-1"], Call { started: true, session: Some("s1".into()), clone: None, end: None });
        assert_eq!(read.calls["k-2"].end, Some(json!({"exitCode": 0})));
        assert_eq!(read.done, None);
        read.write(&Record::Done { value: json!(1) }).unwrap();
        let refused = Journal::open(dir.path()).err().map(|e| e.to_string());
        assert_eq!(refused.as_deref(), Some("refused: another `harness workflow` runs this run now"), "one host at a time");
        drop(read);
        assert_eq!(Journal::open(dir.path()).unwrap().done, Some(json!(1)), "a record after the cut line is read");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.path().join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
