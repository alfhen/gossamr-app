//! Landing: Gossamr's own code decides whether a pull request merges by itself, never an agent's. A merge needs all
//! five conditions read from GitHub, the repo set to "merge when all five hold", and a wave the person landed there
//! themself before. Anything that can't be read counts as failed.
//!
//! Nothing lands by itself until waves run on the workflow host, so outside the tests nothing calls `land` yet.
#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::Core;
use crate::codehost::{CodeHost, PullHead};
use crate::error::{Error, Result};

/// The gates on a repo's default branch: the paths only the person may merge.
pub const GATES_FILE: &str = ".github/pipeline.json";

/// Gated whatever the gates file says, matched in any letter case: what steers agents and the gates themselves.
const FLOOR: [&str; 8] = [".github", ".github/**", "**/.claude", "**/.claude/**", "**/AGENTS.md", "**/CLAUDE.md", "**/CLAUDE.local.md", "docs/goals.md"];

/// Check run conclusions that count as green.
const GREEN: [&str; 3] = ["success", "neutral", "skipped"];

/// Who merges in a repo. Anything but `AllFive` is "I merge".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LandingMode {
    #[default]
    Person,
    AllFive,
}

/// A repo's landing settings, as Settings shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoLanding {
    pub repo: String,
    pub mode: LandingMode,
    /// The login of the review bot whose approval counts, `[bot]` suffix and all.
    pub review_bot: Option<String>,
    /// When the person first landed a wave in this repo themself. Until then every wave waits for them.
    pub person_landed_at: Option<String>,
}

/// The merge-safety verdict on one commit, and which sessions built or reviewed the change.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub safe: bool,
    pub sha: String,
    pub session: String,
    pub built_or_reviewed_by: Vec<String>,
}

/// A pull request a wave asks to land: the commit that was verified and the merge-safety verdict.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub repo: String,
    pub number: u64,
    pub verified_sha: String,
    pub verdict: Option<Verdict>,
}

/// The five conditions of proposal section 3.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Head,
    Gates,
    Ci,
    Review,
    Safety,
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Head => "the head commit is the one that was verified",
            Self::Gates => "the changed paths pass the gates",
            Self::Ci => "CI is green",
            Self::Review => "the named review bot approved this commit",
            Self::Safety => "the merge-safety verdict is safe",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Merged { sha: String },
    /// `condition` doesn't hold, for the reason given.
    Blocked { condition: Condition, why: String },
    /// All five hold, and the person merges.
    WaitsForYou(String),
    /// All five held and GitHub refused the merge.
    Refused(String),
}

/// Leave to merge one pull request at one commit. Only this module makes one, so `CodeHost::merge` is reachable from
/// nowhere else.
pub struct Cleared {
    repo: String,
    number: u64,
    sha: String,
}

impl Cleared {
    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    pub fn sha(&self) -> &str {
        &self.sha
    }
}

type Check = std::result::Result<(), (Condition, String)>;

fn fail(condition: Condition, why: impl Into<String>) -> Check {
    Err((condition, why.into()))
}

