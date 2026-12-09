//! What Gossamr stops an agent for on sight, whatever its permission mode: a workflow, the pipeline's wave or a child
//! agent CLI from an agent that isn't a wave's (only the person starts a wave), and from a wave's agent a merge
//! (landing is Gossamr's) or a push to the default branch or by force. It acts on the tool call or permission request
//! the stream shows, and only while the app runs. It is a first line, never a promise: a call the provider allowed by
//! itself may have begun before the stop reaches it, a workflow's own agents (which make most of a wave's pushes) and a
//! child process run commands the stream never shows, and nothing is watched while the app is closed. Only branch
//! protection on the repo, covering direct pushes as well as merges, makes "nothing merges without you" certain (rule 1).

use std::ops::Range;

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
/// No shell reader is complete, so this fails toward catching: the commands a shell reader finds, and also the text split
/// on every separator, as the guard first read it. Only the data of a command that just shows or stores text (`echo`,
/// `printf`, `cat`, `tee`, `git commit`, a `gh` pull request or issue text) and pipes it into nothing is kept out of the
/// split: its quoted words and heredoc lines, so `cat > f.rs <<'EOF'` holding `"Claude went away"` starts no agent.
/// The data of a program that runs text (`sh`, `python3 -c`, `ssh host '…'`), and all data on a line that pipes into
/// one, is read as a script.
fn commands(command: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    read_script(&words_of(command), &mut found);
    found
}

/// Adds the commands of shell text `text` to `found`.
fn read_script(text: &str, found: &mut Vec<Vec<String>>) {
    let stored = Shell::read(text, found);
    let mut chars: Vec<char> = text.chars().collect();
    for range in stored {
        chars[range].iter_mut().filter(|c| **c != '\n').for_each(|c| *c = ' ');
    }
    let rest: String = chars.into_iter().collect();
    for part in rest.split([';', '|', '&', '(', ')', '`', '$', '\n', '{', '}']) {
        found.extend(programs(part.split_whitespace().map(|w| w.trim_matches(['"', '\'']).to_owned()).collect()));
    }
}

/// Words before a command's program that only shape how it runs.
const KEYWORDS: [&str; 10] = ["{", "}", "!", "if", "then", "else", "elif", "do", "while", "until"];

/// Programs that run the rest of their words as a command.
const WRAPPERS: [&str; 15] = ["env", "exec", "nohup", "command", "builtin", "time", "sudo", "doas", "nice", "timeout", "xargs", "stdbuf", "setsid", "caffeinate", "ssh"];

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(var, _)| var.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && var.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// The ways `words` can run a program: from the first word past keywords and `VAR=x`, and after a wrapper such as
/// `sudo -u me` or `xargs -I{}` from every later word that isn't a flag, since a flag's value can't be told from the
/// program. A program after `xargs` gets words from its input, which stand as one more.
fn programs(words: Vec<String>) -> Vec<Vec<String>> {
    let Some(start) = words.iter().position(|w| !KEYWORDS.contains(&w.as_str()) && !is_assignment(w)) else { return Vec::new() };
    let program = |from: usize| {
        let mut program = words[from..].to_vec();
        // zsh's `=claude` is the path of `claude`.
        if let Some(path) = program[0].strip_prefix('=').filter(|p| !p.is_empty()) {
            program[0] = path.to_owned();
        }
        if words[start..from].iter().any(|w| name(w) == "xargs") {
            program.push("<input>".into());
        }
        program
    };
    let mut found = vec![program(start)];
    if WRAPPERS.contains(&name(&words[start])) {
        found.extend((start + 1..words.len()).filter(|&at| !words[at].starts_with('-') && !is_assignment(&words[at])).map(program));
    }
    found
}

/// Whether `words` runs text it is given as a program: a shell, an interpreter, `ssh` or a wrapper.
fn runs_text(words: &[String]) -> bool {
    let program = name(&words[0]);
    ["sh", "bash", "zsh", "dash", "ksh", "fish", "eval", "source", ".", "perl", "node", "ruby", "osascript"].contains(&program) || program.starts_with("python") || WRAPPERS.contains(&program)
}

/// Whether `words` only shows text or stores it: what it is given is never run.
fn stores_text(words: &[String]) -> bool {
    let word = |at: usize| words.get(at).map_or("", String::as_str);
    match name(word(0)) {
        "echo" | "printf" | "cat" | "tee" | "true" | "false" | ":" => true,
        "git" => words[1..].iter().find(|w| !w.starts_with('-')).is_some_and(|w| w == "commit"),
        "gh" => matches!(word(1), "pr" | "issue") && matches!(word(2), "create" | "edit" | "comment" | "review"),
        _ => false,
    }
}

