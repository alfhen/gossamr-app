//! What Gossamr stops an agent for on sight, whatever its permission mode: a workflow, the pipeline's wave or a child
//! agent CLI from an agent that isn't a wave's (only the person starts a wave), and from a wave's agent a merge
//! (landing is Gossamr's) or a push to the default branch or by force. It acts on the tool call or permission request
//! the stream shows, and only while the app runs. It is a first line, never a promise: a call the provider allowed by
//! itself may have begun before the stop reaches it, a workflow's own agents (which make most of a wave's pushes) and a
//! child process run commands the stream never shows, and nothing is watched while the app is closed. Only branch
//! protection on the repo, covering direct pushes as well as merges, makes "nothing merges without you" certain (rule 1).

use harness::event::Body;
use serde_json::Value;

pub const NOT_A_WAVE: &str = "Gossamr stopped this agent: it began to run a workflow, the pipeline's wave or another agent, which only a wave you start may do.";
pub const WAVE_MERGES: &str = "Gossamr stopped this wave: its agent began to merge a pull request, and a wave goes only as far as open pull requests. Landing is Gossamr's, once you allow it.";
pub const WAVE_PUSHES: &str = "Gossamr stopped this wave: its agent began to push to the default branch, or by force. A wave pushes only the new branches its pull requests are on.";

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
/// Quoted text, a heredoc's lines and a comment are data, as a shell reads them: `echo "Claude went away"` starts no
/// agent. What a shell would still run is read as commands: `$(…)` and backquotes, also inside double quotes and an
/// unquoted heredoc, and the script of `sh -c` or `eval`.
fn commands(command: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    Shell::read(&words_of(command), &mut found);
    found
}

/// Reads one shell text into its commands.
struct Shell<'a> {
    found: &'a mut Vec<Vec<String>>,
    words: Vec<String>,
    word: Option<String>,
    /// Heredocs opened on the current line, whose bodies start on the next: the end word, `<<-`, and a quoted end word.
    heredocs: Vec<(String, bool, bool)>,
}

