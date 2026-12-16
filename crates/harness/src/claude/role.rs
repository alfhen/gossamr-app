//! The agent definition a workflow role runs as (`Launch::agent`), found as Claude Code finds it and, when it lists its
//! tools, passed to Claude by the harness with the session's own endpoint tools added by exact name: a `tools` list
//! drops every tool it does not name, and the endpoint's name is new for each session, so no file can hold it
//! (`docs/agents-cli-findings.md`, "A workflow role as the person's agent definition"). Nothing else of the definition
//! changes: each field goes to Claude as its author wrote it, or the role is refused with the field's name. A role with
//! no definition is refused too, since Claude runs an unknown `--agent` with every tool and says nothing.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Map, Value, json};

/// How long `claude plugin list` has to say where a plugin is. It took 0.6 s on 2.1.332.
const PLUGINS_WITHIN: Duration = if cfg!(test) { Duration::from_millis(1500) } else { Duration::from_secs(20) };

/// The longest definition passed on the command line: one argument may hold 128 KiB on Linux.
const DEFINITION_MAX: usize = 100 << 10;

/// Claude Code's own folder for an organisation's agent definitions, which win over `--agents`.
#[cfg(target_os = "macos")]
const MANAGED: &str = "/Library/Application Support/ClaudeCode/.claude/agents";
#[cfg(not(target_os = "macos"))]
const MANAGED: &str = "/etc/claude-code/.claude/agents";

/// Where a role's definition is looked for: Claude itself, with the session's environment and folder.
pub struct Places<'a> {
    pub claude: &'a Path,
    pub env: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
}

/// The value of `--agents` for `role`, with `own`, the endpoint's tools by their full names, added to its tools. None
/// when its definition lists no tools, so `--agent` alone already leaves it the endpoint's. The error says why the role
/// cannot run.
pub fn definition(role: &str, own: &[String], places: &Places) -> Result<Option<String>, String> {
    let refused = |why: String| format!("the role {role} can't run: {why}");
    let (file, from) = find(role, places).map_err(refused)?;
    let text = std::fs::read_to_string(&file).map_err(|e| refused(format!("its definition can't be read: {e}")))?;
    let Some(given) = passed(&text, own, from).map_err(refused)? else { return Ok(None) };
    let json = json!({ role: given }).to_string();
    match json.len() > DEFINITION_MAX {
        true => Err(refused(format!("its definition is over {} KiB, more than a command line takes", DEFINITION_MAX >> 10))),
        false => Ok(Some(json)),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum From {
    Managed,
    File,
    Plugin,
}

/// The definition's file: `plugin:name` in the folder of the plugin, as Claude names it, and a plain name in the
/// organisation's agents, then the project's from the working folder up to the repo's root, then the login's.
fn find(role: &str, places: &Places) -> Result<(PathBuf, From), String> {
    let none = "no agent definition of that name was found, and without one Claude would run it with every tool";
    if let Some((plugin, rest)) = role.split_once(':') {
        let root = plugin_folder(plugin, places)?;
        let manifest = std::fs::read(root.join(".claude-plugin/plugin.json")).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if manifest.is_some_and(|manifest| !manifest["agents"].is_null()) {
            return Err("its plugin's manifest lists `agents`, which the harness does not read".into());
        }
        let mut folder = root.join("agents");
        let mut parts: Vec<&str> = rest.split(':').collect();
        let name = parts.pop().unwrap_or_default();
        folder.extend(parts);
        // A plugin's definition with no name goes by its file's.
        let named = |file: &Path| name_in(file).or_else(|| Some(file.file_stem()?.to_str()?.to_owned()));
        return only(files(&folder, 0), |file| named(file).as_deref() == Some(name))?.map(|file| (file, From::Plugin)).ok_or_else(|| none.into());
    }
    let mut folders = vec![(PathBuf::from(MANAGED), From::Managed)];
    let root = places.cwd.ancestors().find(|folder| folder.join(".git").exists()).unwrap_or(places.cwd);
    folders.extend(places.cwd.ancestors().take_while(|folder| folder.starts_with(root)).map(|folder| (folder.join(".claude/agents"), From::File)));
    let variable = |name: &str| places.env.iter().find(|(key, value)| key == name && !value.is_empty()).map(|(_, value)| PathBuf::from(value));
    if let Some(login) = variable("CLAUDE_CONFIG_DIR").or_else(|| Some(variable("HOME")?.join(".claude"))) {
        folders.push((login.join("agents"), From::File));
    }
    for (folder, from) in folders {
        if let Some(file) = only(files(&folder, 8), |file| name_in(file).as_deref() == Some(role))? {
            return Ok((file, from));
        }
    }
    Err(none.into())
}

/// The one file `is` holds for. Of two, which one Claude takes is not known.
fn only(files: Vec<PathBuf>, is: impl Fn(&Path) -> bool) -> Result<Option<PathBuf>, String> {
    let mut found = files.into_iter().filter(|file| is(file));
    match (found.next(), found.next()) {
        (Some(_), Some(_)) => Err("two agent definitions in one folder have that name".into()),
        (first, _) => Ok(first),
    }
}

/// The Markdown files of `folder` and of the folders in it, `deeper` levels down.
fn files(folder: &Path, deeper: usize) -> Vec<PathBuf> {
    let mut found = vec![];
    for path in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            if deeper > 0 {
                found.extend(files(&path, deeper - 1));
            }
        } else if path.extension().is_some_and(|extension| extension == "md") {
            found.push(path);
        }
    }
    found
}

