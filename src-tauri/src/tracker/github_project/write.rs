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

/// The item behind `item`, refused when it is redacted or in a project other than `owner`'s `number`.
async fn target(client: &Client, (owner, number): (&str, u64), item: &ItemRef, comments: bool) -> Result<(Target, Project)> {
    let found: Found = serde_json::from_value(client.post(TARGET, json!({ "item": item.external_id, "comments": comments })).await?)?;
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
pub async fn apply(client: &Client, project: (&str, u64), field: &str, write: &Write, draft: Option<&Proposal>) -> Result<Applied> {
    match write {
        Write::Transition { item, to } => {
            let (target, project) = target(client, project, item, false).await?;
            let column = project.fields.nodes.iter().find(|f| f.options.is_some() && f.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(field)));
            let Some((field_id, options)) = column.and_then(|f| Some((f.id.clone()?, f.options.as_deref()?))) else {
                return Err(Error::Proposal(format!("The project has no {field} field now, so nothing was written.")));
            };
            // A project takes a move from any column, so one made on GitHub since the draft would be undone unseen.
            if let Some(basis) = draft.and_then(|d| d.basis.as_ref()) {
                let value = target.field_values.iter().flat_map(|v| &v.nodes).find(|v| v.field.as_ref().and_then(|f| f.id.as_deref()) == Some(field_id.as_str()));
                let now = value.and_then(|v| v.option_id.as_deref()).unwrap_or(NO_STATUS);
                if now != basis.status_id {
                    return Err(Error::Proposal(format!(
                        "{} moved on GitHub since this was drafted, so nothing was written. Skip this draft and draft the move again.",
                        item.key
                    )));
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
        _ => return Err(unsupported_write()),
    }
    Ok(Applied::default())
}