/// A gate as the pipeline writes it: `*` within a folder, `**` across folders, `?` one character, a trailing `/` a folder.
fn glob(pattern: &str, any_case: bool) -> Option<Regex> {
    let pattern = if pattern.ends_with('/') { format!("{pattern}**") } else { pattern.to_string() };
    let mut rx = String::from(r"\A");
    let mut rest = pattern.as_str();
    while let Some(c) = rest.chars().next() {
        let (piece, len) = if rest.starts_with("**/") {
            ("(?:.*/)?".to_string(), 3)
        } else if rest.starts_with("**") {
            (".*".to_string(), 2)
        } else if c == '*' {
            ("[^/]*".to_string(), 1)
        } else if c == '?' {
            ("[^/]".to_string(), 1)
        } else {
            (regex::escape(&c.to_string()), c.len_utf8())
        };
        rx.push_str(&piece);
        rest = &rest[len..];
    }
    rx.push_str(r"\z");
    RegexBuilder::new(&rx).case_insensitive(any_case).dot_matches_new_line(true).build().ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gates {
    gates: Vec<String>,
    #[serde(default = "default_ci_checks")]
    ci_checks: Vec<String>,
}

fn default_ci_checks() -> Vec<String> {
    vec!["ci".into()]
}

/// The gates and required checks from the default branch's gates file, never the pull request's own copy.
async fn read_gates(host: &dyn CodeHost, repo: &str) -> std::result::Result<Gates, (Condition, String)> {
    let file = host.default_branch_file(repo, GATES_FILE).await.map_err(|e| (Condition::Gates, format!("{GATES_FILE} couldn't be read: {e}")))?;
    let text = file.text.ok_or_else(|| (Condition::Gates, format!("{} has no {GATES_FILE}", file.branch)))?;
    serde_json::from_str(&text).map_err(|e| (Condition::Gates, format!("{GATES_FILE} on {} isn't a list of gates: {e}", file.branch)))
}

fn head_holds(pull: &PullHead, verified: &str) -> Check {
    if !pull.open {
        return fail(Condition::Head, "the pull request isn't open");
    }
    if pull.draft {
        return fail(Condition::Head, "the pull request is a draft");
    }
    if pull.head_sha != verified {
        return fail(Condition::Head, format!("the head is {}, not the verified {verified}", pull.head_sha));
    }
    Ok(())
}

async fn gates_hold(host: &dyn CodeHost, c: &Candidate, pull: &PullHead, gates: &Gates) -> Check {
    let changed = host.changed_paths(&c.repo, c.number).await.map_err(|e| (Condition::Gates, format!("the changed files couldn't be read: {e}")))?;
    match pull.changed_files {
        None => return fail(Condition::Gates, "GitHub didn't say how many files changed"),
        Some(n) if n != changed.listed => return fail(Condition::Gates, format!("GitHub lists {} of {n} changed files", changed.listed)),
        Some(n) if n >= 3000 => return fail(Condition::Gates, "3000 changed files or more, so the list may be cut"),
        Some(_) => {}
    }
    let mut patterns = Vec::new();
    for (pattern, any_case) in gates.gates.iter().map(|g| (g.as_str(), false)).chain(FLOOR.iter().map(|g| (*g, true))) {
        patterns.push(glob(pattern, any_case).ok_or_else(|| (Condition::Gates, format!("the gate {pattern:?} can't be read")))?);
    }
    let gated: Vec<&str> = changed.paths.iter().filter(|p| patterns.iter().any(|g| g.is_match(p))).map(String::as_str).collect();
    if !gated.is_empty() {
        return fail(Condition::Gates, format!("gated paths changed: {}", gated.join(", ")));
    }
    Ok(())
}

async fn ci_holds(host: &dyn CodeHost, c: &Candidate, required: &[String]) -> Check {
    let checks = host.checks_at(&c.repo, &c.verified_sha).await.map_err(|e| (Condition::Ci, format!("the checks couldn't be read: {e}")))?;
    if checks.runs.is_empty() && checks.statuses.is_empty() {
        return fail(Condition::Ci, "the commit has no checks at all");
    }
    if let Some(run) = checks.runs.iter().find(|r| r.status != "completed" || !r.conclusion.as_deref().is_some_and(|c| GREEN.contains(&c))) {
        return fail(Condition::Ci, format!("{} is {}", run.name, run.conclusion.as_deref().unwrap_or(&run.status)));
    }
    if !checks.statuses.is_empty() && checks.combined != "success" {
        return fail(Condition::Ci, format!("the commit statuses are {}", checks.combined));
    }
    let found = |name: &String| checks.runs.iter().any(|r| &r.name == name) || checks.statuses.iter().any(|s| &s.context == name && s.state == "success");
    if let Some(missing) = required.iter().find(|n| !found(n)) {
        return fail(Condition::Ci, format!("the required check {missing} hasn't passed on this commit"));
    }
    Ok(())
}

/// The named bot's own latest review must approve this very commit. Replies, resolved threads and anyone else's
/// approval don't count, and the person's own account can't be the bot, since agents act as the person.
async fn review_holds(host: &dyn CodeHost, c: &Candidate, owner: &str, bot: Option<&str>) -> Check {
    let Some(bot) = bot.filter(|b| !b.trim().is_empty()) else { return fail(Condition::Review, "no review bot is named for this repo") };
    if bot.eq_ignore_ascii_case(owner) {
        return fail(Condition::Review, format!("{bot} is your own account, which agents act as"));
    }
    let reviews = host.submitted_reviews(&c.repo, c.number).await.map_err(|e| (Condition::Review, format!("the reviews couldn't be read: {e}")))?;
    let last = reviews.iter().rev().find(|r| r.author.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(bot)));
    match last {
        None => fail(Condition::Review, format!("{bot} hasn't reviewed it")),
        Some(r) if r.state != "APPROVED" => fail(Condition::Review, format!("{bot}'s latest review is {}", r.state.to_lowercase())),
        Some(r) if r.commit_id.as_deref() != Some(c.verified_sha.as_str()) => fail(Condition::Review, format!("{bot} approved another commit")),
        Some(_) => Ok(()),
    }
}