fn name_in(file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    match read(&text)?.0.into_iter().find(|(key, _)| key == "name")?.1 {
        Field::One(name) if !name.is_empty() => Some(name),
        _ => None,
    }
}

/// Where the plugin is, asked of `claude plugin list` rather than read from the login's own files.
pub fn plugin_folder(plugin: &str, places: &Places) -> Result<PathBuf, String> {
    let listed = plugins(places).ok_or("`claude plugin list --json` did not say where its plugin is")?;
    let enabled = listed.iter().filter(|entry| entry["enabled"] == true && entry["id"].as_str().is_some_and(|id| id.split('@').next() == Some(plugin)));
    let mut folders: Vec<&str> = enabled.filter_map(|entry| entry["installPath"].as_str()).collect();
    folders.sort_unstable();
    folders.dedup();
    match folders.as_slice() {
        [folder] => Ok(PathBuf::from(folder)),
        [] => Err(format!("no plugin named {plugin} is on for this login, and without it Claude would run the role with every tool")),
        _ => Err(format!("more than one plugin named {plugin} is on for this login")),
    }
}

fn plugins(places: &Places) -> Option<Vec<Value>> {
    let mut command = std::process::Command::new(places.claude);
    command.args(["plugin", "list", "--json"]).env_clear().envs(places.env.iter().map(|(key, value)| (key, value))).current_dir(places.cwd);
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (said, says) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = vec![];
        let _ = stdout.read_to_end(&mut bytes);
        let _ = said.send(bytes);
    });
    let deadline = std::time::Instant::now() + PLUGINS_WITHIN;
    let bytes = says.recv_timeout(PLUGINS_WITHIN).ok();
    // One deadline for its output and its exit: one that closes its output and goes on is killed too.
    let ended = loop {
        match child.try_wait() {
            Ok(Some(ended)) => break Some(ended),
            Ok(None) if bytes.is_some() && std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    serde_json::from_slice(&bytes.filter(|_| ended.is_some_and(|ended| ended.success()))?).ok()
}

/// What `--agents` is given for the definition in `text`, or None when it lists no tools.
fn passed(text: &str, own: &[String], from: From) -> Result<Option<Value>, String> {
    let (fields, odd, prompt) = read(text).ok_or("its definition has no front matter")?;
    if !fields.iter().any(|(key, _)| key == "tools") {
        return Ok(None);
    }
    if from == From::Managed {
        return Err("your organisation's definition of it lists its tools and wins over the harness's, so it could not give its result".into());
    }
    if let Some(line) = odd {
        return Err(format!("line {line} of its definition is not one the harness can read, and it must pass the whole definition on"));
    }
    if from == From::Plugin && let Some(variable) = ["${CLAUDE_", "${user_config"].iter().find(|variable| prompt.contains(**variable)) {
        return Err(format!("its prompt uses a plugin variable ({variable}...), which Claude fills in only when it reads the file itself"));
    }
    let mut given = Map::from_iter([("description".to_owned(), json!("A workflow role")), ("prompt".to_owned(), json!(prompt))]);
    for (key, field) in fields {
        let cannot = || format!("its definition sets `{key}` in a way the harness can't pass on");
        let value = match (key.as_str(), &field) {
            ("name", _) => continue,
            // How long Claude keeps the role's prompt cache, which gives it no tool or permission: the role runs with
            // the default cache time. Any other key under `experimental` may matter, so it refuses the role.
            ("experimental", Field::Other(text)) if text.strip_prefix("cacheTtl: ").is_some_and(|ttl| !ttl.is_empty() && !ttl.contains(char::is_whitespace)) => continue,
            ("hooks" | "mcpServers" | "permissionMode" | "initialPrompt", _) if from == From::Plugin => {
                return Err(format!("its definition sets `{key}`, which Claude ignores in a plugin's agent and would not ignore from the harness"));
            }
            ("tools" | "disallowedTools", _) => {
                let mut names = field.list().ok_or_else(cannot)?;
                if key == "tools" {
                    names.extend(own.iter().cloned());
                }
                json!(names)
            }
            ("skills", _) => json!(field.list().ok_or_else(cannot)?),
            ("description" | "model" | "effort" | "permissionMode" | "memory" | "isolation" | "color" | "initialPrompt", Field::One(value)) => match value.as_str() {
                "" => continue,
                value => json!(value),
            },
            ("maxTurns" | "autoCompactWindow", Field::One(value)) => json!(value.parse::<u64>().map_err(|_| cannot())?),
            ("background" | "omitClaudeMd", Field::One(value)) => json!(value.parse::<bool>().map_err(|_| cannot())?),
            ("description", Field::Other(text)) => json!(text),
            _ => return Err(cannot()),
        };
        given.insert(key, value);
    }
    Ok(Some(Value::Object(given)))
}

/// A front matter field's value: one scalar, a list of them, or anything else.
#[derive(Debug, PartialEq, Clone)]
enum Field {
    One(String),
    Many(Vec<String>),
    /// Its text, for a description, which holds the role to nothing.
    Other(String),
}

impl Field {
    /// As Claude reads a list of tools: a YAML list, or a string cut at the commas outside parentheses.
    fn list(&self) -> Option<Vec<String>> {
        match self {
            Field::One(text) => cut(text),
            Field::Many(items) => Some(items.clone()),
            Field::Other(_) => None,
        }
    }
}

/// `text` at its commas outside parentheses, each part trimmed and none empty. None when a parenthesis is not closed.
fn cut(text: &str) -> Option<Vec<String>> {
    let (mut parts, mut depth) = (vec![String::new()], 0usize);
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            ',' if depth == 0 => {
                parts.push(String::new());
                continue;
            }
            _ => {}
        }
        parts.last_mut()?.push(c);
    }
    (depth == 0).then(|| parts.iter().map(|part| part.trim().to_owned()).filter(|part| !part.is_empty()).collect())
}

