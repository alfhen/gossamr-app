//! What Gossamr stops an agent for on sight, whatever its permission mode: a workflow, the pipeline's wave or a child
//! agent CLI from an agent that isn't a wave's (only the person starts a wave), and from a wave's agent a merge
//! (landing is Gossamr's) or a push to the default branch, the wave's base or by force. It acts on the tool call or
//! permission request the stream shows, and only while the app runs. It is a first line, never a promise: a call the provider allowed by
//! itself may have begun before the stop reaches it, a workflow's own agents (which make most of a wave's pushes) and a
//! child process run commands the stream never shows, and nothing is watched while the app is closed. Only branch
//! protection on the repo, covering direct pushes as well as merges, makes "nothing merges without you" certain (rule 1).

use harness::event::Body;
use serde_json::Value;

pub const NOT_A_WAVE: &str = "Gossamr stopped this agent: it began to run a workflow, the pipeline's wave or another agent, which only a wave you start may do.";
pub const WAVE_MERGES: &str = "Gossamr stopped this wave: its agent began to merge a pull request, and a wave goes only as far as open pull requests. Landing is Gossamr's, once you allow it.";
pub const WAVE_PUSHES: &str = "Gossamr stopped this wave: its agent began to push to the default branch or the wave's base, or by force. A wave pushes only the new branches its pull requests are on.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The Workflow tool, the pipeline's `run-wave` skill, or a command that starts an agent CLI with work to do.
    Workflow,
    /// A command that merges a pull request.
    Merge,
    /// A `git push` to the default branch, by force, or of every branch.
    Push,
}

/// Letters, digits and `/` alone, lower case, so spacing, odd hyphens and hidden characters change nothing.
fn bare(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric() || *c == '/').flat_map(char::to_lowercase).collect()
}

