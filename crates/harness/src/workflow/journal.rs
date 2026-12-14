//! A workflow run's journal: one JSON line per record, each written and synced before the host goes on. A call is
//! written down before it starts and again when it ends, so a later start knows which calls finished, which started
//! and may have done something, and which never began.

use std::collections::{BTreeMap, HashMap};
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
    /// The run's own login (`--login`), for a call on its provider that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// Who settles each session's permission prompts first, as `open` takes it.
    #[serde(default)]
    pub permissions: crate::driver::Permissions,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub roles: Option<PathBuf>,
    #[serde(default)]
    pub scripts: Option<PathBuf>,
    /// What each role runs on, from `--roles-on`, by its agent type or the name after its last `:`. Kept here, so a
    /// resume runs each role where it first ran.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles_on: BTreeMap<String, RoleOn>,
}

impl Header {
    /// What the role of this agent type runs on: its own entry, else that of the name after its last `:`.
    pub fn role_on(&self, agent_type: &str) -> Option<&RoleOn> {
        self.roles_on.get(agent_type).or_else(|| self.roles_on.get(agent_type.rsplit(':').next()?))
    }
}

/// A role's provider and login, and the model and effort its calls run on when given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleOn {
    pub provider: String,
    /// A login folder of the provider, as `open` takes it; none is its usual setup.
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Record {
    Run(Header),
    /// `digest`: a script step's file, so a step run again is the one that started.
    /// `place`: what an agent call's worktree or clone is named, drawn before either is made, so a resume finds the
    /// session that works in it even when the host was killed before it wrote that session down.
    /// `role`: an agent call's agent type.
    /// `safe`: whether the workflow marked a script step safe to repeat (`safeToRepeat`) when it started. A journal
    /// from before this was written down has none, which is not known.
    Start {
        key: String,
        kind: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        digest: Option<String>,
        #[serde(default)]
        place: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        safe: Option<bool>,
    },
    /// The session an agent call opened, before its prompt is sent, and the provider and login it runs on.
    Session {
        key: String,
        id: String,
        #[serde(default)]
        limits_not_enforced: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<String>,
    },
    End { key: String, value: Value },
    /// The person said to go on without what the journal knew of a call that started and did not end (`--forget`).
    Forget { key: String },
    Done { value: Value },
    /// Why a start of the host stopped before the workflow ended: `failed` when the workflow itself failed,
    /// `forget`, the calls it can go on only without (`--forget`), and `repeat`, the steps it can go on with only once
    /// the person says to run them again (`--repeat`). Not written for a stop from outside (a kill, a
    /// closed stdin), which a resume simply goes on from.
    Stopped {
        why: String,
        #[serde(default)]
        failed: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        forget: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repeat: Vec<String>,
    },
    /// A later start of the host: what the last one stopped on no longer holds.
    Resumed,
}

/// What the journal says of one call.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Call {
    #[serde(skip)]
    pub started: bool,
    pub kind: String,
    pub label: Option<String>,
    pub role: Option<String>,
    #[serde(skip)]
    pub digest: Option<String>,
    pub place: Option<String>,
    pub session: Option<String>,
    pub provider: Option<String>,
    pub login: Option<String>,
    pub limits_not_enforced: bool,
    /// A script step's `safe`, as its start wrote it down.
    pub safe_to_repeat: Option<bool>,
    #[serde(skip)]
    pub end: Option<Value>,
}

/// A session the journal ever named, with its call's key and that call's label when it had one.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub id: String,
    pub key: String,
    pub label: Option<String>,
}

pub struct Journal {
    file: Mutex<File>,
    pub header: Header,
    pub calls: HashMap<String, Call>,
    /// Every session a `Session` record names, once each and in the order first named: those of forgotten calls and of
    /// a repeated call's earlier tries too, which `calls` no longer holds.
    pub opened: Vec<Opened>,
    pub done: Option<Value>,
    /// Whether the last start stopped as failed, the calls it can go on only without, and the steps it can go on with
    /// only once the person says to run them again.
    stopped: Option<(bool, Vec<String>, Vec<String>)>,
}

impl Journal {
    pub fn create(dir: &Path, header: Header) -> Result<Journal> {
        let file = locked(OpenOptions::new().create_new(true).append(true).mode(0o600).open(dir.join(FILE))?)?;
        let journal = Journal { file: Mutex::new(file), header: header.clone(), calls: HashMap::new(), opened: vec![], done: None, stopped: None };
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
        let Some(Read { header, calls, opened, done, stopped, .. }) = read(&bytes) else {
            return Err(crate::error::Error::Refused(format!("{} does not start with its run", path.display())));
        };
        if bytes.last().is_some_and(|last| *last != b'\n') {
            (&file).write_all(b"\n")?;
        }
        let keys = |list: &Value| list.as_array().into_iter().flatten().filter_map(|key| key.as_str().map(str::to_owned)).collect();
        let stopped = stopped.map(|stopped| (stopped["failed"] == true, keys(&stopped["forget"]), keys(&stopped["repeat"])));
        Ok(Journal { file: Mutex::new(file), header, calls, opened, done, stopped })
    }

