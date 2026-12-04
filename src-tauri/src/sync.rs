//! Keeps the cache fresh: what to ask a tracker for, when to ask, and how to back off after a failure.

use chrono::{DateTime, Duration, Utc};

use crate::db::{stamp, Db, SyncState, Upserted};
use crate::domain::{Container, ContainerRef, ContainerScope, Event, EventKind, ItemKind, ItemRef, PersonRef, Subject, WatchMode, WatchSet, WorkItem};
use crate::error::Result;
use crate::events::{derive, my_actions, NewEvent};
use crate::inbox::tickets_of;
use crate::model::EventKind as InboxKind;
use crate::tracker::{SearchOptions, WorkTracker};

/// Tickets the user follows are those they are involved in that changed this recently. Anything else only appears
/// as context, e.g. the children of an epic they watch.
pub const TRACKED_WINDOW_DAYS: u32 = 30;
/// Tickets the inbox tracks. Anything past this drops out of the inbox, so it is a sanity bound, not a page size.
pub const TRACKED_LIMIT: usize = 2000;
/// Tickets read for context, such as an epic's children, so a very broad query can't stall a sync.
pub const CONTEXT_LIMIT: usize = 300;
/// Leeway for clock differences between this machine and the tracker when deciding what changed since a cursor.
pub const CLOCK_SKEW_MINUTES: u32 = 10;

pub const POLL_INTERVAL: Duration = Duration::seconds(60);
/// How soon after the last attempt a window focus may trigger another.
const FOCUS_MIN_GAP: Duration = Duration::seconds(15);
const BACKOFF_BASE: Duration = Duration::seconds(30);
const MAX_BACKOFF: Duration = Duration::minutes(15);
/// Incremental syncs only refresh what changed, so every item is refreshed this often. That is what keeps items
/// that are still followed from looking like ones that dropped out of every query.
const FULL_REFRESH: Duration = Duration::hours(6);
const CONTAINERS_REFRESH: Duration = Duration::hours(12);
/// Items not refreshed for this long are deleted from the cache.
const KEEP_DAYS: i64 = 90;
/// How long an unwatched container's items stay on disk after they were last refreshed, so watching it again soon
/// needs no refetch.
pub const UNWATCH_GRACE_DAYS: i64 = 14;

/// What one sync asks the tracker for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Everything followed within the window.
    Full,
    /// Only what changed in the last `minutes`, which already includes the clock-skew leeway.
    Since { minutes: u32 },
}

fn parse(s: &Option<String>) -> Option<DateTime<Utc>> {
    s.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc))
}

pub fn plan(state: &SyncState, now: DateTime<Utc>) -> Plan {
    let (Some(cursor), Some(full_at)) = (parse(&state.cursor), parse(&state.full_at)) else { return Plan::Full };
    let behind = now - cursor;
    let beyond_window = behind >= Duration::days(i64::from(TRACKED_WINDOW_DAYS));
    if now - full_at >= FULL_REFRESH || behind < Duration::zero() || beyond_window {
        return Plan::Full;
    }
    let minutes = (behind.num_seconds() as u64).div_ceil(60) + u64::from(CLOCK_SKEW_MINUTES);
    Plan::Since { minutes: u32::try_from(minutes).unwrap_or(u32::MAX) }
}

pub struct Pulled {
    /// Followed items, which produce inbox events.
    pub tracked: Vec<WorkItem>,
    /// Children of followed epics, kept only as context.
    pub context: Vec<WorkItem>,
    /// Present when they were due for a refresh and the tracker returned them. With a scope, only the watched ones.
    pub containers: Option<Vec<Container>>,
    /// Watched containers the tracker refused while reading the followed items.
    pub inaccessible: Vec<ContainerRef>,
    /// The tracker read every item it has, so a cached item this pull didn't bring is gone.
    pub complete: bool,
    /// Items the tracker saw but couldn't answer in full, which stay as cached.
    pub kept: Vec<String>,
    /// The tracker stopped before it read every item, so no cached item may go for being old either.
    pub cut_short: bool,
    pub slow_until: Option<DateTime<Utc>>,
    pub notice: Option<String>,
    pub held: Option<String>,
}

