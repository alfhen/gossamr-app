//! A GitHub Project (Projects v2) as a `WorkTracker`. An item is the project item, keyed for life by its node id, so a
//! draft issue that becomes an issue keeps its key. Its issue or pull request shows beside the key. It writes only
//! what you approve (`write.rs`).

mod graphql;
mod write;
pub use write::{no_comments, redacted, unsupported_write};
#[cfg(test)]
pub(crate) mod tests;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use super::{Applied, Connection, ConnectionKind, Followed, Grouping, Move, SearchOptions, TrackerCaps, TransitionModel, WorkTracker};
use crate::auth::CredentialSource;
use crate::domain::{
    Category, Comment, Container, ContainerPage, ContainerQuery, ContainerRef, ContainerScope, ContainerSummary, Doc, Filter, ItemKind, ItemRef,
    Person, PersonRef, ProjectContent, ProjectItem, StatusDef, Transitions, WorkItem, Workflow, Write,
};
use crate::error::{Error, Result};
use crate::model::{self, CachedTicket, Uploaded};
use graphql::{Client, Field, Item, Read};

#[cfg(test)]
use graphql::waiting_for_write;

/// The field whose options are the board's columns, unless the person picks another single-select field.
pub const STATUS_FIELD: &str = "Status";
/// The column of an item with no value in that field.
pub const NO_STATUS: &str = "no-status";
/// How long an item Gossamr made or made an issue is read by itself, not from the paged list, which can lag behind
/// the write.
pub(crate) const SETTLING: Duration = Duration::minutes(2);

/// A new item whose last approval may have made it is looked for before it is sent again, and GitHub may not list it
/// until `SETTLING` has passed since that attempt (the draft's `updated_at`): until then, approving it again waits.
pub(crate) fn hold_retry(draft: &crate::domain::Proposal, now: DateTime<Utc>) -> Result<()> {
    if !matches!(draft.intent, crate::domain::Intent::Create { .. }) || !crate::proposals::attempt_unconfirmed(draft) {
        return Ok(());
    }
    let left = (draft.updated_at + SETTLING - now).num_seconds();
    if left <= 0 {
        return Ok(());
    }
    let wait = match (left + 59) / 60 {
        1 => "a minute".to_string(),
        n => format!("{n} minutes"),
    };
    Err(Error::Proposal(format!(
        "The last approval may have made this on GitHub, and GitHub can take a couple of minutes to list it. Approve again in {wait}, so Gossamr can find it instead of making a second one."
    )))
}

impl Connection {
    /// `ghproject:<owner>/<number>:<login>`, with its own cache file apart from the code host's `github:<login>`. The
    /// id is lower-cased, and `account` keeps the login as typed, because `gh auth token -u` matches it exactly.
    pub fn github_project(owner: &str, number: u64, login: &str, title: &str) -> Self {
        let workspace = format!("{}/{number}", owner.to_ascii_lowercase());
        let id = format!("ghproject:{workspace}:{}", login.to_ascii_lowercase());
        Self { id, kind: ConnectionKind::GithubProject, workspace, account: login.into(), display_name: title.into() }
    }

    /// The project's owner and number, for a GitHub Project connection.
    pub fn project(&self) -> Option<(&str, u64)> {
        let (owner, number) = self.workspace.split_once('/')?;
        Some((owner, number.parse().ok()?))
    }
}

fn category_of(name: &str) -> Category {
    match name.to_lowercase().as_str() {
        "done" | "closed" | "complete" | "completed" | "shipped" => Category::Done,
        "todo" | "to do" | "backlog" | "new" | "triage" | "inbox" => Category::Todo,
        _ => Category::Active,
    }
}

fn no_status() -> StatusDef {
    StatusDef { id: NO_STATUS.into(), name: "No Status".into(), category: Category::Todo }
}

/// The single-select field named `picked`, or Status, case aside.
fn status_field<'a>(fields: &'a [Field], picked: Option<&str>) -> Option<&'a Field> {
    let wanted = picked.unwrap_or(STATUS_FIELD);
    fields.iter().find(|f| f.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(wanted)))
}

fn workflow_of(field: Option<&Field>) -> Workflow {
    let options = field.and_then(|f| f.options.as_deref()).unwrap_or_default();
    let mut statuses = vec![no_status()];
    statuses.extend(options.iter().map(|o| StatusDef { id: o.id.clone(), name: o.name.clone(), category: category_of(&o.name) }));
    Workflow { statuses, transitions: Transitions::Any }
}

/// GitHub logins ignore case, so people are kept lower-cased to match the signed-in login however it was typed.
fn person(connection_id: &str, login: &str) -> PersonRef {
    PersonRef { connection_id: connection_id.into(), account_id: login.to_ascii_lowercase() }
}

