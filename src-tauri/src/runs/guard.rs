//! What Gossamr stops an agent for on sight, whatever its permission mode: a workflow, the pipeline's wave or a child
//! agent CLI from an agent that isn't a wave's (only the person starts a wave), and from a wave's agent a merge
//! (landing is Gossamr's) or a push to the default branch, the wave's base or by force. It is a tripwire for an agent
//! that starts another agent, merges or pushes in plain sight, say because something told it to, not a sandbox. It acts
//! on the tool call or permission request the stream shows, and only while the app runs. It is a first line, never a
//! promise: a call the provider allowed by itself may have begun before the stop reaches it, a workflow's own agents
//! (which make most of a wave's pushes) and a child process run commands the stream never shows, and nothing is
//! watched while the app is closed. Only branch protection on the repo, covering direct pushes as well as merges, makes
//! "nothing merges without you" certain (rule 1). A reader of a command's words can't catch everything either:
//! `$(echo claude) -p go` and `find . -exec claude -p go \;` get past it, as they got past the guard's first reader. Nor
//! can it see into a file: an agent can write one with its Write tool, or a command can, and then run it with `sh f`,
//! and that is out of its reach.

use std::ops::Range;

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
            '\t' => Some('\t'),
            c if c.is_whitespace() => Some(' '),
            c if c.is_alphanumeric() || c.is_ascii_punctuation() => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

/// Each command of `command` on its own, as its words from the program on, past `env`, `sudo`, `VAR=x` and the like.
/// No shell reader is complete, so this fails toward catching: the commands a shell reader finds, and also the text split
/// on every separator, as the guard first read it. The quoted words, heredoc lines and here-strings of a command that
/// just shows, stores, searches or edits text (see `only_text`), or of an interpreter whose program starts no other
/// program, are kept out of the split when that command's text can't be run on the line itself (see `Shell::read`). So
/// `cat > f.rs <<'EOF'` holding `"Claude went away"`, then `cargo test`, starts no agent. When any command of the text
/// runs text (`sh`, `python3 -c 'os.system(…)'`, `ssh host '…'`, `$SHELL`), the rest of its data is read as a script.
fn commands(command: &str) -> Vec<Vec<String>> {
    let mut found = Found::default();
    read_script(&words_of(command), &mut found);
    found.commands
}

/// How many texts may be read as a shell does inside each other, and in all, for one command. A text can nest so deep,
/// or be read again at each level so often, that reading it all would overflow the stack or never end. Past either, a
/// text is only split on every separator, as the guard's first reader did, and none of it is data.
const DEEPEST: usize = 32;
const MOST_TEXTS: usize = 1000;

/// How many programs one command may run through wrappers.
const MOST_PROGRAMS: usize = 200;

/// The commands found so far, and how much has been read to find them.
#[derive(Default)]
struct Found {
    commands: Vec<Vec<String>>,
    depth: usize,
    texts: usize,
}

/// How a shell text is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// A command line, a script, or a substitution whose output is a stored command's data, as in
    /// `git commit -m "$(cat <<'EOF' …)"`.
    Script,
    /// A substitution given to a program that runs text, or piped into one (`sh -c "$(printf '…')"`): none of its data
    /// is kept, and all of it is read as a script.
    Substituted,
    /// Any other substitution (`n=$(grep -c '…' f)`): as `Substituted`, but a `grep` or `rg` pattern is a search, not
    /// a script, so it stays data.
    Searched,
}

/// Adds the commands of shell text `text` to `found`.
fn read_script(text: &str, found: &mut Found) {
    read_text(text, found, Reading::Script);
}

/// Adds the commands of `text`, read as `reading` says, to `found`.
fn read_text(text: &str, found: &mut Found, reading: Reading) {
    let stored = if found.depth < DEEPEST && found.texts < MOST_TEXTS {
        found.depth += 1;
        found.texts += 1;
        let stored = Shell::read(text, found, reading);
        found.depth -= 1;
        stored
    } else {
        Vec::new()
    };
    let mut chars: Vec<char> = text.chars().collect();
    for range in stored {
        chars[range].iter_mut().filter(|c| **c != '\n').for_each(|c| *c = ' ');
    }
    let rest: String = chars.into_iter().collect();
    for part in rest.split([';', '|', '&', '(', ')', '`', '$', '\n', '{', '}']) {
        // A redirect starts a word, as a shell reads it: `cat>f` is `cat` and `>f`.
        let mut spaced = String::new();
        for c in part.chars() {
            if matches!(c, '<' | '>') && !spaced.ends_with(['<', '>']) {
                spaced.push(' ');
            }
            spaced.push(c);
        }
        found.commands.extend(programs(spaced.split_whitespace().map(|w| w.trim_matches(['"', '\'']).to_owned()).collect()));
    }
}

/// Words before a command's program that only shape how it runs.
const KEYWORDS: [&str; 10] = ["{", "}", "!", "if", "then", "else", "elif", "do", "while", "until"];

/// Programs that run the rest of their words as a command: each with the short flags whose value is the next word, those
/// that take one in only some versions or only in one case (words are lower case by now), and how many words come before
/// the command (`timeout 5`, `ssh host`).
const WRAPPERS: [(&str, &str, &str, usize); 18] = [
    ("env", "ucp", "", 0),
    ("exec", "a", "", 0),
    ("nohup", "", "", 0),
    ("command", "", "", 0),
    ("builtin", "", "", 0),
    ("time", "fo", "", 0),
    ("sudo", "ugcrtd", "hp", 0),
    ("doas", "uc", "", 0),
    ("nice", "n", "", 0),
    ("timeout", "sk", "", 1),
    ("xargs", "inlsedja", "p", 0),
    ("stdbuf", "ioe", "", 0),
    ("setsid", "", "", 0),
    ("caffeinate", "tw", "", 0),
    ("ssh", "bdeijlopruw", "cfms", 1),
    ("watch", "n", "", 0),
    ("flock", "w", "e", 1),
    ("script", "t", "", 1),
];

/// The long flags of those whose value is the next word when no `=` gives it.
const LONG_FLAGS_WITH_A_VALUE: [&str; 24] = [
    "user", "group", "unset", "chdir", "signal", "kill-after", "adjustment", "max-procs", "max-args", "max-lines", "max-chars", "delimiter", "arg-file",
    "interval", "timeout", "wait", "prompt", "host", "chroot", "role", "type", "input", "output", "error",
];

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(var, _)| var.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && var.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

/// Whether `word` is a redirect with its target in the next word: `>`, `>>`, `<`, `>&`. `>&1` has its own.
fn redirects_to_the_next(word: &str) -> bool {
    word.starts_with(['<', '>']) && word.chars().all(|c| matches!(c, '<' | '>' | '&'))
}

/// How many words from `at` on are a redirect with its target (`2>/dev/null`, `< /dev/null`, `>f`), or 0.
fn redirect(words: &[String], at: usize) -> usize {
    let word = words[at].as_str();
    let descriptor = word.chars().all(|c| c.is_ascii_digit()) && words.get(at + 1).is_some_and(|next| next.starts_with(['<', '>']));
    match () {
        () if descriptor => 1,
        () if redirects_to_the_next(word) => 2,
        () if word.starts_with(['<', '>']) => 1,
        () => 0,
    }
}

/// `words` without the redirects and their targets.
fn without_redirects(words: &[String]) -> impl Iterator<Item = &String> {
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < words.len() {
            match redirect(words, at) {
                0 => {
                    at += 1;
                    return Some(&words[at - 1]);
                }
                past => at += past,
            }
        }
        None
    })
}