/// The script a shell's `-c` or `eval` runs.
fn script_of(words: &[String]) -> Option<String> {
    match name(&words[0]) {
        "eval" => Some(words[1..].join(" ")),
        program if ["bash", "sh", "zsh", "dash", "ksh", "fish"].contains(&program) => {
            let flag = words[1..].iter().position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))?;
            words[flag + 2..].iter().find(|w| *w != "--").cloned()
        }
        _ => None,
    }
}

/// A command's data: where its quoted words and heredoc lines are, and whether it only stores them or runs them.
struct Data {
    ranges: Vec<Range<usize>>,
    stores: bool,
    runs: bool,
}

/// A heredoc opened on the current line, whose lines start on the next.
struct Heredoc {
    end: String,
    /// `<<-`: tabs before its lines and end word are dropped.
    dash: bool,
    /// The end word was quoted, so its lines have no substitutions.
    quoted: bool,
    /// The command it is given to, by its place in `Shell::commands`.
    owner: usize,
}

/// Reads one shell text into its commands.
struct Shell<'a> {
    found: &'a mut Vec<Vec<String>>,
    words: Vec<String>,
    word: Option<String>,
    data: Vec<Range<usize>>,
    commands: Vec<Data>,
    piped_in: bool,
    /// Something on this text pipes into a program that runs text: then all its data may be run.
    into_a_runner: bool,
    /// The text has a program that runs text and a `<(…)` or `>(…)`, which can hand it any command's output.
    runner: bool,
    process_substitution: bool,
    heredocs: Vec<Heredoc>,
}

