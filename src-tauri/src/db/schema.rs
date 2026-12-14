//! Versioned schema. `PRAGMA user_version` counts the steps applied, so a file from any earlier release is brought
//! forward in place and never rebuilt.

use rusqlite::{Connection, OptionalExtension};

use crate::error::Result;
use crate::inbox::OwnSession;

/// The inbox's own tables, as every release before the connector-neutral cache created them. Idempotent, so a legacy
/// file passes through untouched and a fresh one gets them.
const INBOX: &str = "
CREATE TABLE IF NOT EXISTS tickets (
  key TEXT PRIMARY KEY,
  data TEXT NOT NULL,
  synced_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS events (
  id TEXT PRIMARY KEY,
  ticket_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  actor TEXT NOT NULL,
  at TEXT NOT NULL,
  text TEXT NOT NULL,
  unread INTEGER NOT NULL,
  done_at TEXT,
  snoozed_until TEXT
);
CREATE INDEX IF NOT EXISTS events_at ON events(at);
CREATE TABLE IF NOT EXISTS activity (
  id TEXT PRIMARY KEY,
  ticket_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  at TEXT NOT NULL,
  text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS activity_at ON activity(at);
CREATE TABLE IF NOT EXISTS seen (ticket_key TEXT PRIMARY KEY, at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);";

/// Work items, containers, workflows and events keyed by connection. `data` holds the whole domain value; the other
/// columns exist so queries can narrow before it is read. Timestamps are RFC 3339 in UTC with a `Z`, so text order
/// is time order.
const CACHE: &str = "
CREATE TABLE items (
  connection_id TEXT NOT NULL,
  external_id TEXT NOT NULL,
  key TEXT NOT NULL,
  container_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  title TEXT NOT NULL,
  status_id TEXT NOT NULL,
  status_name TEXT NOT NULL,
  status_category TEXT NOT NULL,
  assignee TEXT,
  reporter TEXT,
  priority TEXT,
  parent_id TEXT,
  created TEXT NOT NULL,
  updated TEXT NOT NULL,
  data TEXT NOT NULL,
  synced_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, external_id)
) WITHOUT ROWID;
CREATE INDEX items_container ON items(connection_id, container_id);
CREATE INDEX items_parent ON items(connection_id, parent_id);
CREATE INDEX items_assignee ON items(connection_id, assignee);
CREATE INDEX items_updated ON items(connection_id, updated);
CREATE TABLE containers (
  connection_id TEXT NOT NULL,
  external_id TEXT NOT NULL,
  key TEXT NOT NULL,
  name TEXT NOT NULL,
  synced_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, external_id)
) WITHOUT ROWID;
CREATE TABLE workflows (
  connection_id TEXT NOT NULL,
  container_id TEXT NOT NULL,
  data TEXT NOT NULL,
  synced_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, container_id)
) WITHOUT ROWID;
CREATE TABLE cache_events (
  connection_id TEXT NOT NULL,
  id TEXT NOT NULL,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  item_id TEXT,
  data TEXT NOT NULL,
  PRIMARY KEY (connection_id, id)
) WITHOUT ROWID;
CREATE INDEX cache_events_item ON cache_events(connection_id, item_id, at);
CREATE TABLE sync_state (
  connection_id TEXT PRIMARY KEY,
  cursor TEXT,
  full_at TEXT,
  containers_at TEXT
) WITHOUT ROWID;";

/// Drafted writes. `data` holds the whole proposal; `state` and the target columns exist so lists can narrow first.
const PROPOSALS: &str = "
CREATE TABLE proposals (
  id TEXT PRIMARY KEY,
  connection_id TEXT NOT NULL,
  item_id TEXT,
  state TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  data TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX proposals_state ON proposals(state, created_at);
CREATE INDEX proposals_item ON proposals(connection_id, item_id);";

/// What each connection follows. A connection with no `watch_settings` row has not chosen yet (`unset`), which is what
/// every database from before this step is, so it keeps syncing everything. `watched_containers` is separate from
/// `containers` because that table is rewritten on every refresh.
const WATCH: &str = "
CREATE TABLE watch_settings (
  connection_id TEXT PRIMARY KEY,
  mode TEXT NOT NULL,
  updated_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE watched_containers (
  connection_id TEXT NOT NULL,
  container_id TEXT NOT NULL,
  depth TEXT NOT NULL DEFAULT 'involved',
  pinned INTEGER NOT NULL DEFAULT 0,
  source TEXT NOT NULL,
  added_at TEXT NOT NULL,
  unwatched_at TEXT,
  inaccessible INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (connection_id, container_id)
) WITHOUT ROWID;
CREATE TABLE container_catalog (
  connection_id TEXT NOT NULL,
  external_id TEXT NOT NULL,
  key TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT,
  archived INTEGER NOT NULL DEFAULT 0,
  last_active TEXT,
  item_hint INTEGER,
  seen_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, external_id)
) WITHOUT ROWID;";

/// What a code host connection caches. `data` holds the whole `CodeChange`. `http_cache` keeps the last answer to each
/// GET with its validators, so polling sends conditional requests and a 304 is answered from here.
const CODE: &str = "
CREATE TABLE code_changes (
  connection_id TEXT NOT NULL,
  external_id TEXT NOT NULL,
  repo TEXT NOT NULL,
  kind TEXT NOT NULL,
  number INTEGER,
  state TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  data TEXT NOT NULL,
  synced_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, external_id)
) WITHOUT ROWID;
CREATE INDEX code_changes_repo ON code_changes(connection_id, repo, kind, updated_at);
CREATE TABLE http_cache (
  connection_id TEXT NOT NULL,
  url TEXT NOT NULL,
  etag TEXT,
  last_modified TEXT,
  link_next TEXT,
  body TEXT NOT NULL,
  fetched_at TEXT NOT NULL,
  PRIMARY KEY (connection_id, url)
) WITHOUT ROWID;";

/// Which work items a code change carries out. Derived from the cached changes and rebuilt whenever they or the known
/// project keys change, so a row is never authoritative; `provenance` is where the key was found.
const LINKS: &str = "
CREATE TABLE item_links (
  item_connection_id TEXT NOT NULL,
  item_id TEXT NOT NULL,
  item_key TEXT NOT NULL,
  connection_id TEXT NOT NULL,
  code_id TEXT NOT NULL,
  provenance TEXT NOT NULL,
  confidence REAL NOT NULL,
  found_at TEXT NOT NULL,
  PRIMARY KEY (item_connection_id, item_id, connection_id, code_id)
) WITHOUT ROWID;
CREATE INDEX item_links_code ON item_links(connection_id, code_id);";

/// Background agent runs. `expected_worktree` is the join key to the CLI's session list, chosen before launch; the
/// unique indexes are what make an approval produce at most one run.
const RUNS: &str = "
CREATE TABLE runs (
  id TEXT PRIMARY KEY,
  proposal_id TEXT NOT NULL,
  connection_id TEXT NOT NULL,
  item_id TEXT, item_key TEXT,
  kind TEXT NOT NULL, repo TEXT NOT NULL,
  expected_worktree TEXT NOT NULL,
  short_id TEXT, session_id TEXT,
  state TEXT NOT NULL,
  queued_at TEXT NOT NULL, last_progress_at TEXT NOT NULL, ended_at TEXT,
  data TEXT NOT NULL
) WITHOUT ROWID;
CREATE UNIQUE INDEX runs_proposal ON runs(proposal_id);
CREATE UNIQUE INDEX runs_worktree ON runs(expected_worktree);
CREATE UNIQUE INDEX runs_short ON runs(short_id) WHERE short_id IS NOT NULL;
CREATE INDEX runs_state ON runs(state, queued_at);
CREATE INDEX runs_item ON runs(connection_id, item_id);
CREATE TABLE run_events (
  run_id TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL,
  kind TEXT NOT NULL, text TEXT NOT NULL, detail TEXT,
  PRIMARY KEY (run_id, seq)
) WITHOUT ROWID;";

