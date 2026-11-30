//! The project tracker against a fake GraphQL server answering in the shape of GitHub's recorded Projects v2 answers.
//! Every owner, login, repository and id here is made up.

use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::{json, Value};

use super::*;
use crate::codehost::github::testserver::{serve, Reply, Server};
use crate::db::{Db, SyncState};
use crate::domain::{Visible, WatchSet};
use crate::sync::{self, Plan, Schedule, Trigger};

pub(crate) const OWNER: &str = "acme";
pub(crate) const LOGIN: &str = "ann";
pub(crate) const RESET: &str = "2026-11-30T13:00:00Z";

fn status(option: &str, name: &str) -> Value {
    json!({ "optionId": option, "name": name, "field": { "id": "PVTSSF_status", "name": "Status" } })
}

fn values(status_value: Option<Value>) -> Value {
    let mut nodes = vec![json!({}), json!({ "text": "Small", "field": { "id": "PVTF_size", "name": "Size" } })];
    nodes.extend(status_value);
    json!({ "nodes": nodes })
}

pub(crate) fn draft(id: &str, title: &str, status_value: Option<Value>) -> Value {
    json!({
        "id": id, "type": "DRAFT_ISSUE", "isArchived": false, "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-21T09:00:00Z",
        "fieldValues": values(status_value),
        "content": { "title": title, "body": "Plan it", "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-21T09:00:00Z", "creator": { "login": LOGIN }, "assignees": { "nodes": [] } }
    })
}

fn content_item(kind: &str, id: &str, number: u64, state: &str, is_draft: bool, status_value: Option<Value>) -> Value {
    let path = if kind == "ISSUE" { "issues" } else { "pull" };
    json!({
        "id": id, "type": kind, "isArchived": false, "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-22T09:00:00Z",
        "fieldValues": values(status_value),
        "content": {
            "title": format!("Thing {number}"), "body": "Do it", "url": format!("https://github.com/acme/shop/{path}/{number}"), "number": number, "state": state,
            "isDraft": is_draft, "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-23T09:00:00Z", "repository": { "nameWithOwner": "acme/shop" },
            "author": { "login": "sam" }, "assignees": { "nodes": [{ "login": LOGIN }] }, "labels": { "nodes": [{ "name": "bug" }] }
        }
    })
}

pub(crate) fn issue(id: &str, number: u64, status_value: Option<Value>) -> Value {
    let mut i = content_item("ISSUE", id, number, "OPEN", false, status_value);
    i["content"].as_object_mut().unwrap().remove("isDraft");
    i
}

fn pull(id: &str, number: u64, state: &str, is_draft: bool) -> Value {
    content_item("PULL_REQUEST", id, number, state, is_draft, Some(status("opt_done", "Done")))
}

fn redacted(id: &str) -> Value {
    json!({ "id": id, "type": "REDACTED", "isArchived": false, "createdAt": "2026-11-20T09:00:00Z", "updatedAt": "2026-11-20T09:00:00Z", "fieldValues": { "nodes": [] }, "content": null })
}

fn archived(mut item: Value) -> Value {
    item["isArchived"] = json!(true);
    item
}

pub(crate) fn todo() -> Option<Value> {
    Some(status("opt_todo", "Todo"))
}

fn status_field() -> Value {
    json!({ "id": "PVTSSF_status", "name": "Status", "options": [{ "id": "opt_todo", "name": "Todo" }, { "id": "opt_doing", "name": "In Progress" }, { "id": "opt_done", "name": "Done" }] })
}

