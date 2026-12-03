//! A project's writes, each from a draft you approved: one read of the item, then exactly one mutation.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

use super::graphql::{Client, Field, Login, Nodes};
use super::NO_STATUS;
use crate::domain::{ItemRef, Proposal, Write};
use crate::error::{Error, Result};
use crate::tracker::Applied;

/// What a write needs to know of the item: what it is, what it holds, its single-select values, and its project's
/// single-select fields. With `$comments`, also the latest comments on its issue or pull request.
const TARGET: &str = r#"query($item: ID!, $comments: Boolean!) {
  node(id: $item) {
    ... on ProjectV2Item {
      type
      content {
        ... on Issue { id comments(last: 50) @include(if: $comments) { nodes { body createdAt viewerDidAuthor } } }
        ... on PullRequest { id comments(last: 50) @include(if: $comments) { nodes { body createdAt viewerDidAuthor } } }
      }
      fieldValues(first: 50) { nodes { ... on ProjectV2ItemFieldSingleSelectValue { optionId field { ... on ProjectV2SingleSelectField { id } } } } }
      project { id number owner { ... on User { login } ... on Organization { login } } fields(first: 50) { nodes { ... on ProjectV2SingleSelectField { id name options { id name } } } } }
    }
  }
}"#;
const SET: &str = "mutation($input: UpdateProjectV2ItemFieldValueInput!) { updateProjectV2ItemFieldValue(input: $input) { projectV2Item { id } } }";
const CLEAR: &str = "mutation($input: ClearProjectV2ItemFieldValueInput!) { clearProjectV2ItemFieldValue(input: $input) { projectV2Item { id } } }";
const COMMENT: &str = "mutation($input: AddCommentInput!) { addComment(input: $input) { commentEdge { node { id } } } }";
/// The project's id and, with `$withRepo`, the repository a new issue goes in. With `$made`, also what this login made
/// there since `$since`: the project's newest items and the repository's issues.
const PLACE: &str = r#"query($owner: String!, $number: Int!, $repoOwner: String!, $repoName: String!, $withRepo: Boolean!, $made: Boolean!, $since: DateTime) {
  viewer @include(if: $made) { login }
  repositoryOwner(login: $owner) { ... on User { projectV2(number: $number) { ...M } } ... on Organization { projectV2(number: $number) { ...M } } }
  repository(owner: $repoOwner, name: $repoName) @include(if: $withRepo) {
    id nameWithOwner viewerPermission hasIssuesEnabled
    issues(first: 50, orderBy: { field: CREATED_AT, direction: DESC }, filterBy: { since: $since }) @include(if: $made) {
      nodes { number title createdAt viewerDidAuthor projectItems(first: 20) { nodes { id project { id } } } }
    }
  }
}
fragment M on ProjectV2 { id items(last: 100) @include(if: $made) { nodes { id type content { ... on DraftIssue { title createdAt creator { login } } } } } }"#;
const DRAFT: &str = "mutation($input: AddProjectV2DraftIssueInput!) { addProjectV2DraftIssue(input: $input) { projectItem { id } } }";
const ISSUE: &str = "mutation($input: CreateIssueInput!) { createIssue(input: $input) { issue { projectItems(first: 20) { nodes { id project { id } } } } } }";
const CONVERT: &str = "mutation($input: ConvertProjectV2DraftIssueItemToIssueInput!) { convertProjectV2DraftIssueItemToIssue(input: $input) { item { id } } }";

#[derive(Deserialize)]
struct Found {
    node: Option<Target>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    #[serde(rename = "type")]
    kind: Option<String>,
    content: Option<Content>,
    field_values: Option<Nodes<Value>>,
    project: Option<Project>,
}