/// What `read` finds: the fields in order, the first line it could not read, and the text after the front matter.
type FrontMatter = (Vec<(String, Field)>, Option<usize>, String);

/// A definition's front matter, the part of YAML agent files use: plain and quoted scalars and lists of them. Anything
/// else is `Other`, or the number of a line that is no field at all, never a guess. None when there is no front matter.
fn read(text: &str) -> Option<FrontMatter> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let mut lines = text.split('\n');
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let rest: Vec<&str> = lines.collect();
    let end = rest.iter().position(|line| line.trim_end() == "---")?;
    let (mut fields, mut odd): (Vec<(String, Field)>, _) = (vec![], None);
    let mut at = 0;
    while at < end {
        let (line, number) = (rest[at], at + 2);
        at += 1;
        if blank(line) {
            continue;
        }
        let field = line.split_once(':').filter(|(key, value)| {
            !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && (value.is_empty() || value.starts_with([' ', '\t']))
        });
        let Some((key, value)) = field.filter(|(key, _)| !fields.iter().any(|(seen, _)| seen == key)) else {
            odd = odd.or(Some(number));
            continue;
        };
        // What belongs to the field: the lines indented under it, and a list's items, which need no indent.
        let from = at;
        while at < end && (blank(rest[at]) || rest[at].starts_with([' ', '\t']) || rest[at] == "-" || rest[at].starts_with("- ")) {
            at += 1;
        }
        let under: Vec<&str> = rest[from..at].iter().copied().filter(|line| !blank(line)).map(str::trim).collect();
        let read = match (scalar(value), under.as_slice()) {
            (Some(value), []) => Some(Field::One(value)),
            (None, []) => value.trim().strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).and_then(flow).map(Field::Many),
            (Some(value), under) if value.is_empty() => {
                let item = |line: &&str| line.strip_prefix("- ").and_then(scalar).filter(|item| !item.is_empty() && !item.contains(": "));
                under.iter().map(item).collect::<Option<_>>().map(Field::Many)
            }
            _ => None,
        };
        let text = || std::iter::once(value.trim().trim_matches(['|', '>', '-', '+'])).chain(under).collect::<Vec<_>>().join(" ").trim().to_owned();
        fields.push((key.to_owned(), read.unwrap_or_else(|| Field::Other(text()))));
    }
    Some((fields, odd, rest[end + 1..].join("\n").trim().to_owned()))
}

