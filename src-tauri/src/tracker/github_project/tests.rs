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
pub(crate) const NO_STATUS_ID: &str = NO_STATUS;
pub(crate) const RESET: &str = "2026-11-30T13:00:00Z";

pub(crate) fn status(option: &str, name: &str) -> Value {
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

pub(crate) fn redacted(id: &str) -> Value {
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
pub(crate) fn tracker_for(base: &str, token: &'static str, connection: &Connection, field: Option<String>) -> Arc<dyn WorkTracker> {
    Arc::new(GithubProjectTracker::new(reqwest::Client::new(), base, Arc::new(crate::auth::FixedToken(token)), connection, field))
}

pub(crate) fn tracker_on(server: &Server, token: &'static str, field: Option<&str>) -> GithubProjectTracker {
    let connection = Connection::github_project(OWNER, 7, LOGIN, "Roadmap");
    GithubProjectTracker::new(reqwest::Client::new(), &server.base, Arc::new(crate::auth::FixedToken(token)), &connection, field.map(String::from))
}

/// `reply`, then an error for any read past it: a server repeats its last reply, so a read that should stop on a page
/// that says there is more would otherwise read it for ever.
fn then_stop(reply: Reply) -> Vec<Reply> {
    vec![reply, Reply::status(500, "{\"message\":\"read past where it should have stopped\"}")]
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
    sync::store(db, &connection_id(), LOGIN, &pulled, &tracker.settling(), Plan::Full, Utc::now(), "2000-01-01T00:00:00Z").unwrap();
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
    let (server, tracker) = served(then_stop(answer(&low, "read:project"))).await;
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
async fn reading_the_project_writes_nothing() {
    let body = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (server, tracker) = served(vec![answer(&body, "project")]).await;
    let db = Db::in_memory().unwrap();
    sync_into(&db, &tracker).await;
    let item = cached(&db).remove(0).item;
    tracker.item(&item, "").await.unwrap();
    let seen = server.seen.lock().unwrap().clone();
    assert!(seen.len() >= 2);
    for s in seen {
        assert_eq!((s.method.as_str(), s.target.as_str()), ("POST", "/graphql"));
        let query = serde_json::from_str::<Value>(&s.body).unwrap()["query"].as_str().unwrap().to_string();
        assert!(query.starts_with("query(") && !query.contains("mutation"), "{query}");
    }
}

#[tokio::test]
async fn an_item_missing_from_a_read_cut_short_is_not_reported_gone() {
    let low = page_with(vec![status_field()], vec![draft("PVTI_a", "Sketch", todo())], Some("cursor1"), 900);
    let (_s, tracker) = served(then_stop(answer(&low, "read:project"))).await;
    let elsewhere = Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_far");
    let e = tracker.item(&elsewhere, "").await.unwrap_err();
    assert!(matches!(e, crate::error::Error::Api { status: 503, .. }), "{e:?}");

    let whole = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    assert!(matches!(tracker.item(&elsewhere, "").await.unwrap_err(), crate::error::Error::Api { status: 404, .. }), "only a whole read may say it's gone");
}

#[tokio::test]
async fn a_spent_points_limit_answered_with_a_200_waits_for_the_reset() {
    let reset = (Utc::now() + Duration::minutes(20)).timestamp().to_string();
    let limited = json!({ "data": null, "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }] }).to_string();
    let reply = Reply::ok(&limited).header("x-oauth-scopes", "read:project").header("x-ratelimit-remaining", "0").header("x-ratelimit-reset", &reset);
    let (_s, tracker) = served(vec![reply]).await;
    match tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap_err() {
        crate::error::Error::RateLimited { retry_after_secs, .. } => assert!((1100..=1200).contains(&retry_after_secs), "{retry_after_secs}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_page_that_says_there_is_more_without_a_cursor_or_with_one_that_doesnt_move_removes_nothing() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let mut no_cursor: Value = serde_json::from_str(&page(vec![draft("PVTI_a", "Sketch", todo())], None)).unwrap();
    no_cursor["data"]["repositoryOwner"]["projectV2"]["items"]["pageInfo"]["hasNextPage"] = json!(true);
    let (server, tracker) = served(then_stop(answer(&no_cursor.to_string(), "read:project"))).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(!pulled.complete && pulled.cut_short);
    assert_eq!(server.seen.lock().unwrap().len(), 1);
    assert_eq!(cached(&db).len(), 2, "PVTI_b stays");

    let first = page(vec![draft("PVTI_a", "Sketch", todo())], Some("cursor1"));
    let (server, tracker) = served(vec![answer(&first, "read:project"), answer(&first, "read:project"), Reply::status(500, "{}")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(pulled.cut_short && !pulled.complete, "a cursor that doesn't move stops the read");
    assert_eq!(server.seen.lock().unwrap().len(), 2);
    assert_eq!(cached(&db).len(), 2);

    let second = page(vec![draft("PVTI_a", "Sketch", todo())], Some("cursor2"));
    let back = page(vec![draft("PVTI_a", "Sketch", todo())], Some("cursor1"));
    let replies = vec![answer(&first, "read:project"), answer(&second, "read:project"), answer(&back, "read:project"), Reply::status(500, "{}")];
    let (server, tracker) = served(replies).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(pulled.cut_short && !pulled.complete, "a cursor that comes round again stops the read");
    assert_eq!(server.seen.lock().unwrap().len(), 3);
    assert_eq!(cached(&db).len(), 2);
}

/// `body` with `errors` beside its data.
fn with_errors(body: String, errors: Value) -> String {
    let mut body: Value = serde_json::from_str(&body).unwrap();
    body["errors"] = errors;
    body.to_string()
}

fn error_at(index: u64, field: &str) -> Value {
    json!({ "type": "FORBIDDEN", "message": "Resource not accessible", "path": ["repositoryOwner", "projectV2", "items", "nodes", index, field] })
}

#[tokio::test]
async fn a_page_with_errors_beside_its_data_reads_on_but_removes_nothing_and_says_what_github_said() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo()), issue("PVTI_c", 14, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let first = with_errors(page(vec![Value::Null, draft("PVTI_a", "Sketch", todo())], Some("cursor1")), json!([error_at(0, "fieldValues")]));
    let second = page(vec![issue("PVTI_c", 14, todo())], None);
    let (server, tracker) = served(vec![answer(&first, "read:project"), answer(&second, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert_eq!(server.seen.lock().unwrap().len(), 2, "the read goes on past the page with errors");
    assert!(!pulled.complete && pulled.cut_short);
    assert_eq!(cached(&db).len(), 3, "PVTI_b, which GitHub couldn't answer, stays");
    assert!(pulled.notice.as_deref().is_some_and(|n| n.contains("Resource not accessible")), "{:?}", pulled.notice);
}

#[tokio::test]
async fn an_item_an_error_left_blank_keeps_its_cached_title_body_and_column() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let mut blank = draft("PVTI_a", "Sketch", todo());
    blank["content"] = Value::Null;
    let errors = json!([{ "message": "Something went wrong while executing your query." }, error_at(1, "status")]);
    let body = with_errors(page(vec![blank, issue("PVTI_b", 12, None)], None), errors);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let items = cached(&db);
    assert_eq!((items[0].title.as_str(), items[0].body.plain_text().as_str()), ("Sketch", "Plan it"), "an error with no path, and no content");
    assert_eq!(items[1].status.name, "Todo", "an error whose path points at the item");
}

#[tokio::test]
async fn an_error_on_an_item_that_came_back_keeps_that_item_and_still_removes_what_left() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo()), issue("PVTI_c", 14, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let mut sso = issue("PVTI_b", 12, todo());
    sso["content"] = Value::Null;
    let mut error = error_at(1, "content");
    error["message"] = json!("Resource protected by organization SAML enforcement.");
    let body = with_errors(page(vec![draft("PVTI_a", "Sketch", todo()), sso], None), json!([error]));
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(pulled.complete, "the error names an item that came back, so the read still knows every item");
    assert!(!pulled.cut_short, "nor did it miss one, so old items may age out");
    let items = cached(&db);
    assert_eq!(items.iter().map(|i| i.item.key.as_str()).collect::<Vec<_>>(), ["PVTI_a", "PVTI_b"], "PVTI_c left");
    assert_eq!(items[1].title, "Thing 12");
    assert!(pulled.notice.as_deref().is_some_and(|n| n.contains("SAML")));
    let kept = Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_b");
    assert!(matches!(tracker.item(&kept, "").await.unwrap_err(), crate::error::Error::Api { status: 503, .. }), "not reported gone");
}

#[tokio::test]
async fn nulls_github_leaves_in_lists_and_a_null_path_dont_fail_the_read() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let mut b = issue("PVTI_b", 12, todo());
    b["content"]["assignees"]["nodes"] = json!([null, { "login": LOGIN }]);
    b["content"]["labels"]["nodes"] = json!([null]);
    b["fieldValues"]["nodes"].as_array_mut().unwrap().push(Value::Null);
    let mut assignee = error_at(0, "content");
    assignee["path"].as_array_mut().unwrap().extend([json!("assignees"), json!("nodes"), json!(0)]);
    let errors = json!([assignee, { "message": "Something went wrong.", "path": null }]);
    let body = with_errors(page_with(vec![status_field()], vec![b, draft("PVTI_a", "Sketch", todo())], None, 4000), errors);
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(!pulled.complete, "an error with no path can't say what it missed");
    let items = cached(&db);
    assert_eq!(items.iter().map(|i| i.item.key.as_str()).collect::<Vec<_>>(), ["PVTI_a", "PVTI_b"]);
    assert_eq!(items[1].labels, ["bug"], "the touched item keeps its cached labels");
}

#[tokio::test]
async fn a_field_an_error_left_out_fails_the_read_instead_of_moving_every_item_to_no_status() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let error = json!({ "type": "FORBIDDEN", "message": "Field not accessible", "path": ["repositoryOwner", "projectV2", "fields", "nodes", 1] });
    let body = with_errors(page_with(vec![Value::Null], vec![issue("PVTI_b", 12, todo())], None, 4000), json!([error]));
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync::pull(&tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &WatchSet::default()).await;
    assert!(matches!(pulled, Err(crate::error::Error::CodeHost { status: 502, ref message }) if message == "Field not accessible"), "{:?}", pulled.err());
    assert_eq!(cached(&db)[0].status.name, "Todo");
}

#[tokio::test]
async fn a_field_an_error_left_out_that_isnt_the_column_field_doesnt_stop_the_read() {
    let error = json!({ "type": "FORBIDDEN", "message": "Field not accessible", "path": ["repositoryOwner", "projectV2", "fields", "nodes", 2] });
    let body = with_errors(page_with(vec![status_field(), Value::Null], vec![issue("PVTI_b", 12, todo())], None, 4000), json!([error]));
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let db = Db::in_memory().unwrap();
    let pulled = sync_into(&db, &tracker).await;
    assert_eq!(cached(&db)[0].status.name, "Todo");
    assert!(pulled.complete, "every item came back");
}

#[tokio::test]
async fn a_column_field_picked_in_other_letters_is_read_by_the_project_s_own_spelling() {
    let unread = issue("PVTI_b", 12, None);
    let mut by_name = issue("PVTI_b", 12, None);
    by_name["status"] = status("opt_todo", "Todo");
    let server = serve(vec![("POST /graphql", vec![answer(&page(vec![unread], None), "read:project"), answer(&page(vec![by_name], None), "read:project")])]).await;
    let tracker = tracker_on(&server, "gho_test", Some("status"));
    let db = Db::in_memory().unwrap();
    sync_into(&db, &tracker).await;
    let asked: Vec<Value> = requests(&server).iter().map(|r| r["variables"]["field"].clone()).collect();
    assert_eq!(asked, [json!("status"), json!("Status")]);
    assert_eq!(cached(&db)[0].status.name, "Todo");
}

#[tokio::test]
async fn an_item_github_keeps_refusing_doesnt_age_out() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    let pulled = sync::pull(&tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &WatchSet::default()).await.unwrap();
    db.upsert_items(&pulled.tracked, "2026-01-01T00:00:00Z").unwrap();

    let mut sso = issue("PVTI_b", 12, todo());
    sso["content"] = Value::Null;
    let body = with_errors(page(vec![draft("PVTI_a", "Sketch", todo()), sso], None), json!([error_at(1, "content")]));
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(pulled.complete && !pulled.cut_short, "a whole read, which may age items out");
    assert_eq!(cached(&db).iter().map(|i| i.item.key.as_str()).collect::<Vec<_>>(), ["PVTI_a", "PVTI_b"], "months old, but GitHub still lists it");
}

#[tokio::test]
async fn a_redacted_node_is_stored_as_redacted_even_when_an_error_points_at_it() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let body = with_errors(page(vec![redacted("PVTI_b")], None), json!([error_at(0, "content")]));
    let (_s, tracker) = served(vec![answer(&body, "read:project")]).await;
    sync_into(&db, &tracker).await;
    assert_eq!(cached(&db)[0].title, "You can't see this item");
}

#[tokio::test]
async fn a_null_item_with_no_error_removes_nothing() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;

    let (_s, tracker) = served(vec![answer(&page(vec![Value::Null, draft("PVTI_a", "Sketch", todo())], None), "read:project")]).await;
    let pulled = sync_into(&db, &tracker).await;
    assert!(!pulled.complete);
    assert_eq!(cached(&db).len(), 2);
}

#[tokio::test]
async fn a_read_cut_short_keeps_even_an_item_old_enough_to_age_out() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo()), issue("PVTI_b", 12, todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    let pulled = sync::pull(&tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &WatchSet::default()).await.unwrap();
    db.upsert_items(&pulled.tracked, "2026-01-01T00:00:00Z").unwrap();

    let low = page_with(vec![status_field()], vec![draft("PVTI_a", "Sketch", todo())], Some("cursor1"), 900);
    let (_s, tracker) = served(then_stop(answer(&low, "read:project"))).await;
    sync_into(&db, &tracker).await;
    assert_eq!(cached(&db).len(), 2, "months old, but the read never reached it");
}

#[tokio::test]
async fn a_scope_that_narrows_the_read_removes_nothing() {
    let db = Db::in_memory().unwrap();
    let whole = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let (_s, tracker) = served(vec![answer(&whole, "read:project")]).await;
    sync_into(&db, &tracker).await;
    let none_watched = WatchSet { mode: crate::domain::WatchMode::Selected, watches: vec![] };
    let pulled = sync::pull(&tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &none_watched).await.unwrap();
    assert!(!pulled.complete);
    sync::store(&db, &connection_id(), LOGIN, &pulled, &[], Plan::Full, Utc::now(), "2000-01-01T00:00:00Z").unwrap();
    assert_eq!(cached(&db).len(), 1);
}

#[tokio::test]
async fn the_column_value_is_read_by_name_when_the_item_has_more_values_than_one_page() {
    let mut item = issue("PVTI_b", 12, None);
    item["status"] = status("opt_doing", "In Progress");
    let (server, tracker) = served(vec![answer(&page(vec![item], None), "read:project")]).await;
    let read = tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap();
    assert_eq!(read.items[0].status.name, "In Progress");
    assert_eq!(requests(&server)[0]["variables"]["field"], "Status");
}

#[tokio::test]
async fn drafts_held_on_a_token_gh_didnt_make_say_what_can_change_it_and_a_refused_fine_grained_token_says_so() {
    let body = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let server = serve(vec![("POST /graphql", vec![Reply::ok(&body)])]).await;
    for (token, says) in [("ghp_exported", "wasn't made by gh"), ("github_pat_fine", "fine-grained token, so Gossamr only reads")] {
        let tracker = tracker_on(&server, token, None);
        let read = tracker.followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap();
        assert!(read.held.as_deref().unwrap().contains(says), "{token}: {:?}", read.held);
    }
    let nothing = json!({ "data": { "rateLimit": null, "repositoryOwner": { "projectV2": null } }, "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve" }] }).to_string();
    let server = serve(vec![("POST /graphql", vec![Reply::ok(&nothing)])]).await;
    let e = tracker_on(&server, "github_pat_fine", None).followed(30, &crate::domain::ContainerScope::Everything, &SearchOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("fine-grained"), "{e}");
}

#[test]
fn a_project_connection_keeps_the_login_as_typed_and_its_id_and_people_lower_cased() {
    let c = Connection::github_project("Acme", 7, "Ann-Smith", "Roadmap");
    assert_eq!((c.id.as_str(), c.account.as_str()), ("ghproject:acme/7:ann-smith", "Ann-Smith"));
    assert_eq!(person(&c.id, "Ann-Smith").account_id, "ann-smith");
}

/// GitHub's answer about a project item before a write: its type, its content, and its project's fields.
pub(crate) fn target_answer(kind: &str, content: Value) -> String {
    target_in(kind, content, OWNER, 7)
}

fn target_in(kind: &str, content: Value, owner: &str, number: u64) -> String {
    json!({ "data": { "node": { "type": kind, "content": content, "project": { "id": "PVT_roadmap", "number": number, "owner": { "login": owner }, "fields": { "nodes": [{}, status_field()] } } } } }).to_string()
}

pub(crate) fn mutated(name: &str) -> String {
    json!({ "data": { name: { "projectV2Item": { "id": "PVTI_a" } } } }).to_string()
}

/// The mutations `server` was sent, each as its query and variables.
pub(crate) fn mutations(server: &Server) -> Vec<Value> {
    requests(server).into_iter().filter(|r| r["query"].as_str().unwrap().starts_with("mutation")).collect()
}

async fn applied(replies: Vec<Reply>, write: Write) -> (Server, crate::error::Result<crate::tracker::Applied>) {
    let (server, tracker) = served(replies).await;
    let result = tracker.apply(&write).await;
    (server, result)
}

fn item_a() -> ItemRef {
    Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_a")
}

/// A draft of `write` made at `at`, when the item was in the column `from`.
fn draft_of(write: &Write, from: &str, at: &str) -> crate::domain::Proposal {
    let at: chrono::DateTime<chrono::Utc> = at.parse().unwrap();
    let basis = crate::domain::Basis { item: item_a(), status_id: from.into(), comment_count: 0, assignee: None, parent: None, priority: None };
    crate::domain::Proposal {
        id: "d1".into(),
        created_at: at,
        updated_at: at,
        origin: crate::domain::Origin::Board,
        created_by: crate::domain::CreatedBy::User,
        intent: write.clone().into(),
        label: None,
        basis: Some(basis),
        state: crate::domain::ProposalState::Applying,
        revisions: vec![],
        created: vec![],
        error: None,
        run: None,
        superseded_by: None,
        posted: None,
        maybe_posted: None,
    }
}

/// The item's answer with its column at `option`, or none.
pub(crate) fn target_at(kind: &str, option: Option<&str>, content: Value) -> String {
    let mut answer: Value = serde_json::from_str(&target_answer(kind, content)).unwrap();
    let values = option.map(|o| vec![json!({}), json!({ "optionId": o, "field": { "id": "PVTSSF_status" } }), json!({ "optionId": "p1", "field": { "id": "PVTSSF_p" } })]).unwrap_or_default();
    answer["data"]["node"]["fieldValues"] = json!({ "nodes": values });
    answer.to_string()
}

async fn applied_from(replies: Vec<Reply>, write: Write, draft: &crate::domain::Proposal) -> (Server, crate::error::Result<crate::tracker::Applied>) {
    let (server, tracker) = served(replies).await;
    let result = tracker.apply_draft(&write, draft, &[]).await;
    (server, result)
}

#[tokio::test]
async fn an_approved_move_sends_one_mutation_setting_the_option_and_changes_no_issue() {
    let issue = json!({ "__typename": "Issue", "id": "I_12" });
    let replies = vec![answer(&target_answer("ISSUE", issue), "project"), answer(&mutated("updateProjectV2ItemFieldValue"), "project"), Reply::status(500, "{}")];
    let (server, result) = applied(replies, Write::Transition { item: item_a(), to: "opt_done".into() }).await;
    result.unwrap();
    let sent = mutations(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["query"].as_str().unwrap().contains("updateProjectV2ItemFieldValue(input: $input)"), "the field alone, never the issue's state");
    assert_eq!(sent[0]["variables"]["input"], json!({ "projectId": "PVT_roadmap", "itemId": "PVTI_a", "fieldId": "PVTSSF_status", "value": { "singleSelectOptionId": "opt_done" } }));
    assert_eq!(requests(&server)[0]["variables"], json!({ "item": "PVTI_a", "comments": false }));
}

#[tokio::test]
async fn a_move_to_no_status_clears_the_field() {
    let replies = vec![answer(&target_answer("DRAFT_ISSUE", json!({ "__typename": "DraftIssue" })), "project"), answer(&mutated("clearProjectV2ItemFieldValue"), "project")];
    let (server, result) = applied(replies, Write::Transition { item: item_a(), to: NO_STATUS.into() }).await;
    result.unwrap();
    let sent = mutations(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["query"].as_str().unwrap().contains("clearProjectV2ItemFieldValue(input: $input)"));
    assert_eq!(sent[0]["variables"]["input"], json!({ "projectId": "PVT_roadmap", "itemId": "PVTI_a", "fieldId": "PVTSSF_status" }));
}

#[tokio::test]
async fn an_approved_comment_goes_once_on_the_item_s_issue_or_pull_request() {
    for (kind, typename, id) in [("ISSUE", "Issue", "I_12"), ("PULL_REQUEST", "PullRequest", "PR_13")] {
        let replies = vec![answer(&target_answer(kind, json!({ "__typename": typename, "id": id })), "project"), answer(&json!({ "data": { "addComment": { "commentEdge": { "node": { "id": "IC_1" } } } } }).to_string(), "project")];
        let (server, result) = applied(replies, Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Looks good") }).await;
        result.unwrap();
        let sent = mutations(&server);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["variables"]["input"], json!({ "subjectId": id, "body": "Looks good" }));
    }
}

#[tokio::test]
async fn a_redacted_item_takes_no_write_and_a_draft_issue_no_comment_and_an_option_gone_none() {
    let redacted_item = then_stop(answer(&target_answer("REDACTED", Value::Null), "project"));
    let (server, result) = applied(redacted_item, Write::Transition { item: item_a(), to: "opt_done".into() }).await;
    assert!(matches!(result, Err(crate::error::Error::Proposal(ref m)) if m.contains("can't see")), "{result:?}");
    assert!(mutations(&server).is_empty());

    let draft_issue = then_stop(answer(&target_answer("DRAFT_ISSUE", json!({ "__typename": "DraftIssue" })), "project"));
    let (server, result) = applied(draft_issue.clone(), Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Hi") }).await;
    assert!(matches!(result, Err(crate::error::Error::Proposal(ref m)) if m.contains("no comments")), "{result:?}");
    assert!(mutations(&server).is_empty());

    let (server, result) = applied(draft_issue, Write::Transition { item: item_a(), to: "opt_gone".into() }).await;
    assert!(result.is_err());
    assert!(mutations(&server).is_empty());
}

#[tokio::test]
async fn an_item_of_another_project_takes_no_write_though_the_login_could_write_there() {
    let issue = json!({ "id": "I_12" });
    for (owner, number) in [("ACME", 8), ("elsewhere", 7)] {
        let (server, result) = applied(then_stop(answer(&target_in("ISSUE", issue.clone(), owner, number), "project")), Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Hi") }).await;
        assert!(matches!(result, Err(crate::error::Error::Proposal(ref m)) if m.contains("isn't in acme/7")), "{result:?}");
        assert!(mutations(&server).is_empty());
    }
    let (_, result) = applied(vec![answer(&target_in("ISSUE", issue, "ACME", 7), "project"), answer(&json!({ "data": { "addComment": { "commentEdge": null } } }).to_string(), "project")], Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Hi") }).await;
    result.expect("the owner's login matches whatever its case");
}

#[tokio::test]
async fn a_move_from_a_column_the_item_left_on_github_since_the_draft_sends_nothing() {
    let issue = json!({ "id": "I_12" });
    let to_done = Write::Transition { item: item_a(), to: "opt_done".into() };
    let draft = draft_of(&to_done, "opt_todo", "2026-11-20T09:00:00Z");
    let (server, result) = applied_from(then_stop(answer(&target_at("ISSUE", Some("opt_doing"), issue.clone()), "project")), to_done.clone(), &draft).await;
    assert!(matches!(result, Err(crate::error::Error::Proposal(ref m)) if m.contains("another column on GitHub") && m.contains("Wait for the board")), "{result:?}");
    assert!(mutations(&server).is_empty());
    let mut unseen = draft.clone();
    unseen.basis = None;
    let (server, result) = applied_from(then_stop(answer(&target_at("ISSUE", Some("opt_todo"), issue.clone()), "project")), to_done.clone(), &unseen).await;
    assert!(matches!(result, Err(crate::error::Error::Proposal(ref m)) if m.contains("nothing was written")), "a draft made before the item was cached: {result:?}");
    assert!(mutations(&server).is_empty());

    let (server, result) = applied_from(vec![answer(&target_at("ISSUE", Some("opt_todo"), issue.clone()), "project"), answer(&mutated("updateProjectV2ItemFieldValue"), "project")], to_done.clone(), &draft).await;
    result.expect("still where it was drafted");
    assert_eq!(mutations(&server).len(), 1);

    let from_none = draft_of(&to_done, NO_STATUS, "2026-11-20T09:00:00Z");
    let (server, result) = applied_from(vec![answer(&target_at("ISSUE", None, issue.clone()), "project"), answer(&mutated("updateProjectV2ItemFieldValue"), "project")], to_done.clone(), &from_none).await;
    result.expect("no value is No Status");
    assert_eq!(mutations(&server).len(), 1);
    let (server, result) = applied_from(then_stop(answer(&target_at("ISSUE", Some("opt_todo"), issue), "project")), to_done, &from_none).await;
    assert!(result.is_err(), "a value set since No Status was drafted");
    assert!(mutations(&server).is_empty());
}

#[tokio::test]
async fn a_comment_this_login_already_posted_since_the_draft_is_not_posted_again() {
    let comment = Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Looks good") };
    let draft = draft_of(&comment, "opt_todo", "2026-11-20T09:00:00Z");
    let posted = |body: &str, at: &str, mine: bool| json!({ "body": body, "createdAt": at, "viewerDidAuthor": mine });
    let with = |comments: Vec<Value>| target_answer("ISSUE", json!({ "id": "I_12", "comments": { "nodes": comments } }));
    let added = || answer(&json!({ "data": { "addComment": { "commentEdge": { "node": { "id": "IC_2" } } } } }).to_string(), "project");

    let (server, result) = applied_from(then_stop(answer(&with(vec![posted("Looks good\r\n", "2026-11-20T09:05:00Z", true)]), "project")), comment.clone(), &draft).await;
    result.expect("what an earlier attempt posted counts as posted");
    assert!(mutations(&server).is_empty());
    assert_eq!(requests(&server)[0]["variables"], json!({ "item": "PVTI_a", "comments": true }));

    for other in [posted("Looks good", "2026-11-20T08:00:00Z", true), posted("Looks good", "2026-11-20T09:05:00Z", false), posted("Looks fine", "2026-11-20T09:05:00Z", true)] {
        let (server, result) = applied_from(vec![answer(&with(vec![other.clone()]), "project"), added()], comment.clone(), &draft).await;
        result.unwrap();
        assert_eq!(mutations(&server).len(), 1, "{other} is not this draft's post");
    }
}

#[tokio::test]
async fn every_refusal_at_approval_says_nothing_was_written_and_a_hidden_issue_is_not_called_a_draft_issue() {
    let hi = || Write::Comment { item: item_a(), body: crate::domain::Doc::paragraph("Hi") };
    let cases = [
        (target_answer("REDACTED", Value::Null), hi()),
        (target_answer("DRAFT_ISSUE", json!({})), hi()),
        (target_answer("ISSUE", Value::Null), hi()),
        (target_in("ISSUE", json!({ "id": "I_12" }), OWNER, 8), hi()),
        (target_answer("ISSUE", json!({ "id": "I_12" })), Write::Transition { item: item_a(), to: "opt_gone".into() }),
        (json!({ "data": { "node": null } }).to_string(), hi()),
        (target_answer("ISSUE", json!({ "id": "I_12" })), Write::Update { item: item_a(), patch: Default::default() }),
    ];
    for (answered, write) in cases {
        let (server, result) = applied(then_stop(answer(&answered, "project")), write).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains("nothing was written"), "{message}");
        assert!(mutations(&server).is_empty());
    }
    let (server, failed) = applied(vec![Reply::status(502, "{}")], hi()).await;
    assert!(failed.unwrap_err().to_string().contains("nothing was written"), "a read that failed before any mutation");
    assert!(mutations(&server).is_empty());
    let (_, hidden) = applied(then_stop(answer(&target_answer("ISSUE", Value::Null), "project")), hi()).await;
    assert!(hidden.unwrap_err().to_string().contains("doesn't show this login"));
}

/// GitHub's answer about where a new issue goes: the project's id and, when asked, the repository.
pub(crate) fn place_answer(repo: Option<Value>) -> String {
    json!({ "data": { "repositoryOwner": { "projectV2": { "id": "PVT_roadmap" } }, "repository": repo } }).to_string()
}

pub(crate) fn repo(permission: &str, issues: bool) -> Value {
    json!({ "id": "R_shop", "nameWithOwner": "acme/shop", "viewerPermission": permission, "hasIssuesEnabled": issues })
}

fn new_item(repo: Option<&str>) -> Write {
    let fields = crate::domain::NewItem {
        title: " Sketch the import ".into(),
        body: crate::domain::Doc::paragraph("First pass"),
        kind: ItemKind::Task,
        assignee: None,
        parent: None,
        priority: None,
        labels: vec![],
        repo: repo.map(String::from),
    };
    Write::Create { container: ContainerRef { connection_id: connection_id(), external_id: "acme/7".into() }, fields, link: None }
}

#[tokio::test]
async fn a_new_item_with_no_repository_is_a_draft_issue_and_with_one_an_issue_in_the_project() {
    let drafted = json!({ "data": { "addProjectV2DraftIssue": { "projectItem": { "id": "PVTI_new" } } } }).to_string();
    let (server, result) = applied(vec![answer(&place_answer(None), "project"), answer(&drafted, "project")], new_item(None)).await;
    assert_eq!(result.unwrap().created, vec![Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_new")]);
    let sent = mutations(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["query"].as_str().unwrap().contains("addProjectV2DraftIssue(input: $input)"));
    assert_eq!(sent[0]["variables"]["input"], json!({ "projectId": "PVT_roadmap", "title": "Sketch the import", "body": "First pass" }));
    assert_eq!(requests(&server)[0]["variables"]["withRepo"], json!(false));

    let elsewhere = json!({ "id": "PVTI_other", "project": { "id": "PVT_other" } });
    let issued = json!({ "data": { "createIssue": { "issue": { "projectItems": { "nodes": [elsewhere, { "id": "PVTI_issue", "project": { "id": "PVT_roadmap" } }] } } } } }).to_string();
    let (server, result) = applied(vec![answer(&place_answer(Some(repo("WRITE", true))), "project"), answer(&issued, "project")], new_item(Some("acme/shop"))).await;
    assert_eq!(result.unwrap().created[0].key, "PVTI_issue", "the new issue's item in this project");
    let sent = mutations(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["query"].as_str().unwrap().contains("createIssue(input: $input)"));
    assert_eq!(sent[0]["variables"]["input"], json!({ "repositoryId": "R_shop", "title": "Sketch the import", "body": "First pass", "projectV2Ids": ["PVT_roadmap"] }));
    assert_eq!(requests(&server)[0]["variables"], json!({ "owner": OWNER, "number": 7, "repoOwner": "acme", "repoName": "shop", "withRepo": true, "made": false, "since": null }));
}

/// GitHub's answer to the read of `item` by its id alone, in project `acme/7`.
pub(crate) fn one_answer(mut item: Value) -> String {
    item["project"] = json!({ "number": 7, "owner": { "login": OWNER }, "fields": { "nodes": [{}, status_field()] } });
    json!({ "data": { "node": item } }).to_string()
}

#[tokio::test]
async fn a_new_item_is_read_by_its_own_id_and_no_list_can_drop_or_overwrite_it_while_it_settles() {
    // Only `projectItem.id` is the item; the draft issue inside it has an id of its own.
    let drafted = json!({ "data": { "addProjectV2DraftIssue": { "projectItem": { "id": "PVTI_new", "content": { "id": "DI_new" } } } } }).to_string();
    let lagging = page(vec![draft("PVTI_a", "Sketch", todo())], None);
    let stale = page(vec![draft("PVTI_a", "Sketch", todo()), draft("PVTI_new", "An old title", todo())], None);
    let replies = [lagging.clone(), place_answer(None), drafted, one_answer(draft("PVTI_new", "Sketch the import", None)), lagging, stale];
    let (server, tracker) = served(replies.iter().map(|r| answer(r, "project")).collect()).await;
    let db = Db::in_memory().unwrap();
    // A sync whose list was read before the write, and is stored after it.
    let in_flight = sync::pull(&tracker, &connection_id(), Plan::Full, &SyncState::default(), &[], "2000-01-01T00:00:00Z", Utc::now(), &WatchSet::default()).await.unwrap();
    let made = tracker.apply(&new_item(None)).await.unwrap().created;
    assert_eq!(made, vec![Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_new")]);

    let item = tracker.item(&made[0], "").await.unwrap();
    assert_eq!((item.title.as_str(), item.status.id.as_str()), ("Sketch the import", NO_STATUS));
    assert_eq!(item.project.as_ref().unwrap().content, ProjectContent::DraftIssue);
    assert_eq!(requests(&server)[3]["variables"], json!({ "id": "PVTI_new", "field": "Status" }), "read by the project item's id");
    db.upsert_items(&[item], &crate::db::stamp(Utc::now())).unwrap();
    let title = |db: &Db| cached(db).into_iter().find(|i| i.item.external_id == "PVTI_new").map(|i| i.title);

    sync::store(&db, &connection_id(), LOGIN, &in_flight, &tracker.settling(), Plan::Full, Utc::now(), "2000-01-01T00:00:00Z").unwrap();
    assert_eq!(title(&db).as_deref(), Some("Sketch the import"), "a sync read before the write keeps it");
    for why in ["a list that doesn't show it yet", "a list that shows it as it was"] {
        let pulled = sync_into(&db, &tracker).await;
        assert!(pulled.complete, "{why}");
        assert_eq!(title(&db).as_deref(), Some("Sketch the import"), "the cache keeps its own read over {why}");
    }
}

/// The read before a create, with what this login (`ann`) made since: `items` in the project, `issues` in `acme/shop`.
pub(crate) fn made_answer(items: Vec<Value>, issues: Option<Vec<Value>>) -> String {
    let repository = issues.map(|nodes| {
        let mut r = repo("WRITE", true);
        r["issues"] = json!({ "nodes": nodes });
        r
    });
    json!({ "data": { "viewer": { "login": "Ann" }, "repositoryOwner": { "projectV2": { "id": "PVT_roadmap", "items": { "nodes": items } } }, "repository": repository } }).to_string()
}

pub(crate) fn made_draft(id: &str, title: &str, by: &str, at: &str) -> Value {
    json!({ "id": id, "type": "DRAFT_ISSUE", "content": { "title": title, "createdAt": at, "creator": { "login": by } } })
}

fn opened(title: &str, at: &str, mine: bool, items: Vec<Value>) -> Value {
    json!({ "number": 31, "title": title, "createdAt": at, "viewerDidAuthor": mine, "projectItems": { "nodes": items } })
}

#[tokio::test]
async fn a_create_whose_last_answer_was_lost_takes_the_item_it_made_instead_of_making_a_second() {
    let drafted_at = "2026-11-25T09:00:00Z";
    let made = json!({ "data": { "addProjectV2DraftIssue": { "projectItem": { "id": "PVTI_second" } } } }).to_string();
    let write = new_item(None);
    let draft = crate::domain::Proposal { error: Some("GitHub didn't answer in time.".into()), ..draft_of(&write, NO_STATUS, drafted_at) };

    let mine = made_draft("PVTI_first", "Sketch the import", "ann", "2026-11-25T09:05:00Z");
    let (server, result) = applied_from(then_stop(answer(&made_answer(vec![mine], None), "project")), write.clone(), &draft).await;
    assert_eq!(result.unwrap().created, vec![Connection::github_project(OWNER, 7, LOGIN, "").item("PVTI_first")]);
    assert!(mutations(&server).is_empty(), "nothing is sent again");
    assert_eq!(requests(&server)[0]["variables"]["since"], json!(drafted_at));

    let others = vec![
        made_draft("PVTI_old", "Sketch the import", "ann", "2026-11-25T08:00:00Z"),
        made_draft("PVTI_sam", "Sketch the import", "sam", "2026-11-25T09:05:00Z"),
        made_draft("PVTI_other", "Something else", "ann", "2026-11-25T09:05:00Z"),
    ];
    let (server, result) = applied_from(vec![answer(&made_answer(others, None), "project"), answer(&made, "project")], write, &draft).await;
    assert_eq!(result.unwrap().created[0].key, "PVTI_second", "one made before the draft, by someone else or titled otherwise isn't this one");
    assert_eq!(mutations(&server).len(), 1);

    let write = new_item(Some("acme/shop"));
    let in_project = opened("Sketch the import", "2026-11-25T09:05:00Z", true, vec![json!({ "id": "PVTI_issue", "project": { "id": "PVT_roadmap" } })]);
    let (server, result) = applied_from(then_stop(answer(&made_answer(vec![], Some(vec![in_project])), "project")), write.clone(), &draft).await;
    assert_eq!(result.unwrap().created[0].key, "PVTI_issue");
    assert!(mutations(&server).is_empty());

    let outside = opened("Sketch the import", "2026-11-25T09:05:00Z", true, vec![]);
    let (server, result) = applied_from(then_stop(answer(&made_answer(vec![], Some(vec![outside])), "project")), write, &draft).await;
    let e = result.unwrap_err().to_string();
    assert!(e.contains("opened acme/shop#31 with this title") && e.contains("nothing was written"), "{e}");
    assert!(mutations(&server).is_empty(), "no second issue");
}

#[tokio::test]
async fn a_lost_create_s_look_leaves_out_an_issue_another_draft_made() {
    let write = new_item(Some("acme/shop"));
    let draft = crate::domain::Proposal { error: Some("GitHub didn't answer in time.".into()), ..draft_of(&write, NO_STATUS, "2026-11-25T09:00:00Z") };
    let in_project = |id: &str| opened("Sketch the import", "2026-11-25T09:05:00Z", true, vec![json!({ "id": id, "project": { "id": "PVT_roadmap" } })]);
    let taken = ["PVTI_theirs".to_string()];

    let (server, tracker) = served(then_stop(answer(&made_answer(vec![], Some(vec![in_project("PVTI_theirs")])), "project"))).await;
    let e = tracker.apply_draft(&write, &draft, &taken).await.unwrap_err().to_string();
    assert!(e.contains("made by another draft"), "{e}");
    assert!(mutations(&server).is_empty());

    let (server, tracker) = served(then_stop(answer(&made_answer(vec![], Some(vec![in_project("PVTI_theirs"), in_project("PVTI_mine")])), "project"))).await;
    assert_eq!(tracker.apply_draft(&write, &draft, &taken).await.unwrap().created[0].key, "PVTI_mine");
    assert!(mutations(&server).is_empty());
}

#[tokio::test]
async fn a_new_item_whose_own_read_failed_is_taken_from_the_list_while_it_settles() {
    let drafted = json!({ "data": { "addProjectV2DraftIssue": { "projectItem": { "id": "PVTI_new" } } } }).to_string();
    let listed = page(vec![draft("PVTI_a", "Sketch", todo()), draft("PVTI_new", "Sketch the import", None)], None);
    let (_server, tracker) = served([place_answer(None), drafted, listed].iter().map(|r| answer(r, "project")).collect()).await;
    let db = Db::in_memory().unwrap();
    tracker.apply(&new_item(None)).await.unwrap();
    assert_eq!(tracker.settling(), ["PVTI_new"]);
    sync_into(&db, &tracker).await;
    assert!(cached(&db).iter().any(|i| i.item.external_id == "PVTI_new"), "no copy of its own yet, so the list's is taken");
}

#[tokio::test]
async fn a_create_with_no_attempt_that_may_have_gone_out_looks_for_nothing_and_is_sent() {
    let made = json!({ "data": { "addProjectV2DraftIssue": { "projectItem": { "id": "PVTI_second" } } } }).to_string();
    let write = new_item(None);
    let mine = made_draft("PVTI_first", "Sketch the import", "ann", "2026-11-25T09:05:00Z");
    for (error, why) in [(None, "a first try"), (Some("A draft issue has no comments on GitHub, so nothing was written."), "a retry after a refusal")] {
        let draft = crate::domain::Proposal { error: error.map(String::from), ..draft_of(&write, NO_STATUS, "2026-11-25T09:00:00Z") };
        let (server, result) = applied_from(vec![answer(&made_answer(vec![mine.clone()], None), "project"), answer(&made, "project")], write.clone(), &draft).await;
        assert_eq!(result.unwrap().created[0].key, "PVTI_second", "{why}: another draft with the same title is an item of its own");
        assert_eq!(requests(&server)[0]["variables"]["made"], json!(false), "{why}");
        assert_eq!(mutations(&server).len(), 1, "{why}");
    }
}

#[tokio::test]
async fn a_draft_issue_made_an_issue_stays_the_same_item_in_the_repository_named() {
    let convert = Write::Convert { item: item_a(), repo: "acme/shop".into() };
    let converted = json!({ "data": { "convertProjectV2DraftIssueItemToIssue": { "item": { "id": "PVTI_a" } } } }).to_string();
    let replies = vec![answer(&target_answer("DRAFT_ISSUE", json!({})), "project"), answer(&place_answer(Some(repo("ADMIN", true))), "project"), answer(&converted, "project")];
    let (server, result) = applied(replies, convert.clone()).await;
    result.unwrap();
    let sent = mutations(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["query"].as_str().unwrap().contains("convertProjectV2DraftIssueItemToIssue(input: $input)"));
    assert_eq!(sent[0]["variables"]["input"], json!({ "itemId": "PVTI_a", "repositoryId": "R_shop" }));

    let (server, result) = applied(then_stop(answer(&target_answer("ISSUE", json!({ "id": "I_12" })), "project")), convert).await;
    assert!(result.unwrap_err().to_string().contains("already an issue"));
    assert!(mutations(&server).is_empty());
}

#[tokio::test]
async fn a_repository_this_login_cant_write_or_open_issues_in_takes_no_new_issue() {
    let cases = [
        (place_answer(Some(Value::Null)), new_item(Some("acme/shop")), "can't see acme/shop"),
        (place_answer(Some(repo("READ", true))), new_item(Some("acme/shop")), "can't write to acme/shop"),
        (place_answer(Some(repo("TRIAGE", true))), new_item(Some("acme/shop")), "can't write to acme/shop"),
        (place_answer(Some(repo("WRITE", false))), new_item(Some("acme/shop")), "issues turned off"),
        (json!({ "data": { "repositoryOwner": null } }).to_string(), new_item(None), "can't see acme/7"),
    ];
    for (answered, write, says) in cases {
        let (server, result) = applied(then_stop(answer(&answered, "project")), write).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains(says) && message.contains("nothing was written"), "{message}");
        assert!(mutations(&server).is_empty());
    }
    let Write::Create { container, mut fields, link } = new_item(None) else { unreachable!() };
    let other = Write::Create { container: ContainerRef { external_id: "acme/8".into(), ..container.clone() }, fields: fields.clone(), link: None };
    fields.labels = vec!["bug".into()];
    for write in [other, Write::Create { container, fields, link }] {
        let (server, result) = applied(then_stop(Reply::status(500, "{}")), write).await;
        assert!(result.unwrap_err().to_string().contains("nothing was written"));
        assert!(requests(&server).is_empty(), "refused before any request");
    }
}

#[tokio::test]
async fn a_project_item_s_comments_are_read_from_its_issue_and_an_item_with_none_has_none() {
    let comment = |id: &str, login: Value, at: &str| json!({ "id": id, "body": "Seen it", "createdAt": at, "author": login });
    let nodes = vec![comment("IC_1", json!({ "login": "Ada" }), "2026-11-20T09:00:00Z"), comment("IC_2", Value::Null, "2026-11-21T09:00:00Z")];
    let answered = json!({ "data": { "node": { "content": { "comments": { "nodes": nodes } } } } }).to_string();
    let (server, tracker) = served(then_stop(answer(&answered, "project"))).await;
    let comments = tracker.comments(&item_a()).await.unwrap();
    assert_eq!(comments.iter().map(|c| (c.id.as_str(), c.author.account_id.as_str(), c.body.plain_text())).collect::<Vec<_>>(), vec![("IC_1", "ada", "Seen it".to_string()), ("IC_2", "ghost", "Seen it".to_string())]);
    assert_eq!(requests(&server)[0]["variables"], json!({ "item": "PVTI_a" }));
    assert!(mutations(&server).is_empty());

    let (_, tracker) = served(then_stop(answer(&json!({ "data": { "node": { "content": {} } } }).to_string(), "project"))).await;
    assert!(tracker.comments(&item_a()).await.unwrap().is_empty(), "a draft issue");
}