/// Fetches what `plan` calls for, within what `watch` follows. `known_epics` are epics already cached, whose children may have
/// changed even when the epic hasn't.
#[allow(clippy::too_many_arguments)]
pub async fn pull(
    tracker: &dyn WorkTracker,
    connection_id: &str,
    plan: Plan,
    state: &SyncState,
    known_epics: &[String],
    history_since: &str,
    now: DateTime<Utc>,
    watch: &WatchSet,
) -> Result<Pulled> {
    let scope = &watch.sync_scope();
    let updated_since_minutes = match plan {
        Plan::Full => None,
        Plan::Since { minutes } => Some(minutes),
    };
    let opts = SearchOptions { limit: TRACKED_LIMIT, history_since: Some(history_since.into()), updated_since_minutes };
    let followed = tracker.followed(TRACKED_WINDOW_DAYS, scope, &opts).await?;
    let read = followed.items.len();
    let tracked: Vec<WorkItem> = followed.items.into_iter().filter(|i| scope.allows(&i.container.external_id)).collect();
    // A read the watch scope narrowed no longer holds every item, so it can't say what has left.
    let complete = followed.complete && tracked.len() == read;

    let mut epics: Vec<ItemRef> = Vec::new();
    let known = known_epics.iter().map(String::as_str);
    let fresh = tracked.iter().filter(|i| i.kind == ItemKind::Epic).map(|i| i.item.external_id.as_str());
    for id in fresh.chain(known) {
        if !epics.iter().any(|e| e.external_id == id) {
            epics.push(ItemRef { connection_id: connection_id.into(), external_id: id.into(), key: id.into() });
        }
    }
    let context = if epics.is_empty() {
        Vec::new()
    } else {
        let opts = SearchOptions { limit: CONTEXT_LIMIT, history_since: None, updated_since_minutes };
        // An epic's children in a container that isn't watched are that container's data, not this one's.
        tracker.children(&epics, &opts).await?.into_iter().filter(|i| scope.allows(&i.container.external_id)).collect()
    };

    let containers_due = parse(&state.containers_at).is_none_or(|at| now - at >= CONTAINERS_REFRESH);
    // Containers are context for the views; a failure to list them must not fail the sync of the items.
    // Every watched container is looked up, including ones the search left out as refused, so one that is readable
    // again is noticed.
    let watched: Vec<ContainerRef> = watch.watches.iter().map(|w| w.container.clone()).collect();
    let containers = match (containers_due, scope) {
        _ if followed.containers.is_some() => followed.containers,
        (false, _) => None,
        (true, ContainerScope::Everything) => tracker.containers().await.ok(),
        (true, ContainerScope::Only(_)) if watched.is_empty() => Some(Vec::new()),
        (true, ContainerScope::Only(_)) => tracker.containers_of(&watched).await.ok(),
    };
    Ok(Pulled {
        tracked,
        context,
        containers,
        inaccessible: followed.inaccessible,
        complete,
        kept: followed.kept,
        cut_short: followed.cut_short,
        slow_until: followed.slow_until,
        notice: followed.notice,
        held: followed.held,
    })
}

pub struct Stored {
    pub upserted: Upserted,
}

/// Writes a pull to the cache and advances the connection's cursor. `settling` are the items the tracker wrote too
/// recently for its reads to be sure of (`WorkTracker::settling`), asked for as this is stored: the cache keeps its own
/// copy of each, since a pull read before the write, or a list that lags, would drop it or overwrite it. One with no
/// copy yet, because its own read failed, is taken from the pull.
#[allow(clippy::too_many_arguments)]
pub fn store(
    db: &Db,
    connection_id: &str,
    me: &str,
    pulled: &Pulled,
    settling: &[String],
    plan: Plan,
    started: DateTime<Utc>,
    unread_after: &str,
) -> Result<Stored> {
    let at = stamp(started);
    let mut own = Vec::new();
    for id in settling {
        let item = ItemRef { connection_id: connection_id.into(), external_id: id.clone(), key: id.clone() };
        if db.item(&item)?.is_some() {
            own.push(id.clone());
        }
    }
    let settling = own.as_slice();
    let fresh = |i: &&WorkItem| !settling.contains(&i.item.external_id);
    let tracked: Vec<WorkItem> = pulled.tracked.iter().filter(fresh).cloned().collect();
    let tickets = tickets_of(&tracked)?;
    let extra_context = pulled.context.iter().filter(fresh).filter(|c| !tracked.iter().any(|t| t.item == c.item));
    let items: Vec<WorkItem> = tracked.iter().chain(extra_context).cloned().collect();
    let upserted = db.upsert_items(&items, &at)?;
    let kept: Vec<String> = pulled.kept.iter().chain(settling).cloned().collect();
    db.touch_items(connection_id, &kept, &at)?;
    // Only a read that reached every page may say what has left; a read cut short keeps what it didn't reach.
    if pulled.complete {
        let seen = items.iter().map(|i| i.item.external_id.as_str()).chain(kept.iter().map(String::as_str));
        db.retain_items(connection_id, &seen.collect::<Vec<_>>())?;
    }

    let derived: Vec<NewEvent> = tickets.iter().flat_map(|t| derive(t, me)).collect();
    db.insert_events(&derived, unread_after)?;
    db.insert_cache_events(&derived.iter().filter_map(|e| domain_event(connection_id, e)).collect::<Vec<_>>())?;
    db.insert_activity(&tickets.iter().flat_map(|t| my_actions(t, me)).collect::<Vec<_>>())?;

    let watch = db.watch_set(connection_id)?;
    let mut state = db.sync_state(connection_id)?;
    state.cursor = Some(at.clone());
    if plan == Plan::Full {
        state.full_at = Some(at.clone());
        if !pulled.cut_short {
            db.prune_items(connection_id, &stamp(started - Duration::days(KEEP_DAYS)))?;
        }
        db.prune_pip_turns(&stamp(started - Duration::days(KEEP_DAYS)))?;
        if watch.mode == WatchMode::Selected {
            db.prune_unwatched(connection_id, &stamp(started - Duration::days(UNWATCH_GRACE_DAYS)))?;
        }
    }
    if let Some(containers) = &pulled.containers {
        db.replace_containers(connection_id, containers, &at)?;
        state.containers_at = Some(at.clone());
        if watch.mode == WatchMode::Selected {
            // A watched container the tracker no longer lists was deleted or lost its access; one it lists again is back.
            let (found, missing): (Vec<_>, Vec<_>) = watch
                .watches
                .iter()
                .map(|w| w.container.external_id.clone())
                .partition(|id| containers.iter().any(|c| &c.container_ref.external_id == id));
            db.set_inaccessible(connection_id, &found, false)?;
            db.set_inaccessible(connection_id, &missing, true)?;
        }
    }
    // After the container refresh, so a search the tracker refused outweighs a listing that still names it.
    let refused: Vec<String> = pulled.inaccessible.iter().map(|c| c.external_id.clone()).collect();
    db.set_inaccessible(connection_id, &refused, true)?;
    db.save_sync_state(connection_id, &state)?;
    Ok(Stored { upserted })
}