fn blank(line: &str) -> bool {
    line.trim().is_empty() || line.trim_start().starts_with('#')
}

/// The items of a one-line `[a, "b"]`. An item with a parenthesis is not read: YAML cuts `Agent(a, b)` at its comma.
fn flow(inner: &str) -> Option<Vec<String>> {
    if inner.trim().is_empty() {
        return Some(vec![]);
    }
    inner.split(',').map(|item| scalar(item).filter(|item| !item.is_empty() && !item.contains(['(', ')', '[', ']', '{', '}', '"', '\'']))).collect()
}

/// One YAML scalar on one line, without its comment. None for a block, a collection, an alias, a tag or an escape.
fn scalar(text: &str) -> Option<String> {
    let text = text.trim();
    let after = |rest: &str| rest.trim().is_empty() || rest.starts_with([' ', '\t']) && rest.trim_start().starts_with('#');
    match text.chars().next() {
        None | Some('#') => Some(String::new()),
        Some(quote @ ('"' | '\'')) => {
            let (inside, rest) = text[1..].split_once(quote)?;
            (after(rest) && !inside.contains('\\')).then(|| inside.to_owned())
        }
        Some('|' | '>' | '[' | ']' | '{' | '}' | '&' | '*' | '!' | '%' | '@' | '`') => None,
        Some(_) => Some(text.find(" #").map_or(text, |at| &text[..at]).trim_end().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &[&str] = &["mcp__e1__result", "mcp__e1__ask"];

    fn own() -> Vec<String> {
        OWN.iter().map(|tool| (*tool).to_owned()).collect()
    }

    fn given(front: &str, from: From) -> Result<Option<Value>, String> {
        passed(&format!("---\nname: r\ndescription: Says: when\n{front}\n---\n\nYou review.\n"), &own(), from)
    }

    #[test]
    fn a_definition_that_lists_its_tools_is_passed_whole_with_the_endpoints_tools_added_by_exact_name_and_nothing_else() {
        let front = "model: opus\neffort: high\ntools: Bash, Read, Agent(Explore, Plan)\ndisallowedTools: [Write, \"Edit\"]\nskills:\n  - greet\nmemory: project\nisolation: worktree\nbackground: false\nomitClaudeMd: true\nmaxTurns: 3\ncolor: blue";
        let want = json!({
            "description": "Says: when", "prompt": "You review.", "model": "opus", "effort": "high",
            "tools": ["Bash", "Read", "Agent(Explore, Plan)", "mcp__e1__result", "mcp__e1__ask"], "disallowedTools": ["Write", "Edit"],
            "skills": ["greet"], "memory": "project", "isolation": "worktree", "background": false, "omitClaudeMd": true, "maxTurns": 3, "color": "blue",
        });
        assert_eq!(given(front, From::Plugin), Ok(Some(want)));
        let folded = passed("---\ntools: Read\ndescription: >-\n  one\n  two\n---\n", &own(), From::File).unwrap().unwrap();
        assert_eq!(folded["description"], "one two");
    }

    #[test]
    fn tools_are_read_as_claude_reads_them_in_each_way_a_definition_writes_them() {
        let tools = |front: &str| given(front, From::File).map(|given| given.unwrap()["tools"].as_array().unwrap()[..].to_vec());
        for (front, want) in [
            ("tools: Read # only this", vec!["Read"]),
            ("tools: \"Read, Grep\"", vec!["Read", "Grep"]),
            ("tools: [Read, 'Grep']", vec!["Read", "Grep"]),
            ("tools:\n  - Read\n  # a note\n  - \"Grep\"", vec!["Read", "Grep"]),
            ("tools:\n- Read", vec!["Read"]),
            ("tools: \"*\"", vec!["*"]),
            // No tool at all, which is what Claude gives such a definition (2.1.332).
            ("tools:", vec![]),
            ("tools: []", vec![]),
        ] {
            let want: Vec<Value> = want.iter().chain(OWN).map(|tool| json!(tool)).collect();
            assert_eq!(tools(front), Ok(want), "{front}");
        }
        assert_eq!(tools("tools: Read\r"), tools("tools: Read"), "a file with Windows line ends");
    }

    #[test]
    fn a_definition_that_lists_no_tools_is_left_to_claude_whatever_else_it_sets() {
        for front in ["disallowedTools: Agent", "experimental:\n  cacheTtl: 1h", "hooks:\n  Stop:\n    - x: y", "model: opus"] {
            assert_eq!(given(front, From::Plugin), Ok(None), "{front}");
        }
    }

    #[test]
    fn a_cache_time_under_experimental_is_left_out_and_the_rest_is_passed_whole() {
        let passed = given("tools: Read\nexperimental:\n  cacheTtl: 1h\nmodel: opus", From::Plugin).unwrap().unwrap();
        assert_eq!(passed.get("experimental"), None, "the role runs with the default cache time");
        assert_eq!((&passed["model"], &passed["tools"][0]), (&json!("opus"), &json!("Read")));
    }

    #[test]
    fn a_field_the_harness_cannot_pass_on_refuses_the_role_and_is_named() {
        for (field, value) in [
            ("hooks", "\n  Stop:\n    - x: y"), ("mcpServers", "\n  - slack"), ("experimental", "\n  newKey: on"), ("experimental", "\n  cacheTtl: 1h\n  newKey: on"),
            ("experimental", " {cacheTtl: 1h}"), ("experimental", "\n  cacheTtl:\n    a: b"), ("newField", " yes"),
            ("maxTurns", " many"), ("background", " maybe"), ("disallowedTools", " *x"), ("skills", "\n  a: b"), ("model", " |\n  opus"), ("effort", " low\n  high"),
        ] {
            let refused = given(&format!("tools: Read\n{field}:{value}"), From::File).expect_err(field);
            assert!(refused.contains(&format!("`{field}`")), "{field}: {refused}");
        }
        for tools in ["tools: Read,\n  Grep", "tools: {a: b}", "tools: Agent(a", "tools: [Agent(a, b)]", "tools:\n  - a: b", "tools: \"a\\nb\""] {
            let refused = given(tools, From::File).expect_err(tools);
            assert!(refused.contains("`tools`"), "{tools}: {refused}");
        }
        // Claude ignores these in a plugin's agent, so passing them would give the role what its file does not.
        for field in ["permissionMode: auto", "initialPrompt: go", "hooks:\n  a: b", "mcpServers:\n  - a"] {
            let refused = given(&format!("tools: Read\n{field}"), From::Plugin).expect_err(field);
            assert!(refused.contains("ignores in a plugin's agent"), "{refused}");
        }
        assert_eq!(given("tools: Read\npermissionMode: plan", From::File).unwrap().unwrap()["permissionMode"], "plan");
        for odd in ["tools: Read\n\"model\": opus", "tools: Read\ntools: Bash", "tools: Read\n? x"] {
            let refused = given(odd, From::File).expect_err(odd);
            assert!(refused.contains("line 5 "), "{odd}: {refused}");
        }
    }

    #[test]
    fn a_plugin_variable_in_the_prompt_and_an_organisations_list_of_tools_refuse_the_role() {
        let text = "---\nname: r\ntools: Read\n---\nRun ${CLAUDE_PLUGIN_ROOT}/x.sh";
        assert!(passed(text, &own(), From::Plugin).unwrap_err().contains("plugin variable"));
        assert!(passed(text, &own(), From::File).unwrap().is_some(), "Claude fills none in elsewhere");
        assert!(passed(text, &own(), From::Managed).unwrap_err().contains("your organisation's"));
        assert_eq!(passed("no front matter", &own(), From::File), Err("its definition has no front matter".into()));
    }

    /// Writes an executable that answers `claude plugin list --json` with `listed` and anything else with a failure.
    fn claude(dir: &Path, listed: &Value) -> PathBuf {
        let said = dir.join("plugins.json");
        std::fs::write(&said, listed.to_string()).unwrap();
        crate::testing::fake_cli(&dir.join("claude"), &format!("[ \"$*\" = 'plugin list --json' ] && exec cat '{}'\nexit 2", said.display()))
    }

    fn write(path: &Path, front: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("---\n{front}\n---\nWork.\n")).unwrap();
    }

    #[test]
    fn a_plugins_role_is_found_where_claude_says_the_plugin_is_and_refused_when_it_is_off_twice_there_or_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let plug = tmp.path().join("plug");
        write(&plug.join("agents/reviewer.md"), "name: reviewer\ntools: Read");
        write(&plug.join("agents/unnamed.md"), "description: d\ntools: Grep");
        write(&plug.join("agents/deep/x.md"), "name: inner\ntools: Glob");
        write(&plug.join("agents/a.md"), "name: twin");
        write(&plug.join("agents/b.md"), "name: twin");
        let entry = |id: &str, enabled: bool, path: &Path| json!({"id": id, "enabled": enabled, "installPath": path});
        let program = claude(tmp.path(), &json!([entry("plug@market", true, &plug), entry("off@market", false, &plug), entry("two@a", true, &plug), entry("two@b", true, tmp.path())]));
        let env = [("PATH".into(), "/usr/bin:/bin".into())];
        let ask = |role: &str| definition(role, &own(), &Places { claude: &program, env: &env, cwd: tmp.path() });
        for (role, tool) in [("plug:reviewer", "Read"), ("plug:unnamed", "Grep"), ("plug:deep:inner", "Glob")] {
            let given: Value = serde_json::from_str(&ask(role).unwrap().unwrap()).unwrap();
            assert_eq!(given[role]["tools"], json!([tool, OWN[0], OWN[1]]), "under its own name: {role}");
        }
        for (role, why) in [("plug:inner", "every tool"), ("off:reviewer", "no plugin named off is on"), ("two:reviewer", "more than one plugin"), ("plug:twin", "two agent definitions")] {
            let refused = ask(role).unwrap_err();
            assert!(refused.starts_with(&format!("the role {role} can't run: ")) && refused.contains(why), "{refused}");
        }
        std::fs::create_dir_all(plug.join(".claude-plugin")).unwrap();
        std::fs::write(plug.join(".claude-plugin/plugin.json"), "{\"agents\": [\"./x.md\"]}").unwrap();
        assert!(ask("plug:reviewer").unwrap_err().contains("manifest"));
        let refused = definition("plug:reviewer", &own(), &Places { claude: Path::new("/nowhere/claude"), env: &env, cwd: tmp.path() });
        assert!(refused.unwrap_err().contains("did not say where"));
    }

    #[test]
    fn a_claude_that_closes_its_output_and_goes_on_is_given_up_on_by_the_same_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let program = crate::testing::fake_cli(&tmp.path().join("claude"), "exec >&-\nexec sleep 30");
        let env = [("PATH".into(), "/usr/bin:/bin".into())];
        let asked = std::time::Instant::now();
        let refused = plugin_folder("plug", &Places { claude: &program, env: &env, cwd: tmp.path() }).unwrap_err();
        assert!(refused.contains("did not say where"), "{refused}");
        assert!(asked.elapsed() < PLUGINS_WITHIN + Duration::from_secs(2), "gave up after {:?}", asked.elapsed());
    }

    #[test]
    fn a_plain_role_is_the_projects_nearest_to_the_folder_and_else_the_logins() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, login) = (tmp.path().join("repo"), tmp.path().join("login"));
        let deep = repo.join("a/b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        write(&tmp.path().join(".claude/agents/x.md"), "name: above\ntools: Read");
        write(&login.join("agents/x.md"), "name: rev\ntools: Read");
        write(&login.join("agents/y.md"), "name: mine\ntools: Read");
        write(&repo.join(".claude/agents/x.md"), "name: rev\ntools: Grep");
        let env = [("CLAUDE_CONFIG_DIR".into(), login.clone().into())];
        let places = Places { claude: Path::new("/nowhere/claude"), env: &env, cwd: &deep };
        let tool = |role: &str| definition(role, &own(), &places).map(|given| serde_json::from_str::<Value>(&given.unwrap()).unwrap()[role]["tools"][0].clone());
        assert_eq!(tool("rev"), Ok(json!("Grep")), "the project's over the login's");
        write(&repo.join("a/.claude/agents/deeper/x.md"), "name: rev\ntools: Glob");
        assert_eq!(tool("rev"), Ok(json!("Glob")), "the nearest to the folder");
        assert_eq!(tool("mine"), Ok(json!("Read")));
        for missing in ["above", "Explore"] {
            assert!(tool(missing).unwrap_err().contains("every tool"), "{missing}: outside the repo, or Claude's own");
        }
    }

    #[test]
    fn a_definition_too_long_for_a_command_line_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join(".claude/agents/x.md");
        write(&file, "name: long\ntools: Read");
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap() + &"x".repeat(DEFINITION_MAX)).unwrap();
        let refused = definition("long", &own(), &Places { claude: Path::new("/nowhere"), env: &[], cwd: tmp.path() });
        assert!(refused.unwrap_err().contains("100 KiB"));
    }
}
