use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{Duration, SecondsFormat, Utc};
use tokio::sync::Notify;

use crate::config::AppConfig;
use crate::connections::{self, Binding, RowKind};
use crate::auth::{Account, Auth, AuthStatus, Scope, Site, SignedIn, TokenSignIn};
use crate::db::{stamp, Db};
use crate::error::{Error, Result};
use crate::events::{derive, my_actions, NewEvent};
use crate::domain::{
    Comment, Container, ContainerRef, Event, FeedPage, FeedQuery, Filter, FilterContext, Identity, ItemRef, PersonRef, Run, RunQuery, RunState, Visible, WorkItem, Workflow,
};
use crate::model::{CachedTicket, Person, Status, Transition};
use crate::proposals;
use crate::runs::ask::Asks;
use crate::runs::binary::CliPlaces;
use crate::runs::env::ShellCapture;
use crate::sync::{self, Schedule, Trigger, CLOCK_SKEW_MINUTES};
use crate::tracker::{self, Connection, Move, Registry, WorkTracker};

pub(crate) mod code;
mod drafts;
#[cfg(test)]
mod fan_out;
mod instances;
pub(crate) mod landing;
mod models;
mod probes;
mod projects;
#[cfg(test)]
pub(crate) use projects::tests as project_testing;
mod provider_probes;
mod providers;
pub use providers::{provider_kinds, ProviderKind};
mod run_outcome;
mod pip_model;
mod pip_scope;
mod pip_runs;
mod pip_turns;
mod report;
mod rewrites;
mod ticket_context;
mod workstreams;
pub use pip_runs::{PipRunAsk, PipStart};
#[cfg(test)]
pub(crate) use workstreams::{basis_of, drifted};
pub use ticket_context::TicketRead;
pub use workstreams::{Adoptable, WorkstreamUndo, WorkstreamView, NOTES_CLOSE, NOTES_LIMIT, NOTES_OPEN};
pub use rewrites::TextSeen;
mod watch;
mod waves;
pub(crate) use waves::BASE_NOT_YET;
#[cfg(test)]
pub(crate) use waves::testing as waves_testing;

pub use code::{CodeRef, CodeService};
pub use drafts::Edit;
pub use run_outcome::{RunOutcome, SUMMARY_ONLY};
pub use probes::Probe;
pub use providers::Lookup;
pub use watch::{CatalogPage, WatchState};


const LAST_SYNC: &str = "last_sync_at";
const CACHE_BACKFILLED: &str = "cache_backfilled";
const EVENTS_BACKFILLED: &str = "events_backfilled";
const PIP_SESSIONS: &str = "pip_sessions";
pub(crate) const OWN_SESSIONS_KEPT: usize = 50;
const ANNOUNCED_NEEDS: &str = "announced_needs";

/// Events after this are new since the previous sync (or, before the first sync, from the last 24 hours).
fn unread_cutoff(last_sync: Option<&str>) -> String {
    match last_sync.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) {
        Some(at) => (at.with_timezone(&Utc) - Duration::minutes(i64::from(CLOCK_SKEW_MINUTES))).to_rfc3339_opts(SecondsFormat::Secs, true),
        None => ago(Duration::hours(24)),
    }
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// `now_iso` to the millisecond, for rows that are ordered by when they were written.
fn now_millis() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn ago(d: Duration) -> String {
    (Utc::now() - d).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Drafts, runs, workstreams and Pip's conversations, shared by every connection.
const APP_DB: &str = "app.sqlite";

/// Separate cache files per site and account, so two people signing in on one Mac never see each other's tickets. Drafts
/// and runs share `APP_DB`; `Db::for_connection` keeps each account's out of the other's view.
fn db_file(connection: &Connection) -> String {
    let safe = |s: &str| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect::<String>();
    let kind = if connection.kind == tracker::ConnectionKind::GithubProject { "ghproject-" } else { "" };
    format!("inbox-{kind}{}-{}.sqlite", safe(&connection.workspace), safe(&connection.account))
}

/// The ticket a tracker left in `extra` for the inbox.
fn ticket_of(item: &WorkItem) -> Result<CachedTicket> {
    Ok(serde_json::from_value(item.extra.clone())?)
}

pub(crate) fn tickets_of(items: &[WorkItem]) -> Result<Vec<CachedTicket>> {
    items.iter().map(ticket_of).collect()
}

fn identity_of(connection_id: &str, me: &Account) -> Identity {
    Identity {
        display_name: me.name.clone(),
        accounts: vec![PersonRef { connection_id: connection_id.into(), account_id: me.account_id.clone() }],
    }
}

fn without_extra(mut item: WorkItem) -> WorkItem {
    item.extra = serde_json::Value::Null;
    item
}

/// Fills the cache from tickets stored before it existed, once, keeping when each was last refreshed. The old table
/// is left as it was.
fn backfill_cache(db: &Db, connection: &Connection) -> Result<()> {
    if db.meta(CACHE_BACKFILLED)?.is_none() {
        for (ticket, synced_at) in db.legacy_tickets()? {
            if let Some(item) = tracker::item_from_ticket(connection, &ticket) {
                db.upsert_items(&[item], &synced_at)?;
            }
        }
        db.set_meta(CACHE_BACKFILLED, &now_iso())?;
    }
    if db.meta(EVENTS_BACKFILLED)?.is_none() {
        let stored: Vec<Event> = db
            .events("")?
            .into_iter()
            .filter(|e| e.kind != crate::model::EventKind::Field)
            .filter_map(|e| {
                let e = NewEvent { id: e.id, kind: e.kind, ticket_key: e.ticket_key, actor: e.actor, at: e.at, text: e.text, field: None };
                sync::domain_event(&connection.id, &e)
            })
            .collect();
        db.insert_cache_events(&stored)?;
        db.set_meta(EVENTS_BACKFILLED, &now_iso())?;
    }
    Ok(())
}

/// A signed-in connection as Settings shows it.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInfo {
    pub id: String,
    /// The row in Settings this connection belongs to.
    pub instance_id: String,
    pub display_name: String,
    pub enabled: bool,
    pub kind: RowKind,
    /// Which CLI a provider row runs, by its name in the harness's provider table. An entry of `config.json` may name
    /// one this build doesn't know; its row is off and says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// A provider's config folder as typed; none for its CLI's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<String>,
    /// The site or organisation.
    pub workspace: String,
    pub url: String,
    /// The person's name on it.
    pub account: String,
    pub last_sync_at: Option<String>,
    pub syncing: bool,
    pub error: Option<String>,
    /// The error is a network failure that the next sync tries again, so it isn't worth interrupting anyone with.
    pub transient: bool,
    /// Jira turned down the API token, so a new one is the only way to sync.
    pub reauth: bool,
    /// What the last probe of the instance found, once there is one.
    pub status: Option<crate::probe::Snapshot>,
    /// It was turned back on and its first sync hasn't finished, so its waiting drafts are still being checked.
    pub rechecking: bool,
    /// Why its drafts can't be approved yet, as for a GitHub Project read without the `project` scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// The field a GitHub Project's columns come from, when you picked one instead of Status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The repositories a GitHub Project's new issue can go in: those its login's GitHub connection watches.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
}

#[derive(Default)]
struct Open {
    /// `app.sqlite` alone, opened on first use and kept for the life of the app.
    app: Option<Db>,
    /// One cache per connection, each open from first use until the connection is removed. A connection is a site and
    /// an account, so two people signing in to the same site on one Mac never see each other's tickets or inbox.
    cache: HashMap<String, Db>,
}

/// How one Jira connection's sync is going.
#[derive(Clone, Default)]
struct JiraSync {
    error: Option<String>,
    reauth: bool,
    syncing: bool,
    /// Why the connection's drafts can't be approved yet, from its last sync.
    held: Option<String>,
    /// The last sync asked the next one to wait until then.
    slow_until: Option<chrono::DateTime<Utc>>,
    /// Which `SyncClaim` set `syncing`, so a claim only ever lets go of its own.
    claim: u64,
}

/// A tracker connection's sync in progress. Taken under one hold of the lock, so the sync loop and
/// `sync_connection_now` never pull the same connection at once; let go when dropped, so a sync that panics or is
/// cancelled doesn't keep the connection from syncing again.
struct SyncClaim<'a> {
    core: &'a Core,
    connection_id: &'a str,
    claim: u64,
}

/// Never reused, so a claim from before a connection was removed and added again can't let go of a newer one.
static NEXT_CLAIM: AtomicU64 = AtomicU64::new(1);

impl<'a> SyncClaim<'a> {
    fn take(core: &'a Core, connection_id: &'a str) -> Option<Self> {
        let mut syncs = core.jira_sync.lock().expect("sync lock poisoned");
        let state = syncs.entry(connection_id.into()).or_default();
        if state.syncing {
            return None;
        }
        state.syncing = true;
        state.claim = NEXT_CLAIM.fetch_add(1, Ordering::Relaxed);
        Some(Self { core, connection_id, claim: state.claim })
    }
}

impl Drop for SyncClaim<'_> {
    fn drop(&mut self) {
        if let Ok(mut syncs) = self.core.jira_sync.lock() {
            if let Some(state) = syncs.get_mut(self.connection_id).filter(|s| s.claim == self.claim) {
                state.syncing = false;
            }
        }
    }
}

/// The person's login shell in the app. A test build gets a fixed environment instead, so a test that gives no shell
/// of its own (`with_shell`) reads no PATH of the machine's.
#[cfg(not(test))]
fn shell_for_this_build() -> ShellCapture {
    ShellCapture::default()
}

#[cfg(test)]
fn shell_for_this_build() -> ShellCapture {
    ShellCapture::with_env(crate::runs::env::RunEnv::from_pairs([("PATH", "/usr/bin:/bin")]))
}

pub struct Core {
    pub auth: Arc<Auth>,
    registry: Registry,
    code: CodeService,
    data_dir: PathBuf,
    /// Clones a run may use have to be under this folder.
    home: Option<PathBuf>,
    /// Where the CLIs of provider instances are looked for.
    places: CliPlaces,
    /// The databases, behind one lock so the app database is never written from two handles at once.
    db: Mutex<Open>,
    jira_sync: Mutex<HashMap<String, JiraSync>>,
    probes: probes::Probes,
    provider_probes: provider_probes::ProviderProbes,
    /// The person's shell environment, which provider instances without a folder take their login from.
    shell: Arc<ShellCapture>,
    /// What `codex debug models` last said, per Codex instance.
    codex_models: models::Seen,
    schedules: Mutex<HashMap<String, Schedule>>,
    /// When each connection was last checked for work assigned outside what it watches.
    radar: Mutex<HashMap<String, chrono::DateTime<Utc>>>,
    /// The questions agents are waiting on, which the MCP server fills and the run service answers.
    asks: Asks,
    /// Ask for a sync now, whatever the schedule says.
    pub wake: Notify,
    /// Held across a whole connect or sign-out, so a slow connect can't land after a sign-out or beside another connect.
    sign_in: tokio::sync::Mutex<()>,
    /// Held while a draft is claimed for posting and while a connection is turned off, so a draft can't be claimed after the check that said its connection was on.
    draft_gate: tokio::sync::Mutex<()>,
    /// Held from the cap check to the end of a run's launch. Removing a provider instance takes it too, so a launch that
    /// has resolved its instance can't finish on one that was removed meanwhile. The run service shares this lock.
    pub(crate) launching: Arc<tokio::sync::Mutex<()>>,
    /// The waves whose workflow host this app runs now, and what stops each: a wave on the host whose host isn't here
    /// was cut.
    pub(crate) hosting: Mutex<HashMap<String, Arc<Notify>>>,
    /// The window gained focus: sync if it has been a while and no failure is being waited out.
    pub focus: Notify,
    /// The harness's own copy of each open permission request, by run and request: what the page shows and an allow is
    /// judged on. `app.sqlite` keeps only the copy the app's redactor masked, so this one lives in memory, and a restart
    /// reads it again from the harness's events.
    shown: Mutex<HashMap<(String, String), crate::domain::PermissionRequest>>,
    /// The queued runs whose start waits for the launch lock, with how many starts of each wait. In memory, since
    /// nothing may write a run's row without that lock.
    held_back: Mutex<HashMap<String, usize>>,
    /// Set while a run's start holds the launch lock, so a run held back by it can say so; anything else that holds
    /// the lock (an answer, a message, a stop) leaves it unset.
    start_holds: AtomicBool,
}

/// A queued run's mark that its start waits for the launch lock, dropped once it has it.
pub struct HeldBack {
    core: Arc<Core>,
    run_id: String,
}

impl Drop for HeldBack {
    fn drop(&mut self) {
        let mut held = self.core.held_back.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = held.get_mut(&self.run_id) {
            *n -= 1;
            if *n == 0 {
                held.remove(&self.run_id);
            }
        }
    }
}

/// The launch lock as a start holds it: the lock's holder reads as a start until it is dropped.
pub struct StartTurn<'a> {
    _turn: tokio::sync::MutexGuard<'a, ()>,
    core: &'a Core,
}

impl Drop for StartTurn<'_> {
    fn drop(&mut self) {
        self.core.start_holds.store(false, Ordering::SeqCst);
    }
}

/// What a sync left behind.
pub struct Synced {
    pub connection_id: String,
    /// Whether any cached item was added or changed.
    pub changed: bool,
    /// Whether reconciling the drafts against the fresh cache revised or retired any.
    pub proposals_changed: bool,
    /// Whether the watch settings changed, as when a small catalog was watched whole.
    pub watch_changed: bool,
    /// Something the person must fix that didn't stop the sync, shown as the connection's error.
    pub notice: Option<String>,
}