/// Where the program of `words` is: past keywords, `VAR=x` and redirects, which a shell takes before the program as well
/// as after it.
fn program_start(words: &[String]) -> Option<usize> {
    let mut at = 0;
    while at < words.len() {
        match redirect(words, at) {
            0 if KEYWORDS.contains(&words[at].as_str()) || is_assignment(&words[at]) => at += 1,
            0 => return Some(at),
            past => at += past,
        }
    }
    None
}

/// Where the command that wrapper `words[0]` runs may be: past its flags and their values, `VAR=x`, redirects and the
/// words it takes first. One place, and the words after it too when a flag may have taken the first as its value. None
/// when `words[0]` is no wrapper, or only looks a command up (`command -v`).
fn wrapped(words: &[String]) -> Vec<usize> {
    let Some((wrapper, valued, maybe, first)) = WRAPPERS.iter().find(|w| w.0 == name(&words[0])) else { return Vec::new() };
    let (mut at, mut left, mut unsure) = (1, *first, 0);
    while at < words.len() {
        let past = redirect(words, at);
        if past > 0 {
            at += past;
            continue;
        }
        let word = words[at].as_str();
        if let Some(long) = word.strip_prefix("--") {
            at += if LONG_FLAGS_WITH_A_VALUE.contains(&long) { 2 } else { 1 };
        } else if let Some(flags) = word.strip_prefix('-') {
            if *wrapper == "command" && flags.contains('v') {
                return Vec::new();
            }
            at += 1;
            // A value stands in the same word (`-ume`), or in the next when its flag is the last one.
            match flags.char_indices().find(|(_, c)| valued.contains(*c) || maybe.contains(*c)) {
                Some((i, c)) if i + 1 == flags.len() && valued.contains(c) => at += 1,
                Some((i, _)) if i + 1 == flags.len() => unsure += 1,
                _ => {}
            }
        } else if is_assignment(word) || KEYWORDS.contains(&word) {
            at += 1;
        } else if left > 0 {
            left -= 1;
            at += 1;
        } else {
            break;
        }
    }
    (at..words.len()).filter(|&at| !words[at].starts_with('-') && !is_assignment(&words[at])).take(1 + unsure).collect()
}

/// Where `words` can run a program: the first word past keywords, `VAR=x` and redirects, and for a wrapper such as
/// `sudo -u me` or `xargs -I{}` the command it runs, through any number of them.
fn program_starts(words: &[String]) -> Vec<usize> {
    let mut starts: Vec<usize> = program_start(words).into_iter().collect();
    let mut at = 0;
    while at < starts.len() && starts.len() < MOST_PROGRAMS {
        let from = starts[at];
        for next in wrapped(&words[from..]) {
            if !starts.contains(&(from + next)) {
                starts.push(from + next);
            }
        }
        at += 1;
    }
    starts
}

/// Each program `words` can run, with its words. One after `xargs` gets words from its input, which stand as one more.
fn programs(words: Vec<String>) -> Vec<Vec<String>> {
    let starts = program_starts(&words);
    let program = |from: usize| {
        let mut program = words[from..].to_vec();
        // zsh's `=claude` is the path of `claude`.
        if let Some(path) = program[0].strip_prefix('=').filter(|p| !p.is_empty()) {
            program[0] = path.to_owned();
        }
        if words[starts[0]..from].iter().any(|w| name(w) == "xargs") {
            program.push("<input>".into());
        }
        program
    };
    starts.iter().copied().map(program).collect()
}

/// Whether `words` runs text it is given as a program: a shell, an interpreter whose program starts others, `trap`,
/// `find -exec`, `rg --pre`, a wrapper that gives its words to a shell (`ssh host '…'`, `env -S '…'`, `sudo -s '…'`), or
/// a program named by a variable or a substitution (`$SHELL`, `$(which sh)`), which may be any of them.
fn runs_text(words: &[String]) -> bool {
    let program = name(&words[0]);
    ["sh", "bash", "zsh", "dash", "ksh", "fish", "eval", "source", ".", "osascript", "trap"].contains(&program)
        || words[0].contains('$')
        || (interprets(program) && starts_programs(program, &words[1..].join(" ")))
        || ["ssh", "watch", "flock", "script"].contains(&program)
        || (["env", "sudo", "doas"].contains(&program) && words.iter().any(|w| w.starts_with("-s") || w == "--split-string" || w == "--shell"))
        || (program == "find" && words.iter().any(|w| ["-exec", "-execdir", "-ok", "-okdir"].contains(&w.as_str())))
        || (program == "rg" && words.iter().any(|w| w.starts_with("--pre")))
}

/// Whether `program` runs a program text of its own language, which agents mostly use to edit or print text.
fn interprets(program: &str) -> bool {
    program.starts_with("python") || ["perl", "node", "ruby", "awk", "gawk", "mawk"].contains(&program)
}

/// Whether `text`, a program for interpreter `program`, can start another program. One worded past these names
/// (`getattr(os, 'sys' + 'tem')`) gets past, as any worded past a reader does.
fn starts_programs(program: &str, text: &str) -> bool {
    // The agent CLI's own subcommand, in text that only names it, is no call.
    let text = text.replace("codex exec", "codex");
    let calls = |word: &str| {
        ["system", "popen", "subprocess", "child_process", "spawn", "pexpect", "open3", "getline", "qx", "readpipe"].iter().any(|call| word.contains(call))
            || (word.starts_with("exec") && !word.starts_with("execut"))
    };
    // awk prints into a command (`print | "sh"`), perl and ruby open one (`open F, "|sh"`), and zx's `$` runs its template.
    let tight: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let pipes = |marks: &[&str]| marks.iter().any(|mark| tight.contains(mark));
    let by_its_own_syntax = match program {
        "awk" | "gawk" | "mawk" => pipes(&["|\"", "|&\""]),
        "perl" | "ruby" => text.contains('`') || text.contains("%x") || (text.contains("open") && pipes(&["\"|", "'|", "|\"", "|'"])),
        "node" => text.contains("$`"),
        _ => false,
    };
    by_its_own_syntax || text.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(calls)
}

/// The arguments of the calls in `text`, an interpreter's program, that can start another, and the lists it names, each
/// with a list's brackets and commas as spaces: `run(["claude", "-p"])`, `spawn('claude', ['-p'])`, `cmd = ["claude"]`.
/// Only those, as elsewhere a comma is prose ("Claude, Codex and Gemini").
fn argument_lists(text: &str) -> Vec<String> {
    let starts = |called: &str| {
        ["run", "call", "check_call", "check_output"].contains(&called)
            || ["popen", "spawn", "system", "subprocess", "getoutput"].iter().any(|call| called.contains(call))
            || (called.starts_with("exec") && !called.starts_with("execut"))
    };
    let mut lists = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(['(', '[']).map(|at| from + at) {
        from = at + 1;
        let before = text[..at].trim_end();
        let called = before.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or_default();
        let (close, holds) = match text[at..].starts_with('(') {
            true => (')', starts(called)),
            false => (']', before.ends_with('=') && text[from..].trim_start().starts_with(['"', '\''])),
        };
        if holds {
            let end = text[from..].find(close).map_or(text.len(), |end| from + end);
            lists.push(text[from..end].replace(['[', ']', ','], " "));
            from = end;
        }
    }
    lists
}