fn content_of(kind: &str) -> ProjectContent {
    match kind {
        "DRAFT_ISSUE" => ProjectContent::DraftIssue,
        "ISSUE" => ProjectContent::Issue,
        "PULL_REQUEST" => ProjectContent::PullRequest,
        _ => ProjectContent::Redacted,
    }
}

/// One project item as a work item. A redacted one carries nothing of its content.
fn work_item(connection_id: &str, container: &ContainerRef, field: Option<&Field>, item: Item) -> WorkItem {
    let content_kind = content_of(&item.kind);
    let content = if content_kind == ProjectContent::Redacted { Default::default() } else { item.content.unwrap_or_default() };
    let field_id = field.and_then(|f| f.id.as_deref());
    let mut status = no_status();
    let mut fields = Vec::new();
    for v in item.status.into_iter().chain(item.field_values.nodes) {
        let Some(name) = v.field.as_ref().and_then(|f| f.name.clone()) else { continue };
        if v.option_id.is_some() && v.field.as_ref().and_then(|f| f.id.as_deref()) == field_id {
            if status.id != NO_STATUS {
                continue;
            }
            let option = v.option_id.unwrap_or_default();
            let name = v.name.unwrap_or_default();
            status = StatusDef { category: category_of(&name), id: option, name };
            continue;
        }
        let value = v.name.or(v.text).or(v.title).or(v.date).or(v.number.map(|n| n.to_string()));
        if let Some(value) = value {
            fields.push((name, value));
        }
    }
    let reference = content.repository.as_ref().zip(content.number).map(|(r, n)| format!("{}#{n}", r.name_with_owner));
    let state = match (content.is_draft, content.state.as_deref()) {
        (Some(true), Some("OPEN")) => Some("draft".to_string()),
        (_, s) => s.map(str::to_lowercase),
    };
    let title = if content_kind == ProjectContent::Redacted { "You can't see this item".to_string() } else { content.title.clone().unwrap_or_default() };
    let body = content.body.clone().unwrap_or_default();
    let assignees: Vec<String> = content.assignees.map(|a| a.nodes.into_iter().map(|l| l.login).collect()).unwrap_or_default();
    let author = content.author.or(content.creator).map(|l| l.login);
    let labels: Vec<String> = content.labels.map(|l| l.nodes.into_iter().map(|n| n.name).collect()).unwrap_or_default();
    let created = content.created_at.unwrap_or(item.created_at);
    let updated = content.updated_at.map_or(item.updated_at, |c| c.max(item.updated_at));
    let key = item.id.clone();
    let named = |login: &String| model::Person { account_id: login.clone(), name: login.clone(), avatar_url: None };
    let ticket = CachedTicket {
        key: key.clone(),
        summary: title.clone(),
        issue_type: format!("{content_kind:?}"),
        is_epic: false,
        status: model::Status::from(&status),
        priority: None,
        assignee: assignees.first().map(named),
        reporter: author.as_ref().map(named),
        parent: None,
        description: body.clone(),
        description_doc: None,
        comments: Vec::new(),
        attachments: Vec::new(),
        subtasks: Vec::new(),
        due_date: None,
        updated: updated.to_rfc3339(),
        resolved: None,
        created: Some(created.to_rfc3339()),
        creator: None,
        watching: false,
        history: Vec::new(),
        labels: labels.clone(),
        links: Vec::new(),
    };
    WorkItem {
        item: ItemRef { connection_id: connection_id.into(), external_id: key.clone(), key },
        container: container.clone(),
        kind: ItemKind::Task,
        title,
        body: Doc::from_text(&body, &[]),
        status,
        assignee: assignees.first().map(|a| person(connection_id, a)),
        reporter: author.as_ref().map(|a| person(connection_id, a)),
        priority: None,
        parent: None,
        labels,
        created,
        updated,
        links: Vec::new(),
        comment_count: 0,
        last_commenter: None,
        extra: serde_json::to_value(&ticket).unwrap_or_default(),
        unwatched: false,
        project: Some(ProjectItem { content: content_kind, reference, url: content.url, state, archived: item.is_archived, fields }),
    }
}

