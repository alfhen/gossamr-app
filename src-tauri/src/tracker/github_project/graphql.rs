//! One Projects v2 query over GitHub's GraphQL API, paged over every item, archived ones included. It only reads.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::auth::CredentialSource;
use crate::codehost::github::http::error_for;
use crate::error::{Error, Result};

/// The fields of one item, for the paged read and the read of one item by id.
macro_rules! item_fragment {
    () => {
        r#"fragment I on ProjectV2Item {
  id type isArchived createdAt updatedAt
  status: fieldValueByName(name: $field) { ... on ProjectV2ItemFieldSingleSelectValue { optionId name field { ... on ProjectV2FieldCommon { id name } } } }
  fieldValues(first: 30) { nodes {
    ... on ProjectV2ItemFieldSingleSelectValue { optionId name field { ... on ProjectV2FieldCommon { id name } } }
    ... on ProjectV2ItemFieldTextValue { text field { ... on ProjectV2FieldCommon { id name } } }
    ... on ProjectV2ItemFieldNumberValue { number field { ... on ProjectV2FieldCommon { id name } } }
    ... on ProjectV2ItemFieldDateValue { date field { ... on ProjectV2FieldCommon { id name } } }
    ... on ProjectV2ItemFieldIterationValue { title field { ... on ProjectV2FieldCommon { id name } } }
  } }
  content {
    ... on DraftIssue { title body createdAt updatedAt creator { login } assignees(first: 5) { nodes { login } } }
    ... on Issue { title body url number state createdAt updatedAt repository { nameWithOwner } author { login } assignees(first: 5) { nodes { login } } labels(first: 10) { nodes { name } } }
    ... on PullRequest { title body url number state isDraft createdAt updatedAt repository { nameWithOwner } author { login } assignees(first: 5) { nodes { login } } labels(first: 10) { nodes { name } } }
  }
}"#
    };
}

/// `ProjectV2.items` orders by position only and has no changed-since filter, so every sync reads every item.
/// `fieldValueByName` on a field the project doesn't have answers null with no error (seen on GitHub), so a project
/// with no Status field reads normally.
const QUERY: &str = concat!(
    r#"query($owner: String!, $number: Int!, $after: String, $field: String!) {
  rateLimit { cost limit remaining resetAt }
  repositoryOwner(login: $owner) {
    ... on User { projectV2(number: $number) { ...P } }
    ... on Organization { projectV2(number: $number) { ...P } }
  }
}
fragment P on ProjectV2 {
  title url
  fields(first: 50) { nodes { ... on ProjectV2SingleSelectField { id name options { id name } } } }
  items(first: 100, after: $after, archivedStates: [ARCHIVED, NOT_ARCHIVED]) {
    pageInfo { hasNextPage endCursor }
    nodes { ...I }
  }
}
"#,
    item_fragment!()
);

/// One item by its node id, with its project's single-select fields, for an item Gossamr has just written: the paged
/// list can lag behind a write.
const ONE: &str = concat!(
    r#"query($id: ID!, $field: String!) {
  node(id: $id) {
    ... on ProjectV2Item {
      ...I
      project { number owner { ... on User { login } ... on Organization { login } } fields(first: 50) { nodes { ... on ProjectV2SingleSelectField { id name options { id name } } } } }
    }
  }
}
"#,
    item_fragment!()
);