/// An inbox event as the neutral event it is, or `None` when its timestamp can't be read.
pub(crate) fn domain_event(connection_id: &str, e: &NewEvent) -> Option<Event> {
    let kind = match e.kind {
        InboxKind::Mention | InboxKind::Comment => EventKind::CommentAdded,
        InboxKind::Status => EventKind::StatusChanged,
        InboxKind::Assigned => EventKind::Assigned,
        InboxKind::Field => EventKind::FieldChanged,
    };
    let at = DateTime::parse_from_rfc3339(&e.at).ok()?.with_timezone(&Utc);
    Some(Event {
        id: e.id.clone(),
        connection_id: connection_id.into(),
        at,
        kind,
        subject: Subject::Item { item: ItemRef { connection_id: connection_id.into(), external_id: e.ticket_key.clone(), key: e.ticket_key.clone() } },
        actor: Some(PersonRef { connection_id: connection_id.into(), account_id: e.actor.account_id.clone() }),
        payload: payload_of(e),
    })
}

fn payload_of(e: &NewEvent) -> serde_json::Value {
    match e.kind {
        InboxKind::Mention => serde_json::json!({ "text": e.text, "mention": true }),
        InboxKind::Status => match e.text.split_once(" → ") {
            Some((from, to)) => serde_json::json!({ "text": e.text, "from": from, "to": to }),
            None => serde_json::json!({ "text": e.text }),
        },
        InboxKind::Field => match &e.field {
            Some(f) => serde_json::json!({ "text": e.text, "field": f.label, "from": f.from, "to": f.to }),
            None => serde_json::json!({ "text": e.text }),
        },
        _ => serde_json::json!({ "text": e.text }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The poll interval elapsed.
    Timer,
    /// The window gained focus or the machine woke.
    Focus,
    /// The person asked, or something just changed that needs a look; skips the wait after a failure.
    Now,
}

/// When one connection is next allowed to sync.
#[derive(Debug, Default)]
pub struct Schedule {
    last_attempt: Option<DateTime<Utc>>,
    failures: u32,
    retry_at: Option<DateTime<Utc>>,
}

impl Schedule {
    pub fn due(&self, now: DateTime<Utc>, trigger: Trigger) -> bool {
        if trigger == Trigger::Now {
            return true;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        let gap = if trigger == Trigger::Focus { FOCUS_MIN_GAP } else { POLL_INTERVAL };
        self.last_attempt.is_none_or(|at| now - at >= gap)
    }

    /// Holds off the next scheduled attempt until `until`, as when the host says when a limit resets.
    pub fn defer(&mut self, until: DateTime<Utc>) {
        self.retry_at = Some(self.retry_at.map_or(until, |at| at.max(until)));
    }

    /// Records an attempt. After a failure the next scheduled one waits twice as long as after the one before, up
    /// to a ceiling.
    pub fn finished(&mut self, now: DateTime<Utc>, ok: bool) {
        self.last_attempt = Some(now);
        if ok {
            self.failures = 0;
            self.retry_at = None;
        } else {
            self.failures = self.failures.saturating_add(1);
            let doubled = BACKOFF_BASE * 2_i32.saturating_pow(self.failures.min(16));
            let backoff = now + doubled.min(MAX_BACKOFF);
            // A retry the person forced must not shorten a deadline the tracker set.
            self.retry_at = Some(self.retry_at.map_or(backoff, |at| at.max(backoff)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;
    use crate::domain::{Comment, Filter, Person, Visible, Workflow};
    use crate::error::Error;
    use crate::model::Uploaded;
    use crate::tracker::testing::sample_ticket;
    use crate::domain::{ContainerPage, ContainerQuery, WatchChange};
    use crate::tracker::{item_from_ticket, Applied, Followed, Move, TrackerCaps};

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn state(cursor: &str, full: &str) -> SyncState {
        SyncState { cursor: Some(cursor.into()), full_at: Some(full.into()), containers_at: None }
    }

    #[test]
    fn a_connection_with_no_history_syncs_everything() {
        assert_eq!(plan(&SyncState::default(), at("2026-09-29T12:00:00Z")), Plan::Full);
        let no_full = SyncState { cursor: Some("2026-09-29T11:59:00Z".into()), ..Default::default() };
        assert_eq!(plan(&no_full, at("2026-09-29T12:00:00Z")), Plan::Full);
    }

    #[test]
    fn a_recent_cursor_asks_for_the_minutes_since_plus_leeway() {
        let s = state("2026-09-29T11:58:30Z", "2026-09-29T08:00:00Z");
        assert_eq!(plan(&s, at("2026-09-29T12:00:00Z")), Plan::Since { minutes: 2 + CLOCK_SKEW_MINUTES });
    }

    #[test]
    fn a_launch_after_a_long_gap_still_catches_up_incrementally_until_a_full_refresh_is_due() {
        let s = state("2026-09-29T05:00:00Z", "2026-09-29T05:00:00Z");
        assert_eq!(plan(&s, at("2026-09-29T10:00:00Z")), Plan::Since { minutes: 300 + CLOCK_SKEW_MINUTES });
        assert_eq!(plan(&s, at("2026-09-29T11:00:00Z")), Plan::Full);
    }

    #[test]
    fn a_cursor_past_the_window_or_in_the_future_starts_over() {
        let old = state("2026-08-01T00:00:00Z", "2026-09-29T11:00:00Z");
        assert_eq!(plan(&old, at("2026-09-29T12:00:00Z")), Plan::Full);
        let future = state("2026-09-30T00:00:00Z", "2026-09-29T11:00:00Z");
        assert_eq!(plan(&future, at("2026-09-29T12:00:00Z")), Plan::Full);
    }

    #[derive(Default)]
    struct Fake {
        followed: Vec<WorkItem>,
        children: Vec<WorkItem>,
        containers_fail: bool,
        /// Containers `followed` reports as refused.
        refuse: Vec<ContainerRef>,
        calls: Mutex<Vec<String>>,
        scopes: Mutex<Vec<ContainerScope>>,
        opts: Mutex<Vec<SearchOptions>>,
    }

    #[async_trait]
    impl WorkTracker for Fake {
        fn capabilities(&self) -> TrackerCaps {
            unimplemented!()
        }
        async fn search(&self, _: &Filter, _: &SearchOptions) -> Result<Vec<WorkItem>> {
            unimplemented!()
        }
        async fn search_native(&self, _: &str, _: &SearchOptions) -> Result<Vec<WorkItem>> {
            unimplemented!()
        }
        async fn followed(&self, _: u32, scope: &ContainerScope, opts: &SearchOptions) -> Result<Followed> {
            self.calls.lock().unwrap().push("followed".into());
            self.scopes.lock().unwrap().push(scope.clone());
            self.opts.lock().unwrap().push(opts.clone());
            Ok(Followed { items: self.followed.clone(), inaccessible: self.refuse.clone(), ..Default::default() })
        }
        async fn children(&self, parents: &[ItemRef], opts: &SearchOptions) -> Result<Vec<WorkItem>> {
            let ids: Vec<&str> = parents.iter().map(|p| p.external_id.as_str()).collect();
            self.calls.lock().unwrap().push(format!("children {}", ids.join(",")));
            self.opts.lock().unwrap().push(opts.clone());
            Ok(self.children.clone())
        }
        async fn item(&self, _: &ItemRef, _: &str) -> Result<WorkItem> {
            unimplemented!()
        }
        async fn containers(&self) -> Result<Vec<Container>> {
            self.calls.lock().unwrap().push("containers".into());
            if self.containers_fail {
                return Err(Error::Api { status: 500, message: "down".into() });
            }
            Ok(vec![])
        }
        async fn list_containers(&self, _: &ContainerQuery) -> Result<ContainerPage> {
            unimplemented!()
        }
        async fn containers_of(&self, refs: &[ContainerRef]) -> Result<Vec<Container>> {
            let ids: Vec<&str> = refs.iter().map(|r| r.external_id.as_str()).collect();
            self.calls.lock().unwrap().push(format!("containers_of {}", ids.join(",")));
            Ok(refs.iter().filter(|r| r.external_id != "GONE").map(|r| Container {
                container_ref: r.clone(),
                key: r.external_id.clone(),
                name: r.external_id.clone(),
                workflow: Workflow { statuses: vec![], transitions: crate::domain::Transitions::Graph(vec![]) },
            }).collect())
        }
        async fn workflow(&self, _: &ContainerRef) -> Result<Workflow> {
            unimplemented!()
        }
        async fn comments(&self, _: &ItemRef) -> Result<Vec<Comment>> {
            unimplemented!()
        }
        async fn transitions(&self, _: &ItemRef) -> Result<Vec<Move>> {
            unimplemented!()
        }
        async fn people(&self, _: &ItemRef, _: &str) -> Result<Vec<Person>> {
            unimplemented!()
        }
        async fn apply_with_files(&self, _: &crate::domain::Write, _: &[Uploaded]) -> Result<Applied> {
            unimplemented!()
        }
        async fn attach(&self, _: &ItemRef, _: &str, _: &str, _: Vec<u8>) -> Result<Uploaded> {
            unimplemented!()
        }
        async fn attachment_limit(&self) -> Result<Option<u64>> {
            unimplemented!()
        }
        async fn media_id(&self, _: &str) -> Result<Option<String>> {
            unimplemented!()
        }
        async fn download(&self, _: &str) -> Result<(String, Vec<u8>)> {
            unimplemented!()
        }
    }

    const CONNECTION: &str = "jira:site:me";

    fn item(key: &str, epic: bool) -> WorkItem {
        let mut t = sample_ticket();
        t.key = key.into();
        t.is_epic = epic;
        item_from_ticket(&crate::auth::SiteScope { cloud_id: "site".into(), account_id: "me".into() }.connection("Site"), &t).unwrap()
    }

    const NOW: &str = "2026-09-29T12:00:00Z";

    #[tokio::test]
    async fn a_full_pull_sends_no_cursor_and_skips_children_without_epics() {
        let fake = Fake { followed: vec![item("CA-1", false)], ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        assert_eq!(pulled.tracked.len(), 1);
        assert_eq!(*fake.calls.lock().unwrap(), ["followed", "containers"]);
        assert_eq!(fake.opts.lock().unwrap()[0].updated_since_minutes, None);
    }

    #[tokio::test]
    async fn an_incremental_pull_sends_the_cursor_and_asks_for_children_of_epics_already_cached() {
        let fake = Fake { followed: vec![item("CA-1", true)], children: vec![item("CA-5", false)], ..Default::default() };
        let known = vec!["CA-1".to_string(), "CA-9".to_string()];
        let state = SyncState { containers_at: Some("2026-09-29T11:00:00Z".into()), ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Since { minutes: 15 }, &state, &known, "h", at(NOW), &WatchSet::default()).await.unwrap();
        assert_eq!(*fake.calls.lock().unwrap(), ["followed", "children CA-1,CA-9"]);
        assert!(fake.opts.lock().unwrap().iter().all(|o| o.updated_since_minutes == Some(15)));
        assert_eq!(pulled.context.len(), 1);
        assert!(pulled.containers.is_none(), "refreshed an hour ago");
    }

    #[tokio::test]
    async fn containers_that_fail_to_load_do_not_fail_the_pull() {
        let fake = Fake { containers_fail: true, ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        assert!(pulled.containers.is_none());
    }

    #[tokio::test]
    async fn syncing_twice_stores_once_and_moves_from_a_full_pull_to_an_incremental_one() {
        let db = Db::in_memory().unwrap();
        let fake = Fake { followed: vec![item("CA-1", true)], children: vec![item("CA-5", false)], ..Default::default() };
        let run = |plan: Plan, started: &str| {
            let started = at(started);
            let state = db.sync_state(CONNECTION).unwrap();
            let fake = &fake;
            let db = &db;
            async move {
                let pulled = pull(fake, CONNECTION, plan, &state, &[], "2000-01-01T00:00:00Z", started, &WatchSet::default()).await.unwrap();
                store(db, CONNECTION, "me", &pulled, &[], plan, started, "2000-01-01T00:00:00Z").unwrap()
            }
        };

        let first = run(Plan::Full, "2026-09-29T10:00:00Z").await;
        assert_eq!(first.upserted.inserted, 2);
        let state = db.sync_state(CONNECTION).unwrap();
        assert_eq!(state.cursor.as_deref(), Some("2026-09-29T10:00:00Z"));
        assert_eq!(state.full_at.as_deref(), Some("2026-09-29T10:00:00Z"));
        assert_eq!(state.containers_at.as_deref(), Some("2026-09-29T10:00:00Z"));
        assert_eq!(plan(&state, at("2026-09-29T10:05:00Z")), Plan::Since { minutes: 5 + CLOCK_SKEW_MINUTES });

        let second = run(Plan::Since { minutes: 15 }, "2026-09-29T10:05:00Z").await;
        assert!(!second.upserted.any(), "the same items again change nothing");
        let state = db.sync_state(CONNECTION).unwrap();
        assert_eq!(state.cursor.as_deref(), Some("2026-09-29T10:05:00Z"));
        assert_eq!(state.full_at.as_deref(), Some("2026-09-29T10:00:00Z"), "only a full pull refreshes every item");
        assert_eq!(db.events_for_item(&ItemRef { connection_id: CONNECTION.into(), external_id: "CA-1".into(), key: "CA-1".into() }, 10).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn the_first_sync_of_a_connection_stores_events() {
        let db = Db::in_memory().unwrap();
        let fake = Fake { followed: vec![item("CA-1", false)], ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        assert_eq!(db.events("2000-01-01T00:00:00Z").unwrap().len(), 2, "events are stored for the inbox");
    }

    #[tokio::test]
    async fn a_full_sync_prunes_items_nobody_has_refreshed_for_months() {
        let db = Db::in_memory().unwrap();
        db.upsert_items(&[item("CA-9", false)], "2026-01-01T00:00:00Z").unwrap();
        let fake = Fake { followed: vec![item("CA-1", false)], ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        let left = db.items_synced_since(CONNECTION, "", &Visible::All).unwrap();
        assert_eq!(left.iter().map(|i| i.item.key.as_str()).collect::<Vec<_>>(), ["CA-1"]);
    }

    #[tokio::test]
    async fn a_full_sync_prunes_pip_turns_on_the_same_horizon_and_an_incremental_one_does_not() {
        let db = Db::in_memory().unwrap();
        let meta = crate::agent::TurnMeta::default();
        db.begin_pip_turn("workspace", "old", "p", &meta, "done", "2026-01-01T00:00:00.000Z").unwrap();
        db.begin_pip_turn("workspace", "recent", "p", &meta, "done", "2026-09-01T00:00:00.000Z").unwrap();
        let fake = Fake::default();
        let pulled = pull(&fake, CONNECTION, Plan::Since { minutes: 30 }, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Since { minutes: 30 }, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        assert_eq!(db.pip_turns("workspace").unwrap().len(), 2);
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        let left: Vec<String> = db.pip_turns("workspace").unwrap().into_iter().map(|t| t.request_id).collect();
        assert_eq!(left, ["recent"]);
    }

    fn in_container(mut i: WorkItem, container: &str) -> WorkItem {
        i.container.external_id = container.into();
        i
    }

    fn selected(db: &Db, changes: &[WatchChange]) {
        db.set_watch_mode(CONNECTION, WatchMode::Selected, "2026-09-01T00:00:00Z").unwrap();
        db.apply_watch_changes(CONNECTION, changes, "2026-09-01T00:00:00Z").unwrap();
    }

    fn watching(id: &str) -> WatchChange {
        WatchChange { container_id: id.into(), watched: Some(true), ..Default::default() }
    }

    #[tokio::test]
    async fn a_scoped_pull_asks_for_the_watched_set_and_refreshes_only_those_containers() {
        let db = Db::in_memory().unwrap();
        selected(&db, &[watching("CA"), watching("WEB")]);
        let scope = db.watch_set(CONNECTION).unwrap();
        let fake = Fake {
            followed: vec![in_container(item("CA-1", true), "CA"), in_container(item("OTH-1", false), "OTH")],
            children: vec![in_container(item("CA-5", false), "CA"), in_container(item("OTH-5", false), "OTH")],
            ..Default::default()
        };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &scope).await.unwrap();
        let keys = |v: &[WorkItem]| v.iter().map(|i| i.item.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&pulled.tracked), ["CA-1"], "a tracker that returns more can't widen the scope");
        assert_eq!(keys(&pulled.context), ["CA-5"], "children in an unwatched container are not fetched for this one");
        assert_eq!(*fake.calls.lock().unwrap(), ["followed", "children CA-1", "containers_of CA,WEB"]);
        let ContainerScope::Only(asked) = fake.scopes.lock().unwrap()[0].clone() else { panic!("scoped") };
        assert_eq!(asked.iter().map(|w| w.container.external_id.as_str()).collect::<Vec<_>>(), ["CA", "WEB"]);
    }

    #[tokio::test]
    async fn an_empty_watch_set_makes_no_request_for_containers() {
        let fake = Fake::default();
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet { mode: WatchMode::Selected, watches: vec![] }).await.unwrap();
        assert_eq!(pulled.containers.map(|c| c.len()), Some(0));
        assert_eq!(*fake.calls.lock().unwrap(), ["followed"]);
    }

    #[tokio::test]
    async fn refused_and_vanished_containers_are_marked_inaccessible_and_listed_ones_recover() {
        let db = Db::in_memory().unwrap();
        selected(&db, &[watching("CA"), watching("GONE"), watching("OLD")]);
        db.set_inaccessible(CONNECTION, &["CA".to_string()], true).unwrap();
        let scope = db.watch_set(CONNECTION).unwrap();
        let fake = Fake { refuse: vec![ContainerRef { connection_id: CONNECTION.into(), external_id: "OLD".into() }], ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &scope).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        let set = db.watch_set(CONNECTION).unwrap();
        let flag = |id: &str| set.watch(id).unwrap().inaccessible;
        assert_eq!((flag("CA"), flag("GONE"), flag("OLD")), (false, true, true));
        assert!(set.is_watched("OLD"), "still watched, so what is cached stays visible");
    }

    #[tokio::test]
    async fn a_container_unwatched_and_watched_again_is_asked_for_again() {
        let db = Db::in_memory().unwrap();
        selected(&db, &[watching("CA"), watching("WEB")]);
        db.apply_watch_changes(CONNECTION, &[WatchChange { container_id: "WEB".into(), watched: Some(false), ..Default::default() }], "2026-09-28T00:00:00Z").unwrap();
        assert!(!db.watch_set(CONNECTION).unwrap().sync_scope().allows("WEB"));

        db.apply_watch_changes(CONNECTION, &[watching("WEB")], "2026-09-29T00:00:00Z").unwrap();
        assert!(db.watch_set(CONNECTION).unwrap().sync_scope().allows("WEB"));
    }

    #[tokio::test]
    async fn a_full_sync_in_selected_mode_removes_items_of_unwatched_containers_not_refreshed_for_the_grace_period() {
        let db = Db::in_memory().unwrap();
        selected(&db, &[watching("CA")]);
        db.upsert_items(&[in_container(item("OLD-1", false), "OLD")], "2026-09-10T00:00:00Z").unwrap();
        db.upsert_items(&[in_container(item("RECENT-1", false), "RECENT")], "2026-09-25T00:00:00Z").unwrap();
        let scope = db.watch_set(CONNECTION).unwrap();
        let fake = Fake { followed: vec![in_container(item("CA-1", false), "CA")], ..Default::default() };
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &scope).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        let mut left: Vec<String> = db.items_synced_since(CONNECTION, "", &Visible::All).unwrap().into_iter().map(|i| i.item.key).collect();
        left.sort();
        assert_eq!(left, ["CA-1", "RECENT-1"], "unrefreshed for longer than the grace period goes; refreshed this week stays");
    }

    #[tokio::test]
    async fn in_everything_mode_a_full_sync_prunes_only_by_age_as_before() {
        let db = Db::in_memory().unwrap();
        db.upsert_items(&[in_container(item("X-1", false), "X")], "2026-09-10T00:00:00Z").unwrap();
        let fake = Fake::default();
        let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
        store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        assert_eq!(db.items_synced_since(CONNECTION, "", &Visible::All).unwrap().len(), 1);
    }

    #[test]
    fn every_inbox_kind_becomes_a_domain_event() {
        let mut t = sample_ticket();
        t.history[0].items.push(crate::model::HistoryItem { field: "priority".into(), from: None, to: Some("High".into()), to_id: None });
        let events = derive(&t, "me");
        assert_eq!(events.len(), 3);
        let mapped: Vec<Event> = events.iter().filter_map(|e| domain_event(CONNECTION, e)).collect();
        assert_eq!(mapped.iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::StatusChanged, EventKind::FieldChanged, EventKind::CommentAdded]);
        assert_eq!(mapped[0].id, "h:500:status");
        assert_eq!(mapped[2].payload["mention"], true, "a mention stays distinguishable from a plain comment");
        let p = &mapped[1].payload;
        assert_eq!((p["field"].as_str(), p["from"].as_str(), p["to"].as_str()), (Some("Priority"), None, Some("High")));
        assert!(mapped[0].payload.get("mention").is_none());
    }

    #[test]
    fn a_field_payload_keeps_the_values_as_recorded() {
        let mut t = sample_ticket();
        t.history[0].items = vec![
            crate::model::HistoryItem { field: "summary".into(), from: Some("A".into()), to: Some("B → C".into()), to_id: None },
            crate::model::HistoryItem { field: "labels".into(), from: Some("None".into()), to: None, to_id: None },
        ];
        t.comments.clear();
        let payloads: Vec<serde_json::Value> = derive(&t, "me").iter().filter_map(|e| domain_event(CONNECTION, e)).map(|e| e.payload).collect();
        assert_eq!((payloads[0]["from"].as_str(), payloads[0]["to"].as_str()), (Some("A"), Some("B → C")));
        assert_eq!((payloads[1]["from"].as_str(), payloads[1]["to"].as_str()), (Some("None"), None));
    }

    #[test]
    fn field_events_reach_the_item_history_and_the_feed() {
        let db = Db::in_memory().unwrap();
        let mut t = sample_ticket();
        t.history[0].items.push(crate::model::HistoryItem { field: "labels".into(), from: Some("a".into()), to: Some("a b".into()), to_id: None });
        let fake = Fake { followed: vec![crate::tracker::item_from_ticket(&crate::auth::SiteScope { cloud_id: "site".into(), account_id: "me".into() }.connection("Site"), &t).unwrap()], ..Default::default() };
        let run = async {
            let pulled = pull(&fake, CONNECTION, Plan::Full, &SyncState::default(), &[], "h", at(NOW), &WatchSet::default()).await.unwrap();
            store(&db, CONNECTION, "me", &pulled, &[], Plan::Full, at(NOW), "2000-01-01T00:00:00Z").unwrap();
        };
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(run);
        let item = ItemRef { connection_id: CONNECTION.into(), external_id: "CA-1".into(), key: "CA-1".into() };
        let kinds: Vec<EventKind> = db.events_for_item(&item, 10).unwrap().iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&EventKind::FieldChanged));
        let feed = db.feed(CONNECTION, &crate::domain::FeedQuery { kinds: vec![EventKind::FieldChanged], ..Default::default() }, &Visible::All).unwrap();
        assert_eq!(feed.entries.len(), 1);
        assert!(feed.entries[0].unread);
        assert_eq!(feed.entries[0].text, "Labels a → a b");
    }

    #[test]
    fn a_status_event_carries_where_it_moved_from_and_to() {
        let events = derive(&sample_ticket(), "me");
        let moved = domain_event(CONNECTION, &events[0]).unwrap();
        assert_eq!(moved.payload["from"], "In Progress");
        assert_eq!(moved.payload["to"], "In Review");
        assert_eq!(moved.payload["text"], "In Progress → In Review");
    }

    #[test]
    fn scheduled_syncs_wait_for_the_poll_interval() {
        let mut s = Schedule::default();
        let t0 = at(NOW);
        assert!(s.due(t0, Trigger::Timer), "launch catches up at once");
        s.finished(t0, true);
        assert!(!s.due(t0 + Duration::seconds(59), Trigger::Timer));
        assert!(s.due(t0 + Duration::seconds(60), Trigger::Timer));
    }

    #[test]
    fn a_focus_can_sync_sooner_but_not_in_a_burst() {
        let mut s = Schedule::default();
        let t0 = at(NOW);
        s.finished(t0, true);
        assert!(!s.due(t0 + Duration::seconds(5), Trigger::Focus));
        assert!(s.due(t0 + Duration::seconds(15), Trigger::Focus));
    }

    #[test]
    fn failures_back_off_exponentially_up_to_a_ceiling_and_success_resets() {
        let mut s = Schedule::default();
        let mut now = at(NOW);
        let mut waits = Vec::new();
        for _ in 0..8 {
            s.finished(now, false);
            let wait = s.retry_at.unwrap() - now;
            waits.push(wait.num_seconds());
            assert!(!s.due(now + wait - Duration::seconds(1), Trigger::Timer));
            assert!(!s.due(now + wait - Duration::seconds(1), Trigger::Focus));
            now += wait;
        }
        assert_eq!(waits, [60, 120, 240, 480, 900, 900, 900, 900]);
        s.finished(now, true);
        assert!(!s.due(now + Duration::seconds(30), Trigger::Timer));
        assert!(s.due(now + POLL_INTERVAL, Trigger::Timer));
    }

    #[test]
    fn a_failed_forced_retry_keeps_the_longer_deadline() {
        let mut s = Schedule::default();
        let t0 = at(NOW);
        s.finished(t0, false);
        s.defer(t0 + Duration::minutes(40));
        let later = t0 + Duration::minutes(5);
        s.finished(later, false);
        assert!(!s.due(t0 + Duration::minutes(39), Trigger::Timer), "the 40 minute deadline survives a failed manual retry");
        assert!(s.due(t0 + Duration::minutes(40), Trigger::Timer));
        s.finished(t0 + Duration::minutes(41), true);
        assert!(s.due(t0 + Duration::minutes(42), Trigger::Timer), "success clears it");
    }

    #[test]
    fn a_rate_limit_holds_off_for_as_long_as_the_tracker_asked() {
        let mut s = Schedule::default();
        let t0 = at(NOW);
        s.finished(t0, false);
        s.defer(t0 + Duration::minutes(40));
        assert!(!s.due(t0 + Duration::minutes(39), Trigger::Timer));
        assert!(!s.due(t0 + Duration::minutes(39), Trigger::Focus));
        assert!(s.due(t0 + Duration::minutes(40), Trigger::Timer));
        assert!(s.due(t0 + Duration::seconds(1), Trigger::Now), "the person asking still goes through");
        let mut s = Schedule::default();
        s.finished(t0, false);
        s.defer(t0 + Duration::seconds(1));
        assert!(!s.due(t0 + Duration::seconds(59), Trigger::Timer), "never sooner than an ordinary failure");
    }

    #[test]
    fn asking_now_ignores_both_the_interval_and_a_backoff() {
        let mut s = Schedule::default();
        let t0 = at(NOW);
        s.finished(t0, false);
        assert!(!s.due(t0 + Duration::seconds(10), Trigger::Timer));
        assert!(s.due(t0 + Duration::seconds(10), Trigger::Now));
    }
}
