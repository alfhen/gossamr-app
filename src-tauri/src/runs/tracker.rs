//! Tells the person when a run needs them. A run's state is what its harness session's events say (`link`,
//! `consumer`); this looks at what waits on the person every few seconds and sends the notifications that are due.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use super::notices::{stuck_runs, Key, Need, Outgoing, Settings as NoticeSettings, Waiting, GENERAL};
use super::redact::redact;
use super::service::RunService;
use crate::db::connection_of;
use crate::domain::workstream::{passes_on, PipAsk};
use crate::domain::{Intent, Origin, ProposalQuery, ProposalState, Run, RunEvent, RunQuery, RunState, StateKind};
use crate::notify::Notice;

pub const POLL_BUSY: Duration = Duration::from_secs(4);
pub const POLL_IDLE: Duration = Duration::from_secs(30);
/// Focusing the window this soon after a notification opens the run it was about.
pub const OPEN_WINDOW: Duration = Duration::from_secs(30);

pub(crate) const NEEDS_KEPT: usize = 500;
/// How much of a question a notification says: the rest waits in Needs you.
const NOTICE_KEPT: usize = 200;
pub(super) const RESULT_KEPT: usize = 20_000;

/// Why a run is worth interrupting for. Being quiet is not one of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    Needs,
    Done,
    Failed,
}

pub trait RunNotifier: Send + Sync {
    /// A run's news, one call per event. Whatever listens for it (the supervisor) hears everything; the system
    /// notifications are chosen apart (`announce`).
    fn notify(&self, run: &Run, why: Attention);

    /// A run stopped, by whoever stopped it. Only Pip's waker hears it: a stop is no news for a system notification.
    fn stopped(&self, _run: &Run) {}

    /// A system notification the person should get (`notices::Board`). Whether it was delivered: a notice that wasn't
    /// is offered again at the next poll. A notifier with nothing to show has delivered it.
    fn announce(&self, _notice: &Outgoing) -> bool {
        true
    }

    /// Whether the person is looking at the app, so a notification would only repeat what they can see.
    fn watching(&self) -> bool {
        false
    }
}

pub struct NoNotices;

impl RunNotifier for NoNotices {
    fn notify(&self, _run: &Run, _why: Attention) {}
}

fn topic(run: &Run) -> &str {
    run.item.as_ref().map_or_else(|| run.spec.repo.as_str(), |i| i.key.as_str())
}

pub fn notice_text(run: &Run, why: Attention) -> Notice {
    let topic = topic(run);
    match why {
        Attention::Needs => {
            let body = match run.state {
                RunState::NeedsPermission => "Claude wants to run a command".to_owned(),
                RunState::SystemBlocked => "Claude needs you to sign in".to_owned(),
                _ => run.needs.as_deref().map_or_else(|| "It is waiting for you".to_owned(), |n| super::consumer::cut_at_word(n, NOTICE_KEPT)),
            };
            Notice { title: format!("{topic} needs you"), body }
        }
        Attention::Done => Notice { title: format!("{topic} finished"), body: "Open it to see what it found".into() },
        Attention::Failed => Notice { title: format!("{topic} couldn't start"), body: run.error.clone().unwrap_or_else(|| "Something went wrong".into()) },
    }
}

/// The run a notification was about, for a short while. The notification plugin has no click handler on desktop, so
/// the window gaining focus soon afterwards is the click.
#[derive(Default)]
pub struct OpenOnFocus {
    pending: Mutex<Option<(String, Instant)>>,
}

impl OpenOnFocus {
    pub fn record(&self, run_id: &str, at: Instant) {
        *self.pending.lock().expect("pending run lock poisoned") = Some((run_id.to_owned(), at));
    }

    /// The run to open, once: later calls and calls after the window give nothing.
    pub fn take(&self, now: Instant) -> Option<String> {
        let (run_id, at) = self.pending.lock().expect("pending run lock poisoned").take()?;
        (now.saturating_duration_since(at) <= OPEN_WINDOW).then_some(run_id)
    }
}

fn cut(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// A run's final answer, redacted and within `RESULT_KEPT`, with the sections drafts are made from kept whole.
pub(super) fn cleaned_answer(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| super::result::keep_within(&redact(s), RESULT_KEPT))
}

pub struct Polled {
    /// Some run is under way, so the next look should be soon.
    pub busy: bool,
}

impl RunService {
    /// Sends the notifications that are due, and says whether a run is under way or waits for a slot, so the next look
    /// should be soon.
    pub async fn poll(&self) -> Polled {
        self.poll_at(Utc::now()).await
    }