/// A command as a shell reads its words: lower case, any dash a `-`, any line break a newline, hidden characters gone.
fn words_of(command: &str) -> String {
    command
        .chars()
        .filter_map(|c| match c {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => Some('-'),
            '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{85}' | '\u{2028}' | '\u{2029}' => Some('\n'),
            c if c.is_whitespace() => Some(' '),
            c if c.is_alphanumeric() || c.is_ascii_punctuation() => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

/// Each command of `command` on its own, as its words from the program on, past `env`, `sudo`, `VAR=x` and the like.
fn commands(command: &str) -> Vec<Vec<String>> {
    words_of(command)
        .split([';', '|', '&', '(', ')', '`', '$', '\n'])
        .map(|part| {
            let words = part.split_whitespace().map(|w| w.trim_matches(['"', '\'']).to_owned());
            words.skip_while(|w| w.contains('=') || ["env", "exec", "nohup", "command", "time", "sudo"].contains(&w.as_str())).collect::<Vec<_>>()
        })
        .filter(|words| !words.is_empty())
        .collect()
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether a command starts `claude`, `codex` or `agy` with anything but a look at its version or help: a child agent
/// whose stream the app never reads.
fn starts_an_agent(words: &[String]) -> bool {
    ["claude", "codex", "agy"].contains(&name(&words[0])) && words[1..].iter().any(|arg| !["--version", "-v", "--help", "-h"].contains(&arg.as_str()))
}

/// Whether a command runs the pipeline's merge or land script, by itself or through a shell: `cat` or `grep` on one
/// only reads it.
fn runs_a_merge_script(words: &[String]) -> bool {
    let shell = ["bash", "sh", "zsh", "dash", "ksh", "fish", "source", "."].contains(&name(&words[0]));
    let script = if shell { words[1..].iter().find(|w| !w.starts_with('-')) } else { Some(&words[0]) };
    script.is_some_and(|s| ["mergeprsh", "mergewavesh", "landwavesh"].iter().any(|named| bare(name(s)).contains(named)))
}

fn merges(command: &str) -> bool {
    let bare = bare(command);
    bare.contains("ghprmerge") || bare.contains("mergepullrequest") || (bare.contains("pulls/") && bare.contains("/merge")) || commands(command).iter().any(|words| runs_a_merge_script(words))
}

/// Whether a command is a `git push` that names one of `guarded` (the default branch, and a wave's base) as where it
/// goes, forces (`--force`, `--force-with-lease`, `-f` among other short flags, a `+` refspec), or pushes every branch
/// (`--all`, `--mirror`).
fn pushes_past_its_branches(words: &[String], guarded: &[&str]) -> bool {
    if name(&words[0]) != "git" {
        return false;
    }
    let Some(push) = words.iter().position(|word| word == "push") else { return false };
    let guarded: Vec<String> = guarded.iter().filter(|b| !b.is_empty()).map(|b| b.to_lowercase()).collect();
    words[push + 1..].iter().any(|arg| match arg.strip_prefix("--") {
        Some(long) => long.starts_with("force") || long == "all" || long == "mirror",
        None if arg.starts_with('-') => arg.contains('f'),
        None => {
            let to = arg.rsplit(':').next().unwrap_or(arg);
            arg.starts_with('+') || guarded.iter().any(|b| to.strip_prefix("refs/heads/").unwrap_or(to) == b)
        }
    })
}

fn seen_in(tool: &str, input: &Value, guarded: &[&str]) -> Vec<Seen> {
    let text = |k: &str| input[k].as_str().unwrap_or_default();
    match tool {
        "Workflow" => vec![Seen::Workflow],
        "Skill" if bare(text("skill")).contains("runwave") => vec![Seen::Workflow],
        // Each rule on its own, so a merge in a command doesn't hide the agent it starts after it.
        "Bash" => {
            let command = text("command");
            let mut seen = Vec::new();
            if merges(command) {
                seen.push(Seen::Merge);
            }
            if commands(command).iter().any(|words| starts_an_agent(words)) {
                seen.push(Seen::Workflow);
            }
            if commands(command).iter().any(|words| pushes_past_its_branches(words, guarded)) {
                seen.push(Seen::Push);
            }
            seen
        }
        _ => Vec::new(),
    }
}

/// What `body` begins that may be refused, on a run whose agent may not push to `guarded`: its base, and the default
/// branch when that is another.
pub fn seen(body: &Body, guarded: &[&str]) -> Vec<Seen> {
    match body {
        Body::ToolCall { name, input, .. } => seen_in(name, input, guarded),
        Body::Permission { tool, input, .. } => seen_in(tool, input, guarded),
        _ => Vec::new(),
    }
}

/// Why the run is stopped for `seen`, when it is: a workflow or child agent off a wave, or a merge or a push past its
/// branches on one. `wave` is none when the run couldn't be told from a wave's, and then all are refused.
pub fn refusal(seen: Seen, wave: Option<bool>) -> Option<&'static str> {
    match (seen, wave) {
        (Seen::Workflow, Some(true)) | (Seen::Merge | Seen::Push, Some(false)) => None,
        (Seen::Workflow, _) => Some(NOT_A_WAVE),
        (Seen::Merge, _) => Some(WAVE_MERGES),
        (Seen::Push, _) => Some(WAVE_PUSHES),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, input: Value) -> Body {
        Body::ToolCall { id: "t1".into(), name: name.into(), input }
    }

    fn bash(command: &str) -> Body {
        call("Bash", json!({ "command": command }))
    }

    #[test]
    fn a_workflow_or_the_wave_skill_is_seen_however_it_is_spelled_and_only_off_a_known_wave_refused() {
        for body in [call("Workflow", json!({})), call("Skill", json!({ "skill": "agent-pr-pipeline:run\u{2011}wave" })), call("Skill", json!({ "skill": "run - \u{200b}wave" }))] {
            assert_eq!(seen(&body, &["main"]), vec![Seen::Workflow], "{body:?}");
        }
        assert_eq!(seen(&call("Skill", json!({ "skill": "agent-pr-pipeline:write-goals" })), &["main"]), vec![]);
        assert_eq!(refusal(Seen::Workflow, Some(false)), Some(NOT_A_WAVE));
        assert_eq!(refusal(Seen::Workflow, None), Some(NOT_A_WAVE), "a run that can't be told from a wave's runs no workflow");
        assert_eq!(refusal(Seen::Workflow, Some(true)), None, "a wave runs its workflow");
    }

    #[test]
    fn a_child_agent_cli_with_work_to_do_is_seen_as_a_wave_start_in_any_command_of_a_line() {
        for command in [
            "claude -p 'run the wave on H3'",
            "cd /tmp && CLAUDE_CONFIG_DIR=x /usr/local/bin/claude --print go",
            "codex exec 'merge it'",
            "nohup agy -p go &",
            "echo hi; c\u{200b}laude \u{2011}p go",
            "(codex e go)",
            "echo ready\nclaude -p go",
            "echo ready\u{2028}claude -p go",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        for command in ["claude --version", "codex --help", "grep claude notes.md", "git log --author codex", "ls claude-files"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
    }

    #[test]
    fn a_merge_does_not_hide_the_child_agent_after_it_so_each_run_refuses_its_own() {
        let both = seen(&bash("gh pr merge 7; claude -p go"), &["main"]);
        assert_eq!(both, vec![Seen::Merge, Seen::Workflow]);
        assert_eq!(both.iter().find_map(|s| refusal(*s, Some(false))), Some(NOT_A_WAVE));
        assert_eq!(both.iter().find_map(|s| refusal(*s, Some(true))), Some(WAVE_MERGES));
    }

    #[test]
    fn a_merge_is_seen_in_a_command_or_a_permission_request_by_any_path_and_only_off_an_ordinary_run_refused() {
        let ask = |command: &str| Body::Permission { id: "p1".into(), kind: harness::event::PermissionKind::Command, tool: "Bash".into(), input: json!({ "command": command }) };
        for command in [
            "gh pr merge 7 --squash",
            "GH  PR\tMERGE 7",
            "gh p\u{200b}r merge 7",
            "bash scripts/merge-pr.sh 7",
            "bash -x scripts/merge-wave.sh",
            "sh scripts/merge-wave.sh",
            "./scripts/land-wave.sh 7",
            "cd repo && ./scripts/merge\u{2011}wave.sh",
            "gh api -X PUT repos/acme/webshop/pulls/7/merge",
            "curl -X PUT -H 'Authorization: token x' https://api.github.com/repos/acme/webshop/pulls/7/merge",
            "gh api graphql -f query='mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
        ] {
            assert_eq!(seen(&ask(command), &["main"]), vec![Seen::Merge], "{command}");
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Merge], "{command}");
        }
        let reads = ["cat scripts/merge-wave.sh", "less scripts/land-wave.sh", "grep gh scripts/merge-pr.sh", "head -20 scripts/merge-wave.sh", "sed -n 1,40p scripts/land-wave.sh"];
        for command in ["gh pr create --fill", "git push origin wave-h1", "gh pr view 7", "git merge pr-7-base", "./land-commits.sh"].into_iter().chain(reads) {
            assert_eq!(seen(&ask(command), &["main"]), vec![], "{command}");
        }
        assert_eq!(refusal(Seen::Merge, Some(true)), Some(WAVE_MERGES));
        assert_eq!(refusal(Seen::Merge, None), Some(WAVE_MERGES));
        assert_eq!(refusal(Seen::Merge, Some(false)), None, "an ordinary agent's merge is rule 1's, as before");
    }

    #[test]
    fn a_push_to_the_default_branch_by_force_or_of_every_branch_is_seen_and_only_a_waves_refused() {
        for command in [
            "git push origin HEAD:main",
            "git push origin main",
            "git push origin wave-h1:refs/heads/main",
            "GIT_TRACE=1 git -C repo push origin HEAD:MAIN",
            "git push --force origin feat/cart",
            "git push -f origin feat/cart",
            "git push -uf origin feat/cart",
            "git push --force-with-lease origin feat/cart",
            "git push origin +feat/cart",
            "git push --all origin",
            "git push --mirror origin",
            "git add -A && git commit -m x && git push origin HEAD:main",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Push], "{command}");
        }
        for command in ["git push -u origin feat/cart", "git push origin HEAD:feat/cart", "git push", "git push origin fix/main-menu", "git fetch origin main", "git log main", "echo git push origin main > notes.md"] {
            assert!(!seen(&bash(command), &["main"]).contains(&Seen::Push), "{command}");
        }
        assert_eq!(seen(&bash("git push origin trunk"), &["trunk"]), vec![Seen::Push], "the run's own default branch");
        assert_eq!(refusal(Seen::Push, Some(true)), Some(WAVE_PUSHES));
        assert_eq!(refusal(Seen::Push, None), Some(WAVE_PUSHES));
        assert_eq!(refusal(Seen::Push, Some(false)), None, "an ordinary agent pushes its own branch, as its brief says");
    }

    #[test]
    fn a_push_to_a_waves_base_or_to_the_default_branch_beside_it_is_seen() {
        let guarded = ["harness", "main"];
        for command in ["git push origin harness", "git push origin HEAD:harness", "git push origin wave-h1:refs/heads/harness", "git push origin HEAD:main", "git push origin main"] {
            assert_eq!(seen(&bash(command), &guarded), vec![Seen::Push], "{command}");
        }
        for command in ["git push -u origin feat/cart", "git push origin HEAD:feat/harness-menu"] {
            assert!(seen(&bash(command), &guarded).is_empty(), "{command}");
        }
        assert!(WAVE_PUSHES.contains("the wave's base"));
    }
}