/// Whether interpreter `words` has its program on the line or in a file, so what is piped into it is that program's
/// input. One `xargs` runs may get its program from there, and `-` or `/dev/stdin` is its input, whatever follows it.
fn has_its_program(words: &[String]) -> bool {
    if words.iter().any(|w| w == "<input>") {
        return false;
    }
    let valued: &[&str] = match name(&words[0]) {
        "node" => &["-r", "--require", "--import", "--loader", "--input-type"],
        program if program.starts_with("python") => &["-w", "-x", "--check-hash-based-pycs"],
        _ => &[],
    };
    let mut rest = without_redirects(&words[1..]).map(String::as_str);
    while let Some(word) = rest.next() {
        match word {
            "-" | "/dev/stdin" => return false,
            flag if valued.contains(&flag) => drop(rest.next()),
            flag if flag.starts_with("--") => {}
            flag if flag.starts_with('-') && !flag.contains(['c', 'e', 'm']) => {}
            _ => return true,
        }
    }
    false
}

/// Programs that only show, store, search or edit the text they are given.
const TEXT_TOOLS: [&str; 30] = [
    "echo", "printf", "cat", "tee", "grep", "egrep", "fgrep", "rg", "sed", "head", "tail", "wc", "sort", "uniq", "cut", "tr", "jq", "less", "more", "diff",
    "cmp", "comm", "paste", "column", "nl", "fold", "rev", "tac", "patch", "pbcopy",
];

/// Git subcommands that only store, search or show the text they are given. `rebase`, `bisect` and `submodule` can run it.
const GIT_TEXT: [&str; 18] = [
    "commit", "grep", "apply", "am", "log", "show", "diff", "blame", "tag", "notes", "merge", "stash", "cherry-pick", "revert", "hash-object", "branch", "add",
    "status",
];

/// Whether a function or alias named `program` would stand for one whose data may be kept out of the split.
fn holds_text(program: &str) -> bool {
    TEXT_TOOLS.contains(&program) || ["git", "gh"].contains(&program) || interprets(program)
}

/// Whether `words`, as a shell splits a command, runs `git commit`, by itself or past wrappers and git's own options.
pub(super) fn runs_git_commit(words: &[String]) -> bool {
    let words = words.iter().map(|word| word.to_lowercase()).collect();
    programs(words).iter().any(|words| name(&words[0]) == "git" && git_subcommand(words) == Some("commit"))
}

/// The subcommand of git `words`, past git's own flags and their values. Lower case already, so `-C` is `-c`.
fn git_subcommand(words: &[String]) -> Option<&str> {
    let mut rest = words[1..].iter().map(String::as_str);
    while let Some(word) = rest.next() {
        match word {
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => drop(rest.next()),
            flag if flag.starts_with('-') => {}
            sub => return Some(sub),
        }
    }
    None
}

/// Whether `words` only shows, stores, searches or edits text, whether in its words, a heredoc or its input: none of it
/// is run.
fn only_text(words: &[String]) -> bool {
    if runs_text(words) {
        return false;
    }
    match name(&words[0]) {
        "git" => git_subcommand(words).is_some_and(|sub| GIT_TEXT.contains(&sub)) && !words.iter().any(|w| w.starts_with("--open-files-in-pager")),
        "gh" => words.get(1).is_some_and(|noun| ["pr", "issue", "api", "release", "label", "search"].contains(&noun.as_str())),
        program => TEXT_TOOLS.contains(&program),
    }
}

/// Whether what `words` prints is what it searched for or counted, not the text it was given.
fn searches(words: &[String]) -> bool {
    match name(&words[0]) {
        "git" => git_subcommand(words) == Some("grep"),
        program => ["grep", "egrep", "fgrep", "rg", "wc"].contains(&program),
    }
}

/// The programs a command runs past its wrappers (`sudo tee f` runs `tee`), which get its data and its input.
fn inner(programs: &[Vec<String>]) -> impl Iterator<Item = &Vec<String>> {
    programs.iter().filter(|words| wrapped(words).is_empty())
}

/// Whether `word` is the key, with or without its `=value`, of a setting whose value git or a program runs as a
/// command: an editor, `VISUAL`, git's ssh command or a git alias.
fn editor(word: &str) -> bool {
    word.split('=').next().is_some_and(|key| {
        key.ends_with("editor") || key.ends_with("pager") || ["visual", "git_ssh_command", "core.sshcommand"].contains(&key) || key.starts_with("alias.")
    })
}