/// A read as the tracker's answer: its items, its one container, and what the person must fix.
fn followed_of(connection_id: &str, picked: Option<&str>, read: Read) -> Followed {
    let (owner_number, title) = (container_id(connection_id), read.title.clone());
    let container_ref = ContainerRef { connection_id: connection_id.into(), external_id: owner_number.clone() };
    let field = status_field(&read.fields, picked);
    let missing_field = field.is_none().then(|| {
        let names: Vec<&str> = read.fields.iter().filter_map(|f| f.name.as_deref()).collect();
        let wanted = picked.unwrap_or(STATUS_FIELD);
        if names.is_empty() {
            format!("{title} has no {wanted} field or other single-select field, so every item is in No Status.")
        } else {
            format!("{title} has no {wanted} field. Pick the field that gives the board's columns: {}.", names.join(", "))
        }
    });
    let notices: Vec<String> = read.error.iter().map(|e| format!("GitHub answered part of {title} with an error, so some items may be out of date: {e}")).chain(missing_field).collect();
    let notice = (!notices.is_empty()).then(|| notices.join(" "));
    let container = Container { container_ref: container_ref.clone(), key: owner_number, name: title, workflow: workflow_of(field) };
    let items = read.items.into_iter().map(|i| work_item(connection_id, &container_ref, field, i)).collect();
    Followed { items, inaccessible: Vec::new(), complete: read.complete, kept: read.kept, cut_short: read.cut_short, slow_until: read.slow_until, notice, held: read.held, containers: Some(vec![container]) }
}

/// `<owner>/<number>` of a project connection's id, the id of its one container.
fn container_id(connection_id: &str) -> String {
    connection_id.trim_start_matches("ghproject:").rsplit_once(':').map_or_else(String::new, |(project, _)| project.to_string())
}

/// The latest comments on a project item's issue or pull request, oldest first.
const COMMENTS: &str = r#"query($item: ID!) {
  node(id: $item) { ... on ProjectV2Item { content {
    ... on Issue { comments(last: 100) { nodes { id body createdAt author { login } } } }
    ... on PullRequest { comments(last: 100) { nodes { id body createdAt author { login } } } }
  } } }
}"#;

pub struct GithubProjectTracker {
    client: Client,
    connection: Connection,
    /// The single-select field the person picked for the columns.
    field: Option<String>,
    /// The container the last read saw.
    seen: Mutex<Option<Container>>,
    /// Items this tracker made, or made issues, and when.
    written: Mutex<Vec<(String, DateTime<Utc>)>>,
}

impl GithubProjectTracker {
    pub fn new(http: reqwest::Client, base: &str, credentials: Arc<dyn CredentialSource>, connection: &Connection, field: Option<String>) -> Self {
        Self { client: Client::new(http, base, credentials, &connection.account), connection: connection.clone(), field, seen: Mutex::new(None), written: Mutex::new(Vec::new()) }
    }

    async fn read(&self) -> Result<Followed> {
        let (owner, number) = self.connection.project().ok_or_else(|| Error::Input(format!("{} isn't a GitHub Project.", self.connection.id)))?;
        let read = self.client.read(owner, number, self.field.as_deref().unwrap_or(STATUS_FIELD)).await?;
        let followed = followed_of(&self.connection.id, self.field.as_deref(), read);
        *self.seen.lock().expect("project lock poisoned") = followed.containers.as_ref().and_then(|c| c.first().cloned());
        Ok(followed)
    }

    async fn write(&self, write: &Write, draft: Option<&crate::domain::Proposal>, taken: &[String]) -> Result<Applied> {
        let project = self.connection.project().ok_or_else(|| Error::Input(format!("{} isn't a GitHub Project.", self.connection.id)))?;
        let applied = write::apply(&self.client, project, self.field.as_deref().unwrap_or(STATUS_FIELD), write, draft, taken).await?;
        let made = applied.created.iter().map(|i| i.external_id.clone());
        let converted = match write {
            Write::Convert { item, .. } => Some(item.external_id.clone()),
            _ => None,
        };
        let now = Utc::now();
        self.written.lock().expect("project lock poisoned").extend(made.chain(converted).map(|id| (id, now)));
        Ok(applied)
    }

    /// The items written less than `SETTLING` ago.
    fn written_lately(&self) -> Vec<String> {
        let mut written = self.written.lock().expect("project lock poisoned");
        let since = Utc::now() - SETTLING;
        written.retain(|(_, at)| *at > since);
        written.iter().map(|(id, _)| id.clone()).collect()
    }

    async fn container(&self) -> Result<Container> {
        if let Some(seen) = self.seen.lock().expect("project lock poisoned").clone() {
            return Ok(seen);
        }
        self.read().await?.containers.and_then(|c| c.into_iter().next()).ok_or_else(|| Error::Api { status: 404, message: "no project".into() })
    }
}

fn read_only<T>() -> Result<T> {
    Err(Error::Proposal("A GitHub Project takes no files.".into()))
}

fn unsupported<T>(what: &str) -> Result<T> {
    Err(Error::Api { status: 501, message: format!("a GitHub Project has no {what}") })
}

#[async_trait]
impl WorkTracker for GithubProjectTracker {
    fn capabilities(&self) -> TrackerCaps {
        TrackerCaps { subtasks: false, mentions: false, attachments: false, transitions: TransitionModel::Any, grouping: Grouping::None, custom_workflows: false, edit_text: false }
    }

    async fn search(&self, _: &Filter, _: &SearchOptions) -> Result<Vec<WorkItem>> {
        unsupported("search")
    }

