//! A project's writes, each from a draft you approved: one read of the item, then exactly one mutation.

use serde::Deserialize;
use serde_json::json;

use super::graphql::{Client, Field, Login, Nodes};
use super::NO_STATUS;
use crate::domain::{ItemRef, Write};
use crate::error::{Error, Result};
use crate::tracker::Applied;

/// What a write needs to know of the item: what it is, what it holds, and its project's single-select fields.
const TARGET: &str = r#"query($item: ID!) {
  node(id: $item) {
    ... on ProjectV2Item {
      type
      content { ... on Issue { id } ... on PullRequest { id } }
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
struct Target {
    #[serde(rename = "type")]
    kind: Option<String>,
    content: Option<Content>,
    project: Option<Project>,
}

#[derive(Deserialize)]
struct Content {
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
async fn target(client: &Client, (owner, number): (&str, u64), item: &ItemRef) -> Result<(Target, Project)> {
    let found: Found = serde_json::from_value(client.post(TARGET, json!({ "item": item.external_id })).await?)?;
    let mut target = found.node.ok_or_else(|| Error::Api { status: 404, message: format!("{} is no longer in the project", item.key) })?;
    if target.kind.as_deref() == Some("REDACTED") {
        return Err(redacted());
    }
    let project = target.project.take().ok_or_else(|| Error::Api { status: 404, message: format!("{} is no longer in the project", item.key) })?;
    // The token can write to every project the login can, so a draft naming another project's item stops here.
    if project.number != number || !project.owner.as_ref().is_some_and(|o| o.login.eq_ignore_ascii_case(owner)) {
        return Err(Error::Proposal(format!("That item isn't in {owner}/{number}, so Gossamr writes nothing to it.")));
    }
    Ok((target, project))
}

pub fn redacted() -> Error {
    Error::Proposal("That item is in a repository this login can't see, so Gossamr writes nothing to it.".into())
}

pub fn no_comments() -> Error {
    Error::Proposal("A draft issue has no comments on GitHub.".into())
}

/// `write` on `owner`'s project `number`, as the person approved it. `field` is the single-select field the columns
/// come from.
pub async fn apply(client: &Client, project: (&str, u64), field: &str, write: &Write) -> Result<Applied> {
    match write {
        Write::Transition { item, to } => {
            let (_, project) = target(client, project, item).await?;
            let column = project.fields.nodes.iter().find(|f| f.options.is_some() && f.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(field)));
            let Some((field_id, options)) = column.and_then(|f| Some((f.id.clone()?, f.options.as_deref()?))) else {
                return Err(Error::Proposal(format!("The project has no {field} field now.")));
            };
            let mut input = json!({ "projectId": project.id, "itemId": item.external_id, "fieldId": field_id });
            // A status move sets the field only: it never opens or closes the item's issue.
            if to == NO_STATUS {
                client.post(CLEAR, json!({ "input": input })).await?;
            } else if options.iter().any(|o| o.id == *to) {
                input["value"] = json!({ "singleSelectOptionId": to });
                client.post(SET, json!({ "input": input })).await?;
            } else {
                return Err(Error::Proposal(format!("{field} has no such option now.")));
            }
        }
        Write::Comment { item, body } => {
            let (target, _) = target(client, project, item).await?;
            // Only an issue or a pull request answers with an id (`TARGET`), and only they take comments.
            let subject = target.content.and_then(|c| c.id).ok_or_else(no_comments)?;
            client.post(COMMENT, json!({ "input": { "subjectId": subject, "body": body.to_markdown() } })).await?;
        }
        _ => return Err(Error::Proposal("Gossamr can't make that change to a GitHub Project yet.".into())),
    }
    Ok(Applied::default())
}