    pub async fn poll_at(&self, now: DateTime<Utc>) -> Polled {
        self.announce_notices(now).await;
        let unfinished = self.core.runs_list(&RunQuery { states: Some(RunState::UNFINISHED.to_vec()), ..RunQuery::default() }).await.unwrap_or_default();
        Polled { busy: unfinished.iter().any(|r| r.state != RunState::Queued || r.slot_wait_since.is_some()) }
    }

    /// Tells the notifier a run's news. A need is found by `announce_notices` from what waits, not from this call.
    pub(super) fn notify_run(&self, run: &Run, why: Attention) {
        self.notifier.notify(run, why);
    }

    /// Looks at everything that waits on the person and sends the system notifications that are due (`notices`).
    pub(super) async fn announce_notices(&self, now: DateTime<Utc>) {
        let settings = self.settings();
        let settings = NoticeSettings { mode: settings.notifications };
        let asking = [RunState::NeedsAnswer, RunState::NeedsPermission, RunState::SystemBlocked];
        let Ok(runs) = self.core.runs_list(&RunQuery { states: Some(asking.to_vec()), ..RunQuery::default() }).await else { return };
        let Ok(drafts) = self.core.proposals(&ProposalQuery { states: Some(vec![StateKind::Pending]), ..ProposalQuery::default() }).await else { return };
        let drafts: Vec<_> = drafts.into_iter().filter(|p| p.state == ProposalState::Pending && p.superseded_by.is_none() && !matches!(&p.intent, Intent::StartRun { .. } | Intent::FollowUp { .. } | Intent::RunAnswer { .. })).collect();
        // The open workstreams give names, run labels and pauses; the closed ones are only told apart by id,
        // so what belongs to one is skipped without loading it. Each connection is asked for its own.
        let scopes = self.core.scopes().await;
        if scopes.is_empty() {
            return;
        }
        let (mut views, mut closed_ids) = (Vec::new(), HashSet::new());
        for scope in &scopes {
            views.extend(self.core.workstreams(scope, false).await.unwrap_or_default());
            closed_ids.extend(self.core.closed_workstream_ids(scope).await.unwrap_or_default());
        }
        // The connection each item belongs to, because which items were announced is kept in that connection's cache.
        let mut owners: HashMap<String, String> = HashMap::new();
        let view_of = |id: &str| views.iter().find(|v| v.workstream.id == id);
        // What belongs to a closed workstream counts under General, as `needs()` in `src/lib/needs.ts` files it.
        let place = |id: &Option<String>| id.clone().filter(|id| !closed_ids.contains(id));
        let label_of = |id: &str, ws: &Option<String>| ws.as_deref().and_then(view_of).and_then(|v| v.labels.iter().find(|(run, _)| run == id)).map(|(_, l)| l.clone());
        let mut needs: BTreeMap<Key, Vec<Need>> = BTreeMap::new();
        // A run's question, permission prompt or sign-in. The state is in the key: a run that asks again another way is new.
        for run in &runs {
            let ws = place(&run.spec.workstream);
            let name = label_of(&run.id, &ws).unwrap_or_else(|| topic(run).to_owned());
            let what = match run.state {
                RunState::NeedsPermission => format!("{name} wants to run a command"),
                RunState::SystemBlocked => format!("{name} needs you to sign in"),
                _ => match run.needs.as_deref().map(|n| cut(&n.split_whitespace().collect::<Vec<_>>().join(" "), 100)).filter(|n| !n.is_empty()) {
                    Some(question) => format!("{name} asks: {question}"),
                    None => format!("{name} has a question"),
                },
            };
            // The need itself is in the key, so a second request in the same state is a new item, announced once.
            let key = format!("run:{}:{:?}:{}", run.id, run.state, need_digest(run.needs.as_deref()));
            owners.insert(key.clone(), run.connection_id.clone());
            needs.entry(ws).or_default().push(Need { key, run_id: Some(run.id.clone()), what, since: run.last_progress_at });
        }
        // A failure is stuck until dealt with, but only the latest run of its kind on its ticket.
        let Ok(all) = self.core.runs_list(&RunQuery::default()).await else { return };
        for run in stuck_runs(&all, now) {
            let ws = place(&run.spec.workstream);
            let name = label_of(&run.id, &ws).unwrap_or_else(|| topic(run).to_owned());
            let what = format!("{name} failed");
            owners.insert(format!("run:{}:failed", run.id), run.connection_id.clone());
            needs.entry(ws).or_default().push(Need { key: format!("run:{}:failed", run.id), run_id: Some(run.id.clone()), what, since: run.ended_at.unwrap_or(run.last_progress_at) });
        }
        // A paused workstream waits to be resumed.
        for v in &views {
            if v.workstream.paused_reason.is_some() {
                owners.insert(format!("paused:{}", v.workstream.id), v.workstream.connection_id.clone());
                needs.entry(Some(v.workstream.id.clone())).or_default().push(Need { key: format!("paused:{}", v.workstream.id), run_id: None, what: "It is paused until you resume it".to_owned(), since: v.workstream.created_at });
            }
        }
        // A question Pip asked the person, unless it passes on the question of a run in that workstream, which is told already.
        for v in &views {
            let passed_on = |ask: &PipAsk| runs.iter().any(|r| r.state == RunState::NeedsAnswer && place(&r.spec.workstream).as_deref() == Some(v.workstream.id.as_str()) && passes_on(ask, r.last_progress_at));
            if let Some(ask) = v.pip_ask.as_ref().filter(|ask| !passed_on(ask)) {
                owners.insert(format!("pip-ask:{}:{}", v.workstream.id, ask.at.timestamp_micros()), v.workstream.connection_id.clone());
                let what = format!("Pip asks: {}", cut(&ask.question.split_whitespace().collect::<Vec<_>>().join(" "), 100));
                needs.entry(Some(v.workstream.id.clone())).or_default().push(Need { key: format!("pip-ask:{}:{}", v.workstream.id, ask.at.timestamp_micros()), run_id: None, what, since: ask.at });
            }
        }
        // Every pending draft waits for approval.
        for draft in &drafts {
            let workstream = place(&draft.workstream().map(str::to_owned));
            let from = match &draft.origin {
                Origin::Run { run_id, .. } => Some(run_id.clone()),
                _ => None,
            };
            let what = match &draft.intent {
                Intent::Rewrite { .. } => "A description update waits for your approval".to_owned(),
                _ => match from.as_deref().and_then(|id| label_of(id, &workstream)) {
                    Some(name) => format!("{name} left a draft for you"),
                    None => "A draft waits for your approval".to_owned(),
                },
            };
            owners.insert(format!("draft:{}", draft.id), connection_of(draft));
            needs.entry(workstream).or_default().push(Need { key: format!("draft:{}", draft.id), run_id: from, what, since: draft.created_at });
        }
        let waiting: Vec<Waiting> = needs.into_iter().map(|(key, needs)| Waiting { key, needs }).collect();
        let name_of = |key: &Key| match key.as_deref() {
            None => GENERAL.to_owned(),
            Some(id) => view_of(id).map(|v| v.workstream.item_key.clone().unwrap_or_else(|| v.workstream.title.clone())).unwrap_or_else(|| "A workstream".to_owned()),
        };
        // A notice counts as told only once it is delivered, so one that fails is offered again at the next poll. What was
        // told is kept, so a restart announces only what is new since.
        let watching = self.notifier.watching();
        if !self.notices.lock().expect("notices lock poisoned").restored() {
            let mut record: Option<BTreeSet<String>> = None;
            for scope in &scopes {
                if let Some(kept) = self.core.announced_needs(scope).await.unwrap_or_default() {
                    record.get_or_insert_with(BTreeSet::new).extend(kept);
                }
            }
            self.notices.lock().expect("notices lock poisoned").restore(record, &waiting);
        }
        let (before, after) = {
            let mut board = self.notices.lock().expect("notices lock poisoned");
            let before = board.seen().clone();
            board.tick(&settings, watching, &waiting, &name_of, &mut |notice| self.notifier.announce(notice));
            (before, board.seen().clone())
        };
        if before != after {
            // A key owned by no Jira scope (a review draft with no ticket goes by the code host) is kept with the primary.
            let home = self.core.primary().await.map_or_else(|_| scopes[0].connection_id.clone(), |p| p.scope.connection_id);
            let home_of = |key: &String| owners.get(key).filter(|owner| scopes.iter().any(|s| &s.connection_id == *owner)).cloned().unwrap_or_else(|| home.clone());
            for scope in &scopes {
                let mine: BTreeSet<String> = after.iter().filter(|key| home_of(key) == scope.connection_id).cloned().collect();
                if let Err(e) = self.core.remember_announced_needs(scope, &mine).await {
                    eprintln!("couldn't keep which items were announced: {e}");
                }
            }
        }
    }

    pub async fn events(&self, run_id: &str) -> crate::error::Result<Vec<RunEvent>> {
        self.core.run_events(run_id).await
    }
}

/// A short stable digest of what a run waits on, for a need's key.
fn need_digest(needs: Option<&str>) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(needs.unwrap_or_default().as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