/// Paging stops while a fifth of the login's points is left: the code host's reads and `gh` itself share them.
const RESERVE_DIVISOR: u64 = 5;
/// Below half the points, the next sync waits this long instead of the usual minute.
const SLOW_DIVISOR: u64 = 2;
pub const SLOW_INTERVAL: Duration = Duration::minutes(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
    pub reset_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SelectOption {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Field {
    pub id: Option<String>,
    pub name: Option<String>,
    pub options: Option<Vec<SelectOption>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub struct Nodes<T> {
    #[serde(default = "Vec::new", deserialize_with = "without_nulls")]
    pub nodes: Vec<T>,
}

/// A list with the nulls an error left in it taken out. The error's path marks the item it is in as touched, so that
/// item isn't stored with the shorter list.
fn without_nulls<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<Option<T>>>::deserialize(d)?.into_iter().flatten().flatten().collect())
}

#[derive(Debug, Deserialize)]
pub struct Login {
    pub login: String,
}

#[derive(Debug, Deserialize)]
pub struct Name {
    pub name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repository {
    pub name_with_owner: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Content {
    pub title: Option<String>,
    pub body: Option<String>,
    pub url: Option<String>,
    pub number: Option<u64>,
    pub state: Option<String>,
    pub is_draft: Option<bool>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub repository: Option<Repository>,
    pub author: Option<Login>,
    pub creator: Option<Login>,
    pub assignees: Option<Nodes<Login>>,
    pub labels: Option<Nodes<Name>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldValue {
    pub option_id: Option<String>,
    pub name: Option<String>,
    pub text: Option<String>,
    pub number: Option<f64>,
    pub date: Option<String>,
    pub title: Option<String>,
    pub field: Option<Field>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub is_archived: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The value of the column field, read by name: `fieldValues` can stop before it on a wide project.
    pub status: Option<FieldValue>,
    #[serde(default)]
    pub field_values: Nodes<FieldValue>,
    pub content: Option<Content>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Items {
    page_info: PageInfo,
    /// An item GitHub couldn't answer is null.
    nodes: Vec<Option<Item>>,
}

#[derive(Debug, Deserialize)]
struct Fields {
    nodes: Vec<Option<Field>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    title: String,
    url: String,
    /// Kept with its nulls: a field an error left out may be the one the columns come from.
    fields: Fields,
    items: Items,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    project_v2: Option<Project>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    rate_limit: Option<RateLimit>,
    repository_owner: Option<Owner>,
}

#[derive(Debug, Deserialize)]
struct GraphError {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: String,
    /// Where the error left a null in the answer, as field names and list indexes.
    #[serde(default)]
    path: Option<Vec<serde_json::Value>>,
}

impl GraphError {
    /// The index on its page of the item the error is in.
    fn item(&self) -> Option<u64> {
        self.path.as_deref()?.windows(3).find_map(|w| (w[0] == "items" && w[1] == "nodes").then(|| w[2].as_u64()).flatten())
    }

    /// The error is in one of the project's fields, which leaves every item there.
    fn in_fields(&self) -> bool {
        self.path.as_deref().is_some_and(|p| p.windows(2).any(|w| w[0] == "fields" && w[1] == "nodes"))
    }
}

#[derive(Debug, Deserialize)]
struct Answer {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<GraphError>,
}

/// Everything one sync read of a project.
#[derive(Debug)]
pub struct Read {
    pub title: String,
    pub url: String,
    /// The project's single-select fields, which can give the board's columns.
    pub fields: Vec<Field>,
    pub items: Vec<Item>,
    /// Every page was read, so an item not among `items` has left the project.
    pub complete: bool,
    /// The read missed items: an error it couldn't place on an item that came back, a null item, or a stop before the
    /// last page, on the budget or on an answer it couldn't trust.
    pub cut_short: bool,
    /// GitHub's first error on a page that also had data.
    pub error: Option<String>,
    /// Items an error touched, which keep what the cache has for them.
    pub kept: Vec<String>,
    /// When the next sync may run, if sooner would spend points the login needs elsewhere.
    pub slow_until: Option<DateTime<Utc>>,
    pub access: Access,
    /// Why drafts can't be approved, when the token can only read.
    pub held: Option<String>,
}

/// Who made the token `gh` gives, which decides what the person can do about a missing scope.
fn missing_scope(login: &str, token: &str) -> String {
    if token.starts_with("github_pat_") {
        format!("The token gh gives for {login} is a fine-grained token, which Gossamr doesn't support for GitHub Projects.")
    } else if !token.starts_with("gho_") {
        format!("The token gh gives for {login} wasn't made by gh (an exported GH_TOKEN or a personal access token), so gh can't add the scope. Give that token read:project on GitHub.")
    } else {
        format!("{login} can't read GitHub Projects yet. Run `gh auth switch -u {login}`, then `gh auth refresh -s project`, in Terminal.")
    }
}

/// What a draft on a project read with `read:project` alone waits for.
pub fn waiting_for_write(login: &str) -> String {
    format!("{login} can read this project but not change it. Run `gh auth switch -u {login}`, then `gh auth refresh -s project`, in Terminal.")
}

/// `waiting_for_write`, worded for a token `gh` didn't make, which `gh auth refresh` can't change.
fn held_for(login: &str, token: &str) -> String {
    if token.starts_with("github_pat_") {
        format!("The token gh gives for {login} is a fine-grained token, so Gossamr only reads this project.")
    } else if !token.starts_with("gho_") {
        format!("The token gh gives for {login} wasn't made by gh, so gh can't add the project scope. Give that token the project scope on GitHub.")
    } else {
        waiting_for_write(login)
    }
}

/// The access a classic token's scopes give, `None` when it gives none, and `Read` when the token lists no scopes
/// (a fine-grained or app token), whose access shows only when a query is refused.
fn access_of(scopes: Option<&str>) -> Option<Access> {
    let Some(scopes) = scopes else { return Some(Access::Read) };
    let has = |s: &str| scopes.split(',').any(|x| x.trim() == s);
    if has("project") {
        Some(Access::Write)
    } else if has("read:project") {
        Some(Access::Read)
    } else {
        None
    }
}

pub struct Client {
    http: reqwest::Client,
    base: String,
    credentials: Arc<dyn CredentialSource>,
    login: String,
}

impl Client {
    pub fn new(http: reqwest::Client, base: &str, credentials: Arc<dyn CredentialSource>, login: &str) -> Self {
        Self { http, base: base.trim_end_matches('/').into(), credentials, login: login.into() }
    }

    /// One query or mutation, answered with its `data`. Any error fails it, since a mutation GitHub answers with an
    /// error made no change.
    pub async fn post(&self, query: &str, variables: serde_json::Value) -> Result<serde_json::Value> {
        let token = self.credentials.token().await?;
        let res = self.http.post(format!("{}/graphql", self.base)).bearer_auth(&token).json(&json!({ "query": query, "variables": variables })).send().await?;
        let (status, headers) = (res.status().as_u16(), res.headers().clone());
        let text = res.text().await?;
        if status != 200 {
            return Err(error_for(status, &headers, &text, Utc::now().timestamp()));
        }
        #[derive(Deserialize)]
        struct Raw {
            data: Option<serde_json::Value>,
            #[serde(default)]
            errors: Vec<GraphError>,
        }
        let raw: Raw = serde_json::from_str(&text)?;
        if raw.errors.iter().any(|e| e.kind.as_deref() == Some("INSUFFICIENT_SCOPES")) {
            return Err(Error::CodeHost { status: 403, message: held_for(&self.login, &token) });
        }
        match (raw.data, raw.errors.first()) {
            (_, Some(e)) if e.kind.as_deref() == Some("NOT_FOUND") => Err(Error::CodeHost { status: 404, message: e.message.clone() }),
            (_, Some(e)) => Err(Error::CodeHost { status: 422, message: e.message.clone() }),
            (Some(data), None) => Ok(data),
            (None, None) => Err(Error::CodeHost { status: 502, message: "GitHub answered with nothing.".into() }),
        }
    }

    /// The item `id` with its project's single-select fields, read by itself, or `None` when it isn't in `owner`'s
    /// project `number`.
    pub async fn item(&self, (owner, number): (&str, u64), id: &str, field: &str) -> Result<Option<(Item, Vec<Field>)>> {
        #[derive(Deserialize)]
        struct Project {
            number: u64,
            owner: Option<Login>,
            fields: Nodes<Field>,
        }
        let data = match self.post(ONE, json!({ "id": id, "field": field })).await {
            Err(Error::CodeHost { status: 404, .. }) => return Ok(None),
            other => other?,
        };
        let node = &data["node"];
        let Some(project) = node.get("project").filter(|p| !p.is_null()) else { return Ok(None) };
        let project: Project = serde_json::from_value(project.clone())?;
        if project.number != number || !project.owner.is_some_and(|o| o.login.eq_ignore_ascii_case(owner)) {
            return Ok(None);
        }
        let fields = project.fields.nodes.into_iter().filter(|f| f.options.is_some()).collect();
        Ok(Some((serde_json::from_value(node.clone())?, fields)))
    }

    /// Every item of `owner`'s project `number`, with each one's value of `field`, unless the points budget runs low
    /// first.
    pub async fn read(&self, owner: &str, number: u64, field: &str) -> Result<Read> {
        let token = self.credentials.token().await?;
        let refused = || Error::CodeHost { status: 403, message: missing_scope(&self.login, &token) };
        let mut after: Option<String> = None;
        let mut cursors = std::collections::HashSet::new();
        // Whether every item there is came back, under an error or not, so one the read didn't bring has left.
        let mut whole = true;
        let mut read: Option<Read> = None;
        let mut field = field.to_string();
        loop {
            let body = json!({ "query": QUERY, "variables": { "owner": owner, "number": number, "after": after, "field": field } });
            let res = self.http.post(format!("{}/graphql", self.base)).bearer_auth(&token).json(&body).send().await?;
            let (status, headers) = (res.status().as_u16(), res.headers().clone());
            let text = res.text().await?;
            if status != 200 {
                return Err(error_for(status, &headers, &text, Utc::now().timestamp()));
            }
            let access = access_of(headers.get("x-oauth-scopes").and_then(|v| v.to_str().ok())).ok_or_else(refused)?;
            let answer: Answer = serde_json::from_str(&text)?;
            if answer.errors.iter().any(|e| e.kind.as_deref() == Some("INSUFFICIENT_SCOPES")) {
                return Err(refused());
            }
            // GitHub answers a spent primary limit with a 200, an error and no data.
            let spent = headers.get("x-ratelimit-remaining").is_some_and(|v| v == "0");
            if answer.data.is_none() && (spent || answer.errors.iter().any(|e| e.kind.as_deref() == Some("RATE_LIMITED"))) {
                return Err(error_for(429, &headers, &text, Utc::now().timestamp()));
            }
            let data = answer.data.ok_or_else(|| Error::CodeHost { status: 502, message: answer.errors.first().map_or("GitHub answered with nothing.".into(), |e| e.message.clone()) })?;
            let Some(project) = data.repository_owner.and_then(|o| o.project_v2) else {
                if token.starts_with("github_pat_") {
                    return Err(refused());
                }
                return Err(Error::CodeHost { status: 404, message: format!("GitHub has no project {owner}/{number} that {} can see.", self.login) });
            };
            let (more, next) = (project.items.page_info.has_next_page, project.items.page_info.end_cursor);
            // With the column field among those an error left out, the read can't tell which column an item is in.
            let column = project.fields.nodes.iter().flatten().filter_map(|f| f.name.as_deref()).find(|n| n.eq_ignore_ascii_case(&field));
            if read.is_none() && column.is_none() && project.fields.nodes.iter().any(Option::is_none) {
                let message = answer.errors.first().map_or("GitHub left out one of the project's fields.".into(), |e| e.message.clone());
                return Err(Error::CodeHost { status: 502, message });
            }
            // `fieldValueByName` matches case exactly, so the first page is read again with the project's spelling.
            if let Some(spelled) = column.filter(|n| *n != field) {
                field = spelled.to_string();
                continue;
            }
            let so_far = read.get_or_insert(Read {
                title: project.title,
                url: project.url,
                fields: project.fields.nodes.into_iter().flatten().filter(|f| f.options.is_some()).collect(),
                items: Vec::new(),
                complete: false,
                cut_short: false,
                error: None,
                kept: Vec::new(),
                slow_until: None,
                held: (access == Access::Read).then(|| held_for(&self.login, &token)),
                access,
            });
            // An error leaves nulls where GitHub couldn't answer, so an item it touched keeps its cached row instead.
            // An error with no path can't say which item it touched: one with no content did. A REDACTED node is
            // GitHub's whole answer for its item, whatever the error says.
            let nodes = project.items.nodes;
            let touched: Vec<usize> = answer.errors.iter().filter_map(GraphError::item).map(|i| i as usize).collect();
            let pathless = answer.errors.iter().any(|e| e.item().is_none() && !e.in_fields());
            whole &= nodes.iter().all(Option::is_some) && !pathless && touched.iter().all(|&i| nodes.get(i).is_some_and(Option::is_some));
            for (i, item) in nodes.into_iter().enumerate() {
                let Some(item) = item else { continue };
                if item.kind != "REDACTED" && (touched.contains(&i) || (pathless && item.content.is_none())) {
                    so_far.kept.push(item.id);
                } else {
                    so_far.items.push(item);
                }
            }
            if let Some(e) = answer.errors.first() {
                so_far.error.get_or_insert_with(|| e.message.clone());
            }
            let rate = data.rate_limit;
            let low = |divisor: u64| rate.as_ref().is_some_and(|r| r.remaining.saturating_mul(divisor) < r.limit);
            // A page that says there is more without a cursor this read hasn't had can't be read on from.
            if more && next.as_ref().is_none_or(|n| !cursors.insert(n.clone())) {
                so_far.cut_short = true;
                break;
            }
            if !more {
                so_far.complete = whole;
                so_far.cut_short = !whole;
                so_far.slow_until = low(SLOW_DIVISOR).then(|| Utc::now() + SLOW_INTERVAL);
                break;
            }
            if low(RESERVE_DIVISOR) {
                so_far.cut_short = true;
                so_far.slow_until = rate.map(|r| r.reset_at);
                break;
            }
            after = next;
        }
        Ok(read.expect("the loop reads at least one page"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_classic_token_reads_with_read_project_writes_with_project_and_is_refused_with_neither() {
        assert_eq!(access_of(Some("repo, read:project")), Some(Access::Read));
        assert_eq!(access_of(Some("project, repo")), Some(Access::Write));
        assert_eq!(access_of(Some("repo, read:org")), None);
        assert_eq!(access_of(None), Some(Access::Read), "a token with no scope list is judged by GitHub's answer");
    }

    #[test]
    fn the_missing_scope_message_names_the_login_and_says_when_gh_did_not_make_the_token() {
        assert!(missing_scope("octo", "gho_x").contains("`gh auth switch -u octo`, then `gh auth refresh -s project`"));
        assert!(missing_scope("octo", "ghp_x").contains("wasn't made by gh"));
        assert!(missing_scope("octo", "github_pat_x").contains("fine-grained"));
    }
}