fn safety_holds(c: &Candidate) -> Check {
    let Some(v) = &c.verdict else { return fail(Condition::Safety, "there is no merge-safety verdict") };
    if !v.safe {
        return fail(Condition::Safety, "the verdict isn't \"safe\"");
    }
    if v.sha != c.verified_sha {
        return fail(Condition::Safety, "the verdict is on another commit");
    }
    if v.session.trim().is_empty() || v.built_or_reviewed_by.contains(&v.session) {
        return fail(Condition::Safety, "the verdict came from a session that built or reviewed the change");
    }
    Ok(())
}

/// All five conditions, in order; the first that fails is the answer.
async fn five_hold(host: &dyn CodeHost, owner: &str, settings: &RepoLanding, c: &Candidate) -> Check {
    let pull = host.pull_head(&c.repo, c.number).await.map_err(|e| (Condition::Head, format!("the pull request couldn't be read: {e}")))?;
    head_holds(&pull, &c.verified_sha)?;
    let gates = read_gates(host, &c.repo).await?;
    gates_hold(host, c, &pull, &gates).await?;
    ci_holds(host, c, &gates.ci_checks).await?;
    review_holds(host, c, owner, settings.review_bot.as_deref()).await?;
    safety_holds(c)
}

/// Merges `c` when all five conditions hold, the repo is set to "merge when all five hold" and the person has landed a
/// wave there before; otherwise says why not. `owner` is the login of the person's GitHub account.
pub async fn land(host: &dyn CodeHost, owner: &str, settings: &RepoLanding, c: &Candidate) -> Outcome {
    if let Err((condition, why)) = five_hold(host, owner, settings, c).await {
        return Outcome::Blocked { condition, why };
    }
    if settings.mode != LandingMode::AllFive {
        return Outcome::WaitsForYou(format!("You merge in {}.", c.repo));
    }
    if settings.person_landed_at.is_none() {
        return Outcome::WaitsForYou(format!("You haven't landed a wave in {} yourself yet.", c.repo));
    }
    let cleared = Cleared { repo: c.repo.clone(), number: c.number, sha: c.verified_sha.clone() };
    match host.merge(&cleared).await {
        Ok(sha) => Outcome::Merged { sha },
        Err(Error::CodeHost { status: 409, message }) => Outcome::Blocked { condition: Condition::Head, why: message },
        Err(e) => Outcome::Refused(e.to_string()),
    }
}

/// A login GitHub could give: letters, digits and inner hyphens, up to 39, with `[bot]` for an app.
fn is_login(login: &str) -> bool {
    let name = login.strip_suffix("[bot]").unwrap_or(login);
    (1..=39).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !name.starts_with('-') && !name.ends_with('-')
}

impl Core {
    /// Lands `c` in a repo of GitHub connection `connection_id`, with that repo's settings and the connection's account
    /// as the person's own.
    #[allow(dead_code)]
    pub async fn land(&self, connection_id: &str, c: &Candidate) -> Result<Outcome> {
        let owner = self.code.session(connection_id)?.login;
        let host = self.code_host(connection_id).await?;
        let settings = self.with_app_db(|db| db.repo_landing(connection_id, &c.repo)).await?;
        Ok(land(host.as_ref(), &owner, &settings, c).await)
    }

    /// The landing settings of the repos of GitHub connection `connection_id` that have any.
    pub async fn landing_settings(&self, connection_id: &str) -> Result<Vec<RepoLanding>> {
        self.code.session(connection_id)?;
        self.with_app_db(|db| db.landing_settings(connection_id)).await
    }

    /// Sets who merges in `repo` and the review bot whose approval counts. The person's own account can't be the bot.
    pub async fn set_landing_settings(&self, connection_id: &str, repo: &str, mode: LandingMode, review_bot: Option<&str>) -> Result<()> {
        let owner = self.code.session(connection_id)?.login;
        let repo = repo.trim();
        if repo.split('/').count() != 2 || repo.split('/').any(|part| part.is_empty()) {
            return Err(Error::Input(format!("{repo:?} isn't an owner/name repository.")));
        }
        let bot = review_bot.map(str::trim).filter(|b| !b.is_empty());
        if let Some(bot) = bot {
            if !is_login(bot) {
                return Err(Error::Input(format!("{bot:?} isn't a GitHub login.")));
            }
            if bot.eq_ignore_ascii_case(&owner) {
                return Err(Error::Input("That's your own account. Agents act as you, so its approval can't count.".into()));
            }
        }
        if mode == LandingMode::AllFive && bot.is_none() {
            return Err(Error::Input("Name the review bot first. Without its approval nothing merges by itself.".into()));
        }
        self.with_app_db(|db| db.set_landing_settings(connection_id, repo, mode, bot)).await
    }
}

#[cfg(test)]
mod tests;