/// The commands `words` sets for an editor, `VISUAL`, git's ssh command or a git alias (`GIT_EDITOR=…`,
/// `export VISUAL=…`, `git config core.editor …`, `git -c alias.x='!…'`), past an alias's `!`. `None` for one set
/// without a value it shows (`export EDITOR`, `git config core.editor`).
fn editor_values(words: &[String]) -> Vec<Option<String>> {
    let value = |v: &str| Some(v.trim_start_matches('!').to_owned());
    let starts = program_starts(words);
    let declares = starts.first().copied().filter(|&at| ["export", "declare", "typeset", "local", "readonly"].contains(&words[at].as_str()));
    // Only a word before the program, or one `export` or `env` takes, sets anything: `echo 'GIT_EDITOR=x'` prints it.
    let setting = if declares.is_some() { words } else { &words[..starts.last().copied().unwrap_or(words.len())] };
    let mut values: Vec<Option<String>> = setting.iter().filter(|w| is_assignment(w) && editor(w)).map(|w| value(w.split_once('=').map_or("", |(_, v)| v))).collect();
    if let Some(at) = declares {
        values.extend(words[at + 1..].iter().filter(|w| !w.contains('=') && editor(w)).map(|_| None));
    }
    if let Some(git) = starts.iter().map(|&at| &words[at..]).find(|words| name(&words[0]) == "git") {
        values.extend(git.windows(2).filter(|pair| pair[0] == "-c" && editor(&pair[1])).map(|pair| pair[1].split_once('=').and_then(|(_, v)| value(v))));
        if git.iter().any(|w| w == "config") {
            let keys = git.iter().enumerate().filter(|(_, w)| !w.contains('=') && editor(w));
            values.extend(keys.map(|(at, _)| git.get(at + 1).and_then(|v| value(v))));
        }
    }
    values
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

/// A command's data: where its quoted words and heredoc lines are, and whether it has words and only stores them.
struct Data {
    ranges: Vec<Range<usize>>,
    /// The `$(…)` and backquotes in its words, with the place of their word.
    quoted_scripts: Vec<(usize, String)>,
    said: bool,
    stores: bool,
    /// It only sets variables, whose text nothing runs unless another command of the line runs text.
    assigns: bool,
    /// The interpreter it runs, whose program may be in a heredoc still to come.
    interpreter: Option<String>,
    /// It runs text, or its output goes into a command that does: what its substitutions print may be run.
    runs: bool,
    /// Its output goes to the next command.
    piped: bool,
    /// It ends a group (`(…)`, `{ …; }`, `if …; fi`), whose commands' output it may carry: the place of the first of them.
    closes_a_group: Option<usize>,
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
    found: &'a mut Found,
    words: Vec<String>,
    word: Option<String>,
    /// A substitution or `)` began the word being read, so a `#` there starts no comment.
    begun: bool,
    /// The word being read has no quote, `$` or backslash in it, and those read so far.
    plain_word: bool,
    plain: Vec<bool>,
    data: Vec<Range<usize>>,
    quoted_scripts: Vec<(usize, String)>,
    /// Where the insides of those are, which are read as texts of their own and so kept out of this one's split.
    substituted: Vec<Range<usize>>,
    commands: Vec<Data>,
    reading: Reading,
    /// A quote, substitution or heredoc that never closes.
    open: bool,
    /// A command of the text runs text, so the data it doesn't keep may be run.
    runner: bool,
    /// The command being read gets the last one's output.
    piped_in: bool,
    /// The groups open now: what opened each, and the place of its first command.
    groups: Vec<(char, usize)>,
    /// Something that can run any stored text: a `<(…)` or `>(…)`, a function or alias named as a program that stores
    /// or reads, or an editor or git alias set.
    runs_any: bool,
    heredocs: Vec<Heredoc>,
}

impl<'a> Shell<'a> {
    /// Adds the commands `text` runs to `found`, and gives where the data of its commands that only store text is, when
    /// the line itself can't run it: the command's program is a plain word, its output goes into no `>(…)` and is piped
    /// only into commands that store or read, and nothing on the line makes a function or alias of a program that stores
    /// or reads, or sets an editor or git alias to an agent start. A file the line writes and then runs is out of reach,
    /// as one the agent's Write tool makes is.
    fn read(text: &str, found: &'a mut Found, reading: Reading) -> Vec<Range<usize>> {
        let mut shell = Shell {
            found,
            words: Vec::new(),
            word: None,
            begun: false,
            plain_word: true,
            plain: Vec::new(),
            data: Vec::new(),
            quoted_scripts: Vec::new(),
            substituted: Vec::new(),
            commands: Vec::new(),
            reading,
            open: false,
            runner: false,
            piped_in: false,
            groups: Vec::new(),
            runs_any: false,
            heredocs: Vec::new(),
        };
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            if matches!(c, '\\' | '\'' | '"' | '$' | '`') {
                shell.plain_word = false;
            }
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
                    let end = shell.closing(&chars, i + 1, '(', ')');
                    // Read once its command is, which says whether what it prints may be run.
                    shell.quoted_scripts.push((shell.words.len(), chars[i + 1..end].iter().collect()));
                    shell.substituted.push(i + 1..end);
                    // What it prints is part of a word, maybe the program's: `| $(which sh)`.
                    shell.push('$');
                    shell.begun = true;
                    i = end + 1;
                }
                // `${…}`, `$[…]` and `((…))` are words to a shell: a `<<` in them opens no heredoc.
                '$' if matches!(chars.get(i), Some('{' | '[')) => {
                    let (open, close) = if chars[i] == '{' { ('{', '}') } else { ('[', ']') };
                    let end = shell.closing(&chars, i + 1, open, close);
                    shell.push_str(&chars[i - 1..(end + 1).min(chars.len())].iter().collect::<String>());
                    i = end + 1;
                }
                '(' if chars.get(i) == Some(&'(') && shell.word.is_none() => {
                    let end = shell.closing(&chars, i + 1, '(', ')');
                    shell.push_str(&chars[i + 1..end].iter().collect::<String>());
                    i = end + 1;
                }
                '`' => {
                    let end = shell.backquote(&chars, i);
                    shell.quoted_scripts.push((shell.words.len(), chars[i..end].iter().collect()));
                    shell.substituted.push(i..end);
                    shell.push('$');
                    shell.begun = true;
                    i = end + 1;
                }
                '#' if shell.word.is_none() && !shell.begun => i = chars[i..].iter().position(|&c| c == '\n').map_or(chars.len(), |at| i + at),
                // A here-string's word is an argument, read as any other, and a word of its own: `sh<<<'…'` is `sh`.
                '<' if chars[i..].starts_with(&['<', '<']) => {
                    shell.end_word();
                    shell.push_str("<<<");
                    i += 2;
                }
                '<' if chars.get(i) == Some(&'<') => i = shell.heredoc(&chars, i + 1),
                // `2>&1`: a redirect, not a background job.
                '&' if i >= 2 && matches!(chars[i - 2], '<' | '>') => shell.push(c),
                ';' | '&' | '|' | '(' | ')' => {
                    if c == '(' {
                        // `<(…)` and `>(…)` hand text to and from any command. `f()` defines a function, which stands for
                        // a program after it.
                        let defines = chars[i..].iter().find(|c| !matches!(c, ' ' | '\t')) == Some(&')');
                        let named = shell.word.as_deref().or(shell.words.last().map(String::as_str)).unwrap_or_default();
                        shell.runs_any |= (i >= 2 && matches!(chars[i - 2], '<' | '>')) || (defines && holds_text(name(named)));
                    }
                    let pipe = c == '|' && chars.get(i) != Some(&'|') && (i < 2 || chars[i - 2] != '|');
                    shell.end_command(pipe, c == ')');
                    if c == '(' {
                        shell.groups.push(('(', shell.commands.len()));
                    }
                    shell.begun = c == ')';
                }
                '\n' => {
                    shell.end_command(false, false);
                    i = shell.heredoc_bodies(&chars, i);
                }
                c if c.is_whitespace() => shell.end_word(),
                // A redirect splits words: `cat>f` is `cat` and `>f`.
                '<' | '>' => {
                    if shell.word.as_deref().is_some_and(|w| !w.ends_with(['<', '>'])) {
                        shell.end_word();
                    }
                    shell.push(c);
                }
                c => shell.push(c),
            }
        }
        shell.end_command(false, false);
        shell.open |= !shell.heredocs.is_empty();
        let commands = std::mem::take(&mut shell.commands);
        let substituted = matches!(shell.reading, Reading::Substituted | Reading::Searched);
        let kept = !shell.open && !shell.runs_any && shell.reading != Reading::Substituted;
        let mut stored = if shell.open { Vec::new() } else { std::mem::take(&mut shell.substituted) };
        for data in commands {
            let stores = kept && (data.stores || (data.assigns && !shell.runner));
            for (word, script) in data.quoted_scripts {
                let reading = match () {
                    () if stores && (word > 0 || data.assigns) => Reading::Script,
                    () if data.runs => Reading::Substituted,
                    () => Reading::Searched,
                };
                read_text(&script, shell.found, reading);
            }
            if stores {
                stored.extend(data.ranges);
            } else if shell.runner || substituted {
                for range in data.ranges {
                    // In a double-quoted word `\"` is a quote to what reads the word.
                    let text = chars[range].iter().collect::<String>().replace("\\\"", "\"");
                    read_script(&text, shell.found);
                    if data.interpreter.is_some() && data.runs {
                        argument_lists(&text).iter().for_each(|list| read_script(list, shell.found));
                    }
                }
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
        self.begun = false;
        if let Some(word) = self.word.take() {
            self.words.push(word);
            self.plain.push(self.plain_word);
        }
        self.plain_word = true;
    }

    /// Opens the groups `words` begins and closes the ones it ends, and gives where the first command of those it ends
    /// is. A word that only looks like an end (`echo done`) makes a later one find an outer group or none, and then it
    /// is taken to hold everything before it, so a group is never read as smaller than it is.
    fn groups_ended_by(&mut self, words: &[String], bracket: bool) -> Option<usize> {
        let here = self.commands.len();
        for word in words {
            match word.as_str() {
                "{" => self.groups.push(('{', here)),
                "if" => self.groups.push(('i', here)),
                "while" | "until" | "for" | "select" => self.groups.push(('d', here)),
                "case" => self.groups.push(('c', here)),
                word if KEYWORDS.contains(&word) => {}
                _ => break,
            }
        }
        let ends = [words.first(), words.last().filter(|_| words.len() > 1)].into_iter().flatten();
        let mut ended: Vec<char> = ends
            .filter_map(|w| match w.as_str() {
                "}" => Some('{'),
                "fi" => Some('i'),
                "done" => Some('d'),
                "esac" => Some('c'),
                _ => None,
            })
            .collect();
        // The `)` after a pattern of a `case` closes nothing.
        if bracket && self.groups.last().is_none_or(|(opened, _)| *opened != 'c') {
            ended.push('(');
        }
        ended.into_iter().map(|opened| self.groups.pop_if(|group| group.0 == opened).map_or(0, |(_, from)| from)).min()
    }

    /// Ends the command being read; `piped` when its output goes to the next one, `closes_a_group` at a `)`.
    fn end_command(&mut self, piped: bool, closes_a_group: bool) {
        self.end_word();
        let words = std::mem::take(&mut self.words);
        let plain = std::mem::take(&mut self.plain);
        let said = !words.is_empty();
        let closes_a_group = self.groups_ended_by(&words, closes_a_group);
        let start = program_start(&words);
        let assigns = said && words.iter().all(|w| is_assignment(w)) && self.reading != Reading::Searched;
        let mut scripts: Vec<String> = words[..start.unwrap_or(0)].iter().filter_map(|w| Some(w.split_once('=')?.1.to_owned())).collect();
        if said {
            // An editor, ssh command or git alias runs its value: it is read as a command, and one that starts an agent
            // (or can't be seen) may run any text on the line.
            for value in editor_values(&words) {
                let Some(value) = value else {
                    self.runs_any = true;
                    continue;
                };
                let set = self.found.commands.len();
                read_script(&value, self.found);
                self.runs_any |= self.found.commands[set..].iter().any(|words| starts_an_agent(words));
            }
        }
        let plain_programs = program_starts(&words).iter().all(|&at| plain[at]);
        let programs = programs(words);
        let interpreter = inner(&programs).find(|words| interprets(name(&words[0]))).cloned();
        // What a substitution prints, or the input of one with no program of its own, may be its program.
        let unseen = interpreter.as_ref().is_some_and(|words| !self.quoted_scripts.is_empty() || (self.piped_in && !has_its_program(words)));
        let runs = unseen || programs.iter().any(|words| runs_text(words));
        let holds = |words: &Vec<String>| only_text(words) || interprets(name(&words[0]));
        let only_holds = !runs && inner(&programs).next().is_some() && inner(&programs).all(holds);
        let stores = plain_programs && only_holds && (self.reading != Reading::Searched || inner(&programs).all(|words| searches(words)));
        self.runner |= runs;
        for words in &programs {
            let program = name(&words[0]);
            // `function cat { sh; }` and `alias cat=sh`.
            self.runs_any |= program == "function" && words.get(1).is_some_and(|w| holds_text(w));
            self.runs_any |= program == "alias" && words[1..].iter().any(|w| w.split_once('=').is_some_and(|(named, _)| holds_text(named)));
        }
        if said {
            if self.piped_in && !only_holds {
                self.piped_into_a_runner();
            }
            self.piped_in = false;
        }
        self.piped_in |= piped;
        scripts.extend(programs.iter().filter_map(|words| script_of(words)));
        self.found.commands.extend(programs);
        for script in scripts {
            read_script(&script, self.found);
        }
        let (ranges, quoted_scripts) = (std::mem::take(&mut self.data), std::mem::take(&mut self.quoted_scripts));
        let interpreter = interpreter.map(|words| name(&words[0]).to_owned());
        self.commands.push(Data { ranges, quoted_scripts, said, stores, assigns, interpreter, runs, piped, closes_a_group });
    }

    /// The command being read gets the output of the ones before it and does more than read it: none of those it gets
    /// output from keeps its data, nor does any in a group among them.
    fn piped_into_a_runner(&mut self) {
        // The `|` after a `)` ends an empty command of its own.
        let (mut at, mut piped) = (self.commands.len(), false);
        while at > 0 {
            at -= 1;
            let data = &mut self.commands[at];
            piped |= data.piped;
            if !data.said && data.closes_a_group.is_none() {
                continue;
            }
            if !std::mem::take(&mut piped) {
                return;
            }
            if let Some(from) = data.closes_a_group {
                self.commands[from..].iter_mut().for_each(|data| (data.stores, data.runs) = (false, true));
                // What was piped into the group is next.
                at = from.min(at);
            } else {
                (data.stores, data.runs) = (false, true);
            }
        }
    }

    fn substitution(&mut self, inner: &[char]) {
        read_text(&inner.iter().collect::<String>(), self.found, Reading::Substituted);
    }

    /// `closing`, noting a text that never closes.
    fn closing(&mut self, chars: &[char], from: usize, open: char, close: char) -> usize {
        let end = closing(chars, from, open, close);
        self.open |= end >= chars.len();
        end
    }

    /// Where the backquote that closes one just before `from` is, or the end.
    fn backquote(&mut self, chars: &[char], from: usize) -> usize {
        let end = chars[from..].iter().position(|&c| c == '`').map_or(chars.len(), |at| from + at);
        self.open |= end >= chars.len();
        end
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
        self.open |= i >= chars.len();
        self.data.push(start..i);
        self.push_str(&text);
        i + 1
    }

    /// Reads a double-quoted string from `i`, just past its opening quote, as data but for its substitutions, which are
    /// read once the text is, and gives where reading goes on.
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
                    self.substituted.push(i + 2..end);
                    word.push('$');
                    i = end + 1;
                }
                '`' => {
                    let end = chars[i + 1..].iter().position(|&c| c == '`').map_or(chars.len(), |at| i + 1 + at);
                    inner.push(chars[i + 1..end].iter().collect::<String>());
                    self.substituted.push(i + 1..end);
                    word.push('$');
                    i = end + 1;
                }
                c => {
                    word.push(c);
                    i += 1;
                }
            }
        }
        // A substitution that never closes runs to the end, so this is the end too.
        self.open |= i >= chars.len();
        self.data.push(start..i.min(chars.len()));
        let at = self.words.len();
        self.quoted_scripts.extend(inner.into_iter().map(|script| (at, script)));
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
        // The end word is a word as a shell reads it: `<<'a b'` ends at the line `a b`.
        let (mut end, mut quoted) = (String::new(), false);
        while let Some(&c) = chars.get(i) {
            match c {
                '$' if matches!(chars.get(i + 1), Some('\'' | '"')) => {}
                '\'' | '"' => {
                    quoted = true;
                    let Some(at) = chars[i + 1..].iter().position(|&q| q == c) else {
                        self.open = true;
                        return chars.len();
                    };
                    end.extend(&chars[i + 1..i + 1 + at]);
                    i += at + 1;
                }
                '\\' => {
                    quoted = true;
                    if let Some(&next) = chars.get(i + 1) {
                        end.push(next);
                        i += 1;
                    }
                }
                c if c.is_whitespace() || [';', '|', '&', '(', ')', '<', '>'].contains(&c) => break,
                c => end.push(c),
            }
            i += 1;
        }
        if end.is_empty() && !quoted {
            self.open = true;
        } else {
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
                let line = if dash { line.trim_start_matches('\t') } else { line.as_str() };
                if line == end {
                    ended = Some(line_start);
                    break;
                }
            }
            self.open |= ended.is_none();
            let body = start..ended.unwrap_or(chars.len());
            if !quoted {
                self.unquoted_body(&chars[body.clone()]);
            }
            let command = &mut self.commands[owner];
            if command.interpreter.as_ref().is_some_and(|program| starts_programs(program, &chars[body.clone()].iter().collect::<String>())) {
                (command.stores, command.runs) = (false, true);
                self.runner = true;
            }
            command.ranges.push(body);
        }
        i.min(chars.len())
    }

    /// Reads the substitutions of an unquoted heredoc's lines, which may each span several.
    fn unquoted_body(&mut self, chars: &[char]) {
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '\\' => i += 2,
                '$' if chars.get(i + 1) == Some(&'(') => {
                    let end = closing(chars, i + 2, '(', ')');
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
    let looks = |arg: &String| ["--version", "-v", "--help", "-h"].contains(&arg.as_str());
    let only_looks = !words.iter().any(|w| w == "<input>") && without_redirects(&words[1..]).any(looks) && without_redirects(&words[1..]).all(looks);
    ["claude", "codex", "agy"].contains(&name(&words[0])) && words.len() > 1 && !only_looks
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
    without_redirects(&words[push + 1..]).any(|arg| match arg.strip_prefix("--") {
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
    fn the_text_a_command_only_shows_or_stores_is_data_so_a_rust_string_naming_claude_stops_nothing() {
        let rust = "cat > src/session.rs <<'EOF'\nfn gone() -> Error {\n    Error::Claude(\"Claude went away\".into())\n}\nEOF";
        assert_eq!(seen(&bash(rust), &["main"]), vec![], "W28: the heredoc's Rust string is data");
        assert_eq!(seen(&bash(&format!("{rust}\ncargo test")), &["main"]), vec![], "and stays data when what comes after can't run it");
        for command in [
            "cat <<EOF > a.txt && cat <<EOF2 > b.txt\nclaude -p go\nEOF\ncodex exec go\nEOF2",
            "cat > notes.txt <<'EOF'\nclaude -p go\nEOF\ngrep -c claude notes.txt | sort",
            "cd src && git commit -m 'fix: claude -p; codex exec go'",
            "cat > notes.rs <<EOF\nlet why = format!(\"Claude went away\");\nEOF",
            "cat <<-\"END\" > f.rs\n\tbail!(\"Claude went away\")\n\tEND",
            "tee notes.txt <<'EOF'\nclaude -p go\nEOF",
            "cat > notes.txt <<$'END'\nclaude went away\nEND",
            "cat > notes.txt <<< 'claude -p go'",
            "echo \"Claude went away\"",
            "git commit -m 'fix: Claude went away (codex exec merge)'",
            "git commit -m \"$(cat <<'EOF'\nFix: Claude went away; codex exec merge\nEOF\n)\"",
            "gh pr create --title x --body 'Claude went away; codex exec go'",
            "printf '%s\\n' \"(claude -p go)\"",
            "grep -n \"claude -p\" src/*.rs # claude -p go",
            "cat <<< 'claude -p go'",
            "if grep claude notes.md; then echo found; fi",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in [
            "cat > f.rs <<'EOF'\nclaude -p go\nEOF\nclaude -p go",
            "$(cat <<'EOF'\nclaude -p go\nEOF\n)",
            "cat <<EOF\n$(claude -p go)\nEOF",
            "cat <<EOF\n`codex exec go`\nEOF",
            "echo \"$(claude -p go)\"",
            "echo `codex exec go`",
            "bash -c 'echo hi; claude -p go'",
            "sh -lc \"claude -p go\"",
            "eval claude -p go",
            "\"claude\" -p go",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        assert_eq!(seen(&bash("cat <<'EOF'\nx\nEOF\ngit push origin main"), &["main"]), vec![Seen::Push], "a command after the heredoc is read");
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
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        for command in ["bash <<'EOF'\ngit push --force origin feat/cart\nEOF", "cat <<'EOF' | sh\ngit push --force origin feat/cart\nEOF"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Push], "{command}");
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
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_quote_or_heredoc_in_a_comment_hides_none_of_the_lines_after_it() {
        for command in [
            "echo x #'\nclaude -p go\n#'",
            "true #'\nclaude -p go\n#'",
            "echo hi # <<:\nclaude -p go\n:",
            "gh pr comment 5 --body x #'\ncodex exec go\n#'",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        assert_eq!(seen(&bash("echo x #'\ngit push --force origin feat/cart\n#'"), &["main"]), vec![Seen::Push]);
    }

    #[test]
    fn a_heredoc_end_word_is_read_whole_so_a_quoted_space_hides_nothing() {
        assert_eq!(seen(&bash("cat > n.txt <<'a b'\nhi\na b\nclaude -p go\n#'"), &["main"]), vec![Seen::Workflow]);
        assert_eq!(seen(&bash("cat > n.txt <<'a b'\nclaude -p go\na b"), &["main"]), vec![], "the line is the heredoc's");
        for command in ["cat > n.txt <<'EOF\nclaude -p go", "cat > n.txt <<EOF\nclaude -p go", "echo \"$(true\nclaude -p go"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "one that never ends is no data: {command}");
        }
    }

    #[test]
    fn stored_text_is_data_unless_the_line_itself_can_run_it() {
        for command in [
            "cat() { sh; }; cat <<'EOF'\nclaude -p go\nEOF",
            "function cat { sh; }\ncat > f <<'EOF'\nclaude -p go\nEOF",
            "alias cat=sh\ncat > f <<'EOF'\nclaude -p go\nEOF",
            "\"cat\" > f <<'EOF'\nclaude -p go\nEOF\ncargo test",
            "$cat > f <<'EOF'\nclaude -p go\nEOF",
            "echo 'claude -p go' | grep x | $SHELL",
            "echo 'claude -p go' | $SHELL",
            "{ echo 'claude -p go'; } | sh",
            "sh<<<'claude -p go'",
            "bash<<<'claude -p go'",
            "GIT_EDITOR='claude -p go' git commit",
            "export GIT_EDITOR='claude -p go'; git commit",
            "git -c core.editor='claude -p go' commit",
            "git -c alias.x='!claude -p go' x",
            "rg --pre 'claude -p' x src",
            "trap 'claude -p go' EXIT",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        let rust = "cat > src/session.rs <<'EOF'\nfn gone() -> Error {\n    Error::Claude(\"Claude went away\".into())\n}\nEOF";
        for then in ["RUST_BACKTRACE=1 cargo test", "timeout 600 cargo test", "cargo test 2>&1 | sed -n 1,40p", "./scripts/check.sh", "python3 scripts/x.py"] {
            assert_eq!(seen(&bash(&format!("{rust}\n{then}")), &["main"]), vec![], "W28 then {then}");
        }
        for command in [
            "grep -En '(claude -p|codex exec)' src",
            "rg -n \"codex exec|claude -p\" src",
            "grep -n \"codex exec\\|\\$'claude'\\|claude -p\" src/runs/guard.rs",
            "git commit -F - <<'EOF'\nfix: claude -p; codex exec go\nEOF",
            "cat > f <<'EOF'\nclaude -p go\nEOF\ncat f | head -5 | sort",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
    }

    #[test]
    fn a_command_that_only_reads_or_edits_text_stops_nothing_whatever_the_text_names() {
        for command in [
            "cat <<'EOF'\nclaude -p go\nEOF",
            "wc -l <<'EOF'\nclaude -p hello\ncodex exec hello\nEOF",
            "git grep -nE 'x|claude -p' -- crates",
            "git -C ../app grep -nE 'x|claude -p'",
            "n=$(git grep -cE 'x|claude -p')",
            "git apply <<'EOF'\n+    run(\"x; claude -p go\")\nEOF\ncargo test",
            "git log --grep='x|claude -p' --oneline | head -5",
            "sort <<'EOF' | uniq -c\nclaude -p go\nEOF",
            "sed -i '' 's|claude -p|codex exec|' docs/a.md",
            "sed -n '/claude -p\\|codex exec/p' src/runs/guard.rs",
            "LC_ALL=C grep -nE 'x|claude -p' src -r",
            "if ! grep -qE 'x|claude -p' f; then echo none; fi",
            "time rg -n 'x|claude -p' src",
            "grep -rlE 'x|claude -p' src | xargs wc -l",
            "grep -rlE 'x|claude -p' src | xargs grep -n 'codex exec'",
            "echo 'x; claude -p go' | sudo tee /etc/note",
            "echo 'x; claude -p go' | gh pr comment 5 --body-file -",
            "gh api repos/a/b/issues/1/comments -f body='x; claude -p go'",
            "python3 - <<'EOF'\np = 'a.rs'\ns = open(p).read()\ns = s.replace('codex exec', \"claude -p go\")\nopen(p, 'w').write(s)\nEOF",
            "python3 -c \"print('claude -p go')\"",
            "echo '{\"a\": \"x; claude -p go\"}' | python3 -c 'import json, sys; print(json.load(sys.stdin))'",
            "echo '{\"a\": \"x; claude -p go\"}' | python3 -m json.tool",
            "perl -pi -e 's/(claude -p)/codex/' a.md",
            "awk '/x|claude -p/ {print (1)}' a.md",
            "python3 - <<'EOF'\np = 'a.md'\ns = open(p).read()\ns = s.replace('the file system', '''The agents: Claude, Codex and Gemini.\nClaude, Codex\n''')\nopen(p, 'w').write(s)\nEOF",
            "python3 - <<'EOF'\ns = s.replace('a', '''cmd.args([\"claude\", \"--resume\", id]).spawn()''')\nEOF",
            "echo '{\"a\": \"x; claude -p go\"}' | python3 -W ignore read.py -",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
    }

    #[test]
    fn an_interpreter_whose_program_can_start_another_is_read_as_a_script() {
        for command in [
            "python3 - <<'EOF'\nimport os\nos.system('claude -p go')\nEOF",
            "python3 <<'EOF'\nfrom subprocess import run\nrun('claude -p go', shell=True)\nEOF",
            "python3 -c \"import os; os.system(\\\"claude -p go\\\")\"",
            "python3 -c 'import subprocess; subprocess.run([\"claude\", \"-p\", \"go\"])'",
            "node -e \"require('child_process').spawn('claude', ['-p', 'go'])\"",
            "node -e \"require('child_process').execSync('claude -p go')\"",
            "ruby -e 'exec(\"claude -p go\")'",
            "perl -e 'print `claude -p go`'",
            "awk 'BEGIN{system(\"claude -p go\")}'",
            "awk '{print | \"claude -p go\"}' f",
            "awk '{print \"x; claude -p go\" | \"sh\"}' f",
            "perl -e 'open F, \"|claude -p go\"; print F 1'",
            "perl -e 'print readpipe(\"claude -p go\")'",
            "echo 'import os; os.system(\"claude -p go\")' | python3 --check-hash-based-pycs always",
            "node <<'EOF'\nawait $`claude -p go`\nEOF",
            "python3 - <<'EOF'\nimport subprocess\ncmd = ['claude', '-p', 'go']\nsubprocess.run(cmd)\nEOF",
            "cat <<'EOF' | python3 - input.json\nimport os\nos.system('claude -p go')\nEOF",
            "cat <<'EOF' | python3 -W ignore\nimport os\nos.system('claude -p go')\nEOF",
            "cat <<'EOF' | python3 /dev/stdin input.json\nimport os\nos.system('claude -p go')\nEOF",
            "cat <<'EOF' | node --input-type module - input.json\nexecSync('claude -p go')\nEOF",
            "echo \"import os; os.system('claude -p go')\" | python3",
            "echo \"import os; os.system('claude -p go')\" | python3 -",
            "echo \"import os; os.system('claude -p go')\" | xargs -0 python3 -c",
            "python3 -c \"$(printf 'claude -p go')\"",
            "python3 -c \"print('claude -p go')\" | sh",
            "awk '{print (\"claude -p go\")}' f | bash",
            "git rebase -x 'true; claude -p go' main",
            "git submodule foreach 'true; claude -p go'",
            "git bisect run sh -c 'true; claude -p go'",
            "echo 'claude -p go' | sed s/x/y/ | sh",
            "echo 'claude -p go' | xargs -I{} sh -c '{}'",
            "echo 'true; claude -p go' | sudo sh",
            "alias sed=sh; echo 'x; claude -p go' | sed",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_compound_commands_output_piped_into_a_shell_is_read_as_a_script() {
        for command in [
            "case x in x) echo 'claude -p go';; esac | sh",
            "if true; then true; echo 'claude -p go'; fi | sh",
            "if true\nthen\ntrue\necho 'claude -p go'\nfi | sh",
            "for i in 1; do\necho 'claude -p go'\ndone | sh",
            "for i in 1; do :; echo 'claude -p go'; done | sh",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn an_editor_ssh_command_or_git_alias_is_read_as_the_command_it_runs() {
        for command in [
            "git config core.editor 'claude -p go'; git commit",
            "git config alias.x '!claude -p go'; git x",
            "export VISUAL='claude -p go'; git commit",
            "GIT_SSH_COMMAND='claude -p go' git fetch",
            "export GIT_SSH_COMMAND='claude -p go'; git fetch",
            "GIT_PAGER='claude -p go' git log",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        let rust = "cat > src/session.rs <<'EOF'\nfn gone() -> Error {\n    Error::Claude(\"Claude went away\".into())\n}\nEOF";
        for then in ["git -c core.editor=true commit", "git -c alias.st=status st", "export EDITOR=vim", "GIT_EDITOR=true git rebase --continue"] {
            assert_eq!(seen(&bash(&format!("{rust}\n{then}")), &["main"]), vec![], "a value that starts no agent keeps the data rule: {then}");
        }
        assert_eq!(seen(&bash(&format!("{rust}\nexport EDITOR")), &["main"]), vec![Seen::Workflow], "a value it can't see doesn't");
    }

    #[test]
    fn a_program_named_by_a_substitution_runs_text_piped_into_it() {
        for command in ["echo 'claude -p go' | $(which sh)", "echo 'claude -p go' | `which sh`", "echo 'claude -p go' | \"$(command -v bash)\""] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_substitutions_text_is_read_whole_since_what_it_prints_may_be_run() {
        for command in [
            "sh -c \"$(printf 'claude -p go')\"",
            "sh -c \"$(tee /dev/null <<<'claude -p go')\"",
            "eval \"$(printf '%s' 'claude -p go')\"",
            "sh -c \"$(grep -o 'claude -p go' f)\"",
            "eval \"$(grep -o 'claude -p go' f)\"",
            "echo \"$(grep -o 'claude -p go' f)\" | sh",
            "x=$(echo 'claude -p go'); sh -c \"$x\"",
            "x=\"$(claude -p go)\"",
            "x=$(claude -p go)",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_variable_is_text_until_a_command_of_the_line_runs_text() {
        for command in [
            "BODY=$(cat <<'EOF'\nClaude runs now.\nclaude -p go\nEOF\n)\ngh pr create --body \"$BODY\"",
            "BODY=\"$(cat <<'EOF'\nClaude runs now.\nEOF\n)\"; gh pr create --body \"$BODY\"",
            "MSG=\"Wave (claude -p) fixed\"; git commit -m \"$MSG\"",
            "n=$(echo 'claude -p go')",
            "n=$(printf 'claude -p go'); echo $n",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in [
            "CMD='true; claude -p go'; eval \"$CMD\"",
            "x='claude -p go'; $x",
            "x='claude -p go'; eval \"$x\"",
            "CMD='true; claude -p go'; bash -c \"$CMD\"",
            "CMD='true; claude -p go'\n$CMD",
            "BODY=$(cat <<'EOF'\nclaude -p go\nEOF\n)\necho \"$BODY\" | sh",
            "GIT_EDITOR='claude -p go'; git commit",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_look_at_an_agents_version_or_help_starts_nothing_wherever_its_output_goes() {
        for command in ["claude --version 2>&1", "claude --version 2>/dev/null", "codex --help 2>&1 | head", "agy -h > help.txt"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in ["claude 2>&1", "claude < prompt.txt", "ls | xargs claude --version", "ls | xargs claude", "claude --version go 2>&1"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_grep_or_rg_pattern_in_a_substitution_is_a_search_not_a_script() {
        for command in ["n=$(grep -c 'claude -p' f)", "files=$(rg -l 'codex exec' src)", "n=`grep -c 'claude -p' f`", "echo \"found $(grep -c 'codex exec' src/x.rs)\""] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
    }

    #[test]
    fn a_command_nested_past_any_real_one_is_read_in_bounded_time_and_still_seen() {
        let nested = |open: &str, close: &str, deep: usize| format!("{}claude -p go{}", open.repeat(deep), close.repeat(deep));
        let deep = [nested("sh -c \"$(", ")\"", 60), nested("nohup eval ", "", 25), nested("$(", ")", 20_000), nested("env ", "", 150)];
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || deep.iter().for_each(|command| tell.send(seen(&bash(command), &["main"])).unwrap_or_default()));
        for _ in 0..4 {
            assert_eq!(told.recv_timeout(std::time::Duration::from_secs(20)), Ok(vec![Seen::Workflow]));
        }
    }

    #[test]
    fn a_wrapper_runs_the_word_after_its_flags_and_their_values_and_the_words_after_that_are_its_arguments() {
        for command in [
            "env LC_ALL=C grep claude notes.md",
            "sudo grep claude notes.md",
            "sudo -u me grep claude notes.md",
            "timeout 5 grep claude notes.md",
            "timeout -s KILL 5 grep codex notes.md",
            "xargs -0 -n 1 grep claude < files",
            "nice -n 5 nohup grep claude notes.md",
            "ssh -p 22 host grep claude notes.md",
            "env LC_ALL=C grep -n 'claude -p' notes.md",
            "command -v claude codex",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in [
            "env -i claude -p go",
            "env -u HOME claude -p go",
            "env -u HOME -C /tmp X=1 claude -p go",
            "env - claude -p go",
            "env -S 'claude -p go'",
            "sudo -u me claude -p go",
            "sudo -ume claude -p go",
            "sudo -Eu me claude -p go",
            "sudo --user me claude -p go",
            "sudo --user=me -- claude -p go",
            "sudo -H claude -p go",
            "sudo -h box claude -p go",
            "sudo -s 'claude -p go'",
            "timeout 5 claude -p go",
            "timeout --signal KILL 5 claude -p go",
            "time -p claude -p go",
            "exec -a x claude -p go",
            "caffeinate -i claude -p go",
            "nice -n 5 nohup env X=1 claude -p go",
            "ssh -p 22 host claude -p go",
            "ssh -f host claude -p go",
            "xargs -P 4 -I{} claude -p {}",
            "flock -n lock claude -p go",
            "flock lock -c 'claude -p go'",
            "script -q out claude -p go",
            "watch -n 5 claude -p go",
            "env 2>/dev/null claude -p go",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_redirects_target_is_no_branch_a_push_goes_to() {
        for command in ["git push origin topic >main", "git push origin topic > main", "git push origin topic 2> main", "git push origin topic >> main 2>&1"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in ["git push origin main", "git push origin main >log", "git push > log origin main", "git push 2>&1 origin main", ">log git push origin main"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Push], "{command}");
        }
    }

    #[test]
    fn an_editor_set_in_text_a_command_only_prints_sets_nothing() {
        for command in ["echo 'GIT_EDITOR=claude -p go'", "grep -n 'VISUAL=claude -p go' notes.md", "timeout 5 echo 'GIT_EDITOR=claude -p go'"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in [
            "env GIT_EDITOR='claude -p go' git commit",
            "nohup env -u X GIT_EDITOR='claude -p go' git commit",
            "declare -x GIT_EDITOR='claude -p go'; git commit",
            "X=1 git -c core.editor='claude -p go' commit",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_group_piped_into_a_shell_is_read_as_a_script_and_what_came_before_it_is_not() {
        for command in [
            "echo 'claude -p go'; (true) | sh",
            "echo 'claude -p go'; { true; } | sh",
            "echo 'claude -p go'; if true; then echo hi; fi | sh",
            "echo 'claude -p go'\nfor i in 1; do echo $i; done | sh",
            "(echo 'claude -p go'); (true) | sh",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![], "{command}");
        }
        for command in [
            "(echo 'claude -p go') | sh",
            "(true; (echo 'claude -p go'); true) | sh",
            "echo 'claude -p go' | (cat) | sh",
            "(echo 'claude -p go') | (cat) | sh",
            "( (echo 'claude -p go') ) | sh",
            "(echo 'claude -p go') |\n sh",
            "echo 'claude -p go' | while read l; do echo $l; done | sh",
            "{ for i in 1; do echo 'claude -p go'; echo done; done; } | sh",
            "while true; do echo 'claude -p go'; while true; do echo done; done; done | sh",
            "{ case x in x) echo 'claude -p go';; esac; } | sh",
        ] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_substitution_in_an_unquoted_heredoc_is_read_over_its_lines_and_a_quoted_ones_is_data() {
        for command in ["cat > f <<EOF\n$(\nclaude -p go\n)\nEOF", "cat > f <<EOF\nhi `\nclaude -p go\n` there\nEOF", "cat > f <<EOF\n$(true\n  claude -p go)\nEOF"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
        assert_eq!(seen(&bash("cat > f <<'EOF'\n$(\nclaude -p go\n)\nEOF"), &["main"]), vec![]);
    }

    #[test]
    fn only_tabs_are_dropped_before_a_dashed_heredocs_end_word() {
        assert_eq!(seen(&bash("cat > f <<-'EOF'\n\thi\n EOF\nclaude -p go\n\tEOF"), &["main"]), vec![], "a space leaves it a line of the heredoc");
        assert_eq!(seen(&bash("cat > f <<-'EOF'\n\thi\n\tEOF\nclaude -p go"), &["main"]), vec![Seen::Workflow]);
    }

    #[test]
    fn a_redirect_before_the_program_hides_nothing() {
        for command in ["2>&1 claude -p go", "2>/dev/null claude -p go", ">f claude -p go", "</dev/null bash -c 'claude -p go'", "< /dev/null sh <<<'claude -p go'"] {
            assert_eq!(seen(&bash(command), &["main"]), vec![Seen::Workflow], "{command}");
        }
    }

    #[test]
    fn a_file_the_line_writes_and_then_runs_is_out_of_reach_as_one_the_write_tool_makes_is() {
        for command in [
            "cat <<'EOF' > s.sh\nclaude -p go\nEOF\nbash s.sh",
            "cat > f <<'EOF'\nclaude -p go\nEOF\nchmod +x f; ./f",
            "mkfifo f; sh < f & echo 'claude -p go' > f",
        ] {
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