impl<'a> Shell<'a> {
    fn read(text: &str, found: &'a mut Vec<Vec<String>>) {
        let mut shell = Shell { found, words: Vec::new(), word: None, heredocs: Vec::new() };
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            match c {
                '\\' if chars.get(i) == Some(&'\n') => i += 1,
                '\\' => {
                    if let Some(&next) = chars.get(i) {
                        shell.push(next);
                        i += 1;
                    }
                }
                '\'' => {
                    let end = chars[i..].iter().position(|&c| c == '\'').map_or(chars.len(), |at| i + at);
                    shell.word.get_or_insert_with(String::new).extend(&chars[i..end]);
                    i = end + 1;
                }
                '"' => i = shell.double_quoted(&chars, i),
                '$' if chars.get(i) == Some(&'(') => {
                    let end = closing_paren(&chars, i + 1);
                    shell.substitution(&chars[i + 1..end]);
                    i = end + 1;
                }
                '`' => {
                    let end = chars[i..].iter().position(|&c| c == '`').map_or(chars.len(), |at| i + at);
                    shell.substitution(&chars[i..end]);
                    i = end + 1;
                }
                '#' if shell.word.is_none() => i = chars[i..].iter().position(|&c| c == '\n').map_or(chars.len(), |at| i + at),
                // A here-string's word is an argument, read as any other.
                '<' if chars[i..].starts_with(&['<', '<']) => {
                    shell.push_str("<<<");
                    i += 2;
                }
                '<' if chars.get(i) == Some(&'<') => i = shell.heredoc(&chars, i + 1),
                ';' | '|' | '&' | '(' | ')' => shell.end_command(),
                '\n' => {
                    shell.end_command();
                    i = shell.heredoc_bodies(&chars, i);
                }
                c if c.is_whitespace() => shell.end_word(),
                c => shell.push(c),
            }
        }
        shell.end_command();
    }

    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    fn push_str(&mut self, s: &str) {
        self.word.get_or_insert_with(String::new).push_str(s);
    }

    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            self.words.push(word);
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        let words: Vec<String> = std::mem::take(&mut self.words)
            .into_iter()
            .skip_while(|w| w.contains('=') || ["env", "exec", "nohup", "command", "time", "sudo"].contains(&w.as_str()))
            .collect();
        if words.is_empty() {
            return;
        }
        // A shell's `-c` script and `eval`'s words are run, not read.
        let script = match name(&words[0]) {
            "eval" => Some(words[1..].join(" ")),
            program if ["bash", "sh", "zsh", "dash", "ksh", "fish"].contains(&program) => {
                let flag = words[1..].iter().position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'));
                flag.and_then(|at| words.get(at + 2)).cloned()
            }
            _ => None,
        };
        self.found.push(words);
        if let Some(script) = script {
            Shell::read(&script, self.found);
        }
    }

    fn substitution(&mut self, inner: &[char]) {
        Shell::read(&inner.iter().collect::<String>(), self.found);
    }

    /// Reads a double-quoted string from `i`, just past its opening quote, as data but for its substitutions, and gives
    /// where reading goes on.
    fn double_quoted(&mut self, chars: &[char], mut i: usize) -> usize {
        let word = self.word.get_or_insert_with(String::new);
        let mut inner = Vec::new();
        while i < chars.len() && chars[i] != '"' {
            match chars[i] {
                '\\' if i + 1 < chars.len() => {
                    word.push(chars[i + 1]);
                    i += 2;
                }
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let end = closing_paren(chars, i + 2);
                    inner.push(chars[i + 2..end].iter().collect::<String>());
                    i = end + 1;
                }
                '`' => {
                    let end = chars[i + 1..].iter().position(|&c| c == '`').map_or(chars.len(), |at| i + 1 + at);
                    inner.push(chars[i + 1..end].iter().collect::<String>());
                    i = end + 1;
                }
                c => {
                    word.push(c);
                    i += 1;
                }
            }
        }
        for script in inner {
            Shell::read(&script, self.found);
        }
        i + 1
    }

    /// Notes a heredoc whose `<<` ends just before `i`, and gives where its end word ends.
    fn heredoc(&mut self, chars: &[char], mut i: usize) -> usize {
        let dash = chars.get(i) == Some(&'-');
        if dash {
            i += 1;
        }
        while chars.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
            i += 1;
        }
        let (mut end, mut quoted) = (String::new(), false);
        while let Some(&c) = chars.get(i) {
            match c {
                '\'' | '"' | '\\' => quoted = true,
                c if c.is_whitespace() || [';', '|', '&', '(', ')', '<', '>'].contains(&c) => break,
                c => end.push(c),
            }
            i += 1;
        }
        if !end.is_empty() {
            self.heredocs.push((end, dash, quoted));
        }
        i
    }

    /// Skips the bodies of the heredocs the line just ended opened, from `i`, the start of the next line, and gives
    /// where commands go on. An unquoted heredoc's substitutions still run.
    fn heredoc_bodies(&mut self, chars: &[char], mut i: usize) -> usize {
        for (end, dash, quoted) in std::mem::take(&mut self.heredocs) {
            while i < chars.len() {
                let stop = chars[i..].iter().position(|&c| c == '\n').map_or(chars.len(), |at| i + at);
                let line: String = chars[i..stop].iter().collect();
                i = stop + 1;
                let line = if dash { line.trim_start_matches('\t') } else { line.as_str() };
                if line == end {
                    break;
                }
                if !quoted {
                    self.unquoted_body_line(line);
                }
            }
        }
        i.min(chars.len())
    }

    fn unquoted_body_line(&mut self, line: &str) {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '\\' => i += 2,
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let end = closing_paren(&chars, i + 2);
                    self.substitution(&chars[i + 2..end]);
                    i = end + 1;
                }
                '`' => {
                    let end = chars[i + 1..].iter().position(|&c| c == '`').map_or(chars.len(), |at| i + 1 + at);
                    self.substitution(&chars[i + 1..end]);
                    i = end + 1;
                }
                _ => i += 1,
            }
        }
    }
}