    /// Writes down why a resume was refused before it began, so the journal says this, not why the last start
    /// stopped; what that start left, failed or with calls to forget, still holds. Answers the refusal.
    pub fn refused(&self, e: crate::error::Error) -> crate::error::Error {
        let (failed, forget, repeat) = self.stopped.clone().unwrap_or_default();
        let _ = self.write(&Record::Stopped { why: e.to_string(), failed, forget, repeat });
        e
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

/// What the journal's lines say, and the keys of its calls in the order they first started, or None when they do not
/// start with their run.
fn read(bytes: &[u8]) -> Option<Read> {
    let mut records = bytes.split(|byte| *byte == b'\n').filter_map(|line| serde_json::from_slice::<Record>(line).ok());
    let Some(Record::Run(header)) = records.next() else { return None };
    let (mut calls, mut done, mut order, mut stopped) = (HashMap::<String, Call>::new(), None, vec![], None);
    let (mut opened, mut labels) = (Vec::<Opened>::new(), HashMap::<String, Option<String>>::new());
    for record in records {
        match record {
            Record::Run(_) => {}
            Record::Start { key, kind, label, digest, place, role, safe } => {
                if !calls.contains_key(&key) {
                    order.push(key.clone());
                }
                labels.insert(key.clone(), label.clone());
                let call = calls.entry(key).or_default();
                (call.started, call.kind, call.label, call.digest, call.place, call.role, call.safe_to_repeat) = (true, kind, label, digest, place, role, safe);
            }
            Record::Session { key, id, limits_not_enforced, provider, login } => {
                if !opened.iter().any(|o| o.id == id) {
                    opened.push(Opened { id: id.clone(), key: key.clone(), label: None });
                }
                let call = calls.entry(key).or_default();
                (call.session, call.limits_not_enforced, call.provider, call.login) = (Some(id), limits_not_enforced, provider, login);
            }
            Record::End { key, value } => calls.entry(key).or_default().end = Some(value),
            Record::Forget { key } => drop(calls.remove(&key)),
            Record::Done { value } => done = Some(value),
            Record::Stopped { why, failed, forget, repeat } => stopped = Some(serde_json::json!({ "why": why, "failed": failed, "forget": forget, "repeat": repeat })),
            Record::Resumed => stopped = None,
        }
    }
    order.retain(|key| calls.contains_key(key));
    for o in &mut opened {
        o.label = labels.get(&o.key).cloned().flatten();
    }
    // A resume that wrote its forgets and stopped before `Resumed` left them asked: one already gone is asked no more.
    for list in ["forget", "repeat"] {
        if let Some(keys) = stopped.as_mut().and_then(|stopped| stopped[list].as_array_mut()) {
            keys.retain(|key| key.as_str().is_some_and(|key| calls.contains_key(key)));
        }
    }
    Some(Read { header, calls, opened, done, order, stopped })
}

struct Read {
    header: Header,
    calls: HashMap<String, Call>,
    opened: Vec<Opened>,
    done: Option<Value>,
    order: Vec<String>,
    stopped: Option<Value>,
}

/// What a client is told of the run in `dir`: its provider, login, repo and roles, each call in the order it started
/// with its role, session, provider, login, whether its role's limits are not enforced and whether it ended, the
/// workflow's answer once it is done. No call's answer but, with `answers`, an agent call's: a script step's output may
/// hold what it printed. Read without the lock, as its host may be writing, and never taking it, which would refuse a
/// host that starts the same moment.
pub fn summary(dir: &Path, answers: bool) -> Result<Value> {
    let path = dir.join(FILE);
    let bytes = std::fs::read(&path)?;
    let Read { header, mut calls, done, order, stopped, .. } = read(&bytes).ok_or_else(|| crate::error::Error::Refused(format!("{} does not start with its run", path.display())))?;
    let calls: Vec<Value> = order
        .into_iter()
        .filter_map(|key| {
            let call = calls.remove(&key)?;
            let mut row = serde_json::to_value(&call).ok()?;
            row["key"] = key.into();
            row["ended"] = call.end.is_some().into();
            if answers && call.kind == "agent" {
                row["answer"] = call.end.clone().unwrap_or(Value::Null);
            }
            Some(row)
        })
        .collect();
    Ok(serde_json::json!({
        "provider": header.provider,
        "login": header.login,
        "repo": header.repo,
        "roles_on": header.roles_on,
        "calls": calls,
        // Apart from `done`, which a workflow that answered nothing ends with too.
        "finished": done.is_some(),
        "done": done,
        "stopped": stopped,
    }))
}

/// Whether the run in `dir` still needs `place`: a call that works there began and has not ended, so a resume follows
/// it. A journal that can't be read still needs it; a run whose folder is gone can't be resumed. Read without the
/// lock, as its host may be writing: a line half written is one not written yet.
pub fn needs(dir: &Path, place: &str) -> bool {
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => read(&bytes).is_none_or(|Read { calls, .. }| calls.values().any(|call| call.place.as_deref() == Some(place) && call.end.is_none())),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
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
        Header { script: "/w.js".into(), args: json!({"a": 1}), cwd: "/c".into(), provider: "mock".into(), login: None, permissions: Default::default(), repo: None, roles: None, scripts: None, roles_on: BTreeMap::new() }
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
        journal.write(&Record::Start { key: "k-1".into(), kind: "agent".into(), label: Some("a".into()), digest: None, place: None, role: None, safe: None }).unwrap();
        journal.write(&Record::Session { key: "k-1".into(), id: "s1".into(), limits_not_enforced: false, provider: None, login: None }).unwrap();
        journal.write(&Record::Start { key: "k-2".into(), kind: "script".into(), label: None, digest: Some("d".into()), place: None, role: None, safe: None }).unwrap();
        journal.write(&Record::Start { key: "k-3".into(), kind: "script".into(), label: None, digest: None, place: None, role: None, safe: None }).unwrap();
        journal.write(&Record::Forget { key: "k-3".into() }).unwrap();
        journal.write(&Record::End { key: "k-2".into(), value: json!({"exitCode": 0}) }).unwrap();
        drop(journal);
        // Cut in the middle of a character.
        let cut = "{\"end\": {\"key\": \"k-1\", \"value\": \"\u{e9}".as_bytes();
        OpenOptions::new().append(true).open(dir.path().join(FILE)).unwrap().write_all(&cut[..cut.len() - 1]).unwrap();
        let read = reopened(dir.path());
        assert_eq!(read.header, header());
        let k1 = Call { started: true, kind: "agent".into(), label: Some("a".into()), session: Some("s1".into()), ..Call::default() };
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

    #[test]
    fn a_resume_that_stopped_after_its_forgets_leaves_only_the_calls_not_forgotten_to_forget() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(dir.path(), header()).unwrap();
        for key in ["k-1", "k-2"] {
            journal.write(&Record::Start { key: key.into(), kind: "script".into(), label: None, digest: None, place: None, role: None, safe: None }).unwrap();
        }
        journal.write(&Record::Stopped { why: "changed".into(), failed: true, forget: vec!["k-1".into(), "k-2".into()], repeat: vec!["k-1".into()] }).unwrap();
        journal.write(&Record::Forget { key: "k-1".into() }).unwrap();
        drop(journal);
        let stopped = summary(dir.path(), false).unwrap()["stopped"].clone();
        assert_eq!(stopped, json!({ "why": "changed", "failed": true, "forget": ["k-2"], "repeat": [] }));
        assert_eq!(reopened(dir.path()).stopped, Some((true, vec!["k-2".to_owned()], vec![])));
    }

    #[test]
    fn a_script_step_says_whether_its_start_was_safe_to_repeat_and_one_an_older_harness_wrote_says_it_is_not_known() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(dir.path(), header()).unwrap();
        journal.write(&Record::Start { key: "k-1".into(), kind: "script".into(), label: None, digest: None, place: None, role: None, safe: Some(true) }).unwrap();
        journal.write(&Record::Start { key: "k-2".into(), kind: "script".into(), label: None, digest: None, place: None, role: None, safe: Some(false) }).unwrap();
        journal.write(&Record::Stopped { why: "unsure".into(), failed: false, forget: vec![], repeat: vec!["k-2".into()] }).unwrap();
        drop(journal);
        // As an older harness wrote them: a start with no `safe`, a stop with no `repeat`.
        let older = "{\"start\":{\"key\":\"k-3\",\"kind\":\"pipeline\",\"label\":\"Open PR\",\"digest\":\"d\",\"place\":null}}\n{\"stopped\":{\"why\":\"cut\",\"failed\":false}}\n";
        OpenOptions::new().append(true).open(dir.path().join(FILE)).unwrap().write_all(older.as_bytes()).unwrap();
        let read = summary(dir.path(), false).unwrap();
        let safe: Vec<_> = read["calls"].as_array().unwrap().iter().map(|call| (call["key"].clone(), call["safe_to_repeat"].clone())).collect();
        assert_eq!(safe, [(json!("k-1"), json!(true)), (json!("k-2"), json!(false)), (json!("k-3"), Value::Null)]);
        assert_eq!(read["stopped"], json!({ "why": "cut", "failed": false, "forget": [], "repeat": [] }));
        let journal = reopened(dir.path());
        assert_eq!((journal.calls["k-3"].safe_to_repeat, journal.calls["k-3"].started, journal.stopped.clone()), (None, true, Some((false, vec![], vec![]))));
    }

    #[test]
    fn a_workflow_that_answered_nothing_reads_finished_and_one_that_runs_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::create(dir.path(), header()).unwrap();
        let read = || summary(dir.path(), false).unwrap();
        assert_eq!((&read()["finished"], &read()["done"]), (&json!(false), &Value::Null));
        journal.write(&Record::Done { value: Value::Null }).unwrap();
        assert_eq!((&read()["finished"], &read()["done"]), (&json!(true), &Value::Null));
    }
}