/// What an agent reported through the report tool, apart from the run's own blob so a tracker poll that rewrites the
/// run can't lose it. A token's hash is never deleted while its run exists: revocation is by the run's state, and a
/// launch whose answer was lost can still be adopted with the token it was given.
const RUN_REPORTS: &str = "
CREATE TABLE run_reports (
  run_id TEXT PRIMARY KEY,
  report TEXT,
  revision INTEGER NOT NULL DEFAULT 0,
  calls INTEGER NOT NULL DEFAULT 0,
  rejections INTEGER NOT NULL DEFAULT 0,
  stale INTEGER NOT NULL DEFAULT 0,
  first_at TEXT, last_at TEXT
) WITHOUT ROWID;
CREATE TABLE run_report_tokens (
  token_hash TEXT PRIMARY KEY,
  run_id TEXT NOT NULL,
  tool_version INTEGER NOT NULL,
  minted_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX run_report_tokens_run ON run_report_tokens(run_id);";

/// Pip's conversations, so one outlives a reload and a restart. A turn is two rows under its request id: the person's
/// (`role` 'user': the prompt and `meta`, the quote, what Pip was looking at and how many images were sent) and Pip's
/// (`role` 'pip': the answer, its steps, status, session and usage). 'wake' is kept for turns nobody typed.
const PIP_TURNS: &str = "
CREATE TABLE pip_turns (
  conversation TEXT NOT NULL,
  request_id TEXT NOT NULL,
  role TEXT NOT NULL,
  prompt TEXT NOT NULL DEFAULT '',
  text TEXT NOT NULL DEFAULT '',
  steps TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL,
  error TEXT,
  session_id TEXT,
  meta TEXT,
  usage TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (request_id, role)
) WITHOUT ROWID;
CREATE INDEX pip_turns_conversation ON pip_turns(conversation, created_at);";

/// Workstreams and their audit. `data` holds the whole workstream; at most one is open per ticket. `workstream_events`
/// is only ever appended to.
const WORKSTREAMS: &str = "
CREATE TABLE workstreams (
  id TEXT PRIMARY KEY,
  connection_id TEXT NOT NULL,
  item_key TEXT,
  repo TEXT,
  title TEXT NOT NULL,
  mode TEXT NOT NULL,
  held_reason TEXT,
  created_at TEXT NOT NULL,
  closed_at TEXT,
  data TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX workstreams_open ON workstreams(connection_id, closed_at);
CREATE UNIQUE INDEX workstreams_open_item ON workstreams(connection_id, item_key) WHERE closed_at IS NULL AND item_key IS NOT NULL;
CREATE TABLE workstream_events (
  workstream_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  run_id TEXT,
  proposal_id TEXT,
  digest TEXT,
  detail TEXT,
  PRIMARY KEY (workstream_id, seq)
) WITHOUT ROWID;";

/// Which kind of origin made each draft and which workstream it belongs to, as columns lists can narrow on. Rows from
/// before are filled from `data`: the origin's workstream, else that of the run a draft would start. A row whose data
/// isn't JSON is left with both empty.
const PROPOSAL_WORKSTREAMS: &str = "
ALTER TABLE proposals ADD COLUMN origin_kind TEXT;
ALTER TABLE proposals ADD COLUMN workstream TEXT;
UPDATE proposals SET origin_kind = json_extract(data, '$.origin.type'),
  workstream = COALESCE(json_extract(data, '$.origin.workstream'), json_extract(data, '$.intent.spec.workstream'))
  WHERE json_valid(data);
CREATE INDEX proposals_workstream ON proposals(workstream, state);";

/// The Pip pane's conversation was `workspace`; it is now `general`, beside each workstream's `ws:<id>`. A ticket's
/// conversation in the classic drawer keeps its key.
const GENERAL_CONVERSATION: &str = "
UPDATE pip_turns SET conversation = 'general' WHERE conversation = 'workspace';";

/// When the person archived a run, as a column so lists can leave archived runs out. The run's own `data` is not the
/// source: the tracker rewrites that whole value, which must never bring an archived run back.
const RUN_ARCHIVE: &str = "
ALTER TABLE runs ADD COLUMN archived_at TEXT;
CREATE INDEX runs_archived ON runs(archived_at);";

/// Pip is woken for a run once, which the workstream's audit records as a supervisor `wake` line. Runs that were already
/// at rest in an open workstream when the waker took over, as most were in one Pip only advised on, get that line too,
/// so only what happens next wakes Pip. A run stopped at a limit wakes nobody, so it gets none. The key is the state,
/// and for a run that finished again after the person carried on, `state@<when>` in whole seconds.
const WAKE_LEDGER: &str = "
INSERT INTO workstream_events (workstream_id, seq, at, actor, action, run_id, detail)
SELECT r.ws,
  (SELECT COALESCE(MAX(seq), -1) FROM workstream_events e WHERE e.workstream_id = r.ws) + ROW_NUMBER() OVER (PARTITION BY r.ws ORDER BY r.id),
  strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), 'supervisor', 'wake', r.id, r.key
FROM (
  SELECT json_extract(data, '$.spec.workstream') AS ws, id,
    CASE WHEN state <> 'failed' AND json_extract(data, '$.continuedAt') IS NOT NULL
      THEN state || '@' || strftime('%s', json_extract(data, '$.continuedAt')) ELSE state END AS key
  FROM runs
  WHERE json_valid(data) AND state IN ('done', 'failed', 'stopped')
    AND NOT (state = 'stopped' AND COALESCE(json_extract(data, '$.stoppedByLimit'), 0))
) r
JOIN workstreams w ON w.id = r.ws AND w.closed_at IS NULL
WHERE NOT EXISTS (
  SELECT 1 FROM workstream_events e
  WHERE e.workstream_id = r.ws AND e.actor = 'supervisor' AND e.action = 'wake' AND e.run_id = r.id AND e.detail = r.key
);";

/// A run no longer needs a draft: `proposal_id` may be empty, and `start_key` is what makes a start happen at most once
/// (an approved draft's id, or the key Gossamr derives from a Pip turn and a call). Rows from before take their draft's
/// id as the key. Messages Pip has queued for a run that is still working wait in `run_messages`, apart from the run's
/// own value, which the tracker rewrites.
const RUN_START_KEYS: &str = "
CREATE TABLE runs_next (
  id TEXT PRIMARY KEY,
  proposal_id TEXT,
  start_key TEXT NOT NULL,
  connection_id TEXT NOT NULL,
  item_id TEXT, item_key TEXT,
  kind TEXT NOT NULL, repo TEXT NOT NULL,
  expected_worktree TEXT NOT NULL,
  short_id TEXT, session_id TEXT,
  state TEXT NOT NULL,
  queued_at TEXT NOT NULL, last_progress_at TEXT NOT NULL, ended_at TEXT,
  data TEXT NOT NULL,
  archived_at TEXT
) WITHOUT ROWID;
INSERT INTO runs_next (id, proposal_id, start_key, connection_id, item_id, item_key, kind, repo, expected_worktree, short_id, session_id, state, queued_at, last_progress_at, ended_at, data, archived_at)
  SELECT id, proposal_id, proposal_id, connection_id, item_id, item_key, kind, repo, expected_worktree, short_id, session_id, state, queued_at, last_progress_at, ended_at, data, archived_at FROM runs;
DROP TABLE runs;
ALTER TABLE runs_next RENAME TO runs;
CREATE UNIQUE INDEX runs_start ON runs(start_key);
CREATE UNIQUE INDEX runs_proposal ON runs(proposal_id) WHERE proposal_id IS NOT NULL;
CREATE UNIQUE INDEX runs_worktree ON runs(expected_worktree);
CREATE UNIQUE INDEX runs_short ON runs(short_id) WHERE short_id IS NOT NULL;
CREATE INDEX runs_state ON runs(state, queued_at);
CREATE INDEX runs_item ON runs(connection_id, item_id);
CREATE INDEX runs_archived ON runs(archived_at);
CREATE TABLE run_messages (
  run_id TEXT PRIMARY KEY,
  text TEXT NOT NULL,
  queued_at TEXT NOT NULL
) WITHOUT ROWID;";

/// Pip starts and messages agents itself, so drafts to start a run, send a follow-up or answer a question are no longer
/// made. Those still waiting are retired; decided ones stay as history.
const RETIRE_AGENT_DRAFTS: &str = "
UPDATE proposals SET state = 'retired',
  updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now'),
  data = json_set(data, '$.state', json_object('type', 'retired', 'reason', 'Pip starts and messages agents directly now'),
    '$.updatedAt', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
  WHERE state = 'pending' AND json_valid(data) AND json_extract(data, '$.intent.type') IN ('startRun', 'followUp', 'runAnswer');";

/// A run's kind is its role: a label Pip picks. The six kind names read as roles of the same name.
const RUN_ROLES: &str = "
ALTER TABLE runs RENAME COLUMN kind TO role;";

/// The watch list is a plain list: unwatching removes the row, so those still in their grace period go. The `depth` and
/// `unwatched_at` columns stay, unused. A project watched as `whole` now syncs like the rest (only tickets you are
/// involved in), so its cached tickets would never refresh. Those updated within the full sync's window
/// (`TRACKED_WINDOW_DAYS`, 30) go, and the next sync is a full one that refills the ones you are involved in. Older
/// ones stay: no sync would refresh them for any project, and they age out. Drafts and events keep their item ids and
/// join to items with a left join.
const WATCH_LIST: &str = "
DELETE FROM items WHERE EXISTS (SELECT 1 FROM watched_containers w WHERE w.connection_id = items.connection_id AND w.container_id = items.container_id AND w.depth = 'whole' AND w.unwatched_at IS NULL)
  AND items.updated >= strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-30 days');
UPDATE sync_state SET full_at = NULL WHERE connection_id IN (SELECT connection_id FROM watched_containers WHERE depth = 'whole' AND unwatched_at IS NULL);
DELETE FROM watched_containers WHERE unwatched_at IS NOT NULL;";

/// Marks a cache whose copies of the app tables `Db::open_with_app` has emptied. It empties them with `clear_app_copies`
/// on every open, not here, because a release from before the move can write to them again at this version.
const APP_COPIES_CLEARED: &str = "";

/// The tables stay: a release from before the move opens the file without recreating them and fails on its first query
/// of one.
const CLEAR_APP_COPIES: &str = "
DELETE FROM proposals;
DELETE FROM runs;
DELETE FROM run_events;
DELETE FROM run_messages;
DELETE FROM run_reports;
DELETE FROM run_report_tokens;
DELETE FROM pip_turns;
DELETE FROM workstreams;
DELETE FROM workstream_events;
DELETE FROM meta WHERE k LIKE 'claude:%' OR k = 'pip_sessions';";

pub(crate) const STEPS: &[&str] = &[INBOX, CACHE, PROPOSALS, WATCH, CODE, LINKS, RUNS, RUN_REPORTS, PIP_TURNS, WORKSTREAMS, PROPOSAL_WORKSTREAMS, GENERAL_CONVERSATION, RUN_ARCHIVE, WAKE_LEDGER, RUN_START_KEYS, RETIRE_AGENT_DRAFTS, RUN_ROLES, WATCH_LIST, APP_COPIES_CLEARED];

/// What Gossamr itself keeps, apart from any one connection's cache: drafts, runs and their reports, workstreams, Pip's
/// conversations and the sessions Pip started. These are the final shapes of the tables the cache steps built up, so
/// the rows of an existing cache copy across column for column.
const APP: &str = "
CREATE TABLE proposals (
  id TEXT PRIMARY KEY,
  connection_id TEXT NOT NULL,
  item_id TEXT,
  state TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  data TEXT NOT NULL,
  origin_kind TEXT,
  workstream TEXT
) WITHOUT ROWID;
CREATE INDEX proposals_state ON proposals(state, created_at);
CREATE INDEX proposals_item ON proposals(connection_id, item_id);
CREATE INDEX proposals_workstream ON proposals(workstream, state);
CREATE TABLE runs (
  id TEXT PRIMARY KEY,
  proposal_id TEXT,
  start_key TEXT NOT NULL,
  connection_id TEXT NOT NULL,
  item_id TEXT, item_key TEXT,
  role TEXT NOT NULL, repo TEXT NOT NULL,
  expected_worktree TEXT NOT NULL,
  short_id TEXT, session_id TEXT,
  state TEXT NOT NULL,
  queued_at TEXT NOT NULL, last_progress_at TEXT NOT NULL, ended_at TEXT,
  data TEXT NOT NULL,
  archived_at TEXT
) WITHOUT ROWID;
CREATE UNIQUE INDEX runs_start ON runs(start_key);
CREATE UNIQUE INDEX runs_proposal ON runs(proposal_id) WHERE proposal_id IS NOT NULL;
CREATE UNIQUE INDEX runs_worktree ON runs(expected_worktree);
CREATE UNIQUE INDEX runs_short ON runs(short_id) WHERE short_id IS NOT NULL;
CREATE INDEX runs_state ON runs(state, queued_at);
CREATE INDEX runs_item ON runs(connection_id, item_id);
CREATE INDEX runs_archived ON runs(archived_at);
CREATE TABLE run_events (
  run_id TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL,
  kind TEXT NOT NULL, text TEXT NOT NULL, detail TEXT,
  PRIMARY KEY (run_id, seq)
) WITHOUT ROWID;
CREATE TABLE run_messages (
  run_id TEXT PRIMARY KEY,
  text TEXT NOT NULL,
  queued_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE run_reports (
  run_id TEXT PRIMARY KEY,
  report TEXT,
  revision INTEGER NOT NULL DEFAULT 0,
  calls INTEGER NOT NULL DEFAULT 0,
  rejections INTEGER NOT NULL DEFAULT 0,
  stale INTEGER NOT NULL DEFAULT 0,
  first_at TEXT, last_at TEXT
) WITHOUT ROWID;
CREATE TABLE run_report_tokens (
  token_hash TEXT PRIMARY KEY,
  run_id TEXT NOT NULL,
  tool_version INTEGER NOT NULL,
  minted_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX run_report_tokens_run ON run_report_tokens(run_id);
CREATE TABLE pip_turns (
  conversation TEXT NOT NULL,
  request_id TEXT NOT NULL,
  role TEXT NOT NULL,
  prompt TEXT NOT NULL DEFAULT '',
  text TEXT NOT NULL DEFAULT '',
  steps TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL,
  error TEXT,
  session_id TEXT,
  meta TEXT,
  usage TEXT,
  created_at TEXT NOT NULL,
  PRIMARY KEY (request_id, role)
) WITHOUT ROWID;
CREATE INDEX pip_turns_conversation ON pip_turns(conversation, created_at);
CREATE TABLE workstreams (
  id TEXT PRIMARY KEY,
  connection_id TEXT NOT NULL,
  item_key TEXT,
  repo TEXT,
  title TEXT NOT NULL,
  mode TEXT NOT NULL,
  held_reason TEXT,
  created_at TEXT NOT NULL,
  closed_at TEXT,
  data TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX workstreams_open ON workstreams(connection_id, closed_at);
CREATE UNIQUE INDEX workstreams_open_item ON workstreams(connection_id, item_key) WHERE closed_at IS NULL AND item_key IS NOT NULL;
CREATE TABLE workstream_events (
  workstream_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  run_id TEXT,
  proposal_id TEXT,
  digest TEXT,
  detail TEXT,
  PRIMARY KEY (workstream_id, seq)
) WITHOUT ROWID;
CREATE TABLE app_meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);";
// The app database is the main schema with a cache attached, so an unqualified table name finds the app's table first.
// That is why its key-value table is `app_meta`: a `meta` here would hide every cache's.

/// The provider instance a run is on, so Remove can tell whether an instance has live runs. Runs from before it ran on the default.
const RUNS_ON: &str = "
ALTER TABLE runs ADD COLUMN runs_on TEXT NOT NULL DEFAULT 'claude';
CREATE INDEX runs_on_state ON runs(runs_on, state);";

/// Who queued a waiting message, so it is delivered and recorded as theirs. Messages from before were Pip's.
const RUN_MESSAGE_AUTHOR: &str = "
ALTER TABLE run_messages ADD COLUMN author TEXT NOT NULL DEFAULT 'pip';";

/// The agent process of a run's current turn as JSON, for a backend that has to find it again. It is not in `data`, which the page also gets.
const RUN_PROCESS: &str = "ALTER TABLE runs ADD COLUMN process TEXT;";

/// The harness session each run follows, and how far: `data` is a `SessionFollow`. The run and its row are written in
/// one transaction, so an event is applied once.
const RUN_SESSIONS: &str = "
CREATE TABLE run_sessions (
  run_id TEXT PRIMARY KEY,
  session TEXT NOT NULL UNIQUE,
  data TEXT NOT NULL
) WITHOUT ROWID;";

/// When the app stopped, once, every agent the old `claude --bg` path had running, as Claude's runs moved to the harness.
/// A row means it is done.
const HARNESS_MOVE: &str = "CREATE TABLE harness_move (done_at TEXT NOT NULL);";

/// Which provider's old-path agents each move stopped: the move of Claude's runs came first, so a row from before is
/// Claude's.
const HARNESS_MOVE_PROVIDER: &str = "ALTER TABLE harness_move ADD COLUMN provider TEXT NOT NULL DEFAULT 'claude';";

/// Each repo's landing settings, per GitHub connection. `repo` is kept in lower case. `mode` is `person` ("I merge") or
/// `allFive`; anything else reads as `person`.
const LANDING_REPOS: &str = "
CREATE TABLE landing_repos (
  connection_id TEXT NOT NULL,
  repo TEXT NOT NULL,
  mode TEXT NOT NULL DEFAULT 'person',
  review_bot TEXT,
  person_landed_at TEXT,
  PRIMARY KEY (connection_id, repo)
) WITHOUT ROWID;
CREATE TABLE landing_candidates (
  connection_id TEXT NOT NULL,
  repo TEXT NOT NULL,
  number INTEGER NOT NULL,
  verified_sha TEXT NOT NULL,
  verdict_safe INTEGER,
  verdict_sha TEXT,
  verdict_session TEXT,
  built_or_reviewed_by TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (connection_id, repo, number)
) WITHOUT ROWID;";

/// The waves Pip proposed, per account. `state` is `proposed`, `declined` or `started`; a started wave's progress is its
/// run's. `entries` is a JSON list.
const WAVES: &str = "
CREATE TABLE waves (
  id TEXT PRIMARY KEY,
  connection_id TEXT NOT NULL,
  workstream TEXT NOT NULL,
  repo TEXT NOT NULL,
  plan TEXT NOT NULL,
  entries TEXT NOT NULL,
  why TEXT NOT NULL,
  state TEXT NOT NULL,
  run_id TEXT,
  proposed_at TEXT NOT NULL,
  decided_at TEXT
);
CREATE INDEX waves_by_run ON waves(run_id);";

/// A wave's base branch, when it is not the repo's default branch, and the default branch a started one with a base
/// found, which its agent may not push to either.
const WAVE_BASE: &str = "
ALTER TABLE waves ADD COLUMN base TEXT;
ALTER TABLE waves ADD COLUMN default_branch TEXT;";

/// A wave on the workflow host: its prep's run and its workflow's (`wf-` names), the checked arguments as JSON, why it
/// was refused or stopped, how it ended (`done`, `blocked`, `failed` or `stopped`, all for good) once it has, or
/// `host_failed` while its workflow failed and can still be resumed, and the steps its host left unfinished when it
/// stopped and the calls it can go on only without, each a JSON list of `[key, label]`. `wave_calls` holds the run each of its sessions is
/// followed as.
const WAVE_HOST: &str = "
ALTER TABLE waves ADD COLUMN prep TEXT;
ALTER TABLE waves ADD COLUMN workflow TEXT;
ALTER TABLE waves ADD COLUMN args TEXT;
ALTER TABLE waves ADD COLUMN said TEXT;
ALTER TABLE waves ADD COLUMN ended TEXT;
ALTER TABLE waves ADD COLUMN unsure TEXT;
ALTER TABLE waves ADD COLUMN forget TEXT;
CREATE TABLE wave_calls (
  run_id TEXT PRIMARY KEY,
  wave_id TEXT NOT NULL,
  session TEXT NOT NULL UNIQUE,
  ended INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX wave_calls_by_wave ON wave_calls(wave_id);";

const WAVE_CALLS_LISTED: &str = "ALTER TABLE waves ADD COLUMN calls TEXT;";

/// How each pull request of a wave on the host landed, as a JSON list of `PrLanding`.
const WAVE_LANDING: &str = "ALTER TABLE waves ADD COLUMN landing TEXT;";

const APP_STEPS: &[&str] = &[APP, RUNS_ON, RUN_MESSAGE_AUTHOR, RUN_PROCESS, RUN_SESSIONS, HARNESS_MOVE, HARNESS_MOVE_PROVIDER, LANDING_REPOS, WAVES, WAVE_BASE, WAVE_HOST, WAVE_CALLS_LISTED, WAVE_LANDING];

const APP_TABLES: &[&str] = &["proposals", "runs", "run_events", "run_messages", "run_reports", "run_report_tokens", "pip_turns", "workstreams", "workstream_events"];

/// Keys of the cache's `meta` table that are app state: the sessions Pip started.
const APP_META_KEYS: &str = "k LIKE 'claude:%'";

/// How many of the cache's steps it takes to give its copies of the app tables their final shape. The copy into the
/// app database reads them after these, so `migrate` stops here and only `Db::open_with_app` applies the rest, after the copy.
pub const CACHE_STEPS_WITH_APP_STATE: usize = 18;

pub(crate) fn apply(conn: &mut Connection, steps: &[&str]) -> Result<()> {
    let applied: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in steps.iter().enumerate().skip(applied as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

pub fn migrate(conn: &mut Connection) -> Result<()> {
    apply(conn, &STEPS[..CACHE_STEPS_WITH_APP_STATE])
}

pub fn migrate_app(conn: &mut Connection) -> Result<()> {
    apply(conn, APP_STEPS)
}

/// Empties the cache's copies of the app tables. Only call it once the app database holds their rows.
pub fn clear_app_copies(conn: &mut Connection) -> Result<()> {
    if conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'proposals'", [], |_| Ok(())).optional()?.is_none() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    tx.execute_batch(CLEAR_APP_COPIES)?;
    tx.commit()?;
    Ok(())
}


/// Copies the app state a cache file holds into the app database, once per cache file. The cache keeps its rows until
/// `clear_app_copies`, which the caller runs after this returns. Needs the cache attached as `cache`. Returns
/// what the cache held that a closed app left half done.
pub fn adopt_cached_app_state(conn: &Connection, cache_file: &str) -> Result<Adopted> {
    let marker = format!("copied:{cache_file}");
    let copied = conn.query_row("SELECT 1 FROM main.app_meta WHERE k = ?1", [&marker], |_| Ok(())).optional()?.is_some();
    let tx = conn.unchecked_transaction()?;
    let mut adopted = Adopted::default();
    if has_cached_table(&tx, "pip_turns")? {
        let mut stmt = tx.prepare(
            "SELECT request_id FROM cache.pip_turns WHERE role = 'pip' AND status IN ('running', 'queued')
             AND request_id NOT IN (SELECT request_id FROM main.pip_turns WHERE role = 'pip')",
        )?;
        adopted.pip_turns = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    if has_cached_table(&tx, "proposals")? {
        let mut stmt = tx.prepare("SELECT id FROM cache.proposals WHERE state = 'applying' AND id NOT IN (SELECT id FROM main.proposals)")?;
        adopted.applying = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    copy_cached_rows(&tx)?;
    if !copied {
        tx.execute("INSERT INTO main.app_meta (k, v) VALUES (?1, '1')", [&marker])?;
    }
    tx.commit()?;
    Ok(adopted)
}

/// What `adopt_cached_app_state` copied that was cut off when the cache was last written: drafts mid-post and Pip
/// turns running or queued, by id.
#[derive(Default)]
pub struct Adopted {
    pub applying: Vec<String>,
    pub pip_turns: Vec<String>,
}

/// Copies the cache's app rows the app database lacks, so rows a release from before the move wrote to a cache that was
/// already marked copied survive `clear_app_copies`. Returns the tables the cache held.
fn copy_cached_rows(tx: &rusqlite::Transaction) -> Result<Vec<&'static str>> {
    let mut held = Vec::new();
    for table in APP_TABLES {
        let mut stmt = tx.prepare(&format!("SELECT name FROM pragma_table_info('{table}', 'cache')"))?;
        let columns = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?.join(", ");
        if columns.is_empty() {
            continue;
        }
        tx.execute_batch(&format!("INSERT OR IGNORE INTO main.{table} ({columns}) SELECT {columns} FROM cache.{table};"))?;
        held.push(*table);
    }
    if !held.is_empty() {
        copy_cached_meta(tx)?;
    }
    Ok(held)
}

fn has_cached_table(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM cache.sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(())).optional()?.is_some())
}

fn copy_cached_meta(tx: &rusqlite::Transaction) -> Result<()> {
    let mine = OwnSession::list(tx.query_row("SELECT v FROM main.app_meta WHERE k = 'pip_sessions'", [], |r| r.get(0)).optional()?);
    let theirs = OwnSession::list(tx.query_row("SELECT v FROM cache.meta WHERE k = 'pip_sessions'", [], |r| r.get(0)).optional()?);
    let mut merged = mine.clone();
    merged.extend(theirs.into_iter().filter(|s| !mine.iter().any(|m| m.id() == s.id())));
    merged.truncate(crate::inbox::OWN_SESSIONS_KEPT);
    if merged != mine {
        tx.execute(
            "INSERT INTO main.app_meta (k, v) VALUES ('pip_sessions', ?1) ON CONFLICT(k) DO UPDATE SET v = ?1",
            [serde_json::to_string(&merged)?],
        )?;
    }
    tx.execute_batch(&format!("INSERT OR IGNORE INTO main.app_meta (k, v) SELECT k, v FROM cache.meta WHERE {APP_META_KEYS};"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape a cache has when the app database copies from it.
    fn migrate_to_copy_shape(conn: &mut Connection) -> Result<()> {
        apply(conn, &STEPS[..CACHE_STEPS_WITH_APP_STATE])
    }

    #[test]
    fn a_file_at_the_shipped_app_steps_takes_run_sessions_as_its_next_step_and_keeps_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        let run = crate::domain::Run::queued("r1".into(), "p1".into(), "c1".into(), None, crate::domain::fixtures::run_spec(), chrono::Utc::now());
        {
            let mut conn = Connection::open(&path).unwrap();
            // The steps a release before this one shipped, named and in their order, not read from `APP_STEPS`.
            apply(&mut conn, &[APP, RUNS_ON, RUN_MESSAGE_AUTHOR, RUN_PROCESS]).unwrap();
            conn.execute(
                "INSERT INTO runs (id, proposal_id, start_key, connection_id, role, repo, expected_worktree, state, queued_at, last_progress_at, data)
                 VALUES ('r1', 'p1', 'k1', 'c1', 'builder', 'acme/webshop', '/w/r1', 'queued', 't', 't', ?1)",
                [serde_json::to_string(&run).unwrap()],
            )
            .unwrap();
        }
        let db = crate::db::Db::open_app(&path).unwrap();
        assert_eq!(db.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), APP_STEPS.len() as i64);
        assert_eq!(db.run("r1").unwrap().map(|r| r.id), Some("r1".to_owned()), "the run reads as it did");
        db.bind_run_session("r1", "s1").unwrap();
        assert_eq!(db.session_run("s1").unwrap().map(|(id, _)| id), Some("r1".to_owned()));
    }

    fn tables(conn: &Connection) -> Vec<String> {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn the_app_tables_have_the_columns_the_cache_steps_end_with() {
        let columns = |conn: &Connection, table: &str| -> Vec<(String, String, bool)> {
            let mut stmt = conn.prepare(&format!("SELECT name, type, \"notnull\" FROM pragma_table_info('{table}')")).unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap()
        };
        let mut cache = Connection::open_in_memory().unwrap();
        migrate_to_copy_shape(&mut cache).unwrap();
        let mut app = Connection::open_in_memory().unwrap();
        migrate_app(&mut app).unwrap();
        for table in APP_TABLES {
            let mut expected = columns(&cache, table);
            if table == &"runs" {
                expected.push(("runs_on".into(), "TEXT".into(), true));
                expected.push(("process".into(), "TEXT".into(), false));
            }
            if table == &"run_messages" {
                expected.push(("author".into(), "TEXT".into(), true));
            }
            assert_eq!(columns(&app, table), expected, "{table}");
        }
        assert_eq!(app.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), APP_STEPS.len() as i64);
    }

    #[test]
    fn the_move_a_release_before_the_provider_column_made_is_claudes_and_leaves_codexs_to_make() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.sqlite");
        {
            let mut conn = Connection::open(&path).unwrap();
            // The steps H10 shipped, named and in their order, not read from `APP_STEPS`.
            apply(&mut conn, &[APP, RUNS_ON, RUN_MESSAGE_AUTHOR, RUN_PROCESS, RUN_SESSIONS, HARNESS_MOVE]).unwrap();
            conn.execute("INSERT INTO harness_move (done_at) VALUES ('t')", []).unwrap();
        }
        let db = crate::db::Db::open_app(&path).unwrap();
        assert_eq!((db.harness_moved("claude").unwrap(), db.harness_moved("codex").unwrap()), (true, false));
        db.mark_harness_moved("codex").unwrap();
        assert!(db.harness_moved("codex").unwrap());
    }

    #[test]
    fn a_message_queued_before_the_author_column_is_pips() {
        let mut app = Connection::open_in_memory().unwrap();
        apply(&mut app, &APP_STEPS[..2]).unwrap();
        app.execute_batch("INSERT INTO run_messages (run_id, text, queued_at) VALUES ('old', 'Hi.', 't');").unwrap();
        migrate_app(&mut app).unwrap();
        let author: String = app.query_row("SELECT author FROM run_messages WHERE run_id = 'old'", [], |r| r.get(0)).unwrap();
        assert_eq!(author, "pip");
    }

    #[test]
    fn runs_stored_before_the_instance_column_are_on_the_default_instance() {
        let mut app = Connection::open_in_memory().unwrap();
        apply(&mut app, &APP_STEPS[..1]).unwrap();
        app.execute_batch(
            "INSERT INTO runs (id, start_key, connection_id, role, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES ('old', 'old', 'c', 'build', 'a/b', '/w', 'done', 't', 't', '{}');",
        )
        .unwrap();
        migrate_app(&mut app).unwrap();
        let on: String = app.query_row("SELECT runs_on FROM runs WHERE id = 'old'", [], |r| r.get(0)).unwrap();
        assert_eq!(on, crate::connections::DEFAULT_CLAUDE);
    }

    #[test]
    fn a_fresh_file_gets_the_cache_tables_at_the_last_cache_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let names = tables(&conn);
        for t in ["tickets", "events", "activity", "seen", "meta", "items", "containers", "workflows", "cache_events", "sync_state", "watch_settings", "watched_containers", "container_catalog", "code_changes", "http_cache", "item_links"] {
            assert!(names.contains(&t.to_string()), "missing {t}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn clearing_the_app_copies_keeps_their_tables_and_the_cache_and_removes_only_the_sessions_pip_started_from_meta() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_to_copy_shape(&mut conn).unwrap();
        conn.execute_batch(
            "INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES ('p', 'c', 'pending', 't', 't', '{}');
             INSERT INTO pip_turns (conversation, request_id, role, status, created_at) VALUES ('workspace', 'q1', 'pip', 'done', 't');
             INSERT INTO meta (k, v) VALUES ('claude:CA-1', '{}'), ('pip_sessions', '[]'), ('last_sync_at', 't'), ('claude_note', 'x');
             INSERT INTO sync_state (connection_id, cursor) VALUES ('c', 'x');",
        )
        .unwrap();

        clear_app_copies(&mut conn).unwrap();

        for table in APP_TABLES {
            assert!(tables(&conn).contains(&table.to_string()), "{table}");
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{table}");
        }
        let kept: Vec<String> = conn.prepare("SELECT k FROM meta ORDER BY k").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(kept, ["claude_note", "last_sync_at"]);
        assert_eq!(conn.query_row("SELECT count(*) FROM sync_state", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn migrate_leaves_the_app_rows_in_a_cache_for_the_copy() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn.execute("INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES ('p', 'c', 'pending', 't', 't', '{}')", []).unwrap();
        migrate(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM proposals", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn a_file_from_before_the_cache_keeps_its_rows_and_gains_the_new_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(INBOX).unwrap();
        conn.execute("INSERT INTO tickets (key, data, synced_at) VALUES ('CA-1', '{}', '2026-09-01T00:00:00Z')", []).unwrap();
        conn.execute("INSERT INTO seen (ticket_key, at) VALUES ('CA-1', '2026-09-02T00:00:00Z')", []).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

        migrate_to_copy_shape(&mut conn).unwrap();

        assert_eq!(conn.query_row("SELECT count(*) FROM tickets", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT count(*) FROM seen", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert!(tables(&conn).contains(&"items".to_string()));
    }

    #[test]
    fn a_cache_from_before_proposals_gains_the_table_and_keeps_its_rows() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(INBOX).unwrap();
        conn.execute_batch(CACHE).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute("INSERT INTO sync_state (connection_id, cursor) VALUES ('c', 'x')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        assert!(tables(&conn).contains(&"proposals".to_string()));
        assert_eq!(conn.query_row("SELECT count(*) FROM sync_state", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn a_cache_from_before_watching_keeps_everything_and_has_not_chosen_yet() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in [INBOX, CACHE, PROPOSALS] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute("INSERT INTO sync_state (connection_id, cursor) VALUES ('c', 'x')", []).unwrap();
        conn.execute("INSERT INTO containers (connection_id, external_id, key, name, synced_at) VALUES ('c', 'CA', 'CA', 'Cats', 't')", []).unwrap();
        conn.execute(
            "INSERT INTO items (connection_id, external_id, key, container_id, kind, title, status_id, status_name, status_category,
               created, updated, data, synced_at) VALUES ('c', 'CA-1', 'CA-1', 'CA', 'task', 't', '1', 'To Do', 'todo', 'a', 'a', '{}', 'a')",
            [],
        )
        .unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        for t in ["sync_state", "containers", "items"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{t}");
        }
        for t in ["watch_settings", "watched_containers", "container_catalog"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        for t in ["code_changes", "http_cache"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
        }
    }

    #[test]
    fn a_cache_from_before_code_hosts_keeps_its_rows_and_gains_the_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in [INBOX, CACHE, PROPOSALS, WATCH] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute("INSERT INTO watch_settings (connection_id, mode, updated_at) VALUES ('c', 'selected', 't')", []).unwrap();
        conn.execute("INSERT INTO container_catalog (connection_id, external_id, key, name, seen_at) VALUES ('c', 'CA', 'CA', 'Cats', 't')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        assert!(tables(&conn).contains(&"code_changes".to_string()));
        assert_eq!(conn.query_row("SELECT count(*) FROM watch_settings", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT count(*) FROM container_catalog", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn a_code_cache_from_before_links_keeps_its_changes_and_gains_the_table() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in [INBOX, CACHE, PROPOSALS, WATCH, CODE] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute(
            "INSERT INTO code_changes (connection_id, external_id, repo, kind, number, state, updated_at, data, synced_at)
             VALUES ('github:ann', 'pr:acme/webshop#1', 'acme/webshop', 'pullRequest', 1, 'open', 't', '{}', 't')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO http_cache (connection_id, url, body, fetched_at) VALUES ('github:ann', 'u', '[]', 't')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        assert!(tables(&conn).contains(&"item_links".to_string()));
        for t in ["code_changes", "http_cache"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{t}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn a_file_from_before_agent_runs_keeps_its_rows_and_gains_the_tables() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in [INBOX, CACHE, PROPOSALS, WATCH, CODE, LINKS] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute(
            "INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES ('p', 'c', 'pending', 't', 't', '{}')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO item_links (item_connection_id, item_id, item_key, connection_id, code_id, provenance, confidence, found_at) VALUES ('c', '1', 'A-1', 'g', 'x', 'branch', 1.0, 't')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        for t in ["runs", "run_events"] {
            assert!(tables(&conn).contains(&t.to_string()), "missing {t}");
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
        }
        for t in ["proposals", "item_links"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{t}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn runs_at_rest_in_open_workstreams_are_recorded_as_woken_for_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..13] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 13).unwrap();
        for (id, state) in [("w-open", None), ("w-closed", Some("2026-10-01T00:00:00Z"))] {
            conn.execute("INSERT INTO workstreams (id, connection_id, title, mode, created_at, closed_at, data) VALUES (?1, 'c', 't', 'advise', 't', ?2, '{}')", rusqlite::params![id, state]).unwrap();
        }
        let run = |id: &str, ws: &str, state: &str, extra: &str| {
            conn.execute(
                "INSERT INTO runs (id, proposal_id, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES (?1, ?1, 'c', 'build', 'a/b', ?1, ?3, 't', 't', ?4)",
                rusqlite::params![id, ws, state, format!(r#"{{"spec":{{"workstream":"{ws}"}}{extra}}}"#)],
            )
            .unwrap();
        };
        run("done", "w-open", "done", "");
        run("again", "w-open", "done", r#","continuedAt":"2026-10-01T10:00:00.5Z""#);
        run("failed", "w-open", "failed", r#","continuedAt":"2026-10-01T10:00:00Z""#);
        run("limit", "w-open", "stopped", r#","stoppedByLimit":true"#);
        run("working", "w-open", "working", "");
        run("closed", "w-closed", "done", "");
        conn.execute("INSERT INTO workstream_events (workstream_id, seq, at, actor, action) VALUES ('w-open', 0, 't', 'person', 'opened')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        let mut stmt = conn.prepare("SELECT workstream_id || ' ' || seq || ' ' || actor || ' ' || action || ' ' || COALESCE(run_id, '-') || ' ' || COALESCE(detail, '-') FROM workstream_events ORDER BY workstream_id, seq").unwrap();
        let rows: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(
            rows,
            [
                "w-open 0 person opened - -",
                "w-open 1 supervisor wake again done@1790848800",
                "w-open 2 supervisor wake done done",
                "w-open 3 supervisor wake failed failed"
            ]
        );
    }

    #[test]
    fn a_version_eight_file_keeps_its_runs_and_drafts_and_gains_pip_turns() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..8] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        conn.execute(
            "INSERT INTO runs (id, proposal_id, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES ('r1', 'p1', 'c', 'investigate', 'a/b', '/w', 'done', 't', 't', '{}')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES ('p1', 'c', 'pending', 't', 't', '{}')", []).unwrap();
        conn.execute("INSERT INTO run_reports (run_id, revision) VALUES ('r1', 2)", []).unwrap();
        assert!(!tables(&conn).contains(&"pip_turns".to_string()));

        migrate_to_copy_shape(&mut conn).unwrap();

        for t in ["runs", "proposals", "run_reports"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{t}");
        }
        assert!(tables(&conn).contains(&"pip_turns".to_string()));
        assert_eq!(conn.query_row("SELECT count(*) FROM pip_turns", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);

        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn a_file_with_runs_gains_the_report_tables_and_keeps_every_run() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..7] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        conn.execute(
            "INSERT INTO runs (id, proposal_id, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES ('r1', 'p1', 'c', 'investigate', 'a/b', '/w', 'done', 't', 't', '{}')",
            [],
        )
        .unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        for t in ["run_reports", "run_report_tokens"] {
            assert!(tables(&conn).contains(&t.to_string()), "missing {t}");
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
        }
        assert_eq!(conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn migrating_twice_changes_nothing() {
        let mut conn = Connection::open_in_memory().unwrap();
        apply(&mut conn, STEPS).unwrap();
        conn.execute("INSERT INTO sync_state (connection_id, cursor) VALUES ('c', 'x')", []).unwrap();
        conn.execute("INSERT INTO meta (k, v) VALUES ('last_sync_at', 't')", []).unwrap();
        apply(&mut conn, STEPS).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM sync_state", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT count(*) FROM meta", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), STEPS.len() as i64);
    }

    #[test]
    fn a_version_nine_file_keeps_everything_and_gains_workstreams() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..9] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 9).unwrap();
        conn.execute(
            "INSERT INTO runs (id, proposal_id, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES ('r1', 'p1', 'c', 'investigate', 'a/b', '/w', 'done', 't', 't', '{}')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES ('p1', 'c', 'pending', 't', 't', '{}')", []).unwrap();
        conn.execute("INSERT INTO pip_turns (conversation, request_id, role, status, created_at) VALUES ('workspace', 'q1', 'pip', 'done', 't')", []).unwrap();
        assert!(!tables(&conn).contains(&"workstreams".to_string()));

        migrate_to_copy_shape(&mut conn).unwrap();

        for t in ["runs", "proposals", "pip_turns"] {
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1, "{t}");
        }
        for t in ["workstreams", "workstream_events"] {
            assert!(tables(&conn).contains(&t.to_string()), "missing {t}");
            assert_eq!(conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap(), 0, "{t}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);

        conn.execute("INSERT INTO workstreams (id, connection_id, item_key, title, mode, created_at, data) VALUES ('w1', 'c', 'CA-1', 't', 'advise', 't', '{}')", []).unwrap();
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM workstreams", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn one_open_workstream_per_ticket_but_any_number_closed_or_ticketless() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate_to_copy_shape(&mut conn).unwrap();
        let add = |id: &str, key: Option<&str>, closed: Option<&str>| {
            conn.execute(
                "INSERT INTO workstreams (id, connection_id, item_key, title, mode, created_at, closed_at, data) VALUES (?1, 'c', ?2, 't', 'advise', 't', ?3, '{}')",
                rusqlite::params![id, key, closed],
            )
        };
        add("w1", Some("CA-1"), None).unwrap();
        assert!(add("w2", Some("CA-1"), None).is_err());
        add("w3", Some("CA-1"), Some("t")).unwrap();
        add("w4", None, None).unwrap();
        add("w5", None, None).unwrap();
    }

    #[test]
    fn a_version_ten_file_fills_the_origin_kind_and_workstream_of_every_draft() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..10] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 10).unwrap();
        let add = |id: &str, data: &str| {
            conn.execute("INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES (?1, 'c', 'pending', 't', 't', ?2)", rusqlite::params![id, data]).unwrap();
        };
        add("chat", r#"{"origin":{"type":"chat","requestId":"q"},"intent":{"type":"comment"}}"#);
        add("run", r#"{"origin":{"type":"run","runId":"r","shortId":null},"createdBy":"user","intent":{"type":"comment"}}"#);
        add("start", r#"{"origin":{"type":"board"},"intent":{"type":"startRun","spec":{"workstream":"w1"}}}"#);
        add("in-ws", r#"{"origin":{"type":"chat","requestId":"q","workstream":"w2"},"intent":{"type":"startRun","spec":{"workstream":"w3"}}}"#);
        add("empty", "{}");
        add("broken", "not json");

        migrate_to_copy_shape(&mut conn).unwrap();

        let row = |id: &str| {
            conn.query_row("SELECT origin_kind, workstream FROM proposals WHERE id = ?1", [id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?))).unwrap()
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(row("chat"), (some("chat"), None));
        assert_eq!(row("run"), (some("run"), None));
        assert_eq!(row("start"), (some("board"), some("w1")));
        assert_eq!(row("in-ws"), (some("chat"), some("w2")), "the origin's workstream wins");
        assert_eq!(row("empty"), (None, None));
        assert_eq!(row("broken"), (None, None));
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM proposals", [], |r| r.get::<_, i64>(0)).unwrap(), 6);
    }

    #[test]
    fn a_version_eleven_file_moves_the_workspace_conversation_to_general_and_leaves_ticket_conversations_alone() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..11] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 11).unwrap();
        let add = |conversation: &str, id: &str| {
            for role in ["user", "pip"] {
                conn.execute(
                    "INSERT INTO pip_turns (conversation, request_id, role, status, created_at) VALUES (?1, ?2, ?3, 'done', 't')",
                    rusqlite::params![conversation, id, role],
                )
                .unwrap();
            }
        };
        add("workspace", "q1");
        add("workspace", "q2");
        add("CA-1", "q3");
        add("ws:w1", "q4");

        migrate_to_copy_shape(&mut conn).unwrap();

        let in_conversation = |conn: &Connection, c: &str| conn.query_row("SELECT count(*) FROM pip_turns WHERE conversation = ?1", [c], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((in_conversation(&conn, "general"), in_conversation(&conn, "workspace")), (4, 0));
        assert_eq!((in_conversation(&conn, "CA-1"), in_conversation(&conn, "ws:w1")), (2, 2));
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(in_conversation(&conn, "general"), 4);
    }

    #[test]
    fn a_version_twelve_file_keeps_its_runs_unarchived_and_gains_the_archive_column() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..12] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 12).unwrap();
        conn.execute("INSERT INTO runs (id, proposal_id, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES ('r1', 'p1', 'c', 'investigate', 'a/b', '/w', 'done', 't', 't', '{}')", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        assert_eq!(conn.query_row("SELECT archived_at FROM runs WHERE id = 'r1'", [], |r| r.get::<_, Option<String>>(0)).unwrap(), None);
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn a_file_from_before_roles_keeps_every_run_and_its_kind_as_a_role_of_the_same_name() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..16] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 16).unwrap();
        for (id, kind, worktree) in [("r1", "investigate", "/w1"), ("r2", "build", "/w2")] {
            conn.execute(
                "INSERT INTO runs (id, proposal_id, start_key, connection_id, kind, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES (?1, ?1, ?1, 'c', ?2, 'a/b', ?3, 'done', 't', 't', '{}')",
                rusqlite::params![id, kind, worktree],
            )
            .unwrap();
        }

        migrate_to_copy_shape(&mut conn).unwrap();

        let roles: Vec<(String, String)> = conn.prepare("SELECT id, role FROM runs ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(roles, [("r1".to_string(), "investigate".to_string()), ("r2".to_string(), "build".to_string())]);
        assert!(conn.prepare("SELECT kind FROM runs").is_err(), "the column is the role now");
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
    }

    #[test]
    fn a_file_from_before_pip_started_agents_keeps_every_run_and_may_now_hold_one_with_no_draft() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..14] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 14).unwrap();
        let insert = |id: &str, draft: &str, worktree: &str, short: Option<&str>| {
            conn.execute(
                "INSERT INTO runs (id, proposal_id, connection_id, item_id, item_key, kind, repo, expected_worktree, short_id, session_id, state, queued_at, last_progress_at, data)
                 VALUES (?1, ?2, 'c', '10', 'CA-1', 'build', 'a/b', ?3, ?4, 's', 'done', 't', 't', '{\"id\":\"x\"}')",
                rusqlite::params![id, draft, worktree, short],
            )
            .unwrap();
        };
        insert("r1", "p1", "/w1", Some("aa11bb22"));
        insert("r2", "p2", "/w2", None);
        conn.execute("UPDATE runs SET archived_at = '2026-10-01T00:00:00Z' WHERE id = 'r2'", []).unwrap();

        migrate_to_copy_shape(&mut conn).unwrap();

        let row = |id: &str| conn.query_row("SELECT proposal_id, start_key, short_id, archived_at, data FROM runs WHERE id = ?1", [id], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, String>(4)?))).unwrap();
        assert_eq!(row("r1"), (Some("p1".into()), "p1".into(), Some("aa11bb22".into()), None, "{\"id\":\"x\"}".into()));
        assert_eq!(row("r2").3.as_deref(), Some("2026-10-01T00:00:00Z"), "an archived run stays archived");
        assert_eq!(row("r2").1, "p2");
        assert!(tables(&conn).contains(&"run_messages".to_string()));

        let add = |id: &str, draft: Option<&str>, key: &str, worktree: &str| {
            conn.execute(
                "INSERT INTO runs (id, proposal_id, start_key, connection_id, role, repo, expected_worktree, state, queued_at, last_progress_at, data) VALUES (?1, ?2, ?3, 'c', 'build', 'a/b', ?4, 'queued', 't', 't', '{}')",
                rusqlite::params![id, draft, key, worktree],
            )
        };
        add("r3", None, "pip:one", "/w3").unwrap();
        add("r4", None, "pip:two", "/w4").unwrap();
        assert!(add("r5", None, "pip:one", "/w5").is_err(), "a start key starts one run");
        assert!(add("r6", Some("p1"), "other", "/w6").is_err(), "a draft still starts one run");
        assert!(add("r7", Some("p7"), "p1", "/w7").is_err(), "and an old row's key is its draft's id");
        assert!(add("r8", None, "pip:three", "/w1").is_err(), "the worktree is still unique");
        for index in ["runs_start", "runs_proposal", "runs_worktree", "runs_short", "runs_state", "runs_item", "runs_archived"] {
            assert_eq!(conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?1", [index], |r| r.get::<_, i64>(0)).unwrap(), 1, "{index}");
        }
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
        migrate_to_copy_shape(&mut conn).unwrap();
        assert_eq!(conn.query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0)).unwrap(), 4);
    }

    #[test]
    fn waiting_drafts_to_start_message_or_answer_an_agent_are_retired_and_everything_else_stays() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..15] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 15).unwrap();
        let add = |id: &str, state: &str, kind: &str| {
            let data = format!(r#"{{"id":"{id}","state":{{"type":"{state}"}},"updatedAt":"2026-01-01T00:00:00Z","intent":{{"type":"{kind}"}}}}"#);
            conn.execute("INSERT INTO proposals (id, connection_id, state, created_at, updated_at, data) VALUES (?1, 'c', ?2, 't', 't', ?3)", rusqlite::params![id, state, data]).unwrap();
        };
        add("start", "pending", "startRun");
        add("follow", "pending", "followUp");
        add("answer", "pending", "runAnswer");
        add("comment", "pending", "comment");
        add("sent", "applied", "startRun");

        migrate_to_copy_shape(&mut conn).unwrap();

        let row = |id: &str| conn.query_row("SELECT state, data FROM proposals WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, serde_json::from_str::<serde_json::Value>(&r.get::<_, String>(1)?).unwrap()))).unwrap();
        for id in ["start", "follow", "answer"] {
            let (state, data) = row(id);
            assert_eq!(state, "retired", "{id}");
            assert_eq!(data["state"], serde_json::json!({ "type": "retired", "reason": "Pip starts and messages agents directly now" }));
            let read: crate::domain::Proposal = serde_json::from_value(serde_json::json!({
                "id": id, "createdAt": "2026-01-01T00:00:00Z", "updatedAt": data["updatedAt"], "origin": { "type": "board" }, "createdBy": "user",
                "intent": { "type": "runAnswer", "connectionId": "c", "runId": "r", "item": null, "message": "Yes." }, "label": null, "basis": null, "state": data["state"], "error": null
            })).unwrap();
            assert_eq!(read.state, crate::domain::ProposalState::Retired("Pip starts and messages agents directly now".into()));
        }
        assert_eq!(row("comment").0, "pending");
        assert_eq!(row("sent").0, "applied");
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), CACHE_STEPS_WITH_APP_STATE as i64);
    }

    #[test]
    fn a_container_in_its_grace_period_leaves_the_watch_list_and_the_rest_stay() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..17] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 17).unwrap();
        for (id, unwatched) in [("KEEP", None), ("GONE", Some("2026-09-01T00:00:00Z"))] {
            conn.execute(
                "INSERT INTO watched_containers (connection_id, container_id, source, added_at, unwatched_at) VALUES ('c', ?1, 'manual', 't', ?2)",
                rusqlite::params![id, unwatched],
            )
            .unwrap();
        }

        migrate_to_copy_shape(&mut conn).unwrap();

        let left: Vec<String> = conn.prepare("SELECT container_id FROM watched_containers").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(left, ["KEEP"]);
    }

    #[test]
    fn a_whole_project_loses_its_tickets_inside_the_full_sync_window_and_keeps_older_ones_and_is_due_a_full_sync() {
        let mut conn = Connection::open_in_memory().unwrap();
        for step in &STEPS[..17] {
            conn.execute_batch(step).unwrap();
        }
        conn.pragma_update(None, "user_version", 17).unwrap();
        let recent = (chrono::Utc::now() - chrono::Duration::days(5)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let old = (chrono::Utc::now() - chrono::Duration::days(60)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        for (c, id, depth) in [("c", "WHOLE", "whole"), ("c", "INV", "involved"), ("d", "OTHER", "involved")] {
            conn.execute(
                "INSERT INTO watched_containers (connection_id, container_id, depth, source, added_at) VALUES (?1, ?2, ?3, 'manual', 't')",
                rusqlite::params![c, id, depth],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO items (connection_id, external_id, key, container_id, kind, title, status_id, status_name, status_category,
                   created, updated, data, synced_at) VALUES (?1, ?2, ?2, ?3, 'task', 't', '1', 'To Do', 'todo', 'a', ?4, '{}', 'a')",
                rusqlite::params![c, format!("{id}-1"), id, recent],
            )
            .unwrap();
            if id == "WHOLE" {
                conn.execute(
                    "INSERT INTO items (connection_id, external_id, key, container_id, kind, title, status_id, status_name, status_category,
                       created, updated, data, synced_at) VALUES ('c', 'WHOLE-OLD', 'WHOLE-OLD', 'WHOLE', 'task', 't', '1', 'To Do', 'todo', 'a', ?1, '{}', 'a')",
                    [&old],
                )
                .unwrap();
            }
        }
        for c in ["c", "d"] {
            conn.execute("INSERT INTO sync_state (connection_id, cursor, full_at) VALUES (?1, 'x', 'f')", [c]).unwrap();
        }

        migrate_to_copy_shape(&mut conn).unwrap();

        let items: Vec<String> = conn.prepare("SELECT external_id FROM items ORDER BY external_id").unwrap().query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(items, ["INV-1", "OTHER-1", "WHOLE-OLD"]);
        let full = |c: &str| conn.query_row("SELECT full_at FROM sync_state WHERE connection_id = ?1", [c], |r| r.get::<_, Option<String>>(0)).unwrap();
        assert_eq!(full("c"), None);
        assert_eq!(full("d").as_deref(), Some("f"));
    }

    #[test]
    fn the_watch_list_step_uses_the_full_sync_window() {
        assert!(WATCH_LIST.contains(&format!("'-{} days'", crate::sync::TRACKED_WINDOW_DAYS)));
    }
}