impl Core {
    /// Keeps the harness's own copy of an open request of `run_id`, to show and to judge an allow on.
    pub fn keep_shown(&self, run_id: &str, copy: crate::domain::PermissionRequest) {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).insert((run_id.to_owned(), copy.id.clone()), copy);
    }

    /// Whether the harness's own copy of a request is held.
    pub fn holds_shown(&self, run_id: &str, request: &str) -> bool {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(run_id.to_owned(), request.to_owned()))
    }

    /// Forgets the copies of `run`'s requests that are no longer open.
    pub fn prune_shown(&self, run: &Run) {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).retain(|(of, id), _| of != &run.id || run.permissions.iter().any(|open| open.id == *id));
    }

    /// `run` as the page sees it: each open request the harness's own copy where one is held. Without one it is the copy
    /// `app.sqlite` keeps, which is masked, so deny-only, wherever the app's redactor masked anything. Never saved.
    pub fn shown(&self, mut run: Run) -> Run {
        let held = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        for open in &mut run.permissions {
            if let Some(copy) = held.get(&(run.id.clone(), open.id.clone())) {
                *open = copy.clone();
            }
        }
        if run.state == RunState::Queued && self.held_back.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&run.id) {
            run.queue_reason = Some(self.lock_holder_words().into());
        }
        run
    }

    /// Why a run whose start waits for the launch lock waits: another run's start, or another action on an agent.
    pub fn lock_holder_words(&self) -> &'static str {
        match self.start_holds.load(Ordering::SeqCst) {
            true => crate::runs::service::BEHIND_A_START,
            false => crate::runs::service::BEHIND_AN_ACTION,
        }
    }

    /// Marks `run_id` as waiting for the launch lock, until the mark is dropped.
    pub fn hold_back(self: &Arc<Self>, run_id: &str) -> HeldBack {
        *self.held_back.lock().unwrap_or_else(|e| e.into_inner()).entry(run_id.to_owned()).or_default() += 1;
        HeldBack { core: self.clone(), run_id: run_id.to_owned() }
    }

    /// Marks the launch lock, which `turn` holds, as held by a start until the result is dropped.
    pub fn as_start<'a>(&'a self, turn: tokio::sync::MutexGuard<'a, ()>) -> StartTurn<'a> {
        self.start_holds.store(true, Ordering::SeqCst);
        StartTurn { _turn: turn, core: self }
    }

    /// The runs as the page sees them (`shown`).
    pub async fn runs_shown(&self, query: &RunQuery) -> Result<Vec<Run>> {
        Ok(self.runs_list(query).await?.into_iter().map(|run| self.shown(run)).collect())
    }

    /// Forgets every copy, as a restart of the app does.
    #[cfg(test)]
    pub fn forget_shown(&self) {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl Core {
    pub fn new(auth: Arc<Auth>, registry: Registry, data_dir: PathBuf) -> Self {
        Self {
            auth,
            registry,
            code: CodeService::new(crate::net::client()),
            data_dir,
            home: dirs::home_dir().and_then(|h| h.canonicalize().ok()),
            places: crate::runs::toolchain::cli_places(dirs::home_dir().and_then(|h| h.canonicalize().ok())),
            db: Mutex::new(Open::default()),
            jira_sync: Mutex::new(HashMap::new()),
            probes: probes::Probes::default(),
            provider_probes: Default::default(),
            shell: Arc::new(shell_for_this_build()),
            codex_models: Default::default(),
            schedules: Mutex::new(HashMap::new()),
            radar: Mutex::new(HashMap::new()),
            shown: Mutex::new(HashMap::new()),
            held_back: Mutex::new(HashMap::new()),
            start_holds: AtomicBool::new(false),
            asks: Asks::default(),
            wake: Notify::new(),
            sign_in: tokio::sync::Mutex::new(()),
            draft_gate: tokio::sync::Mutex::new(()),
            launching: Arc::default(),
            hosting: Mutex::default(),
            focus: Notify::new(),
        }
    }

    /// The capture that probes and agents share, so the shell is read once. Pip keeps the app's own environment and takes
    /// only its login variables from a provider instance.
    pub fn shell(&self) -> Arc<ShellCapture> {
        self.shell.clone()
    }

    pub fn asks(&self) -> &Asks {
        &self.asks
    }

    /// A core whose home is `home`, which looks for CLIs only under it.
    #[cfg(test)]
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = home.canonicalize().ok();
        self.places = CliPlaces::only_under(self.home.as_deref().unwrap_or(&home));
        self
    }

    #[cfg(test)]
    pub fn with_shell(mut self, shell: ShellCapture) -> Self {
        self.shell = Arc::new(shell);
        self
    }

    /// Replaces the GitHub service, for an app that shares one HTTP client, or a test that scripts GitHub.
    pub fn with_code(mut self, code: CodeService) -> Self {
        self.code = code;
        self
    }

    /// The registered connection for `scope`. Callers still hold a `Scope`, so this is the adapter between the two;
    /// a scope that isn't registered is one the person has since signed out of or replaced.
    fn connection(&self, scope: &Scope) -> Result<Connection> {
        self.registry.connection(&scope.connection_id).ok_or(Error::SiteChanged)
    }

    fn tracker(&self, scope: &Scope) -> Result<Arc<dyn WorkTracker>> {
        if code::is_code_connection(&scope.connection_id) {
            return Err(Error::NoTracker);
        }
        Ok(self.registry.tracker(&self.connection(scope)?))
    }

    fn item(scope: &Scope, key: &str) -> ItemRef {
        ItemRef { connection_id: scope.connection_id.clone(), external_id: key.into(), key: key.into() }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.clone()
    }

    /// Signs in with an API token. Without `instance_id` the account is added beside the others, unless an instance
    /// is left with no sign-in for it (see `orphaned_instance`), which it takes back. With one it takes over that
    /// instance, and when it is another account than the instance had, the old one is disconnected completely.
    pub async fn connect_jira(&self, input: &TokenSignIn, instance_id: Option<&str>) -> Result<AuthStatus> {
        let name = input.name.as_deref().filter(|n| !n.trim().is_empty()).map(instances::clean_name).transpose()?;
        let _alone = self.sign_in.lock().await;
        let credentials = self.auth.verify(input).await?;
        let connection = credentials.connection();
        let orphan = match instance_id {
            None => self.orphaned_instance(&connection.id).await,
            Some(_) => None,
        };
        let instance_id = instance_id.or(orphan.as_deref());
        self.refuse_taken_account(&connection.id, instance_id)?;
        let mut binding = Binding::jira(&connection.id, &credentials.site.name, &credentials.site.url).with_email(input.email.trim());
        if let (Some(name), None) = (&name, instance_id) {
            binding = binding.named(name);
        }
        match instance_id {
            None => {
                self.auth.add(credentials).await?;
                if let Err(e) = self.try_bind_instance(binding) {
                    eprintln!("couldn't save the connections to config.json: {e}");
                }
                self.probes_rebound();
            }
            Some(id) => {
                let old = self.bound_account(id);
                let changing = old != connection.id;
                let _gate = if changing { Some(self.draft_gate.lock().await) } else { None };
                let name = self.instance_name(id);
                if changing {
                    self.refuse_while_posting(&old, &name).await?;
                    self.refuse_while_running(&old).await?;
                }
                self.auth.replace(&old, credentials).await?;
                if let Err(e) = self.rebind_instance(id, binding) {
                    eprintln!("couldn't save the connections to config.json: {e}");
                }
                if changing {
                    self.unregister_jira(&old).await;
                    self.close_cache(&old);
                    if let Err(e) = self.close_drafts(&old, &format!("{name} now uses another account.")).await {
                        eprintln!("couldn't close the drafts for {name}: {e}");
                    }
                }
            }
        }
        self.registry.register(connection.clone());
        self.auth.status(Some(&connection.id)).await
    }

    /// The site and account of the primary connection, so the page labels the session with the account it shows. A
    /// token no connection is registered for is not shown: every Jira call would refuse it. A GitHub Project is its
    /// project and login; with neither, the GitHub login, if any.
    pub async fn jira_status(&self) -> Result<AuthStatus> {
        match self.primary().await {
            Ok(primary) if primary.connection.kind == tracker::ConnectionKind::GithubProject => Ok(AuthStatus { site: Some(primary.site), me: Some(primary.me), ..AuthStatus::default() }),
            Ok(primary) => self.auth.status(Some(&primary.connection.id)).await,
            Err(_) => Ok(AuthStatus { github: self.usable_code_login().await, ..AuthStatus::default() }),
        }
    }

    /// Takes a connection out of the registry, which is the proof `with_app_db_for` relies on that its scope is still
    /// signed in. The Pip turns still open fail when it was the last registered account: they don't record their
    /// connection yet, so with another one registered they can't be told apart from its own, and a late write for this
    /// one is refused and would leave its turn open until the next launch.
    pub(super) async fn unregister_jira(&self, connection_id: &str) {
        self.registry.remove(connection_id);
        self.forget_sync(connection_id);
        if !self.accounts().await.iter().any(|s| self.registry.connection(&s.connection.id).is_some()) {
            self.settle_pip_turns(crate::db::DISCONNECTED).await;
        }
    }

    /// Registers the connections restored from the Keychain that an instance is bound to. A token no instance is bound
    /// to stays in the vault; it is registered only when that would leave the person signed out of every account.
    /// Before the first adoption the first session is registered.
    pub async fn restore(&self) {
        let signed_in = self.auth.accounts().await;
        let config = AppConfig::load(&self.data_dir);
        let registered: Vec<SignedIn> = if connections::is_live(&config) {
            let bound: Vec<SignedIn> = signed_in.iter().filter(|s| config.connections.iter().any(|i| i.bound_to.as_deref() == Some(s.connection.id.as_str()))).cloned().collect();
            if bound.is_empty() { signed_in.into_iter().take(1).collect() } else { bound }
        } else {
            signed_in.into_iter().take(1).collect()
        };
        for session in registered {
            self.registry.register(session.connection);
        }
        self.restore_projects();
        self.restore_code().await;
    }

    /// Late writes for a connection that has left the registry are refused, so the turns it was running would stay
    /// open until the next launch.
    /// Bookkeeping only: a failure is logged and never blocks removing a connection.
    async fn settle_pip_turns(&self, reason: &str) {
        if let Err(e) = self.with_app_db(|db| db.fail_open_pip_turns(reason).map(drop)).await {
            eprintln!("couldn't fail the Pip turns that were still open: {e}");
        }
    }

    /// The primary connection: the first signed-in account that is on, or the first one when all are off. Work that
    /// isn't about a particular connection starts here.
    pub async fn primary(&self) -> Result<SignedIn> {
        let registered: Vec<SignedIn> = self.accounts().await.into_iter().filter(|s| self.registry.connection(&s.connection.id).is_some()).collect();
        if registered.len() > 1 {
            let off = self.off_names();
            if let Some(on) = registered.iter().find(|s| off.name(&s.connection.id).is_none()) {
                return Ok(on.clone());
            }
        }
        registered.into_iter().next().ok_or(Error::NotSignedIn)
    }

    async fn identity(&self) -> Result<(Scope, Site, Account)> {
        Ok(self.primary().await?.identity())
    }

    /// The registered connection of `scope` and the site and account it is signed in as. A scope that is no longer
    /// registered, or whose account has changed, is refused: work started for it must not run as another account.
    async fn identity_for(&self, scope: &Scope) -> Result<(Connection, Site, Account)> {
        if let Some(found) = self.code_identity(scope) {
            return Ok(found);
        }
        let Some(connection) = self.registry.connection(&scope.connection_id) else {
            let signed_out = self.accounts().await.is_empty() && self.code_login().is_none();
            return Err(if signed_out { Error::NotSignedIn } else { Error::SiteChanged });
        };
        let signed_in = self.accounts().await.into_iter().find(|s| s.connection.id == connection.id && &s.scope == scope);
        signed_in.map(|s| (connection, s.site, s.me)).ok_or(Error::SiteChanged)
    }

    /// The tracker accounts whose items are shown: registered and on, in the order they were added. Signed out of
    /// everything is an error; every account off, or GitHub with no tracker yet, is none.
    async fn on_accounts(&self) -> Result<Vec<SignedIn>> {
        let registered: Vec<SignedIn> = self.accounts().await.into_iter().filter(|s| self.registry.connection(&s.connection.id).is_some()).collect();
        if registered.is_empty() {
            return if self.code_login().is_some() { Ok(Vec::new()) } else { Err(Error::NotSignedIn) };
        }
        let off = self.off_names();
        Ok(registered.into_iter().filter(|s| off.name(&s.connection.id).is_none()).collect())
    }

    /// The scope of the registered connection `connection_id`, on or off: what a read that names its connection runs as.
    pub(super) async fn scope_of(&self, connection_id: &str) -> Result<Scope> {
        if let Some(scope) = self.code_scope_of(connection_id) {
            return Ok(scope);
        }
        let accounts = self.accounts().await;
        if accounts.is_empty() && self.code_login().is_none() {
            return Err(Error::NotSignedIn);
        }
        let found = accounts.into_iter().find(|s| s.connection.id == connection_id);
        found.filter(|_| self.registry.connection(connection_id).is_some()).map(|s| s.scope).ok_or(Error::SiteChanged)
    }

    #[cfg(test)]
    async fn with_db<T>(&self, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        let (scope, _, _) = self.identity().await?;
        self.with_db_for(&scope, f).await
    }

    /// Runs `f` against `scope`'s database, but only if that connection is still registered and signed in as that
    /// account. Work that fetched data before the connection was removed or replaced must not land in a reopened file.
    async fn with_db_for<T>(&self, scope: &Scope, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        if self.code_scope_of(&scope.connection_id).as_ref() == Some(scope) {
            // GitHub has no tracker cache: the work of a person with no tracker lives in the app tables alone.
            return self.with_app_db_for(scope, f).await;
        }
        let (connection, _, _) = self.identity_for(scope).await?;
        let mut open = self.db.lock().expect("db lock poisoned");
        // Removal unregisters before `delete_cache` takes this lock, so a caller that waited on it must look again.
        if self.registry.connection(&connection.id).is_none() {
            return Err(Error::SiteChanged);
        }
        self.open_app(&mut open)?;
        if !open.cache.contains_key(&connection.id) {
            let db = Db::open_with_app(&self.data_dir.join(db_file(&connection)), &self.data_dir.join(APP_DB))?.for_connection(&connection.id);
            backfill_cache(&db, &connection)?;
            open.cache.insert(connection.id.clone(), db);
        }
        f(&open.cache[&connection.id])
    }

    /// The app database, opened on first use, which is also when what a closed app left half done is settled. That must
    /// stay once per launch: a draft this launch is posting would otherwise be reset to pending.
    fn open_app<'a>(&self, open: &'a mut Open) -> Result<&'a mut Db> {
        if open.app.is_none() {
            let db = Db::open_app(&self.data_dir.join(APP_DB))?;
            db.release_interrupted(Utc::now())?;
            db.fail_interrupted_pip_turns()?;
            open.app = Some(db);
        }
        Ok(open.app.as_mut().expect("opened above"))
    }

    /// Runs `f` against the app database, for work that touches only app tables and needs no one signed in. Drafts and
    /// runs of every connection are visible; `with_app_db_for` limits them to one.
    pub(crate) async fn with_app_db<T>(&self, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        let mut open = self.db.lock().expect("db lock poisoned");
        f(self.open_app(&mut open)?)
    }

    /// `with_app_db` limited to `scope`'s drafts and runs, and only while its connection is still registered.
    async fn with_app_db_for<T>(&self, scope: &Scope, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        self.connection(scope)?;
        let mut open = self.db.lock().expect("db lock poisoned");
        self.open_app(&mut open)?.homed(&scope.connection_id, f)
    }

    async fn with_app_db_atomically_for<T>(&self, scope: &Scope, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        self.with_app_db_for(scope, |db| db.atomically(f)).await
    }

    /// `with_db_for` as one transaction: everything `f` writes (a change and its audit line) lands together, or nothing does.
    async fn with_db_atomically_for<T>(&self, scope: &Scope, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        self.with_db_for(scope, |db| db.atomically(f)).await
    }

    /// Lets go of `connection_id`'s open cache. The app database stays open: recovery runs once per launch.
    fn close_cache(&self, connection_id: &str) {
        self.db.lock().expect("db lock poisoned").cache.remove(connection_id);
    }

    /// Closes `connection`'s cache and deletes its files under one hold of the database lock, so nothing can reopen
    /// the file between the two.
    fn delete_cache(&self, connection: &Connection) {
        let mut open = self.db.lock().expect("db lock poisoned");
        open.cache.remove(&connection.id);
        instances::remove_db_files(&self.data_dir.join(db_file(connection)));
    }

    /// What quitting and opening the app does to the databases.
    #[cfg(test)]
    pub fn restart(&self) {
        *self.db.lock().expect("db lock poisoned") = Open::default();
    }

    fn sync_state(&self, connection_id: &str) -> JiraSync {
        self.jira_sync.lock().expect("sync lock poisoned").get(connection_id).cloned().unwrap_or_default()
    }

    /// Forgets how a removed connection's sync went, but keeps the claim of a sync still running, so the connection
    /// added again doesn't sync beside it on the same cache.
    fn forget_sync(&self, connection_id: &str) {
        let mut syncs = self.jira_sync.lock().expect("sync lock poisoned");
        match syncs.get(connection_id) {
            Some(state) if state.syncing => {
                let claim = state.claim;
                syncs.insert(connection_id.into(), JiraSync { syncing: true, claim, ..JiraSync::default() });
            }
            _ => {
                syncs.remove(connection_id);
            }
        }
    }

    fn update_sync(&self, connection_id: &str, f: impl FnOnce(&mut JiraSync)) {
        f(self.jira_sync.lock().expect("sync lock poisoned").entry(connection_id.into()).or_default());
    }

    pub fn set_error(&self, connection_id: &str, e: Option<String>) {
        self.update_sync(connection_id, |state| (state.error, state.reauth) = (e, false));
    }

    /// Records a failed sync, remembering whether only a new sign-in can fix it.
    pub fn set_sync_failure(&self, connection_id: &str, e: &Error) {
        self.update_sync(connection_id, |state| (state.error, state.reauth) = (Some(e.to_string()), e.needs_reauth()));
    }

    /// Syncs each Jira connection that is on and due. Each has its own schedule, so one that is rate limited waits alone.
    pub async fn sync_if_due(&self, trigger: Trigger) -> Vec<(String, Result<Synced>)> {
        let mut out = Vec::new();
        for session in self.accounts().await {
            if let Some(synced) = self.sync_one_if_due(&session, trigger).await {
                out.push(synced);
            }
        }
        out
    }

    /// Syncs `connection_id` straight away, on the caller's task, so a new connection doesn't wait for the sync
    /// loop to finish what it is doing (a first code sync can take minutes). `None` when it isn't a registered tracker
    /// connection that is on, or it is syncing already.
    pub async fn sync_connection_now(&self, connection_id: &str) -> Option<(String, Result<Synced>)> {
        let session = self.accounts().await.into_iter().find(|s| s.connection.id == connection_id)?;
        self.sync_one_if_due(&session, Trigger::Now).await
    }

    async fn sync_one_if_due(&self, session: &SignedIn, trigger: Trigger) -> Option<(String, Result<Synced>)> {
        let id = session.connection.id.clone();
        if self.registry.connection(&id).is_none() || self.off_name(&id).is_some() {
            return None;
        }
        let due = self.schedules.lock().expect("schedule lock poisoned").entry(id.clone()).or_default().due(Utc::now(), trigger);
        if !due {
            return None;
        }
        let claim = SyncClaim::take(self, &id)?;
        let result = self.sync(&session.scope).await;
        {
            let mut schedules = self.schedules.lock().expect("schedule lock poisoned");
            let schedule = schedules.entry(id.clone()).or_default();
            schedule.finished(Utc::now(), result.is_ok());
            if let Some(until) = self.sync_state(&id).slow_until {
                schedule.defer(until);
            }
            if let Err(Error::RateLimited { retry_after_secs, .. }) = &result {
                schedule.defer(Utc::now() + Duration::seconds(i64::try_from(*retry_after_secs).unwrap_or(i64::MAX / 1000)));
            }
        }
        // Let go only once the schedule says it ran, or another sync could start in between as if it were still due.
        drop(claim);
        Some((id, result))
    }

    /// Fetches what changed since the last sync (or everything, when due) and stores it in the cache.
    pub async fn sync(&self, scope: &Scope) -> Result<Synced> {
        let (_, _, me) = self.identity_for(scope).await?;
        let connection_id = scope.connection_id.clone();
        let started = Utc::now();
        let (previous, state, known_epics, watch) = self
            .with_db_for(scope, |db| {
                let last = db.meta(LAST_SYNC)?;
                let epics = db.epic_ids_synced_since(&connection_id, &stamp(started - Duration::days(1)))?;
                Ok((last, db.sync_state(&connection_id)?, epics, db.watch_set(&connection_id)?))
            })
            .await?;
        let unread_after = unread_cutoff(previous.as_deref());
        let tracker = self.tracker(scope)?;
        let (watch, watch_changed) = self.settle_watch_mode(scope, tracker.as_ref(), watch).await?;
        let plan = sync::plan(&state, started);
        let pulled = sync::pull(tracker.as_ref(), &connection_id, plan, &state, &known_epics, &unread_after, started, &watch).await?;
        self.update_sync(&connection_id, |state| (state.held, state.slow_until) = (pulled.held.clone(), pulled.slow_until));

        self.with_db_for(scope, |db| {
            let stored = sync::store(db, &connection_id, &me.account_id, &pulled, &tracker.settling(), plan, started, &unread_after)?;
            db.set_meta(LAST_SYNC, &stamp(started))?;
            let containers_changed = pulled.containers.is_some();
            // A draft that can't be re-judged must not stop the items from syncing, but it keeps the connection's drafts held.
            let revised = match proposals::reconcile_pending(db, &identity_of(&connection_id, &me), Utc::now()) {
                Ok(revised) => {
                    self.finish_recheck(&connection_id, started);
                    revised
                }
                Err(e) => {
                    eprintln!("couldn't re-judge the waiting drafts of {connection_id}: {e}");
                    0
                }
            };
            Ok(Synced {
                connection_id: connection_id.clone(),
                changed: stored.upserted.any() || containers_changed,
                proposals_changed: revised > 0,
                watch_changed,
                notice: pulled.notice.clone(),
            })
        })
        .await
    }

    /// Re-reads one issue after a write so the UI shows the result without waiting for the next sync.
    async fn refresh(&self, scope: &Scope, key: &str) -> Result<()> {
        let last_sync = self.with_db_for(scope, |db| db.meta(LAST_SYNC)).await?;
        let since = unread_cutoff(last_sync.as_deref());
        let target = Self::item(scope, key);
        let item = match self.tracker(scope)?.item(&target, &since).await {
            Err(e @ Error::Api { status: 404, .. }) => {
                self.with_db_for(scope, |db| db.forget_item(&target)).await?;
                return Err(e);
            }
            other => other?,
        };
        let t = ticket_of(&item)?;
        let connection_id = scope.connection_id.clone();
        self.with_db_for(scope, |db| {
            // An item the person was handed in a container they don't watch isn't kept.
            if !db.watch_set(&item.item.connection_id)?.is_watched(&item.container.external_id) {
                return Ok(());
            }
            db.upsert_items(&[item], &now_iso())?;
            let events = derive(&t, &scope.account_id);
            db.insert_events(&events, &since)?;
            db.insert_cache_events(&events.iter().filter_map(|e| sync::domain_event(&connection_id, e)).collect::<Vec<_>>())?;
            db.insert_activity(&my_actions(&t, &scope.account_id))?;
            Ok(())
        })
        .await
    }

    /// Marks an event of `connection_id` read or unread. Event ids are per site, so the connection is needed.
    pub async fn set_unread(&self, connection_id: &str, id: &str, unread: bool) -> Result<()> {
        let scope = self.scope_of(connection_id).await?;
        self.with_db_for(&scope, |db| db.set_unread(id, unread)).await
    }

    /// Like `scope_of`, and refused while the connection is off: for what an agent reads.
    pub(crate) async fn visible_scope_of(&self, connection_id: &str) -> Result<Scope> {
        self.refuse_hidden(connection_id)?;
        self.scope_of(connection_id).await
    }

    /// The scope of every registered, signed-in connection, in the order they were added. Off ones are included: their
    /// runs and workstreams stay reachable. Each GitHub account's comes after them: it holds the workstreams opened while
    /// there was no tracker. Every caller reads a scope's workstreams and runs by its exact connection, so none is read
    /// twice.
    pub async fn scopes(&self) -> Vec<Scope> {
        let mut scopes: Vec<Scope> = self.accounts().await.into_iter().filter(|s| self.registry.connection(&s.connection.id).is_some()).map(|s| s.scope).collect();
        scopes.extend(self.code.connection_ids().iter().filter_map(|id| self.code_scope_of(id)));
        scopes
    }

    /// The signed-in scope, for work that starts now.
    pub async fn scope(&self) -> Result<Scope> {
        match self.identity().await {
            Ok((scope, _, _)) => Ok(scope),
            Err(Error::NotSignedIn) => self.code_scope().ok_or(Error::NotSignedIn),
            Err(e) => Err(e),
        }
    }

    /// The moves open to a ticket. A move's id is its target status.
    pub async fn transitions(&self, scope: &Scope, key: &str) -> Result<Vec<Transition>> {
        self.refuse_hidden(&scope.connection_id)?;
        let moves = self.tracker(scope)?.transitions(&Self::item(scope, key)).await?;
        Ok(moves.into_iter().map(|m| Transition { id: m.to.id.clone(), name: m.name, to: Status::from(&m.to) }).collect())
    }

    pub async fn mentionable(&self, item: &ItemRef, query: &str) -> Result<Vec<Person>> {
        let scope = self.scope_of(&item.connection_id).await?;
        let people = self.tracker(&scope)?.people(item, query).await?;
        Ok(people
            .into_iter()
            .map(|p| Person { account_id: p.person_ref.account_id, name: p.display_name, avatar_url: p.avatar_url })
            .collect())
    }

    /// Re-reads a ticket after a successful write. A failure here must not be reported as a failed write, or a retry
    /// would post the comment twice; the next sync picks the change up instead.
    async fn after_write(&self, scope: &Scope, key: &str) {
        if let Err(e) = self.refresh(scope, key).await {
            self.set_error(&scope.connection_id, Some(format!("Saved, but couldn't refresh {key}: {e}")));
            self.wake.notify_one();
        }
    }

    /// The cached item, or a fresh read from Jira when it isn't cached.
    pub async fn work_item(&self, scope: &Scope, key: &str) -> Result<WorkItem> {
        self.refuse_hidden(&scope.connection_id)?;
        let item = Self::item(scope, key);
        let (cached, last_sync) = self.with_db_for(scope, |db| Ok((db.item(&item)?, db.meta(LAST_SYNC)?))).await?;
        match cached {
            Some(item) => Ok(item),
            None => self.tracker(scope)?.item(&item, &unread_cutoff(last_sync.as_deref())).await,
        }
    }

    /// The cached items of every connection that is on that match `filter`, newest first. The raw tracker payload is left
    /// out; it is for Core, not for the page.
    pub async fn cache_search(&self, filter: &Filter, include_unwatched: bool) -> Result<Vec<WorkItem>> {
        let mut found = Vec::new();
        for account in self.on_accounts().await? {
            found.extend(self.search_cached_with(&account.scope, filter, include_unwatched).await?);
        }
        found.sort_by_key(|i| std::cmp::Reverse(i.updated));
        Ok(found.into_iter().map(without_extra).collect())
    }

    /// Like `cache_search`, for `scope` only, and with each item's tracker payload kept. Only watched containers. A
    /// GitHub account's scope has no tracker cache, so it finds nothing.
    pub async fn search_cached(&self, scope: &Scope, filter: &Filter) -> Result<Vec<WorkItem>> {
        if code::is_code_connection(&scope.connection_id) {
            return Ok(Vec::new());
        }
        self.search_cached_with(scope, filter, false).await
    }

    async fn search_cached_with(&self, scope: &Scope, filter: &Filter, include_unwatched: bool) -> Result<Vec<WorkItem>> {
        let (_, _, me) = self.identity_for(scope).await?;
        let connection_id = scope.connection_id.clone();
        if self.off_name(&connection_id).is_some() {
            return Ok(Vec::new());
        }
        let now = Utc::now();
        self.with_db_for(scope, |db| {
            let visible = if include_unwatched { Visible::All } else { db.watch_set(&connection_id)?.visible() };
            let needs_me = db
                .needs_me_keys(&connection_id, &me.account_id, &stamp(now), &visible)?
                .into_iter()
                .map(|key| ItemRef { connection_id: connection_id.clone(), external_id: key.clone(), key })
                .collect();
            let me = identity_of(&connection_id, &me);
            db.search(&connection_id, filter, &FilterContext { me, now, needs_me }, &visible)
        })
        .await
    }

    pub async fn cache_containers(&self, include_unwatched: bool) -> Result<Vec<Container>> {
        let mut found = Vec::new();
        for account in self.on_accounts().await? {
            found.extend(self.containers_with(&account.scope, include_unwatched).await?);
        }
        Ok(found)
    }

    /// The watched containers of `scope`'s connection.
    pub async fn containers_in(&self, scope: &Scope) -> Result<Vec<Container>> {
        self.containers_with(scope, false).await
    }

    async fn containers_with(&self, scope: &Scope, include_unwatched: bool) -> Result<Vec<Container>> {
        let id = scope.connection_id.clone();
        if self.off_name(&id).is_some() {
            return Ok(Vec::new());
        }
        self.with_db_for(scope, |db| {
            let visible = if include_unwatched { Visible::All } else { db.watch_set(&id)?.visible() };
            Ok(db.containers(&id)?.into_iter().filter(|c| visible.allows(&c.container_ref.external_id)).collect())
        })
        .await
    }

    pub async fn workflow_in(&self, scope: &Scope, container: &ContainerRef) -> Result<Option<Workflow>> {
        self.with_db_for(scope, |db| db.workflow(container)).await
    }

    /// The signed-in person, across the connections that are on. The name is the first one's; with every connection
    /// off it is the primary's.
    pub async fn cache_me(&self) -> Result<Identity> {
        let on = self.on_accounts().await?;
        let Some(first) = on.first() else {
            if let Ok((scope, _, me)) = self.identity().await {
                return Ok(identity_of(&scope.connection_id, &me));
            }
            // GitHub alone: no tracker account owns an item yet.
            let login = self.code_login().ok_or(Error::NotSignedIn)?;
            return Ok(Identity { display_name: login, accounts: Vec::new() });
        };
        let mut identity = identity_of(&first.scope.connection_id, &first.me);
        identity.accounts = on.iter().flat_map(|s| identity_of(&s.scope.connection_id, &s.me).accounts).collect();
        Ok(identity)
    }

    /// People named on the cached tickets of every connection that is on, so views can show a name for an account id.
    pub async fn cache_people(&self) -> Result<Vec<Person>> {
        let mut seen: HashMap<String, Person> = HashMap::new();
        for account in self.on_accounts().await? {
            for item in self.search_cached(&account.scope, &Filter::And { filters: vec![] }).await? {
                let t = ticket_of(&item)?;
                for p in people_on(&t) {
                    seen.entry(p.account_id.clone()).or_insert_with(|| p.clone());
                }
            }
        }
        Ok(seen.into_values().collect())
    }

    /// An item's comments, oldest first. From the cache unless `refresh`, which reads them from the tracker and
    /// falls back to the cached ones when it can't be reached.
    pub async fn cache_comments(&self, item: &ItemRef, refresh: bool) -> Result<Vec<Comment>> {
        let scope = self.scope_of(&item.connection_id).await?;
        let connection = self.connection(&scope)?;
        if self.off_name(&connection.id).is_some() {
            return Ok(Vec::new());
        }
        if refresh {
            if let Ok(live) = self.tracker(&scope)?.comments(item).await {
                return Ok(live);
            }
        }
        match self.with_db_for(&scope, |db| db.item(item)).await? {
            Some(cached) => Ok(tracker::comments_from_ticket(&connection, &ticket_of(&cached)?)),
            None => Ok(Vec::new()),
        }
    }

    /// The moves open to an item right now; Jira reveals them per item.
    pub async fn cache_transitions(&self, item: &ItemRef) -> Result<Vec<Move>> {
        let scope = self.scope_of(&item.connection_id).await?;
        if self.off_name(&scope.connection_id).is_some() {
            return Ok(Vec::new());
        }
        self.tracker(&scope)?.transitions(item).await
    }

    /// Each signed-in Jira connection with how its sync is going, then the GitHub ones.
    pub async fn connections(&self) -> Result<Vec<ConnectionInfo>> {
        let mut out = Vec::new();
        let config = AppConfig::load(&self.data_dir);
        for SignedIn { scope, site, me, .. } in self.accounts().await {
            let Ok(connection) = self.connection(&scope) else { continue };
            let last_sync_at = self.with_db_for(&scope, |db| db.meta(LAST_SYNC)).await?;
            let sync = self.sync_state(&connection.id);
            let field = connections::project_field(&config, &connection.id);
            let repos = self.project_repos(&connection);
            out.push(ConnectionInfo {
                instance_id: connection.id.clone(),
                display_name: site.name.clone(),
                enabled: true,
                id: connection.id,
                kind: connection.kind.into(),
                driver: None,
                config_dir: None,
                workspace: site.name,
                url: site.url,
                account: me.name,
                last_sync_at,
                syncing: sync.syncing,
                error: sync.error,
                transient: false,
                reauth: sync.reauth,
                status: None,
                rechecking: false,
                held: sync.held,
                field,
                repos,
            });
        }
        out.extend(self.code_connections());
        self.name_instances(&mut out);
        Ok(out)
    }

    /// Every row Settings lists: the connections, then the providers.
    pub async fn settings_rows(&self) -> Result<Vec<ConnectionInfo>> {
        let mut rows = self.connections().await?;
        rows.extend(self.provider_rows());
        Ok(rows)
    }

    pub async fn cache_events(&self, item: &ItemRef, limit: usize) -> Result<Vec<Event>> {
        let scope = self.scope_of(&item.connection_id).await?;
        if self.off_name(&scope.connection_id).is_some() {
            return Ok(Vec::new());
        }
        self.with_db_for(&scope, |db| db.events_for_item(item, limit)).await
    }

    /// The feed of every connection that is on, merged by `(at, id, connection)`, which is also the cursor. A feed of one
    /// container reads only that container's connection.
    pub async fn cache_feed(&self, query: &FeedQuery) -> Result<FeedPage> {
        let mut pages = Vec::new();
        for account in self.on_accounts().await? {
            let id = account.connection.id;
            if query.container.as_ref().is_some_and(|c| c.connection_id != id) {
                continue;
            }
            pages.push(
                self.with_db_for(&account.scope, |db| {
                    let visible = if query.include_unwatched { Visible::All } else { db.watch_set(&id)?.visible() };
                    db.feed(&id, query, &visible)
                })
                .await?,
            );
        }
        Ok(FeedPage::merge(pages, Db::feed_limit(query)))
    }

    /// How many feed entries of the connections that are on are unread, of `kinds` (every kind when empty).
    pub async fn cache_feed_unread(&self, kinds: &[crate::domain::EventKind]) -> Result<usize> {
        let mut unread = 0;
        for account in self.on_accounts().await? {
            let id = account.connection.id;
            unread += self.with_db_for(&account.scope, |db| db.feed_unread(&id, kinds, &db.watch_set(&id)?.visible())).await?;
        }
        Ok(unread)
    }

    /// The Needs you items already announced by a system notice, kept between launches; `None` before any were recorded.
    pub async fn announced_needs(&self, scope: &Scope) -> Result<Option<std::collections::BTreeSet<String>>> {
        if let Some(key) = self.code_announced_key(scope) {
            return self.with_app_db_for(scope, |db| Ok(db.app_meta(&key)?.and_then(|s| serde_json::from_str(&s).ok()))).await;
        }
        self.with_db_for(scope, |db| Ok(db.meta(ANNOUNCED_NEEDS)?.and_then(|s| serde_json::from_str(&s).ok()))).await
    }

    pub async fn remember_announced_needs(&self, scope: &Scope, keys: &std::collections::BTreeSet<String>) -> Result<()> {
        if let Some(key) = self.code_announced_key(scope) {
            return self.with_app_db_for(scope, |db| db.set_app_meta(&key, &serde_json::to_string(keys)?)).await;
        }
        self.with_db_for(scope, |db| db.set_meta(ANNOUNCED_NEEDS, &serde_json::to_string(keys)?)).await
    }

    /// Where a GitHub account's scope keeps what was announced: it has no tracker cache to keep it in.
    fn code_announced_key(&self, scope: &Scope) -> Option<String> {
        (self.code_scope_of(&scope.connection_id).as_ref() == Some(scope)).then(|| format!("{ANNOUNCED_NEEDS}:{}", scope.connection_id))
    }

    /// Records a session started in Pip's sandbox folder on `instance_id`, and as the one to continue for `key` when there
    /// is one. Sessions recorded by earlier versions, which ran in a user-chosen folder, never enter this list.
    pub async fn remember_claude_session(&self, scope: &Scope, key: Option<&str>, session_id: &str, instance_id: &str) -> Result<()> {
        self.with_app_db_for(scope, |db| {
            if let Some(key) = key {
                db.set_app_meta(&format!("claude:{}:{key}", scope.connection_id), &serde_json::json!({ "id": session_id, "instance": instance_id }).to_string())?;
            }
            let mut own = OwnSession::list(db.app_meta(PIP_SESSIONS)?);
            own.retain(|s| s.id() != session_id);
            own.insert(0, OwnSession::On { id: session_id.to_string(), instance: instance_id.to_string(), connection: Some(scope.connection_id.clone()) });
            own.truncate(OWN_SESSIONS_KEPT);
            db.set_app_meta(PIP_SESSIONS, &serde_json::to_string(&own)?)
        })
        .await
    }

    /// Forgets every session Pip started, once Pip runs on another machine: a Claude session is kept on the machine
    /// that ran it, so each conversation starts afresh there.
    pub async fn forget_pip_sessions(&self) -> Result<()> {
        self.with_app_db(|db| {
            db.set_app_meta(PIP_SESSIONS, "[]")?;
            db.forget_workstream_sessions()
        })
        .await
    }

    /// Whether Pip started `session_id` on `instance_id` in its sandbox folder, which is the only place it can be resumed
    /// from: one of the last sessions it started, or the session of an open workstream, which stays resumable however long
    /// it runs. A Claude session lives in the login folder that wrote it, so another instance never resumes it, and it
    /// remembers the tickets it read, so a turn on another Jira connection never resumes it either.
    pub async fn is_pip_session(&self, session_id: &str, instance_id: &str, connection_id: &str) -> Result<bool> {
        self.with_app_db(|db| {
            let own = OwnSession::list(db.app_meta(PIP_SESSIONS)?);
            let started_here = own.iter().any(|s| s.id() == session_id && s.instance() == Some(instance_id) && s.connection() == Some(connection_id));
            Ok(started_here || db.is_open_workstream_session(session_id, instance_id, connection_id)?)
        })
        .await
    }
}

