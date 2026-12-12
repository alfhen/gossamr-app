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
    /// `digest`: a script step's file, so a step run again is the one that started.
    Start { key: String, kind: String, #[serde(default)] label: Option<String>, #[serde(default)] digest: Option<String> },
    /// The session an agent call opened, once its prompt was sent, and the throwaway clone it works in, if any.
    Session { key: String, id: String, #[serde(default)] clone: Option<PathBuf>, #[serde(default)] limits_not_enforced: bool },
    End { key: String, value: Value },
    /// The person said to go on without what the journal knew of a call that started and did not end (`--forget`).
    Forget { key: String },
    Done { value: Value },
}

/// What the journal says of one call.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Call {
    pub started: bool,
    pub label: Option<String>,
    pub digest: Option<String>,
    pub session: Option<String>,
    pub clone: Option<PathBuf>,
    pub limits_not_enforced: bool,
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

    /// A line cut short by a kill, in the middle of a character too, is read as never written, and the next record
    /// starts on a line of its own.
    pub fn open(dir: &Path) -> Result<Journal> {
        let path = dir.join(FILE);
        // Read under the lock, so a host that held it until now has written all it will.
        let file = locked(OpenOptions::new().append(true).open(&path)?)?;
        let bytes = std::fs::read(&path)?;
        let mut records = bytes.split(|byte| *byte == b'\n').filter_map(|line| serde_json::from_slice::<Record>(line).ok());
        let Some(Record::Run(header)) = records.next() else {
            return Err(crate::error::Error::Refused(format!("{} does not start with its run", path.display())));
        };
        let (mut calls, mut done) = (HashMap::<String, Call>::new(), None);
        for record in records {
            match record {
                Record::Run(_) => {}
                Record::Start { key, label, digest, .. } => {
                    let call = calls.entry(key).or_default();
                    (call.started, call.label, call.digest) = (true, label, digest);
                }
                Record::Session { key, id, clone, limits_not_enforced } => {
                    let call = calls.entry(key).or_default();
                    (call.session, call.clone, call.limits_not_enforced) = (Some(id), clone, limits_not_enforced);
                }
                Record::End { key, value } => calls.entry(key).or_default().end = Some(value),
                Record::Forget { key } => drop(calls.remove(&key)),
                Record::Done { value } => done = Some(value),
            }
        }
        if bytes.last().is_some_and(|last| *last != b'\n') {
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

/// A call's key: a digest of what it does, and how many times the run asked the same before it. Calls are matched by
/// what they do rather than by their place, since the calls a `parallel()` makes after its first answers come in the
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

    /// The journal in `dir`, once its lock is free: a child another test forks holds a copy of it until it execs.
    fn reopened(dir: &Path) -> Journal {
        let given = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match Journal::open(dir) {
                Err(crate::error::Error::Refused(why)) if why == IN_USE && std::time::Instant::now() < given => std::thread::sleep(std::time::Duration::from_millis(10)),
                opened => break opened.unwrap(),
            }
        }
    }

    const IN_USE: &str = "another `harness workflow` runs this run now";

    #[test]
    fn a_journal_read_back_knows_each_calls_start_session_and_end_and_ignores_a_line_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(dir.path(), header()).unwrap();
        journal.write(&Record::Start { key: "k-1".into(), kind: "agent".into(), label: Some("a".into()), digest: None }).unwrap();
        journal.write(&Record::Session { key: "k-1".into(), id: "s1".into(), clone: None, limits_not_enforced: false }).unwrap();
        journal.write(&Record::Start { key: "k-2".into(), kind: "script".into(), label: None, digest: Some("d".into()) }).unwrap();
        journal.write(&Record::Start { key: "k-3".into(), kind: "script".into(), label: None, digest: None }).unwrap();
        journal.write(&Record::Forget { key: "k-3".into() }).unwrap();
        journal.write(&Record::End { key: "k-2".into(), value: json!({"exitCode": 0}) }).unwrap();
        drop(journal);
        // Cut in the middle of a character.
        let cut = "{\"end\": {\"key\": \"k-1\", \"value\": \"\u{e9}".as_bytes();
        OpenOptions::new().append(true).open(dir.path().join(FILE)).unwrap().write_all(&cut[..cut.len() - 1]).unwrap();
        let read = reopened(dir.path());
        assert_eq!(read.header, header());
        let k1 = Call { started: true, label: Some("a".into()), session: Some("s1".into()), ..Call::default() };
        assert_eq!(read.calls["k-1"], k1);
        assert_eq!((read.calls["k-2"].end.clone(), read.calls["k-2"].digest.as_deref()), (Some(json!({"exitCode": 0})), Some("d")));
        assert!(!read.calls.contains_key("k-3"), "a forgotten call is as if it never started");
        assert_eq!(read.done, None);
        read.write(&Record::Done { value: json!(1) }).unwrap();
        let refused = Journal::open(dir.path()).err().map(|e| e.to_string());
        assert_eq!(refused.as_deref(), Some(format!("refused: {IN_USE}").as_str()), "one host at a time");
        drop(read);
        assert_eq!(reopened(dir.path()).done, Some(json!(1)), "a record after the cut line is read");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.path().join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