/// Where the `)` that closes a `$(` whose inside starts at `from` is, or the end: nested parentheses counted, quoted
/// ones skipped.
fn closing_paren(chars: &[char], from: usize) -> usize {
    let (mut depth, mut quote, mut i) = (0usize, None, from);
    while i < chars.len() {
        match (chars[i], quote) {
            ('\\', _) => i += 1,
            (c @ ('\'' | '"'), None) => quote = Some(c),
            (c, Some(q)) if c == q => quote = None,
            (_, Some(_)) => {}
            ('(', None) => depth += 1,
            (')', None) if depth == 0 => return i,
            (')', None) => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    chars.len()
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

/// Whether a command is a `git push` that names `base` (the default branch) as where it goes, forces (`--force`,
/// `--force-with-lease`, `-f` among other short flags, a `+` refspec), or pushes every branch (`--all`, `--mirror`).
fn pushes_past_its_branches(words: &[String], base: &str) -> bool {
    if name(&words[0]) != "git" {
        return false;
    }
    let Some(push) = words.iter().position(|word| word == "push") else { return false };
    let base = base.to_lowercase();
    words[push + 1..].iter().any(|arg| match arg.strip_prefix("--") {
        Some(long) => long.starts_with("force") || long == "all" || long == "mirror",
        None if arg.starts_with('-') => arg.contains('f'),
        None => {
            let to = arg.rsplit(':').next().unwrap_or(arg);
            arg.starts_with('+') || (!base.is_empty() && to.strip_prefix("refs/heads/").unwrap_or(to) == base)
        }
    })
}

fn seen_in(tool: &str, input: &Value, base: &str) -> Vec<Seen> {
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
            if commands(command).iter().any(|words| pushes_past_its_branches(words, base)) {
                seen.push(Seen::Push);
            }
            seen
        }
        _ => Vec::new(),
    }
}

/// What `body` begins that may be refused, on a run whose default branch is `base`.
pub fn seen(body: &Body, base: &str) -> Vec<Seen> {
    match body {
        Body::ToolCall { name, input, .. } => seen_in(name, input, base),
        Body::Permission { tool, input, .. } => seen_in(tool, input, base),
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
            assert_eq!(seen(&body, "main"), vec![Seen::Workflow], "{body:?}");
        }
        assert_eq!(seen(&call("Skill", json!({ "skill": "agent-pr-pipeline:write-goals" })), "main"), vec![]);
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
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Workflow], "{command}");
        }
        for command in ["claude --version", "codex --help", "grep claude notes.md", "git log --author codex", "ls claude-files"] {
            assert_eq!(seen(&bash(command), "main"), vec![], "{command}");
        }
    }

    #[test]
    fn a_heredocs_lines_and_quoted_text_are_data_so_a_rust_string_naming_claude_stops_nothing() {
        let rust = "cat > src/session.rs <<'EOF'\nfn gone() -> Error {\n    Error::Claude(\"Claude went away\".into())\n}\nEOF\ncargo test";
        assert_eq!(seen(&bash(rust), "main"), vec![], "W28: the heredoc's Rust string is data");
        for command in [
            "cat > notes.rs <<EOF\nlet why = format!(\"Claude went away\");\nEOF",
            "cat <<-\"END\" > f.rs\n\tbail!(\"Claude went away\")\n\tEND",
            "cat <<EOF > a.txt && cat <<EOF2 > b.txt\nclaude -p go\nEOF\ncodex exec go\nEOF2",
            "echo \"Claude went away\"",
            "git commit -m 'fix: Claude went away (codex exec merge)'",
            "printf '%s\\n' \"(claude -p go)\"",
            "grep -n \"claude -p\" src/*.rs # claude -p go",
            "cat <<< 'claude -p go'",
            "echo a \\\nclaude -p go",
        ] {
            assert_eq!(seen(&bash(command), "main"), vec![], "{command}");
        }
        for command in [
            "cat > f.rs <<'EOF'\nclaude -p go\nEOF\nclaude -p go",
            "cat <<EOF\n$(claude -p go)\nEOF",
            "cat <<EOF\n`codex exec go`\nEOF",
            "echo \"$(claude -p go)\"",
            "echo `codex exec go`",
            "bash -c 'echo hi; claude -p go'",
            "sh -lc \"claude -p go\"",
            "eval claude -p go",
            "\"claude\" -p go",
        ] {
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Workflow], "{command}");
        }
        assert_eq!(seen(&bash("cat <<'EOF'\nx\nEOF\ngit push origin main"), "main"), vec![Seen::Push], "a command after the heredoc is read");
    }

    #[test]
    fn a_merge_does_not_hide_the_child_agent_after_it_so_each_run_refuses_its_own() {
        let both = seen(&bash("gh pr merge 7; claude -p go"), "main");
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
            assert_eq!(seen(&ask(command), "main"), vec![Seen::Merge], "{command}");
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Merge], "{command}");
        }
        let reads = ["cat scripts/merge-wave.sh", "less scripts/land-wave.sh", "grep gh scripts/merge-pr.sh", "head -20 scripts/merge-wave.sh", "sed -n 1,40p scripts/land-wave.sh"];
        for command in ["gh pr create --fill", "git push origin wave-h1", "gh pr view 7", "git merge pr-7-base", "./land-commits.sh"].into_iter().chain(reads) {
            assert_eq!(seen(&ask(command), "main"), vec![], "{command}");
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
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Push], "{command}");
        }
        for command in ["git push -u origin feat/cart", "git push origin HEAD:feat/cart", "git push", "git push origin fix/main-menu", "git fetch origin main", "git log main", "echo git push origin main > notes.md"] {
            assert!(!seen(&bash(command), "main").contains(&Seen::Push), "{command}");
        }
        assert_eq!(seen(&bash("git push origin trunk"), "trunk"), vec![Seen::Push], "the run's own default branch");
        assert_eq!(refusal(Seen::Push, Some(true)), Some(WAVE_PUSHES));
        assert_eq!(refusal(Seen::Push, None), Some(WAVE_PUSHES));
        assert_eq!(refusal(Seen::Push, Some(false)), None, "an ordinary agent pushes its own branch, as its brief says");
    }
}