/// A session Pip started. A list entry from before instances is a bare id and resumes on no instance: the default's login
/// folder may not be the one that wrote it. One from before Jira connections had a say has no connection and resumes on none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum OwnSession {
    Legacy(String),
    On {
        id: String,
        instance: String,
        #[serde(default)]
        connection: Option<String>,
    },
}

impl OwnSession {
    pub(crate) fn list(stored: Option<String>) -> Vec<Self> {
        stored.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub(crate) fn id(&self) -> &str {
        match self {
            Self::Legacy(id) | Self::On { id, .. } => id,
        }
    }

    fn instance(&self) -> Option<&str> {
        match self {
            Self::Legacy(_) => None,
            Self::On { instance, .. } => Some(instance),
        }
    }

    fn connection(&self) -> Option<&str> {
        match self {
            Self::Legacy(_) => None,
            Self::On { connection, .. } => connection.as_deref(),
        }
    }
}

/// Everyone a ticket names, including those who only appear in its history.
fn people_on(t: &crate::model::CachedTicket) -> impl Iterator<Item = &Person> {
    let comment_authors = t.comments.iter().map(|c| &c.author);
    let editors = t.history.iter().map(|h| &h.author);
    t.assignee.iter().chain(t.reporter.iter()).chain(t.creator.iter()).chain(comment_authors).chain(editors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Doc;

    #[test]
    fn people_include_those_who_only_appear_in_history() {
        let mut t = crate::tracker::testing::sample_ticket();
        t.comments.clear();
        t.history[0].author = Person { account_id: "557058:f58".into(), name: "Leigh".into(), avatar_url: None };
        assert!(people_on(&t).any(|p| p.account_id == "557058:f58" && p.name == "Leigh"));
    }

    #[tokio::test]
    async fn the_default_fixture_never_reaches_atlassian() {
        let fx = super::testing::fixture().await;
        let asked = fx.core.auth.whoami(&fx.scope.connection_id, std::time::Duration::from_secs(10)).await;
        let Some(Err(Error::Http(refused))) = asked else { panic!("the fixture's Jira login was not refused at a closed port") };
        let url = refused.url().expect("a refused request has its URL");
        assert_eq!((url.host_str(), url.port(), refused.is_connect()), (Some("127.0.0.1"), Some(1), true));
    }

    #[tokio::test]
    async fn only_sessions_started_in_the_sandbox_can_be_resumed() {
        let fx = super::testing::fixture().await;
        fx.core
            .with_db(|db| db.set_app_meta("claude:CA-1", r#"{"id":"old-1","cwd":"/Users/me/code/app"}"#))
            .await
            .unwrap();
        assert!(!fx.core.is_pip_session("old-1", "claude", &fx.scope.connection_id).await.unwrap());

        fx.core.remember_claude_session(&fx.scope, Some("CA-1"), "new-1", "claude").await.unwrap();
        fx.core.remember_claude_session(&fx.scope, None, "ws-1", "claude").await.unwrap();
        assert!(fx.core.is_pip_session("new-1", "claude", &fx.scope.connection_id).await.unwrap() && fx.core.is_pip_session("ws-1", "claude", &fx.scope.connection_id).await.unwrap());
        assert!(!fx.core.is_pip_session("new-1", "claude", "jira:beta:bo").await.unwrap(), "a session read one site's tickets, so another site's turn doesn't resume it");
        assert!(!fx.core.is_pip_session("old-1", "claude", &fx.scope.connection_id).await.unwrap());
    }

    #[tokio::test]
    async fn a_session_resumes_only_on_the_instance_that_started_it_and_an_old_entry_resumes_on_none() {
        let fx = super::testing::fixture().await;
        fx.core.with_app_db(|db| db.set_app_meta(PIP_SESSIONS, r#"["legacy-1",{"id":"no-connection","instance":"claude_2"}]"#)).await.unwrap();
        fx.core.remember_claude_session(&fx.scope, Some("CA-1"), "work-1", "claude_2").await.unwrap();
        assert!(!fx.core.is_pip_session("legacy-1", "claude", &fx.scope.connection_id).await.unwrap());
        assert!(!fx.core.is_pip_session("legacy-1", "claude_2", &fx.scope.connection_id).await.unwrap());
        assert!(!fx.core.is_pip_session("no-connection", "claude_2", &fx.scope.connection_id).await.unwrap());
        assert!(fx.core.is_pip_session("work-1", "claude_2", &fx.scope.connection_id).await.unwrap());
        assert!(!fx.core.is_pip_session("work-1", "claude", &fx.scope.connection_id).await.unwrap());
        let kept = fx.core.with_app_db(|db| db.app_meta("claude:jira:site:me:CA-1")).await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&kept).unwrap(), serde_json::json!({ "id": "work-1", "instance": "claude_2" }));
    }

    #[tokio::test]
    async fn a_workstream_s_session_stays_resumable_however_many_others_are_remembered() {
        let fx = super::testing::fixture().await;
        let ws = fx.core.open_workstream(&fx.scope, Some(fx.item("CA-1")), None).await.unwrap();
        fx.core.remember_claude_session(&fx.scope, None, "ws-session", "claude").await.unwrap();
        fx.core.remember_claude_session(&fx.scope, None, "loose-session", "claude").await.unwrap();
        fx.core.set_workstream_session(&fx.scope, &ws.id, "ws-session", "claude").await.unwrap();
        for n in 0..60 {
            fx.core.remember_claude_session(&fx.scope, None, &format!("other-{n}"), "claude").await.unwrap();
        }
        assert!(fx.core.is_pip_session("ws-session", "claude", &fx.scope.connection_id).await.unwrap(), "pinned by its workstream");
        assert!(!fx.core.is_pip_session("loose-session", "claude", &fx.scope.connection_id).await.unwrap(), "the list itself still keeps only the last 50");
        assert!(fx.core.is_pip_session("other-59", "claude", &fx.scope.connection_id).await.unwrap() && !fx.core.is_pip_session("other-0", "claude", &fx.scope.connection_id).await.unwrap());

        fx.core.close_workstream(&fx.scope, &ws.id).await.unwrap();
        assert!(!fx.core.is_pip_session("ws-session", "claude", &fx.scope.connection_id).await.unwrap(), "closing the workstream lets it go");
    }

    #[tokio::test]
    async fn a_core_built_in_a_test_looks_in_no_folder_of_the_machine_and_reads_no_shell_of_its_own() {
        let dir = std::env::temp_dir().join(format!("gossamr-core-places-{}", std::process::id()));
        let core = Core::new(Arc::new(Auth::signed_out(reqwest::Client::new())), Registry::new(|_| unreachable!("no tracker is asked")), dir.clone());
        let shell = core.shell().get().await.unwrap();
        assert_eq!(shell.get("PATH"), Some(std::ffi::OsStr::new("/usr/bin:/bin")), "not the person's login shell");
        core.shell().forget().await;
        assert_eq!(core.shell().get().await.unwrap().get("PATH"), Some(std::ffi::OsStr::new("/usr/bin:/bin")), "a missing CLI forgets the capture, which keeps the test's");
        for driver in crate::connections::Driver::ALL {
            assert_eq!(core.places.find(driver, &shell), None, "{driver:?}");
        }
        assert!(core.code.auth.gh_dirs().is_empty(), "{:?}", core.code.auth.gh_dirs());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_app_database_opens_with_no_one_signed_in_and_touches_no_cache() {
        let dir = std::env::temp_dir().join(format!("gossamr-app-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let core = Core::new(Arc::new(Auth::signed_out(reqwest::Client::new())), Registry::new(|_| unreachable!("no tracker is asked")), dir.clone());

        core.with_app_db(|db| db.set_app_meta("claude:CA-1", r#"{"id":"s-1"}"#)).await.unwrap();
        core.with_app_db(|db| db.set_app_meta(PIP_SESSIONS, r#"[{"id":"s-1","instance":"claude","connection":"jira:site:me"}]"#)).await.unwrap();
        assert!(core.is_pip_session("s-1", "claude", "jira:site:me").await.unwrap());
        core.forget_pip_sessions().await.unwrap();
        assert!(!core.is_pip_session("s-1", "claude", "jira:site:me").await.unwrap(), "forgotten once Pip runs on another machine");
        assert!(core.pip_turns("general").await.unwrap().is_empty());
        assert!(core.with_db(|_| Ok(())).await.is_err(), "a cache still needs the sign-in");

        let files: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| !n.starts_with("app.sqlite")).collect();
        assert!(files.is_empty(), "{files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn changing_the_signed_in_connection_does_not_run_recovery_again() {
        let fx = super::testing::fixture().await;
        fx.core.pip_turn_begin(&fx.scope, "general", "q1", "Hi", &crate::agent::TurnMeta::default(), "running").await.unwrap();
        fx.core.close_cache(&fx.scope.connection_id);
        fx.core.with_db_for(&fx.scope, |_| Ok(())).await.unwrap();
        assert_eq!(fx.core.pip_turns("general").await.unwrap()[0].status, "running", "the app is still open, so nothing was cut off");

        fx.core.restart();
        assert_eq!(fx.core.pip_turns("general").await.unwrap()[0].status, "failed");
    }

    #[tokio::test]
    async fn replacing_the_account_refuses_the_old_accounts_writes_to_the_app_database_and_fails_its_open_turns() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.pip_turn_begin(&fx.scope, "general", "q1", "Hi", &crate::agent::TurnMeta::default(), "running").await.unwrap();

        fx.core.connect_jira(&token_for("else", "fast"), Some("jira")).await.unwrap();

        let finished = fx.core.pip_turn_finish(&fx.scope, "q1", "A's answer", true, None, None, None).await;
        assert!(matches!(finished, Err(Error::SiteChanged)), "{finished:?}");
        assert_eq!(fx.core.pip_turns("jira:site:me:general").await.unwrap()[0].status, "failed", "the turn the old account had open is settled");
        let other = Scope { connection_id: "jira:site:else".into(), account_id: "else".into() };
        let begun = fx.core.pip_turn_begin(&other, "general", "q2", "Hi", &crate::agent::TurnMeta::default(), "running").await;
        assert!(begun.is_ok(), "{begun:?}");
    }

    /// Connects as whoever `email` names; a connect with the token `slow` waits until `release` after saying it has begun.
    struct Gated {
        begun: Notify,
        release: Notify,
    }

    #[async_trait::async_trait]
    impl crate::auth::Authenticator for Gated {
        async fn find_cloud_id(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn connect(&self, input: &TokenSignIn) -> Result<crate::auth::Credentials> {
            if input.token == "slow" {
                self.begun.notify_one();
                self.release.notified().await;
            }
            let cloud_id = if input.site == "acme" { "site".to_string() } else { input.site.clone() };
            let site = Site { cloud_id, name: "Acme".into(), url: format!("https://{}.example", input.site) };
            let me = Account { account_id: input.email.clone(), name: input.email.clone(), avatar_url: None };
            Ok(crate::auth::Credentials { email: input.email.clone(), token: input.token.clone(), expires_on: "2999-01-01".into(), site, me })
        }
        async fn whoami(&self, _: &crate::auth::AccessToken) -> Result<Account> {
            unimplemented!()
        }
    }

    fn token_for(email: &str, token: &str) -> TokenSignIn {
        token_for_site("acme", email, token)
    }

    fn token_for_site(site: &str, email: &str, token: &str) -> TokenSignIn {
        TokenSignIn { site: site.into(), cloud_id: None, email: email.into(), token: token.into(), expires_on: "2999-01-01".into(), name: None }
    }

    #[tokio::test]
    async fn a_connect_still_waiting_on_jira_cannot_undo_a_removal_pressed_meanwhile() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated.clone())).await;

        let core = fx.core.clone();
        let connecting = tokio::spawn(async move { core.connect_jira(&token_for("b", "slow"), None).await });
        gated.begun.notified().await;
        let core = fx.core.clone();
        let removing = tokio::spawn(async move { core.remove_instance("jira:site:b").await });
        tokio::task::yield_now().await;
        gated.release.notify_one();
        connecting.await.unwrap().unwrap();
        removing.await.unwrap().unwrap();

        assert_eq!(fx.core.auth.connections().await.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["jira:site:me"]);
        assert!(fx.core.connection(&Scope { connection_id: "jira:site:b".into(), account_id: "b".into() }).is_err());
        assert!(crate::secrets::keys_with_prefix("jira-token:").unwrap().is_empty());
    }

    #[tokio::test]
    async fn connecting_without_an_instance_adds_the_account_beside_the_others_with_an_instance_of_its_own() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;

        fx.core.connect_jira(&token_for("a", "fast"), None).await.unwrap();
        fx.core.connect_jira(&token_for_site("beta", "b", "fast"), None).await.unwrap();

        assert_eq!(crate::secrets::keys_with_prefix("jira-token:").unwrap(), ["jira-token:jira:beta:b", "jira-token:jira:site:a"]);
        let signed_in: Vec<String> = fx.core.auth.connections().await.into_iter().map(|c| c.id).collect();
        assert_eq!(signed_in, ["jira:site:me", "jira:site:a", "jira:beta:b"]);
        assert!(signed_in.iter().all(|id| fx.core.registry.connection(id).is_some()));
        let config = AppConfig::load(&fx.core.data_dir());
        let bound: Vec<_> = config.connections.iter().map(|i| (i.id.as_str(), i.bound_to.as_deref().unwrap())).collect();
        assert_eq!(bound, [("jira", "jira:site:me"), ("jira_2", "jira:site:a"), ("jira_3", "jira:beta:b")]);
        let rows = fx.core.connections().await.unwrap();
        assert_eq!(rows.iter().filter(|r| r.kind == RowKind::Jira).count(), 3, "one row per Jira");
    }

    #[tokio::test]
    async fn a_second_jira_connect_with_another_account_and_a_name_keeps_the_first_and_stores_the_name() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.connect_jira(&token_for("a", "fast"), None).await.unwrap();

        let named = TokenSignIn { name: Some("  Client work ".into()), ..token_for_site("beta", "b", "fast") };
        fx.core.connect_jira(&named, None).await.unwrap();

        let signed_in: Vec<String> = fx.core.auth.connections().await.into_iter().map(|c| c.id).collect();
        assert_eq!(signed_in, ["jira:site:me", "jira:site:a", "jira:beta:b"], "the first accounts stay signed in");
        let config = AppConfig::load(&fx.core.data_dir());
        let names: Vec<_> = config.connections.iter().map(|i| i.display_name.as_str()).collect();
        assert_eq!(names[2], "Client work");
        assert_ne!(names[1], "Client work");
    }

    #[tokio::test]
    async fn a_jira_connect_with_a_name_that_cannot_be_kept_is_refused_before_the_token_is() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        let before = fx.core.auth.connections().await.len();

        let bad = TokenSignIn { name: Some("two\nlines".into()), ..token_for("a", "fast") };
        assert!(fx.core.connect_jira(&bad, None).await.is_err());

        assert_eq!(fx.core.auth.connections().await.len(), before);
        assert!(crate::secrets::keys_with_prefix("jira-token:").unwrap().is_empty());
    }

    #[tokio::test]
    async fn connecting_an_account_an_instance_already_has_is_refused_and_keeps_the_token_it_had() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.connect_jira(&token_for("a", "first"), None).await.unwrap();

        let again = fx.core.connect_jira(&token_for("a", "second"), None).await.err().unwrap();
        assert_eq!(again.to_string(), connections::ALREADY_HAVE_ACCOUNT);
        let other = fx.core.connect_jira(&token_for("a", "second"), Some("jira")).await.err().unwrap();
        assert_eq!(other.to_string(), connections::ALREADY_HAVE_ACCOUNT, "an instance can't take another's account either");

        let kept: crate::auth::Credentials = crate::secrets::load("jira-token:jira:site:a").unwrap().unwrap();
        assert_eq!(kept.token, "first");
        assert_eq!(AppConfig::load(&fx.core.data_dir()).connections.len(), 2);
        assert_eq!(fx.core.auth.connections().await.len(), 2);
    }

    #[tokio::test]
    async fn replacing_an_instances_account_with_itself_renews_the_token_and_changes_nothing_else() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.add_item(2).await;

        fx.core.connect_jira(&token_for("me", "renewed"), Some("jira")).await.unwrap();

        let kept: crate::auth::Credentials = crate::secrets::load("jira-token:jira:site:me").unwrap().unwrap();
        assert_eq!(kept.token, "renewed");
        assert_eq!(fx.core.auth.connections().await.len(), 1);
        assert!(fx.core.cache_item(&fx.item("CA-2")).await.unwrap().is_some(), "the cache is the same account's");
        assert_eq!(AppConfig::load(&fx.core.data_dir()).connections[0].bound_to.as_deref(), Some("jira:site:me"));
    }

    #[tokio::test]
    async fn changing_account_then_relaunching_restores_only_the_new_account_and_the_old_token_is_gone() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.connect_jira(&token_for("me", "first"), Some("jira")).await.unwrap();
        let old_cache = fx.core.connection(&fx.scope).unwrap();
        fx.core.with_db_for(&fx.scope, |_| Ok(())).await.unwrap();

        fx.core.connect_jira(&token_for("b", "second"), Some("jira")).await.unwrap();

        assert!(fx.core.connection(&fx.scope).is_err(), "unregistered");
        assert!(!fx.core.db.lock().unwrap().cache.contains_key(&old_cache.id), "its cache handle is closed");
        assert_eq!(crate::secrets::keys_with_prefix("jira-token:").unwrap(), ["jira-token:jira:site:b"]);
        let config = AppConfig::load(&fx.core.data_dir());
        let [jira] = config.connections.as_slice() else { panic!("{:?}", config.connections) };
        assert_eq!((jira.id.as_str(), jira.bound_to.as_deref()), ("jira", Some("jira:site:b")));

        let relaunched = Core::new(Arc::new(Auth::load(reqwest::Client::new())), Registry::new(|_| unreachable!("no tracker is asked")), fx.dir.clone());
        relaunched.restore().await;
        let restored: Vec<String> = relaunched.auth.connections().await.into_iter().map(|c| c.id).collect();
        assert_eq!(restored, ["jira:site:b"]);
        assert!(relaunched.registry.connection("jira:site:b").is_some() && relaunched.registry.connection("jira:site:me").is_none());
    }

    async fn transition_draft(fx: &super::testing::Fixture) -> crate::domain::Proposal {
        let intent = crate::domain::Intent::Transition { item: fx.item("CA-1"), to: "10001".into() };
        let draft = crate::proposals::Draft { origin: crate::domain::Origin::Board, created_by: crate::domain::CreatedBy::User, intent, label: None, basis: None };
        fx.core.with_app_db(|db| crate::proposals::create(db, draft, Utc::now())).await.unwrap()
    }

    async fn state_of(fx: &super::testing::Fixture, id: &str) -> crate::domain::ProposalState {
        fx.core.with_app_db(|db| Ok(db.proposal(id)?.unwrap().state)).await.unwrap()
    }

    #[tokio::test]
    async fn replacing_an_instances_account_with_another_closes_the_old_accounts_pending_drafts() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        let draft = transition_draft(&fx).await;

        fx.core.connect_jira(&token_for("b", "fast"), Some("jira")).await.unwrap();

        assert_eq!(state_of(&fx, &draft.id).await, crate::domain::ProposalState::Retired("Acme now uses another account.".into()));
    }

    #[tokio::test]
    async fn replacing_an_instances_account_with_itself_keeps_its_pending_drafts() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        let draft = transition_draft(&fx).await;

        fx.core.connect_jira(&token_for("me", "renewed"), Some("jira")).await.unwrap();

        assert_eq!(state_of(&fx, &draft.id).await, crate::domain::ProposalState::Pending);
    }

