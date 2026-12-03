//! What Gossamr stops an agent for on sight, whatever its permission mode: a workflow, or the pipeline's wave, from an
//! agent that isn't a wave's (only the person starts a wave), and a merge from a wave's agent (landing is Gossamr's).
//! It acts on the tool call or permission request the stream shows. A request that waits on an answer never runs; a call
//! the provider allowed by itself may have begun before the stop reaches it, and a workflow's own agents may run
//! commands the stream never shows. Branch protection for admins is what closes that (rule 1).

use harness::event::Body;
use serde_json::Value;

pub const NOT_A_WAVE: &str = "Gossamr stopped this agent: it began to run a workflow or the pipeline's wave, which only a wave you start may do.";
pub const WAVE_MERGES: &str = "Gossamr stopped this wave: its agent began to merge a pull request, and a wave goes only as far as open pull requests. Landing is Gossamr's, once you allow it.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The Workflow tool, or the pipeline's `run-wave` skill.
    Workflow,
    /// A command that merges a pull request: `gh pr merge`, the merge endpoint through `gh api`, or the pipeline's
    /// merge or land scripts.
    Merge,
}

/// Letters, digits and `/` alone, lower case, so spacing, odd hyphens and hidden characters change nothing.
fn bare(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric() || *c == '/').flat_map(char::to_lowercase).collect()
}

fn seen_in(tool: &str, input: &Value) -> Option<Seen> {
    let text = |k: &str| bare(input[k].as_str().unwrap_or_default());
    match tool {
        "Workflow" => Some(Seen::Workflow),
        "Skill" if text("skill").contains("runwave") => Some(Seen::Workflow),
        "Bash" => {
            let command = text("command");
            let merges = command.contains("ghprmerge") || command.contains("mergepr") || command.contains("landcommits") || (command.contains("ghapi") && command.contains("/merge"));
            merges.then_some(Seen::Merge)
        }
        _ => None,
    }
}

/// What `body` begins that may be refused, if anything.
pub fn seen(body: &Body) -> Option<Seen> {
    match body {
        Body::ToolCall { name, input, .. } => seen_in(name, input),
        Body::Permission { tool, input, .. } => seen_in(tool, input),
        _ => None,
    }
}

/// Why the run is stopped for `seen`, when it is: a workflow off a wave, or a merge on one.
pub fn refusal(seen: Seen, wave: bool) -> Option<&'static str> {
    match (seen, wave) {
        (Seen::Workflow, false) => Some(NOT_A_WAVE),
        (Seen::Merge, true) => Some(WAVE_MERGES),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, input: Value) -> Body {
        Body::ToolCall { id: "t1".into(), name: name.into(), input }
    }

    #[test]
    fn a_workflow_or_the_wave_skill_is_seen_however_it_is_spelled_and_only_off_a_wave_refused() {
        for body in [call("Workflow", json!({})), call("Skill", json!({ "skill": "agent-pr-pipeline:run\u{2011}wave" })), call("Skill", json!({ "skill": "run - \u{200b}wave" }))] {
            assert_eq!(seen(&body), Some(Seen::Workflow), "{body:?}");
        }
        assert_eq!(seen(&call("Skill", json!({ "skill": "agent-pr-pipeline:write-goals" }))), None);
        assert_eq!(refusal(Seen::Workflow, false), Some(NOT_A_WAVE));
        assert_eq!(refusal(Seen::Workflow, true), None, "a wave runs its workflow");
    }

    #[test]
    fn a_merge_is_seen_in_a_command_or_a_permission_request_and_only_on_a_wave_refused() {
        let ask = |command: &str| Body::Permission { id: "p1".into(), kind: harness::event::PermissionKind::Command, tool: "Bash".into(), input: json!({ "command": command }) };
        for command in ["gh pr merge 7 --squash", "GH  PR\tMERGE 7", "gh p\u{200b}r merge 7", "bash scripts/merge-pr.sh 7", "./land-commits.sh", "gh api -X PUT repos/acme/webshop/pulls/7/merge"] {
            assert_eq!(seen(&ask(command)), Some(Seen::Merge), "{command}");
            assert_eq!(seen(&call("Bash", json!({ "command": command }))), Some(Seen::Merge), "{command}");
        }
        for command in ["gh pr create --fill", "git push origin wave-h1", "gh pr view 7"] {
            assert_eq!(seen(&ask(command)), None, "{command}");
        }
        assert_eq!(refusal(Seen::Merge, true), Some(WAVE_MERGES));
        assert_eq!(refusal(Seen::Merge, false), None, "an ordinary agent's merge is rule 1's, as before");
    }
}