impl<'a> Shell<'a> {
    /// Adds the commands `text` runs to `found`, and gives where the data of commands that only store text is.
    fn read(text: &str, found: &'a mut Vec<Vec<String>>) -> Vec<Range<usize>> {
        let mut shell = Shell {
            found,
            words: Vec::new(),
            word: None,
            data: Vec::new(),
            commands: Vec::new(),
            piped_in: false,
            into_a_runner: false,
            runner: false,
            process_substitution: false,
            heredocs: Vec::new(),
        };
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
                '\'' => i = shell.single_quoted(&chars, i, false),
                '$' if chars.get(i) == Some(&'\'') => i = shell.single_quoted(&chars, i + 1, true),
                '"' => i = shell.double_quoted(&chars, i),
                '$' if chars.get(i) == Some(&'"') => i = shell.double_quoted(&chars, i + 1),
                '$' if chars.get(i) == Some(&'(') => {
                    let end = closing(&chars, i + 1, '(', ')');
                    shell.substitution(&chars[i + 1..end]);
                    i = end + 1;
                }
                // `${…}`, `$[…]` and `((…))` are words to a shell: a `<<` in them opens no heredoc.
                '$' if matches!(chars.get(i), Some('{' | '[')) => {
                    let (open, close) = if chars[i] == '{' { ('{', '}') } else { ('[', ']') };
                    let end = closing(&chars, i + 1, open, close);
                    shell.push_str(&chars[i - 1..(end + 1).min(chars.len())].iter().collect::<String>());
                    i = end + 1;
                }
                '(' if chars.get(i) == Some(&'(') && shell.word.is_none() => {
                    let end = closing(&chars, i + 1, '(', ')');
                    shell.push_str(&chars[i + 1..end].iter().collect::<String>());
                    i = end + 1;
                }
                '`' => {
                    let end = chars[i..].iter().position(|&c| c == '`').map_or(chars.len(), |at| i + at);
                    shell.substitution(&chars[i..end]);
                    i = end + 1;
                }
                // A here-string's word is an argument, read as any other.
                '<' if chars[i..].starts_with(&['<', '<']) => {
                    shell.push_str("<<<");
                    i += 2;
                }
                '<' if chars.get(i) == Some(&'<') => i = shell.heredoc(&chars, i + 1),
                '|' if chars.get(i) == Some(&'|') => {
                    shell.end_command(false);
                    i += 1;
                }
                '|' => {
                    shell.end_command(true);
                    if chars.get(i) == Some(&'&') {
                        i += 1;
                    }
                }
                '(' => {
                    shell.process_substitution |= i >= 2 && matches!(chars[i - 2], '<' | '>');
                    shell.end_command(false);
                }
                ';' | '&' | ')' => shell.end_command(false),
                '\n' => {
                    shell.end_command(false);
                    i = shell.heredoc_bodies(&chars, i);
                }
                c if c.is_whitespace() => shell.end_word(),
                c => shell.push(c),
            }
        }
        shell.end_command(false);
        let all_run = shell.into_a_runner || (shell.runner && shell.process_substitution);
        let mut stored = Vec::new();
        for data in std::mem::take(&mut shell.commands) {
            if data.runs || all_run {
                for range in data.ranges {
                    read_script(&chars[range].iter().collect::<String>(), shell.found);
                }
            } else if data.stores {
                stored.extend(data.ranges);
            }
        }
        stored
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

    /// Ends the command being read; `pipe` when its output goes to the next one.
    fn end_command(&mut self, pipe: bool) {
        self.end_word();
        let programs = programs(std::mem::take(&mut self.words));
        let runs = programs.iter().any(|words| runs_text(words));
        let stores = !pipe && programs.first().is_some_and(|words| stores_text(words));
        self.into_a_runner |= runs && self.piped_in;
        self.runner |= runs;
        self.piped_in = pipe;
        let scripts: Vec<String> = programs.iter().filter_map(|words| script_of(words)).collect();
        self.found.extend(programs);
        for script in scripts {
            read_script(&script, self.found);
        }
        self.commands.push(Data { ranges: std::mem::take(&mut self.data), stores, runs });
    }

    fn substitution(&mut self, inner: &[char]) {
        read_script(&inner.iter().collect::<String>(), self.found);
    }

    /// Reads a single-quoted string from `i`, just past its opening quote, as data, and gives where reading goes on.
    /// `ansi` is `$'…'`, whose backslashes escape.
    fn single_quoted(&mut self, chars: &[char], mut i: usize, ansi: bool) -> usize {
        let start = i;
        let mut text = String::new();
        while i < chars.len() && chars[i] != '\'' {
            match chars[i] {
                '\\' if ansi && i + 1 < chars.len() => i = unescape(chars, i + 1, &mut text),
                c => {
                    text.push(c);
                    i += 1;
                }
            }
        }
        self.data.push(start..i);
        self.push_str(&text);
        i + 1
    }

    /// Reads a double-quoted string from `i`, just past its opening quote, as data but for its substitutions, and gives
    /// where reading goes on.
    fn double_quoted(&mut self, chars: &[char], mut i: usize) -> usize {
        let start = i;
        let word = self.word.get_or_insert_with(String::new);
        let mut inner = Vec::new();
        while i < chars.len() && chars[i] != '"' {
            match chars[i] {
                '\\' if i + 1 < chars.len() => {
                    word.push(chars[i + 1]);
                    i += 2;
                }
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let end = closing(chars, i + 2, '(', ')');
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
        self.data.push(start..i.min(chars.len()));
        for script in inner {
            read_script(&script, self.found);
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
                '$' if matches!(chars.get(i + 1), Some('\'' | '"')) => {}
                '\'' | '"' | '\\' => quoted = true,
                c if c.is_whitespace() || [';', '|', '&', '(', ')', '<', '>'].contains(&c) => break,
                c => end.push(c),
            }
            i += 1;
        }
        if !end.is_empty() {
            self.heredocs.push(Heredoc { end, dash, quoted, owner: self.commands.len() });
        }
        i
    }

    /// Skips the lines of the heredocs the line just ended opened, from `i`, the start of the next line, as their
    /// commands' data, and gives where commands go on. An unquoted heredoc's substitutions still run. A heredoc with no
    /// end line is never only stored.
    fn heredoc_bodies(&mut self, chars: &[char], mut i: usize) -> usize {
        for Heredoc { end, dash, quoted, owner } in std::mem::take(&mut self.heredocs) {
            let start = i.min(chars.len());
            let mut ended = None;
            while i < chars.len() {
                let stop = chars[i..].iter().position(|&c| c == '\n').map_or(chars.len(), |at| i + at);
                let line: String = chars[i..stop].iter().collect();
                let line_start = i;
                i = stop + 1;
                // `words_of` made tabs spaces.
                let line = if dash { line.trim_start_matches(' ') } else { line.as_str() };
                if line == end {
                    ended = Some(line_start);
                    break;
                }
                if !quoted {
                    self.unquoted_body_line(line);
                }
            }
            let data = &mut self.commands[owner];
            data.ranges.push(start..ended.unwrap_or(chars.len()));
            data.stores &= ended.is_some();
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
                    let end = closing(&chars, i + 2, '(', ')');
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

/// Where the `close` that closes an `open` whose inside starts at `from` is, or the end: nested ones counted, quoted
/// ones skipped.
fn closing(chars: &[char], from: usize, open: char, close: char) -> usize {
    let (mut depth, mut quote, mut i) = (0usize, None, from);
    while i < chars.len() {
        match (chars[i], quote) {
            ('\\', _) => i += 1,
            (c @ ('\'' | '"'), None) => quote = Some(c),
            (c, Some(q)) if c == q => quote = None,
            (_, Some(_)) => {}
            (c, None) if c == close && depth == 0 => return i,
            (c, None) if c == close => depth -= 1,
            (c, None) if c == open => depth += 1,
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// Adds the character a `$'…'` escape stands for to `text`, from `i` just past its backslash, and gives where reading
/// goes on. The text is lower case already, so what an escape spells is too.
fn unescape(chars: &[char], i: usize, text: &mut String) -> usize {
    let number = |from: usize, radix: u32, most: usize| {
        let digits: String = chars[from..].iter().take(most).take_while(|c| c.is_digit(radix)).collect();
        (u32::from_str_radix(&digits, radix).ok(), from + digits.len())
    };
    let (code, next) = match chars[i] {
        'x' => number(i + 1, 16, 2),
        'u' => number(i + 1, 16, 4),
        '0'..='7' => number(i, 8, 3),
        'n' => (Some(10), i + 1),
        't' => (Some(9), i + 1),
        c => (Some(c as u32), i + 1),
    };
    text.extend(code.and_then(char::from_u32).into_iter().flat_map(char::to_lowercase));
    next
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
    fn the_text_a_command_only_shows_or_stores_is_data_so_a_rust_string_naming_claude_stops_nothing() {
        let rust = "cat > src/session.rs <<'EOF'\nfn gone() -> Error {\n    Error::Claude(\"Claude went away\".into())\n}\nEOF\ncargo test";
        assert_eq!(seen(&bash(rust), "main"), vec![], "W28: the heredoc's Rust string is data");
        for command in [
            "cat > notes.rs <<EOF\nlet why = format!(\"Claude went away\");\nEOF",
            "cat <<-\"END\" > f.rs\n\tbail!(\"Claude went away\")\n\tEND",
            "cat <<EOF > a.txt && cat <<EOF2 > b.txt\nclaude -p go\nEOF\ncodex exec go\nEOF2",
            "cat > notes.txt <<$'END'\nclaude went away\nEND",
            "echo \"Claude went away\"",
            "git commit -m 'fix: Claude went away (codex exec merge)'",
            "git commit -m \"$(cat <<'EOF'\nFix: Claude went away; codex exec merge\nEOF\n)\"",
            "gh pr create --title x --body 'Claude went away; codex exec go'",
            "printf '%s\\n' \"(claude -p go)\"",
            "grep -n \"claude -p\" src/*.rs # claude -p go",
            "cat <<< 'claude -p go'",
            "if grep claude notes.md; then echo found; fi",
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
    fn text_given_to_a_shell_or_a_program_that_runs_it_is_read_as_a_script() {
        for command in [
            "sh <<EOF\nclaude -p go\nEOF",
            "bash <<'EOF'\nclaude -p go\nEOF",
            "cat <<'EOF' | bash\nclaude -p go\nEOF",
            "echo 'true; claude -p go' | sh",
            "echo 'claude -p go' | sh",
            "(echo 'claude -p go') | bash",
            "cat <<'EOF' > >(sh)\nclaude -p go\nEOF",
            "source <(echo 'claude -p go')",
            "bash <<< 'true; claude -p go'",
            "bash <<< 'claude -p go'",
            "python3 -c \"import os; os.system('claude -p go')\"",
            "perl -e 'system(\"claude -p go\")'",
            "ssh host 'cd x && claude -p go'",
            "nice sh -c 'claude -p go'",
            "xargs -I{} sh -c 'claude -p go'",
            "sudo -u me sh -c 'claude -p go'",
            "bash -c -- 'true; claude -p go'",
            "bash -c -- 'claude -p go'",
        ] {
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Workflow], "{command}");
        }
        for command in ["bash <<'EOF'\ngit push --force origin feat/cart\nEOF", "cat <<'EOF' | sh\ngit push --force origin feat/cart\nEOF"] {
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Push], "{command}");
        }
    }

    #[test]
    fn quoting_substitutions_and_arithmetic_are_read_as_a_shell_reads_them() {
        for command in [
            "$'claude' -p go",
            "$\"claude\" -p go",
            "$'\\x63laude' -p go",
            "echo $(true)#; claude -p go",
            "echo `true`#; claude -p go",
            "cat <(true)#; claude -p go",
            "((x=1<<zz))\nclaude -p go",
            "echo $[1<<zz]\nclaude -p go",
            "echo ${x//<</y}\nclaude -p go",
            "cat > notes.txt <<$'END'\nhi\nEND\nclaude -p go",
            "{ claude -p go; }",
            "if true; then claude -p go; fi",
            "ls | xargs claude",
            "env -i claude -p go",
            "command -p claude -p go",
            "=claude -p go",
        ] {
            assert_eq!(seen(&bash(command), "main"), vec![Seen::Workflow], "{command}");
        }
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