    #[tokio::test]
    async fn an_account_cannot_replace_the_one_whose_draft_is_being_posted() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        let posting = transition_draft(&fx).await;
        fx.core.with_app_db(|db| db.begin_applying(&posting.id, Utc::now())).await.unwrap();

        let refused = fx.core.connect_jira(&token_for("b", "fast"), Some("jira")).await.err().unwrap();

        assert!(matches!(&refused, Error::Input(m) if m.contains("posting a draft")), "{refused}");
        assert_eq!(state_of(&fx, &posting.id).await, crate::domain::ProposalState::Applying);
        assert_eq!(crate::secrets::keys_with_prefix("jira-token:").unwrap().len(), 0, "nothing was stored");
        assert!(fx.core.connection(&fx.scope).is_ok());
        assert_eq!(AppConfig::load(&fx.core.data_dir()).connections[0].bound_to.as_deref(), Some("jira:site:me"));
    }

    #[tokio::test]
    async fn a_new_token_for_an_account_whose_token_is_gone_renews_its_instance_instead_of_being_refused() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.auth.disconnect(&fx.scope.connection_id).await.unwrap();
        fx.core.registry.remove(&fx.scope.connection_id);

        fx.core.connect_jira(&token_for("me", "again"), None).await.unwrap();

        let config = AppConfig::load(&fx.core.data_dir());
        let [jira] = config.connections.as_slice() else { panic!("{:?}", config.connections) };
        assert_eq!((jira.id.as_str(), jira.bound_to.as_deref()), ("jira", Some("jira:site:me")));
        assert!(fx.core.registry.connection("jira:site:me").is_some());
    }

    #[tokio::test]
    async fn signing_in_as_another_account_takes_over_a_lone_instance_whose_account_has_no_sign_in_and_keeps_its_name() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.auth.disconnect(&fx.scope.connection_id).await.unwrap();
        fx.core.registry.remove(&fx.scope.connection_id);
        AppConfig::update_if(&fx.core.data_dir(), |config| {
            config.connections[0].display_name = "Work Jira".into();
            true
        })
        .unwrap();

        let named = TokenSignIn { name: Some("Typed name".into()), ..token_for("b", "fast") };
        fx.core.connect_jira(&named, None).await.unwrap();

        let config = AppConfig::load(&fx.core.data_dir());
        let [jira] = config.connections.as_slice() else { panic!("{:?}", config.connections) };
        assert_eq!((jira.id.as_str(), jira.display_name.as_str(), jira.bound_to.as_deref()), ("jira", "Work Jira", Some("jira:site:b")));
    }

    #[tokio::test]
    async fn replacing_an_instances_account_among_several_leaves_the_others_and_their_open_turns_alone() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        fx.core.connect_jira(&token_for("a", "fast"), None).await.unwrap();
        fx.core.pip_turn_begin(&fx.scope, "general", "q1", "Hi", &crate::agent::TurnMeta::default(), "running").await.unwrap();

        fx.core.connect_jira(&token_for("c", "fast"), Some("jira_2")).await.unwrap();

        let signed_in: Vec<String> = fx.core.auth.connections().await.into_iter().map(|c| c.id).collect();
        assert_eq!(signed_in, ["jira:site:me", "jira:site:c"], "the new account takes the old one's place");
        assert_eq!(fx.core.pip_turns("general").await.unwrap()[0].status, "running");
    }

    #[tokio::test]
    async fn pips_conversations_are_kept_after_removing_jira_and_each_site_has_its_own() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        let meta = crate::agent::TurnMeta::default();
        fx.core.pip_turn_begin(&fx.scope, "general", "q1", "In the first site", &meta, "done").await.unwrap();
        fx.core.pip_turn_begin(&fx.scope, "ws:w1", "q2", "In a workstream", &meta, "done").await.unwrap();

        fx.core.remove_instance(&fx.scope.connection_id).await.unwrap();
        assert_eq!(fx.core.pip_turns("general").await.unwrap().len(), 1, "readable while disconnected");

        fx.core.connect_jira(&token_for_site("beta", "b", "fast"), None).await.unwrap();
        let (scope, _, _) = fx.core.auth.identity().await.unwrap();
        assert_eq!(scope.connection_id, "jira:beta:b");
        assert_eq!(fx.core.pip_turns("general").await.unwrap().len(), 0, "the first site's talk is not the second's");
        assert_eq!(fx.core.pip_turns("jira:site:me:general").await.unwrap().len(), 1, "but it is kept");
        assert_eq!(fx.core.pip_turns("ws:w1").await.unwrap().len(), 1);
        fx.core.pip_turn_begin(&scope, "general", "q3", "In the second site", &meta, "done").await.unwrap();
        assert_eq!(fx.core.pip_turns("general").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn two_connects_at_once_both_land_in_the_order_they_began() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated.clone())).await;

        let core = fx.core.clone();
        let first = tokio::spawn(async move { core.connect_jira(&token_for("a", "slow"), None).await });
        gated.begun.notified().await;
        let core = fx.core.clone();
        let second = tokio::spawn(async move { core.connect_jira(&token_for("b", "fast"), None).await });
        tokio::task::yield_now().await;
        gated.release.notify_one();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();

        let signed_in: Vec<String> = fx.core.auth.connections().await.into_iter().map(|c| c.id).collect();
        assert_eq!(signed_in, ["jira:site:me", "jira:site:a", "jira:site:b"]);
        assert!(signed_in.iter().all(|id| fx.core.registry.connection(id).is_some()));
    }

    #[tokio::test]
    async fn the_app_database_shows_a_scope_only_its_own_drafts_and_resets_afterwards() {
        use crate::domain::{ItemRef, Intent, ProposalQuery};
        use crate::proposals::Draft;

        let fx = super::testing::fixture().await;
        let comment = |connection: &str| Draft::from_pip("q", None, Intent::Comment { item: ItemRef { connection_id: connection.into(), external_id: "1".into(), key: "CA-1".into() }, body: Doc::paragraph("hi") }, None);
        let mine = fx.core.propose(&fx.scope, comment(&fx.scope.connection_id)).await.unwrap();
        let theirs = fx.core.with_app_db(|db| proposals::create(db, comment("jira:site:other"), Utc::now())).await.unwrap();

        let seen_by = |ps: Vec<crate::domain::Proposal>| ps.into_iter().map(|p| p.id).collect::<Vec<_>>();
        let own = seen_by(fx.core.proposals_in(&fx.scope, &ProposalQuery::default()).await.unwrap());
        assert!(own.len() == 1 && own[0] == mine.id, "{own:?}");
        assert!(fx.core.proposal_in(&fx.scope, &theirs.id).await.unwrap().is_none());
        let all = seen_by(fx.core.with_app_db(|db| db.proposals(&ProposalQuery::default())).await.unwrap());
        assert!(all.contains(&mine.id) && all.contains(&theirs.id), "the filter is the call's, not the handle's");
    }

    #[tokio::test]
    async fn the_signed_in_person_is_known_without_the_legacy_snapshot() {
        let fx = super::testing::fixture().await;
        let me = fx.core.cache_me().await.unwrap();
        assert_eq!(me.display_name, "Me");
        assert_eq!(me.accounts, vec![PersonRef { connection_id: "jira:site:me".into(), account_id: "me".into() }]);
    }

    #[tokio::test]
    async fn people_come_from_the_cached_tickets() {
        let fx = super::testing::fixture().await;
        let names: Vec<String> = fx.core.cache_people().await.unwrap().into_iter().map(|p| p.name).collect();
        assert!(names.contains(&"Me Myself".to_string()) && names.contains(&"Sam".to_string()), "{names:?}");
    }

    #[tokio::test]
    async fn comments_come_from_the_tracker_and_fall_back_to_the_cache_when_it_is_unreachable() {
        let fx = super::testing::fixture().await;
        let item = fx.item("CA-1");
        let cached = fx.core.cache_comments(&item, false).await.unwrap();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].author.account_id, "sam");

        let live = crate::domain::Comment {
            id: "77".into(),
            author: PersonRef { connection_id: item.connection_id.clone(), account_id: "kim".into() },
            body: Doc::paragraph("fresh"),
            created: chrono::Utc::now(),
            mentions: vec![],
        };
        *fx.tracker.comments.lock().unwrap() = Some(vec![live.clone()]);
        assert_eq!(fx.core.cache_comments(&item, true).await.unwrap(), vec![live]);
        assert_eq!(fx.core.cache_comments(&item, false).await.unwrap().len(), 1, "without refresh the cache answers");

        *fx.tracker.comments.lock().unwrap() = None;
        assert_eq!(fx.core.cache_comments(&item, true).await.unwrap(), cached);
    }

    #[tokio::test]
    async fn another_connections_items_are_refused() {
        let fx = super::testing::fixture().await;
        let mut foreign = fx.item("CA-1");
        foreign.connection_id = "jira:other:me".into();
        assert!(fx.core.cache_comments(&foreign, true).await.is_err());
        assert!(fx.core.cache_transitions(&foreign).await.is_err());
    }

    #[tokio::test]
    async fn the_connection_row_names_the_site_and_the_last_sync() {
        let fx = super::testing::fixture().await;
        let rows = fx.core.connections().await.unwrap();
        assert_eq!((rows[0].workspace.as_str(), rows[0].account.as_str(), rows[0].syncing), ("Acme", "Me", false));
        assert_eq!(rows[0].last_sync_at, None);
    }

    #[tokio::test]
    async fn the_jira_sign_in_becomes_the_jira_instance_and_the_row_lists_under_it() {
        let fx = super::testing::fixture().await;
        fx.core.adopt_instances().await;
        let config = crate::config::AppConfig::load(&fx.core.data_dir());
        let [jira] = config.connections.as_slice() else { panic!("{:?}", config.connections) };
        assert_eq!((jira.id.as_str(), jira.display_name.as_str(), jira.bound_to.as_deref(), jira.config.site.as_deref()), ("jira", "Acme", Some("jira:site:me"), Some("acme.example")));
        let rows = fx.core.connections().await.unwrap();
        assert_eq!((rows[0].instance_id.as_str(), rows[0].display_name.as_str(), rows[0].enabled), ("jira", "Acme", true));
    }

    #[tokio::test]
    async fn only_a_dead_sign_in_marks_the_connection_for_reauth_and_a_good_sync_clears_it() {
        let fx = super::testing::fixture().await;
        fx.core.set_sync_failure(&fx.scope.connection_id, &Error::Api { status: 503, message: "down".into() });
        assert!(!fx.core.connections().await.unwrap()[0].reauth);
        fx.core.set_sync_failure(&fx.scope.connection_id, &Error::ReauthRequired);
        assert!(fx.core.connections().await.unwrap()[0].reauth);
        fx.core.set_error(&fx.scope.connection_id, None);
        assert!(!fx.core.connections().await.unwrap()[0].reauth);
    }

    #[tokio::test]
    async fn the_primary_is_the_first_account_that_is_on_and_scope_and_identity_follow_it() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        assert_eq!(fx.core.primary().await.unwrap().scope, fx.scope);
        assert_eq!(fx.core.scope().await.unwrap(), fx.scope);

        fx.core.set_instance_enabled("jira", false).await.unwrap();
        assert_eq!(fx.core.scope().await.unwrap(), second);
        assert_eq!(fx.core.identity().await.unwrap().0, second);

        fx.core.set_instance_enabled("jira_2", false).await.unwrap();
        assert_eq!(fx.core.scope().await.unwrap(), fx.scope, "with every account off the first is still the primary");
    }

    #[tokio::test]
    async fn with_every_jira_off_and_a_github_project_on_the_app_reads_as_signed_in_to_the_project() {
        let fx = super::testing::fixture().await;
        fx.core.adopt_instances().await;
        let project = Connection::github_project("acme", 7, "Ann", "Roadmap");
        AppConfig::update(&fx.core.data_dir, |c| connections::bind(c, Binding::github_project(&project)).unwrap()).unwrap();
        fx.core.registry.register(project);
        assert_ne!(fx.core.jira_status().await.unwrap().site.map(|s| s.name).as_deref(), Some("Roadmap"), "Jira comes first while it is on");

        fx.core.set_instance_enabled("jira", false).await.unwrap();
        let status = fx.core.jira_status().await.unwrap();
        assert_eq!(status.site.map(|s| s.name).as_deref(), Some("Roadmap"));
        assert_eq!(status.me.map(|m| m.account_id).as_deref(), Some("ann"));
    }

    #[tokio::test]
    async fn every_registered_connection_has_its_own_cache_and_a_changed_account_is_refused() {
        use crate::tracker::testing::sample_ticket;

        let (fx, second) = super::testing::fixture_with_two_jira().await;
        let connection = fx.core.connection(&second).unwrap();
        let item = tracker::item_from_ticket(&connection, &sample_ticket()).unwrap();
        let at = item.item.clone();
        fx.core.with_db_for(&second, |db| db.upsert_items(&[item], "2026-09-29T12:00:00Z").map(|_| ())).await.unwrap();

        assert!(fx.core.with_db_for(&second, |db| db.item(&at)).await.unwrap().is_some());
        assert!(fx.core.with_db_for(&fx.scope, |db| db.item(&at)).await.unwrap().is_none(), "the first account's cache never saw it");
        assert_eq!(fx.core.db.lock().unwrap().cache.len(), 2, "both stay open");
        for scope in [&fx.scope, &second] {
            assert!(fx.dir.join(db_file(&fx.core.connection(scope).unwrap())).exists());
        }

        let changed = Scope { connection_id: second.connection_id.clone(), account_id: "someone-else".into() };
        assert!(matches!(fx.core.with_db_for(&changed, |_| Ok(())).await, Err(Error::SiteChanged)));
    }

    #[tokio::test]
    async fn sync_errors_and_reauth_are_kept_per_connection() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.set_sync_failure(&fx.scope.connection_id, &Error::ReauthRequired);
        let (first, other) = (fx.core.sync_state(&fx.scope.connection_id), fx.core.sync_state(&second.connection_id));
        assert!(first.reauth && first.error.is_some());
        assert!(!other.reauth && other.error.is_none());

        fx.core.set_error(&second.connection_id, Some("down".into()));
        fx.core.set_error(&fx.scope.connection_id, None);
        assert_eq!(fx.core.sync_state(&second.connection_id).error.as_deref(), Some("down"));
        assert!(!fx.core.sync_state(&fx.scope.connection_id).reauth);
    }

    #[tokio::test]
    async fn the_sync_loop_and_the_radar_go_over_every_connection_that_is_on() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        let synced: Vec<String> = fx.core.sync_if_due(Trigger::Now).await.into_iter().map(|(id, _)| id).collect();
        assert_eq!(synced, [fx.scope.connection_id.clone(), second.connection_id.clone()]);
        fx.core.radar_if_due().await;
        assert_eq!(fx.core.radar.lock().unwrap().len(), 2);

        fx.core.set_instance_enabled("jira_2", false).await.unwrap();
        fx.core.radar.lock().unwrap().clear();
        let synced: Vec<String> = fx.core.sync_if_due(Trigger::Now).await.into_iter().map(|(id, _)| id).collect();
        fx.core.radar_if_due().await;
        assert_eq!(synced, std::slice::from_ref(&fx.scope.connection_id));
        assert_eq!(fx.core.radar.lock().unwrap().keys().collect::<Vec<_>>(), [&fx.scope.connection_id]);
    }

    #[tokio::test]
    async fn restoring_registers_the_accounts_an_instance_is_bound_to_and_leaves_the_other_tokens_alone() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        fx.core.unbind_instance(&fx.scope.connection_id);
        fx.core.registry.remove(&fx.scope.connection_id);
        fx.core.registry.remove(&second.connection_id);

        fx.core.restore().await;
        assert!(fx.core.connection(&second).is_ok());
        assert!(fx.core.connection(&fx.scope).is_err(), "no instance is bound to it");
        assert_eq!(fx.core.auth.accounts().await.len(), 2, "its token is still held");
        assert_eq!(fx.core.scope().await.unwrap(), second);
    }

    #[tokio::test]
    async fn restoring_before_the_instances_exist_registers_only_the_first_account() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.registry.remove(&fx.scope.connection_id);
        fx.core.registry.remove(&second.connection_id);

        fx.core.restore().await;
        assert!(fx.core.connection(&fx.scope).is_ok());
        assert!(fx.core.connection(&second).is_err());
    }

    #[tokio::test]
    async fn an_account_removed_and_added_again_starts_from_an_empty_cache() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        let scope = Scope { connection_id: "jira:site:b".into(), account_id: "b".into() };
        let sign_in = token_for("b", "fast");

        fx.core.connect_jira(&sign_in, None).await.unwrap();
        let item = tracker::item_from_ticket(&fx.core.connection(&scope).unwrap(), &crate::tracker::testing::sample_ticket()).unwrap();
        let at = item.item.clone();
        fx.core.with_db_for(&scope, |db| db.upsert_items(&[item], "2026-09-29T12:00:00Z").map(|_| ())).await.unwrap();
        let file = fx.dir.join(db_file(&fx.core.connection(&scope).unwrap()));
        assert!(file.exists());

        fx.core.remove_instance(&scope.connection_id).await.unwrap();
        assert!(!file.exists());
        assert!(!fx.core.db.lock().unwrap().cache.contains_key(&scope.connection_id));

        fx.core.connect_jira(&sign_in, None).await.unwrap();
        assert!(fx.core.with_db_for(&scope, |db| db.item(&at)).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn restoring_with_a_live_list_registers_only_the_first_token_when_no_instance_is_bound_to_one() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        fx.core.unbind_instance(&fx.scope.connection_id);
        fx.core.unbind_instance(&second.connection_id);
        fx.core.registry.remove(&fx.scope.connection_id);
        fx.core.registry.remove(&second.connection_id);

        fx.core.restore().await;
        assert!(fx.core.connection(&fx.scope).is_ok(), "the person is not signed out of every account");
        assert!(fx.core.connection(&second).is_err());
        assert_eq!(fx.core.auth.accounts().await.len(), 2, "both tokens are still held");
    }

    #[tokio::test]
    async fn restoring_with_a_live_list_registers_the_bound_tokens_and_leaves_the_others() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        fx.core.unbind_instance(&fx.scope.connection_id);
        fx.core.registry.remove(&fx.scope.connection_id);
        fx.core.registry.remove(&second.connection_id);

        fx.core.restore().await;
        assert!(fx.core.connection(&second).is_ok());
        assert!(fx.core.connection(&fx.scope).is_err());
        assert_eq!(fx.core.primary().await.unwrap().scope, second);
    }

    #[tokio::test]
    async fn signing_in_as_an_account_whose_instance_points_at_another_keeps_that_instance() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;
        AppConfig::update_if(&fx.dir, |config| {
            config.connections[0].bound_to = Some("jira:site:gone".into());
            config.connections[0].display_name = "Work Jira".into();
            true
        })
        .unwrap();

        fx.core.connect_jira(&token_for("b", "fast"), Some("jira")).await.unwrap();

        let config = AppConfig::load(&fx.dir);
        assert_eq!(config.connections.len(), 1);
        let jira = &config.connections[0];
        assert_eq!((jira.id.as_str(), jira.display_name.as_str(), jira.bound_to.as_deref()), ("jira", "Work Jira", Some("jira:site:b")));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_that_waited_on_the_db_lock_through_a_removal_does_not_recreate_the_cache() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        let file = fx.dir.join(db_file(&fx.core.connection(&second).unwrap()));
        let runtime = tokio::runtime::Handle::current();
        let held = fx.core.db.lock().unwrap();
        let outcome = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| runtime.block_on(fx.core.with_db_for(&second, |_| Ok(()))));
            std::thread::sleep(std::time::Duration::from_millis(200));
            fx.core.registry.remove(&second.connection_id);
            drop(held);
            waiting.join().unwrap()
        });

        assert!(matches!(outcome, Err(Error::SiteChanged)));
        assert!(!file.exists());
        assert!(!fx.core.db.lock().unwrap().cache.contains_key(&second.connection_id));
    }

    #[tokio::test]
    async fn removing_an_instance_whose_token_is_gone_still_deletes_its_cache() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        let file = fx.dir.join(db_file(&fx.core.connection(&second).unwrap()));
        fx.core.with_db_for(&second, |_| Ok(())).await.unwrap();
        assert!(file.exists());
        fx.core.auth.disconnect(&second.connection_id).await.unwrap();

        fx.core.remove_instance("jira_2").await.unwrap();
        assert!(!file.exists());
        assert!(fx.core.db.lock().unwrap().cache.keys().all(|id| id != &second.connection_id));
    }

    #[tokio::test]
    async fn removing_one_account_leaves_the_other_signed_in_and_its_cache_alone() {
        let (fx, second) = super::testing::fixture_with_two_jira().await;
        fx.core.adopt_instances().await;
        let gone = db_file(&fx.core.connection(&second).unwrap());
        fx.core.with_db_for(&second, |_| Ok(())).await.unwrap();

        fx.core.remove_instance("jira_2").await.unwrap();
        assert!(fx.core.connection(&second).is_err());
        assert!(!fx.dir.join(gone).exists());
        assert_eq!(fx.core.auth.accounts().await.len(), 1);
        assert!(fx.core.cache_item(&fx.item("CA-1")).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn replacing_the_account_points_the_instance_at_the_new_one_and_keeps_its_id() {
        let vault = crate::secrets::fake::Fake::default();
        let _vault = crate::secrets::fake::install(&vault);
        let gated = Arc::new(Gated { begun: Notify::new(), release: Notify::new() });
        let fx = super::testing::fixture_with_authenticator(None, Some(gated)).await;
        fx.core.adopt_instances().await;

        fx.core.connect_jira(&token_for("b", "fast"), Some("jira")).await.unwrap();
        let config = AppConfig::load(&fx.core.data_dir());
        let [jira] = config.connections.as_slice() else { panic!("{:?}", config.connections) };
        assert_eq!((jira.id.as_str(), jira.bound_to.as_deref(), jira.config.email.as_deref()), ("jira", Some("jira:site:b"), Some("b")));
    }

    #[test]
    fn unread_cutoff_allows_for_clock_skew_and_defaults_to_a_day() {
        assert_eq!(unread_cutoff(Some("2026-09-28T12:00:00Z")), "2026-09-28T11:50:00Z");
        let fallback = unread_cutoff(None);
        assert!(fallback < now_iso() && fallback > ago(Duration::hours(25)));
    }

    #[test]
    fn each_site_and_account_gets_its_own_database_file() {
        let of = |cloud: &str, account: &str| crate::auth::SiteScope { cloud_id: cloud.into(), account_id: account.into() }.connection("Site");
        let a = of("c1", "712020:ab-cd");
        let b = of("c1", "someone-else");
        assert_eq!(db_file(&a), "inbox-c1-712020_ab-cd.sqlite");
        assert_ne!(db_file(&a), db_file(&b));
        assert!(!db_file(&of("../x", "y")).contains('/'));
    }

    #[test]
    fn a_ticket_comes_back_out_of_its_work_item() {
        let ticket = crate::tracker::testing::sample_ticket();
        let item = WorkItem { extra: serde_json::to_value(&ticket).unwrap(), ..crate::domain::fixtures::work_item("1", "todo") };
        assert_eq!(ticket_of(&item).unwrap().key, ticket.key);
        assert!(ticket_of(&crate::domain::fixtures::work_item("1", "todo")).is_err(), "no payload, no ticket");
    }

    #[test]
    fn a_database_from_before_the_cache_is_migrated_in_place_and_backfilled_once() {
        let dir = std::env::temp_dir().join(format!("gossamr-backfill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("inbox-site-me.sqlite");
        let ticket = crate::tracker::testing::sample_ticket();
        let mut stored = serde_json::to_value(&ticket).unwrap();
        stored.as_object_mut().unwrap().retain(|k, _| k != "labels" && k != "links");
        {
            let old = rusqlite::Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE tickets (key TEXT PRIMARY KEY, data TEXT NOT NULL, synced_at TEXT NOT NULL);
                 CREATE TABLE events (id TEXT PRIMARY KEY, ticket_key TEXT NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL,
                   at TEXT NOT NULL, text TEXT NOT NULL, unread INTEGER NOT NULL, done_at TEXT, snoozed_until TEXT);
                 CREATE TABLE activity (id TEXT PRIMARY KEY, ticket_key TEXT NOT NULL, kind TEXT NOT NULL, at TEXT NOT NULL, text TEXT NOT NULL);
                 CREATE TABLE seen (ticket_key TEXT PRIMARY KEY, at TEXT NOT NULL);
                 CREATE TABLE meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
                 INSERT INTO seen VALUES ('CA-1', '2026-09-01T00:00:00Z');
                 INSERT INTO meta VALUES ('last_sync_at', '2026-09-28T10:00:00Z');",
            )
            .unwrap();
            old.execute(
                "INSERT INTO tickets VALUES (?1, ?2, '2026-09-28T10:00:00Z')",
                rusqlite::params![ticket.key, stored.to_string()],
            )
            .unwrap();
        }
        let connection = crate::auth::SiteScope { cloud_id: "site".into(), account_id: "me".into() }.connection("Site");

        let db = Db::open(&path).unwrap();
        backfill_cache(&db, &connection).unwrap();
        backfill_cache(&db, &connection).unwrap();

        let item = db.item(&connection.item("CA-1")).unwrap().expect("backfilled");
        assert_eq!(item.title, "Do the thing");
        assert_eq!(ticket_of(&item).unwrap().key, "CA-1");
        assert_eq!(db.items_synced_since(&connection.id, "2026-09-28T10:00:00Z", &Visible::All).unwrap().len(), 1);
        assert_eq!(db.meta(LAST_SYNC).unwrap().as_deref(), Some("2026-09-28T10:00:00Z"));
        assert_eq!(db.sync_state(&connection.id).unwrap().full_at, None, "the first sync is a full one, which fills in labels and links");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A signed-in Core over a temporary database and a recording tracker, for tests that need the whole path.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::auth::Credentials;
    use crate::domain::{Category, StatusDef, Transitions};
    use crate::tracker::testing::{sample_ticket, Recorder};

    pub struct Fixture {
        pub core: Arc<Core>,
        pub scope: Scope,
        pub tracker: Arc<Recorder>,
        /// The tracker of the second account in `fixture_with_two_jira`; nothing reaches it in the other fixtures.
        pub second_tracker: Arc<Recorder>,
        pub dir: PathBuf,
        /// Where clones for runs may live.
        pub home: PathBuf,
        /// What the scripted GitHub was asked, when there is one.
        pub github: Option<Arc<std::sync::Mutex<Vec<crate::codehost::github::testserver::Seen>>>>,
        /// What the scripted GitHub answers from, when there is one.
        pub github_routes: Option<crate::codehost::github::testserver::Routes>,
    }

    impl Fixture {
        /// The method and target of every request the scripted GitHub received, in order.
        /// Has the scripted GitHub answer `target` with `replies` from now on.
        pub fn github_route(&self, target: &str, replies: Vec<crate::codehost::github::testserver::Reply>) {
            crate::codehost::github::testserver::add_route(self.github_routes.as_ref().expect("a fixture with GitHub"), target, replies);
        }

        pub fn github_seen(&self) -> Vec<(String, String)> {
            let seen = self.github.as_ref().expect("a fixture with GitHub");
            seen.lock().unwrap().iter().map(|s| (s.method.clone(), s.target.clone())).collect()
        }

        pub fn item(&self, key: &str) -> ItemRef {
            Core::item(&self.scope, key)
        }

        /// Takes every Jira out of the registry, as if none had been added: GitHub is left alone.
        pub async fn without_trackers(&self) {
            for account in self.core.auth.accounts().await {
                self.core.registry.remove(&account.connection.id);
            }
        }

        /// Replaces the cached containers.
        pub async fn set_containers(&self, containers: &[Container]) {
            let id = self.scope.connection_id.clone();
            self.core.with_db_for(&self.scope, |db| db.replace_containers(&id, containers, "2026-09-29T12:00:00Z")).await.unwrap();
        }

        /// Adds an item with `key` in `container` (a copy of the sample ticket) to the cache.
        pub async fn add_in(&self, key: &str, container: &str) {
            let connection = self.core.connection(&self.scope).unwrap();
            let mut ticket = sample_ticket();
            ticket.key = key.into();
            let mut item = tracker::item_from_ticket(&connection, &ticket).unwrap();
            item.container.external_id = container.into();
            item.title = format!("Ticket {key}");
            self.core.with_db_for(&self.scope, |db| db.upsert_items(&[item], "2026-09-29T12:00:00Z").map(|_| ())).await.unwrap();
        }

        /// The item `key` as the tracker gives it (a copy of the sample ticket), payload and all.
        pub fn tracker_item(&self, key: &str) -> WorkItem {
            let connection = self.core.connection(&self.scope).unwrap();
            let mut item = tracker::item_from_ticket(&connection, &sample_ticket()).unwrap();
            item.item = connection.item(key);
            item
        }

        /// Changes the cached item `key`, as a sync of an edited ticket would.
        pub async fn edit_item(&self, key: &str, f: impl FnOnce(&mut WorkItem)) {
            let at = self.item(key);
            let mut item = self.core.with_db_for(&self.scope, |db| db.item(&at)).await.unwrap().unwrap();
            f(&mut item);
            self.core.with_db_for(&self.scope, |db| db.upsert_items(&[item], "2026-09-29T13:00:00Z").map(|_| ())).await.unwrap();
        }

        /// Adds `CA-<n>` (a copy of the sample ticket) to the cache.
        pub async fn add_item(&self, n: u32) {
            let connection = self.core.connection(&self.scope).unwrap();
            let mut item = tracker::item_from_ticket(&connection, &sample_ticket()).unwrap();
            let key = format!("CA-{n}");
            item.item = connection.item(&key);
            item.title = format!("Ticket {n}");
            self.core.with_db_for(&self.scope, |db| db.upsert_items(&[item], "2026-09-29T12:00:00Z").map(|_| ())).await.unwrap();
        }

        /// Adds an item with `key` (a copy of the sample ticket, titled "Ticket <key>") to `scope`'s cache.
        pub async fn add_item_in(&self, scope: &Scope, key: &str) {
            let connection = self.core.connection(scope).unwrap();
            let mut item = tracker::item_from_ticket(&connection, &sample_ticket()).unwrap();
            item.item = connection.item(key);
            item.title = format!("Ticket {key}");
            self.core.with_db_for(scope, |db| db.upsert_items(&[item], "2026-09-29T12:00:00Z").map(|_| ())).await.unwrap();
        }

        /// Stores `run` as it is, without a draft or an approval.
        pub async fn insert_run(&self, run: &crate::domain::Run) {
            self.core.with_db_for(&self.scope, |db| db.insert_run(run)).await.unwrap();
        }

        /// Stores `ws` as it is, whatever its connection.
        pub async fn insert_workstream(&self, ws: &crate::domain::Workstream) {
            self.core.with_db_for(&self.scope, |db| db.insert_workstream(ws)).await.unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub async fn fixture() -> Fixture {
        fixture_with(None).await
    }

    /// The fixture with a GitHub connection that watches `repos` (`owner/name`), for what only watched repositories may do.
    pub async fn fixture_watching(repos: &[&str]) -> Fixture {
        fixture_watching_with(repos, Vec::new()).await
    }

    /// `fixture_watching` with more GitHub routes scripted: replies come in order and the last repeats.
    pub async fn fixture_watching_with(repos: &[&str], extra: Vec<(&str, Vec<crate::codehost::github::testserver::Reply>)>) -> Fixture {
        watching_signed_in_to(repos, extra, None, vec![credentials("site", "Acme", "me", "Me")], None).await
    }

    /// `fixture_watching`, with `shell` as the captured shell environment, for a test on the person's real tools.
    pub async fn fixture_watching_on(repos: &[&str], shell: ShellCapture) -> Fixture {
        watching_signed_in_to(repos, Vec::new(), None, vec![credentials("site", "Acme", "me", "Me")], Some(shell)).await
    }

    /// `fixture_with_two_jira` that also has a GitHub connection watching `repos`.
    pub async fn fixture_watching_two_jira(repos: &[&str], extra: Vec<(&str, Vec<crate::codehost::github::testserver::Reply>)>) -> (Fixture, Scope) {
        let second = credentials("beta", "Beta", "bo", "Bo");
        let scope = second.scope();
        let fx = watching_signed_in_to(repos, extra, Some(Arc::new(Echo)), vec![credentials("site", "Acme", "me", "Me"), second], None).await;
        (fx, scope)
    }

    async fn watching_signed_in_to(
        repos: &[&str],
        extra: Vec<(&str, Vec<crate::codehost::github::testserver::Reply>)>,
        authenticator: Option<Arc<dyn crate::auth::Authenticator>>,
        sessions: Vec<Credentials>,
        shell: Option<ShellCapture>,
    ) -> Fixture {
        use crate::auth::GithubAuth;
        use crate::codehost::github::testserver::{serve, Reply};
        use crate::codehost::github::GithubHost;

        let rows: Vec<String> = repos
            .iter()
            .map(|r| {
                let (owner, name) = r.split_once('/').expect("owner/name");
                format!("{{\"id\":1,\"name\":\"{name}\",\"full_name\":\"{r}\",\"private\":true,\"owner\":{{\"login\":\"{owner}\"}},\"fork\":false,\"archived\":false,\"default_branch\":\"main\",\"pushed_at\":\"2026-09-29T10:00:00Z\",\"permissions\":{{\"push\":true,\"pull\":true}}}}")
            })
            .collect();
        let mut routes = vec![
            ("/user", vec![Reply::ok(include_str!("codehost/github/fixtures/user.json"))]),
            ("/user/repos", vec![Reply::ok(&format!("[{}]", rows.join(",")))]),
        ];
        routes.extend(extra);
        let server = serve(routes).await;
        let http = reqwest::Client::new();
        let (base, factory_http) = (server.base.clone(), http.clone());
        let auth = GithubAuth::for_test(http, &server.base, crate::auth::fake_gh("ghp_x"));
        let code = CodeService::with_factory(
            auth,
            Box::new(move |s, credentials, db| Arc::new(GithubHost::new(factory_http.clone(), &base, credentials, &Connection::github_id(&s.login), &s.login, db))),
        );
        let mut fx = fixture_signed_in_to(Some(code), authenticator, sessions, shell).await;
        fx.github = Some(server.seen.clone());
        fx.github_routes = Some(server.routes.clone());
        fx.core.github_connect(None).await.unwrap();
        fx
    }

    /// The fixture with a scripted GitHub service in place of the real one.
    pub async fn fixture_with(code: Option<CodeService>) -> Fixture {
        fixture_with_authenticator(code, None).await
    }

    /// `fixture_with`, signed in to Jira through `authenticator` instead of Atlassian.
    pub async fn fixture_with_authenticator(code: Option<CodeService>, authenticator: Option<Arc<dyn crate::auth::Authenticator>>) -> Fixture {
        fixture_signed_in_to(code, authenticator, vec![credentials("site", "Acme", "me", "Me")], None).await
    }

    /// `fixture`, with `shell` as the captured shell environment and the data folder inside the home folder, as on a Mac.
    pub async fn fixture_with_shell(shell: ShellCapture) -> Fixture {
        fixture_signed_in_to(None, None, vec![credentials("site", "Acme", "me", "Me")], Some(shell)).await
    }

    /// The fixture signed in to two Jira accounts on two sites, both registered, with the first as the primary. The
    /// returned scope is the second account's; it has no cached items.
    pub async fn fixture_with_two_jira() -> (Fixture, Scope) {
        fixture_with_two_jira_and(None).await
    }

    /// `fixture_with_two_jira` with a code host service.
    pub async fn fixture_with_two_jira_and(code: Option<CodeService>) -> (Fixture, Scope) {
        let second = credentials("beta", "Beta", "bo", "Bo");
        let scope = second.scope();
        let fx = fixture_signed_in_to(code, Some(Arc::new(Echo)), vec![credentials("site", "Acme", "me", "Me"), second], None).await;
        (fx, scope)
    }

    /// Answers `whoami` as the account the token belongs to, and signs in as the site and email it is given.
    struct Echo;

    #[async_trait::async_trait]
    impl crate::auth::Authenticator for Echo {
        async fn find_cloud_id(&self, _: &str) -> Result<Option<String>> {
            Ok(None)
        }
        async fn connect(&self, input: &TokenSignIn) -> Result<Credentials> {
            let site = Site { cloud_id: input.site.clone(), name: input.site.clone(), url: format!("https://{}.example", input.site) };
            let me = Account { account_id: input.email.clone(), name: input.email.clone(), avatar_url: None };
            Ok(Credentials { email: input.email.clone(), token: input.token.clone(), expires_on: "2999-01-01".into(), site, me })
        }
        async fn whoami(&self, token: &crate::auth::AccessToken) -> Result<Account> {
            Ok(Account { account_id: token.scope.account_id.clone(), name: token.scope.account_id.clone(), avatar_url: None })
        }
    }

    fn credentials(cloud_id: &str, site_name: &str, account_id: &str, name: &str) -> Credentials {
        let site = Site { cloud_id: cloud_id.into(), name: site_name.into(), url: format!("https://{}.example", site_name.to_lowercase()) };
        let me = Account { account_id: account_id.into(), name: name.into(), avatar_url: None };
        Credentials { email: format!("{account_id}@example.com"), token: "t".into(), expires_on: "2999-01-01".into(), site, me }
    }

    async fn fixture_signed_in_to(code: Option<CodeService>, authenticator: Option<Arc<dyn crate::auth::Authenticator>>, sessions: Vec<Credentials>, shell: Option<ShellCapture>) -> Fixture {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("gossamr-core-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let scope = sessions[0].scope();
        let tracker = Arc::new(Recorder::default());
        let shared = tracker.clone();
        let second_tracker = Arc::new(Recorder::default());
        let (second_id, second_shared) = (sessions.get(1).map(|c| c.connection().id), second_tracker.clone());
        let registry = Registry::new(move |c| if Some(&c.id) == second_id.as_ref() { second_shared.clone() } else { shared.clone() });
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home = home.canonicalize().unwrap();
        let data_dir = if shell.is_some() { home.join("data") } else { dir.clone() };
        std::fs::create_dir_all(&data_dir).unwrap();
        let connections: Vec<Connection> = sessions.iter().map(Credentials::connection).collect();
        let authenticator = authenticator.unwrap_or_else(|| Arc::new(crate::auth::Atlassian::nowhere()));
        let mut core = Core::new(Arc::new(Auth::with_sessions(authenticator, sessions)), registry, data_dir).with_home(home.clone());
        core = core.with_shell(shell.unwrap_or_else(|| ShellCapture::with_env(crate::runs::env::RunEnv::from_pairs([("PATH", "/usr/bin:/bin")]))));
        if let Some(code) = code {
            core = core.with_code(code);
        }
        let core = Arc::new(core);
        for connection in connections {
            core.registry.register(connection);
        }

        let fx = Fixture { core, scope, tracker, second_tracker, dir, home, github: None, github_routes: None };
        fx.add_item(1).await;
        let connection = fx.core.connection(&fx.scope).unwrap();
        let item = fx.core.cache_item(&connection.item("CA-1")).await.unwrap().unwrap();
        let done = StatusDef { id: "10001".into(), name: "Done".into(), category: Category::Done };
        let workflow = Workflow { statuses: vec![item.status.clone(), done], transitions: Transitions::Any };
        let container = Container { container_ref: item.container, key: "CA".into(), name: "Cats".into(), workflow };
        fx.core.with_db_for(&fx.scope, |db| db.replace_containers(&connection.id, &[container], "2026-09-29T12:00:00Z")).await.unwrap();
        fx
    }
}