#[derive(Deserialize)]
struct Content {
    id: Option<String>,
    comments: Option<Nodes<Posted>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Posted {
    body: String,
    created_at: DateTime<Utc>,
    viewer_did_author: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Value {
    option_id: Option<String>,
    field: Option<FieldId>,
}

#[derive(Deserialize)]
struct FieldId {
    id: Option<String>,
}

#[derive(Deserialize)]
struct Project {
    id: String,
    number: u64,
    owner: Option<Login>,
    fields: Nodes<Field>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Place {
    viewer: Option<Login>,
    repository_owner: Option<Owner>,
    repository: Option<Repo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    project_v2: Option<PlaceProject>,
}

#[derive(Deserialize)]
struct PlaceProject {
    id: String,
    items: Option<Nodes<Made>>,
}

#[derive(Deserialize)]
struct Made {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    content: Option<MadeDraft>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MadeDraft {
    title: Option<String>,
    created_at: Option<DateTime<Utc>>,
    creator: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Opened {
    number: u64,
    title: String,
    created_at: DateTime<Utc>,
    viewer_did_author: bool,
    project_items: Nodes<InProject>,
}

#[derive(Deserialize)]
struct InProject {
    id: String,
    project: NodeId,
}

#[derive(Deserialize)]
struct NodeId {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    id: String,
    name_with_owner: String,
    viewer_permission: Option<String>,
    has_issues_enabled: bool,
    issues: Option<Nodes<Opened>>,
}

/// Where a new item goes, and the item this login already made there with the same title, if any.
struct Placed {
    project: String,
    repo: Option<String>,
    made: Option<String>,
}

/// A read before any mutation: when it fails, the draft can say for sure that nothing was written.
async fn read(client: &Client, query: &str, variables: serde_json::Value) -> Result<serde_json::Value> {
    client.post(query, variables).await.map_err(|e| Error::Proposal(format!("{e} Gossamr didn't get that far, so nothing was written.")))
}

/// What a create whose answer was lost looks for: the item this login made with `title` since `since`, which no other
/// draft made (`taken`).
struct Lost<'a> {
    title: &'a str,
    since: DateTime<Utc>,
    taken: &'a [String],
}

fn made_by_another_draft() -> Error {
    Error::Proposal("An item with this title was made by another draft. Check GitHub, then skip or edit this one.".into())
}

/// The project's id, and the id of `repo` when it is a repository this login can write and open issues in. With
/// `made`, also the item this login made with that title since then: a create whose answer was lost made it, and
/// sending the create again would make a second one.
async fn place(client: &Client, (owner, number): (&str, u64), repo: Option<&str>, made: Option<Lost<'_>>) -> Result<Placed> {
    let (repo_owner, repo_name) = match repo {
        Some(name) => name.split_once('/').ok_or_else(|| Error::Proposal(format!("{name} isn't a repository as owner/name, so nothing was written.")))?,
        None => ("", ""),
    };
    let vars = json!({ "owner": owner, "number": number, "repoOwner": repo_owner, "repoName": repo_name, "withRepo": repo.is_some(), "made": made.is_some(), "since": made.as_ref().map(|m| m.since) });
    let place: Place = serde_json::from_value(read(client, PLACE, vars).await?)?;
    let project = place.repository_owner.and_then(|o| o.project_v2).ok_or_else(|| Error::Proposal(format!("This login can't see {owner}/{number} now, so nothing was written.")))?;
    let me = place.viewer.map(|v| v.login);
    let Some(name) = repo else {
        let mine = |c: &MadeDraft| c.creator.as_ref().zip(me.as_ref()).is_some_and(|(c, me)| c.login.eq_ignore_ascii_case(me));
        let Some(made) = made else { return Ok(Placed { project: project.id, repo: None, made: None }) };
        let items = project.items.as_ref().map(|i| i.nodes.as_slice()).unwrap_or_default();
        let same = |c: &MadeDraft| mine(c) && c.title.as_deref().map(str::trim) == Some(made.title) && c.created_at.is_some_and(|at| at >= made.since);
        let mut found = items.iter().rev().filter(|i| i.kind == "DRAFT_ISSUE" && i.content.as_ref().is_some_and(same)).peekable();
        let another = found.peek().is_some();
        return match found.find(|i| !made.taken.contains(&i.id)) {
            Some(item) => Ok(Placed { project: project.id, repo: None, made: Some(item.id.clone()) }),
            None if another => Err(made_by_another_draft()),
            None => Ok(Placed { project: project.id, repo: None, made: None }),
        };
    };
    let found = place.repository.filter(|r| r.name_with_owner.eq_ignore_ascii_case(name));
    let Some(found) = found else { return Err(Error::Proposal(format!("This login can't see {name}, so nothing was written."))) };
    if !matches!(found.viewer_permission.as_deref(), Some("WRITE" | "MAINTAIN" | "ADMIN")) {
        return Err(Error::Proposal(format!("This login can't write to {name}, so nothing was written.")));
    }
    if !found.has_issues_enabled {
        return Err(Error::Proposal(format!("{name} has issues turned off, so nothing was written.")));
    }
    let Some(made) = made else { return Ok(Placed { project: project.id, repo: Some(found.id), made: None }) };
    let issues = found.issues.as_ref().map(|i| i.nodes.as_slice()).unwrap_or_default();
    let mut another = false;
    for issue in issues.iter().filter(|i| i.viewer_did_author && i.title.trim() == made.title && i.created_at >= made.since) {
        match issue.project_items.nodes.iter().find(|i| i.project.id == project.id) {
            Some(item) if made.taken.contains(&item.id) => another = true,
            Some(item) => return Ok(Placed { project: project.id, repo: Some(found.id), made: Some(item.id.clone()) }),
            None => {
                let what = format!("{name}#{}", issue.number);
                return Err(Error::Proposal(format!("This login opened {what} with this title since this was drafted, and it isn't in the project, so nothing was written. Add {what} to the project on GitHub, or skip this draft.")));
            }
        }
    }
    if another {
        return Err(made_by_another_draft());
    }
    Ok(Placed { project: project.id, repo: Some(found.id), made: None })
}

/// The item behind `item`, refused when it is redacted or in a project other than `owner`'s `number`.
async fn target(client: &Client, (owner, number): (&str, u64), item: &ItemRef, comments: bool) -> Result<(Target, Project)> {
    let found: Found = serde_json::from_value(read(client, TARGET, json!({ "item": item.external_id, "comments": comments })).await?)?;
    let gone = || Error::Proposal(format!("{} is no longer in the project, so nothing was written.", item.key));
    let mut target = found.node.ok_or_else(gone)?;
    if target.kind.as_deref() == Some("REDACTED") {
        return Err(redacted());
    }
    let project = target.project.take().ok_or_else(gone)?;
    // The token can write to every project the login can, so a draft naming another project's item stops here.
    if project.number != number || !project.owner.as_ref().is_some_and(|o| o.login.eq_ignore_ascii_case(owner)) {
        return Err(Error::Proposal(format!("That item isn't in {owner}/{number}, so nothing was written to it.")));
    }
    Ok((target, project))
}

// A refusal at approval says "nothing was written", so the draft isn't kept as one that may have been sent.
pub fn redacted() -> Error {
    Error::Proposal("That item is in a repository this login can't see, so nothing was written to it.".into())
}

pub fn no_comments() -> Error {
    Error::Proposal("A draft issue has no comments on GitHub, so nothing was written.".into())
}

/// Core re-reads the item after this refusal, so the board shows the column GitHub has.
pub fn moved(key: &str) -> Error {
    Error::Proposal(format!("{key} is in another column on GitHub than this draft was made from, so nothing was written. Wait for the board to show where it is now, then approve again or skip this draft."))
}

pub fn unsupported_write() -> Error {
    Error::Proposal("Gossamr can't make that change to a GitHub Project yet, so nothing was written.".into())
}

/// GitHub may answer a comment with `\r\n` line ends.
fn same_text(a: &str, b: &str) -> bool {
    a.replace("\r\n", "\n").trim() == b.replace("\r\n", "\n").trim()
}

/// `write` on `owner`'s project `number`, as the person approved it in `draft`. `field` is the single-select field the
/// columns come from. A move goes only from the column the draft was made in, and a comment that an earlier attempt
/// already posted isn't posted again.
pub async fn apply(client: &Client, project: (&str, u64), field: &str, write: &Write, draft: Option<&Proposal>, taken: &[String]) -> Result<Applied> {
    match write {
        Write::Transition { item, to } => {
            let (target, project) = target(client, project, item, false).await?;
            let column = project.fields.nodes.iter().find(|f| f.options.is_some() && f.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(field)));
            let Some((field_id, options)) = column.and_then(|f| Some((f.id.clone()?, f.options.as_deref()?))) else {
                return Err(Error::Proposal(format!("The project has no {field} field now, so nothing was written.")));
            };
            // A project takes a move from any column, so one made on GitHub since the draft would be undone unseen.
            // A draft made before the item was cached has no column to compare, so it is refused the same way.
            if let Some(draft) = draft {
                let value = target.field_values.iter().flat_map(|v| &v.nodes).find(|v| v.field.as_ref().and_then(|f| f.id.as_deref()) == Some(field_id.as_str()));
                let now = value.and_then(|v| v.option_id.as_deref()).unwrap_or(NO_STATUS);
                if draft.basis.as_ref().is_none_or(|b| now != b.status_id) {
                    return Err(moved(&item.key));
                }
            }
            let mut input = json!({ "projectId": project.id, "itemId": item.external_id, "fieldId": field_id });
            // A status move sets the field only: it never opens or closes the item's issue.
            if to == NO_STATUS {
                client.post(CLEAR, json!({ "input": input })).await?;
            } else if options.iter().any(|o| o.id == *to) {
                input["value"] = json!({ "singleSelectOptionId": to });
                client.post(SET, json!({ "input": input })).await?;
            } else {
                return Err(Error::Proposal(format!("{field} has no such option now, so nothing was written.")));
            }
        }
        Write::Comment { item, body } => {
            let (target, _) = target(client, project, item, draft.is_some()).await?;
            let body = body.to_markdown();
            let content = match (target.kind.as_deref(), target.content) {
                (Some("DRAFT_ISSUE"), _) => return Err(no_comments()),
                (_, Some(c)) if c.id.is_some() => c,
                _ => return Err(Error::Proposal("GitHub doesn't show this login that item's issue or pull request, so nothing was written.".into())),
            };
            // A post that timed out or failed may have landed; the draft can be approved again, and this login's
            // same words since it was drafted are that post.
            if let Some(since) = draft.map(|d| d.created_at) {
                if content.comments.iter().flat_map(|c| &c.nodes).any(|c| c.viewer_did_author && c.created_at >= since && same_text(&c.body, &body)) {
                    return Ok(Applied::default());
                }
            }
            client.post(COMMENT, json!({ "input": { "subjectId": content.id, "body": body } })).await?;
        }
        Write::Create { container, fields, link } => {
            if container.external_id != format!("{}/{}", project.0.to_ascii_lowercase(), project.1) {
                return Err(Error::Proposal(format!("That isn't {}/{}, so nothing was written.", project.0, project.1)));
            }
            if link.is_some() || fields.assignee.is_some() || fields.parent.is_some() || fields.priority.is_some() || !fields.labels.is_empty() {
                return Err(unsupported_write());
            }
            let title = fields.title.trim();
            // Only a retry whose last answer was lost looks: another draft with the same title is an item of its own.
            let unsure = draft.filter(|d| crate::proposals::attempt_unconfirmed(d));
            let placed = place(client, project, fields.repo.as_deref(), unsure.map(|d| Lost { title, since: d.created_at, taken })).await?;
            if let Some(id) = placed.made {
                return Ok(Applied { created: vec![ItemRef { connection_id: container.connection_id.clone(), key: id.clone(), external_id: id }], error: None });
            }
            let (project_id, body) = (placed.project, fields.body.to_markdown());
            let made = match placed.repo {
                None => client.post(DRAFT, json!({ "input": { "projectId": project_id, "title": title, "body": body } })).await?["addProjectV2DraftIssue"]["projectItem"]["id"].as_str().map(String::from),
                Some(repo_id) => {
                    let data = client.post(ISSUE, json!({ "input": { "repositoryId": repo_id, "title": title, "body": body, "projectV2Ids": [project_id] } })).await?;
                    let items = data["createIssue"]["issue"]["projectItems"]["nodes"].as_array().cloned().unwrap_or_default();
                    items.iter().find(|i| i["project"]["id"] == project_id.as_str()).and_then(|i| i["id"].as_str()).map(String::from)
                }
            };
            let created = made.map(|id| ItemRef { connection_id: container.connection_id.clone(), key: id.clone(), external_id: id });
            return Ok(Applied { created: created.into_iter().collect(), error: None });
        }
        Write::Convert { item, repo } => {
            let (target, _) = target(client, project, item, false).await?;
            if target.kind.as_deref() != Some("DRAFT_ISSUE") {
                return Err(Error::Proposal(format!("{} is already an issue or pull request, so nothing was written.", item.key)));
            }
            let repo_id = place(client, project, Some(repo), None).await?.repo;
            // The item stays the same project item, so it keeps its key, its workstream and its drafts.
            client.post(CONVERT, json!({ "input": { "itemId": item.external_id, "repositoryId": repo_id } })).await?;
        }
        _ => return Err(unsupported_write()),
    }
    Ok(Applied::default())
}