/// One page of the project's items, as GitHub answers the query.
pub(crate) fn page_with(fields: Vec<Value>, items: Vec<Value>, next: Option<&str>, remaining: u64) -> String {
    let fields: Vec<Value> = std::iter::once(json!({})).chain(fields).collect();
    json!({
        "data": {
            "rateLimit": { "cost": 5, "limit": 5000, "remaining": remaining, "resetAt": RESET },
            "repositoryOwner": { "projectV2": {
                "title": "Roadmap", "url": "https://github.com/orgs/acme/projects/7",
                "fields": { "nodes": fields },
                "items": { "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next }, "nodes": items }
            } }
        }
    })
    .to_string()
}

pub(crate) fn page(items: Vec<Value>, next: Option<&str>) -> String {
    page_with(vec![status_field(), json!({ "id": "PVTSSF_size2", "name": "Priority", "options": [{ "id": "p1", "name": "P1" }] })], items, next, 4000)
}

pub(crate) fn answer(body: &str, scopes: &str) -> Reply {
    Reply::ok(body).header("x-oauth-scopes", scopes)
}

/// The tracker the app would build for `connection`, on GitHub itself.
pub(crate) fn real_tracker(http: reqwest::Client, credentials: Arc<dyn crate::auth::CredentialSource>, connection: &Connection) -> Arc<dyn WorkTracker> {
    Arc::new(GithubProjectTracker::new(http, crate::codehost::github::API_BASE, credentials, connection, None))
}

pub(crate) fn waiting(login: &str) -> String {
    waiting_for_write(login)
}

/// A tracker for `connection` that reads from `base` with `token`, as the registry would build one.
pub(crate) fn tracker_for(base: &str, token: &'static str, connection: &Connection) -> Arc<dyn WorkTracker> {
    Arc::new(GithubProjectTracker::new(reqwest::Client::new(), base, Arc::new(crate::auth::FixedToken(token)), connection, None))
}

pub(crate) fn tracker_on(server: &Server, token: &'static str, field: Option<&str>) -> GithubProjectTracker {
    let connection = Connection::github_project(OWNER, 7, LOGIN, "Roadmap");
    GithubProjectTracker::new(reqwest::Client::new(), &server.base, Arc::new(crate::auth::FixedToken(token)), &connection, field.map(String::from))
}

async fn served(replies: Vec<Reply>) -> (Server, GithubProjectTracker) {
    let server = serve(vec![("POST /graphql", replies)]).await;
    let tracker = tracker_on(&server, "gho_test", None);
    (server, tracker)
}

fn connection_id() -> String {
    Connection::github_project(OWNER, 7, LOGIN, "").id
}

async fn sync_into(db: &Db, tracker: &GithubProjectTracker) -> crate::sync::Pulled {
    let pulled = sync::pull(tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &WatchSet::default()).await.unwrap();
    sync::store(db, &connection_id(), LOGIN, &pulled, Plan::Full, Utc::now(), "2000-01-01T00:00:00Z").unwrap();
    pulled
}

fn cached(db: &Db) -> Vec<WorkItem> {
    let mut items = db.items_synced_since(&connection_id(), "", &Visible::All).unwrap();
    items.sort_by(|a, b| a.item.key.cmp(&b.item.key));
    items
}

fn requests(server: &Server) -> Vec<Value> {
    server.seen.lock().unwrap().iter().map(|s| serde_json::from_str(&s.body).unwrap()).collect()
}

#[tokio::test]
async fn every_item_kind_syncs_into_the_cache_and_a_redacted_one_carries_no_content() {
    let first = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, Some(status("opt_doing", "In Progress")))], Some("cursor1"));
    let second = page(vec![pull("PVTI_c", 13, "OPEN", false), redacted("PVTI_d")], None);
    let (server, tracker) = served(vec![answer(&first, "repo, read:project"), answer(&second, "repo, read:project")]).await;
    let db = Db::in_memory().unwrap();
    sync_into(&db, &tracker).await;

    let items = cached(&db);
    let kinds: Vec<_> = items.iter().map(|i| (i.item.key.as_str(), i.project.as_ref().unwrap().content)).collect();
    assert_eq!(kinds, [("PVTI_a", ProjectContent::DraftIssue), ("PVTI_b", ProjectContent::Issue), ("PVTI_c", ProjectContent::PullRequest), ("PVTI_d", ProjectContent::Redacted)]);
    assert!(items.iter().all(|i| i.item.external_id == i.item.key), "the node id is the item's id and its key");
    let issue = &items[1];
    assert_eq!((issue.title.as_str(), issue.status.name.as_str()), ("Thing 12", "In Progress"));
    assert_eq!(issue.project.as_ref().unwrap().reference.as_deref(), Some("acme/shop#12"), "shown beside the key");
    assert_eq!(issue.project.as_ref().unwrap().fields, [("Size".to_string(), "Small".to_string())]);
    assert_eq!(issue.assignee.as_ref().unwrap().account_id, LOGIN);
    let hidden = &items[3];
    assert_eq!((hidden.title.as_str(), hidden.body.plain_text().as_str(), hidden.status.id.as_str()), ("You can't see this item", "", NO_STATUS));
    assert!(hidden.assignee.is_none() && hidden.labels.is_empty() && hidden.project.as_ref().unwrap().reference.is_none());

    let asked = requests(&server);
    assert_eq!((asked[0]["variables"]["after"].clone(), asked[1]["variables"]["after"].clone()), (Value::Null, json!("cursor1")));
    assert!(asked[0]["query"].as_str().unwrap().contains("archivedStates: [ARCHIVED, NOT_ARCHIVED]"));
    let columns: Vec<String> = db.containers(&connection_id()).unwrap()[0].workflow.statuses.iter().map(|s| s.name.clone()).collect();
    assert_eq!(columns, ["No Status", "Todo", "In Progress", "Done"]);
}