    async fn search_native(&self, _: &str, _: &SearchOptions) -> Result<Vec<WorkItem>> {
        unsupported("query language")
    }

    /// Every item of the project, whatever the window: Projects can't say what changed since a time.
    async fn followed(&self, _: u32, _: &ContainerScope, _: &SearchOptions) -> Result<Followed> {
        self.read().await
    }

    async fn children(&self, _: &[ItemRef], _: &SearchOptions) -> Result<Vec<WorkItem>> {
        Ok(Vec::new())
    }

    /// The list may not show these yet, or show them as they were.
    fn settling(&self) -> Vec<String> {
        self.written_lately()
    }

    async fn item(&self, item: &ItemRef, _: &str) -> Result<WorkItem> {
        if self.written_lately().contains(&item.external_id) {
            let project = self.connection.project().ok_or_else(|| Error::Input(format!("{} isn't a GitHub Project.", self.connection.id)))?;
            let Some((found, fields)) = self.client.item(project, &item.external_id, self.field.as_deref().unwrap_or(STATUS_FIELD)).await? else {
                return Err(Error::Api { status: 404, message: format!("{} is no longer in the project", item.key) });
            };
            let container = ContainerRef { connection_id: self.connection.id.clone(), external_id: container_id(&self.connection.id) };
            return Ok(work_item(&self.connection.id, &container, status_field(&fields, self.field.as_deref()), found));
        }
        let read = self.read().await?;
        let complete = read.complete && !read.kept.contains(&item.external_id);
        match read.items.into_iter().find(|i| i.item == *item) {
            Some(found) => Ok(found),
            // Only a read that reached every page may say the item is gone; a 404 makes Core forget it.
            None if complete => Err(Error::Api { status: 404, message: format!("{} is no longer in the project", item.key) }),
            None => Err(Error::Api { status: 503, message: "Gossamr couldn't read the whole project just now. It tries again at the next sync.".into() }),
        }
    }

    async fn containers(&self) -> Result<Vec<Container>> {
        Ok(vec![self.container().await?])
    }

    async fn list_containers(&self, _: &ContainerQuery) -> Result<ContainerPage> {
        let c = self.container().await?;
        let summary = ContainerSummary { container_ref: c.container_ref, key: c.key, name: c.name, kind: None, archived: false, last_active: None, item_hint: None };
        Ok(ContainerPage { containers: vec![summary], next: None })
    }

    async fn containers_of(&self, refs: &[ContainerRef]) -> Result<Vec<Container>> {
        let c = self.container().await?;
        Ok(refs.contains(&c.container_ref).then_some(c).into_iter().collect())
    }

    async fn workflow(&self, _: &ContainerRef) -> Result<Workflow> {
        Ok(self.container().await?.workflow)
    }

    /// The comments on the item's issue or pull request, read live. A draft issue and a redacted item have none.
    async fn comments(&self, item: &ItemRef) -> Result<Vec<Comment>> {
        let data = self.client.post(COMMENTS, serde_json::json!({ "item": item.external_id })).await?;
        let nodes = data["node"]["content"]["comments"]["nodes"].as_array().cloned().unwrap_or_default();
        Ok(nodes
            .into_iter()
            .filter_map(|c| {
                let created = c["createdAt"].as_str()?.parse().ok()?;
                // A deleted account answers with no author; GitHub shows it as "ghost".
                let login = c["author"]["login"].as_str().unwrap_or("ghost");
                let body = c["body"].as_str().unwrap_or_default();
                Some(Comment { id: c["id"].as_str()?.into(), author: person(&self.connection.id, login), body: Doc::from_text(body, &[]), created, mentions: Vec::new() })
            })
            .collect())
    }

    async fn transitions(&self, _: &ItemRef) -> Result<Vec<Move>> {
        Ok(Vec::new())
    }

    async fn people(&self, _: &ItemRef, _: &str) -> Result<Vec<Person>> {
        Ok(Vec::new())
    }

    async fn apply_with_files(&self, write: &Write, files: &[Uploaded]) -> Result<Applied> {
        if !files.is_empty() {
            return Err(Error::Proposal("A GitHub Project takes no files.".into()));
        }
        self.write(write, None, &[]).await
    }

    async fn apply_draft(&self, write: &Write, draft: &crate::domain::Proposal, taken: &[String]) -> Result<Applied> {
        self.write(write, Some(draft), taken).await
    }

    async fn attach(&self, _: &ItemRef, _: &str, _: &str, _: Vec<u8>) -> Result<Uploaded> {
        read_only()
    }

    async fn attachment_limit(&self) -> Result<Option<u64>> {
        Ok(None)
    }

    async fn media_id(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }

    async fn download(&self, _: &str) -> Result<(String, Vec<u8>)> {
        unsupported("attachments")
    }
}