#[tokio::test]
async fn a_read_cut_short_by_the_points_budget_removes_no_item_and_waits_for_the_reset() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let low = page_with(vec![status_field()], vec![draft("PVTI_a", "Sketch", todo())], Some("cursor1"), 900);
    let (server, tracker) = served(vec![answer(&low, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert_eq!(server.seen.lock().unwrap().len(), 1, "no page past the reserve");
    assert!(!pulled.complete);
    assert_eq!(pulled.slow_until.map(|t| t.to_rfc3339()), Some("2026-11-30T13:00:00+00:00".into()));
    assert_eq!(cached(&db).len(), 2, "the item the read didn't reach stays");
}

#[tokio::test]
async fn an_item_taken_out_of_the_project_leaves_the_cache_and_an_archived_one_shows_archived() {
    let db = Db::in_memory().unwrap();
    let before = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let after = page(vec![archived(issue("PVTI_b", 12, todo()))], None);
    let (_s, tracker) = served(vec![answer(&before, "read:project"), answer(&after, "read:project")]).await;
    sync_into(&db, &tracker).await;
    sync_into(&db, &tracker).await;
    let items = cached(&db);
    assert_eq!(items.iter().map(|i| i.item.key.as_str()).collect::<Vec<_>>(), ["PVTI_b"]);
    assert!(items[0].project.as_ref().unwrap().archived);
}

#[tokio::test]
async fn a_project_item_that_is_also_a_pull_request_shows_once_with_github_s_state_on_it() {
    let db = Db::in_memory().unwrap();
    let body = page(vec![pull("PVTI_c", 13, "MERGED", false), pull("PVTI_e", 14, "OPEN", true)], None);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    sync_into(&db, &tracker).await;
    let items = cached(&db);
    let shown: Vec<_> = items.iter().map(|i| (i.project.as_ref().unwrap().reference.clone().unwrap(), i.project.as_ref().unwrap().state.clone().unwrap())).collect();
    assert_eq!(shown, [("acme/shop#13".to_string(), "merged".to_string()), ("acme/shop#14".to_string(), "draft".to_string())]);
}

#[tokio::test]
async fn a_token_with_neither_scope_is_refused_naming_the_login_and_read_project_alone_reads_but_holds_drafts() {
    let body = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (_s, tracker) = served(vec![answer(&body, "repo, read:org")]).await;
    let e = tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap_err().to_string();
    assert_eq!(e, "ann can't read GitHub Projects yet. Run `gh auth switch -u ann`, then `gh auth refresh -s project`, in Terminal.");

    let refused = json!({ "data": null, "errors": [{ "type": "INSUFFICIENT_SCOPES", "message": "Your token has not been granted the required scopes" }] }).to_string();
    let server = serve(vec![("POST /graphql", vec![Reply::ok(&refused)])]).await;
    let e = tracker_on(&server, "ghp_exported", None).followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("for ann wasn't made by gh"), "{e}");

    let (_s, tracker) = served(vec![answer(&body, "repo, read:project")]).await;
    let read = tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap();
    assert_eq!(read.items.len(), 1);
    assert_eq!(read.held.as_deref(), Some(waiting_for_write(LOGIN).as_str()));
    let (_s, tracker) = served(vec![answer(&body, "project")]).await;
    assert!(tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap().held.is_none());
}

#[tokio::test]
async fn a_project_with_no_status_field_asks_for_one_and_an_item_with_no_value_is_in_no_status() {
    let db = Db::in_memory().unwrap();
    let priority = json!({ "id": "PVTSSF_p", "name": "Priority", "options": [{ "id": "p1", "name": "P1" }] });
    let body = page_with(vec![priority], vec![draft("PVTI_a", "Sketch", None)], None, 4000);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert_eq!(pulled.notice.as_deref(), Some("Roadmap has no Status field. Pick the field that gives the board's columns: Priority."));
    assert_eq!(cached(&db)[0].status.id, NO_STATUS);

    let body = page(vec![draft("PVTI_a", "Sketch", None)], None);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(pulled.notice.is_none());
    assert_eq!(cached(&db)[0].status.name, "No Status");

    let picked = page_with(vec![json!({ "id": "PVTSSF_p", "name": "Priority", "options": [{ "id": "p1", "name": "P1" }] })], vec![draft("PVTI_a", "Sketch", Some(json!({ "optionId": "p1", "name": "P1", "field": { "id": "PVTSSF_p", "name": "Priority" } })))], None, 4000);
    let server = serve(vec![("POST /graphql", vec![answer(&picked, "read:project")])]).await;
    sync_into(&db, &tracker_on(&server, "gho_test", Some("priority"))).await;
    assert_eq!(cached(&db)[0].status.name, "P1", "a picked field gives the columns");
}

#[tokio::test]
async fn a_read_near_the_points_budget_slows_the_next_sync() {
    let body = page_with(vec![status_field()], vec![draft("PVTI_a", "Sketch", todo())], None, 2000);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let read = tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap();
    let until = read.slow_until.expect("slower below half the points");
    assert!(read.complete, "it still read everything");
    let mut schedule = Schedule::default();
    let now = Utc::now();
    schedule.finished(now, true);
    schedule.defer(until);
    assert!(!schedule.due(now + Duration::minutes(5), Trigger::Timer));
    assert!(schedule.due(now + Duration::minutes(11), Trigger::Timer));

    let plenty = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (_s, tracker) = served(vec![answer(&plenty, "read:project")]).await;
    assert!(tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap().slow_until.is_none());
}

#[tokio::test]
async fn nothing_is_written_to_github() {
    let body = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (server, tracker) = served(vec![answer(&body, "project")]).await;
    let db = Db::in_memory().unwrap();
    sync_into(&db, &tracker).await;
    let item = cached(&db).remove(0).item;
    let write = Write::Transition { item: item.clone(), to: "opt_done".into() };
    assert!(tracker.apply(&write).await.is_err());
    tracker.item(&item, "").await.unwrap();
    let seen = server.seen.lock().unwrap().clone();
    assert!(seen.len() >= 2);
    for s in seen {
        assert_eq!((s.method.as_str(), s.target.as_str()), ("POST", "/graphql"));
        let query = serde_json::from_str::<Value>(&s.body).unwrap()["query"].as_str().unwrap().to_string();
        assert!(query.starts_with("query(") && !query.contains("mutation"), "{query}");
    }
}
