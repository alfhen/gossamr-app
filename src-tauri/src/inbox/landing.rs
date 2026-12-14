//! Landing: Gossamr's own code decides whether a pull request merges by itself, never an agent's. A merge needs all
//! five conditions read from GitHub, the repo set to "merge when all five hold", and a wave the person landed there
//! themself before. Anything that can't be read counts as failed.
//!
//! `Core::land` is the one way in. It reads the repo's settings, the person's login and the verified commit and verdict
//! from the app's own store, so no caller, Pip's tools and agents' included, can vouch for any of them.
//!
//! A wave on the host that ends done or blocked lands each pull request it made ready through `Core::land_wave`, which
//! records what the wave's journal says of it and calls `Core::land`.

use std::fmt;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

use super::Core;
use crate::codehost::{CodeHost, Merge, PullHead};
use crate::domain::wave::Wave;
use crate::domain::wave_landing::{Found, PrLanding};
use crate::error::{Error, Result};

/// What a pull request of a wave says while Gossamr lands the wave, and still says if the app stops before it is done.
pub const UNSURE_LANDING: &str = "Gossamr stopped while it was landing the wave, so it may have merged. Check it on GitHub first.";

/// The gates on a repo's default branch: the paths only the person may merge.
pub const GATES_FILE: &str = ".github/pipeline.json";

/// Gated whatever the gates file says, matched in any letter case: what steers agents and the gates themselves.
const FLOOR: [&str; 8] = [".github", ".github/**", "**/.claude", "**/.claude/**", "**/AGENTS.md", "**/CLAUDE.md", "**/CLAUDE.local.md", "docs/goals.md"];

/// Check run conclusions that count as green. A required check must be `success`.
const GREEN: [&str; 3] = ["success", "neutral", "skipped"];

/// Who merges in a repo. Anything but `AllFive` is "I merge".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LandingMode {
    #[default]
    Person,
    AllFive,
}

/// A repo's landing settings, as Settings shows them. Never `Deserialize`: they come only from the app's own store.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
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

/// A pull request a wave asks to land: the commit that was verified and the merge-safety verdict, as the app recorded them.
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
    /// The merge was sent and its answer lost or unclear, so it may have merged. The person checks; nothing resends it.
    Unsure(String),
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

/// Proof that your own Merge in Gossamr merged a pull request of `repo`: only this module makes one, from GitHub's
/// answer, so nothing else can record that you landed a wave (`Db::record_person_landing`).
pub struct Landed {
    repo: String,
}

impl Landed {
    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// For tests that set up a repo where you landed a wave before.
    #[cfg(test)]
    pub fn earlier(repo: &str) -> Self {
        Self { repo: repo.to_owned() }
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
/// Also gives the default branch's name.
async fn read_gates(host: &dyn CodeHost, repo: &str) -> std::result::Result<(String, Gates), (Condition, String)> {
    let file = host.default_branch_file(repo, GATES_FILE).await.map_err(|e| (Condition::Gates, format!("{GATES_FILE} couldn't be read: {e}")))?;
    let text = file.text.ok_or_else(|| (Condition::Gates, format!("{} has no {GATES_FILE}", file.branch)))?;
    let gates = serde_json::from_str(&text).map_err(|e| (Condition::Gates, format!("{GATES_FILE} on {} isn't a list of gates: {e}", file.branch)))?;
    Ok((file.branch, gates))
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
    // Anyone who can push can post a commit status, agents included, with your `gh`; a check run needs a GitHub App.
    if checks.runs.is_empty() {
        return fail(Condition::Ci, "the commit has no check runs, and a commit status alone isn't CI");
    }
    if let Some(run) = checks.runs.iter().find(|r| r.status != "completed" || !r.conclusion.as_deref().is_some_and(|c| GREEN.contains(&c))) {
        return fail(Condition::Ci, format!("{} is {}", run.name, run.conclusion.as_deref().unwrap_or(&run.status)));
    }
    if !checks.statuses.is_empty() && checks.combined != "success" {
        return fail(Condition::Ci, format!("the commit statuses are {}", checks.combined));
    }
    let passed = |name: &String| checks.runs.iter().any(|r| &r.name == name && r.conclusion.as_deref() == Some("success"));
    if let Some(missing) = required.iter().find(|n| !passed(n)) {
        return fail(Condition::Ci, format!("the required check {missing} hasn't succeeded on this commit"));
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
    if let Some(problem) = bot_problem(bot) {
        return fail(Condition::Review, problem);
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

/// All five conditions, in order; the first that fails is the answer. Gives the default branch they were checked against.
async fn five_hold(host: &dyn CodeHost, owner: &str, settings: &RepoLanding, c: &Candidate) -> std::result::Result<String, (Condition, String)> {
    let pull = host.pull_head(&c.repo, c.number).await.map_err(|e| (Condition::Head, format!("the pull request couldn't be read: {e}")))?;
    head_holds(&pull, &c.verified_sha)?;
    let (default_branch, gates) = read_gates(host, &c.repo).await?;
    // The gates are the default branch's, so they say nothing of a merge into any other branch.
    if pull.base != default_branch {
        return Err((Condition::Head, format!("the pull request merges into {}, not the default branch {default_branch}", pull.base)));
    }
    gates_hold(host, c, &pull, &gates).await?;
    ci_holds(host, c, &gates.ci_checks).await?;
    review_holds(host, c, owner, settings.review_bot.as_deref()).await?;
    safety_holds(c)?;
    Ok(default_branch)
}

/// The merge request names the head but not the base, so a pull request retargeted during the checks would merge into
/// another branch. Read both again last, one request before the merge.
async fn still_holds(host: &dyn CodeHost, c: &Candidate, default_branch: &str) -> Check {
    let pull = host.pull_head(&c.repo, c.number).await.map_err(|e| (Condition::Head, format!("the pull request couldn't be read again before the merge: {e}")))?;
    head_holds(&pull, &c.verified_sha)?;
    if pull.base != default_branch {
        return fail(Condition::Head, format!("the pull request now merges into {}, not the default branch {default_branch}", pull.base));
    }
    Ok(())
}

/// Merges `c` when all five conditions hold, the repo is set to "merge when all five hold" and the person has landed a
/// wave there before; otherwise says why not. `owner` is the login of the person's GitHub account. Private, so that
/// only `Core::land`, which reads every argument itself, reaches it.
async fn land(host: &dyn CodeHost, owner: &str, settings: &RepoLanding, c: &Candidate) -> Outcome {
    let default_branch = match five_hold(host, owner, settings, c).await {
        Ok(branch) => branch,
        Err((condition, why)) => return Outcome::Blocked { condition, why },
    };
    if settings.mode != LandingMode::AllFive {
        return Outcome::WaitsForYou(format!("{} is set to “I merge”.", c.repo));
    }
    if settings.person_landed_at.is_none() {
        return Outcome::WaitsForYou(format!("You haven't landed a wave in {} yourself yet.", c.repo));
    }
    if let Err((condition, why)) = still_holds(host, c, &default_branch).await {
        return Outcome::Blocked { condition, why };
    }
    let cleared = Cleared { repo: c.repo.clone(), number: c.number, sha: c.verified_sha.clone() };
    match host.merge(&cleared).await {
        Ok(Merge::Merged(sha)) => Outcome::Merged { sha },
        Ok(Merge::Unknown(why)) => Outcome::Unsure(why),
        Err(Error::CodeHost { status: 409, message }) => Outcome::Blocked { condition: Condition::Head, why: message },
        Err(e) => Outcome::Refused(e.to_string()),
    }
}

/// A login GitHub could give: letters, digits and inner hyphens, up to 39, with `[bot]` for an app.
fn is_login(login: &str) -> bool {
    let name = login.strip_suffix("[bot]").unwrap_or(login);
    (1..=39).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !name.starts_with('-') && !name.ends_with('-')
}

/// Why `bot` can't be the review bot, or `None`. Only a GitHub App acts as a `[bot]` login, where any person could sign up
/// as the name without it; and every workflow, one an agent pushes included, acts as `github-actions[bot]`.
fn bot_problem(bot: &str) -> Option<String> {
    if !is_login(bot) {
        return Some(format!("{bot:?} isn't a GitHub login."));
    }
    if !bot.ends_with("[bot]") {
        return Some(format!("{bot} isn't an app's login. A review bot's login ends in [bot]."));
    }
    if bot.eq_ignore_ascii_case("github-actions[bot]") {
        return Some("Any workflow acts as github-actions[bot], an agent's too, so its approval can't count.".into());
    }
    None
}

impl Core {
    /// Lands pull request `number` of `repo`, of GitHub connection `connection_id`, with that repo's settings, the
    /// verified commit and verdict the app recorded for it, and the connection's account as the person's own.
    pub async fn land(&self, connection_id: &str, repo: &str, number: u64) -> Result<Outcome> {
        let owner = self.code.session(connection_id)?.login;
        let host = self.code_host(connection_id).await?;
        let (settings, candidate) = self.with_app_db(|db| Ok((db.repo_landing(connection_id, repo)?, db.landing_candidate(connection_id, repo, number)?))).await?;
        let Some(c) = candidate else {
            return Ok(Outcome::Blocked { condition: Condition::Head, why: format!("no wave verified {repo}#{number}") });
        };
        Ok(land(host.as_ref(), &owner, &settings, &c).await)
    }

    /// Records for each pull request `wave` made ready the head its journal verified and the merge-safety verdict, lands
    /// it through `land`, and keeps on the wave how each went, with the verified head for your own Merge. In a repo set
    /// to "I merge", `land` only checks and leaves each to you. `found` is what its journal says, or why it couldn't be
    /// read, which every pull request of the wave is left to you with. False when there was nothing to land.
    pub async fn land_wave(&self, wave: &Wave, found: std::result::Result<Vec<Found>, String>) -> Result<bool> {
        // No GitHub connection for the repo: Gossamr can neither check nor merge there.
        let Ok((connection_id, repo)) = self.code_connection_for(&wave.repo) else { return Ok(false) };
        let yours = |pr: &str, number: Option<u64>, why: &str| PrLanding { pr: pr.to_owned(), number, merged: false, said: format!("You merge it: {why}"), sha: None, blocked: None };
        let found = match found {
            Ok(found) => found.into_iter().filter(|f| f.ready).collect::<Vec<_>>(),
            Err(why) => {
                let ids = wave.args.as_ref().and_then(|args| args["prs"].as_array().cloned()).unwrap_or_default();
                let landing: Vec<PrLanding> = ids.iter().filter_map(|pr| pr["id"].as_str()).map(|id| yours(id, None, &why)).collect();
                self.note_wave_landing(&wave.id, &landing).await?;
                return Ok(!landing.is_empty());
            }
        };
        if found.is_empty() {
            return Ok(false);
        }
        // Each is listed before any lands, and each outcome as it comes, so a stop between two merges leaves none unsaid.
        let landing: Vec<PrLanding> = found.iter().map(|f| yours(&f.id, f.number, UNSURE_LANDING)).collect();
        self.note_wave_landing(&wave.id, &landing).await?;
        let host = match self.code_host(&connection_id).await {
            Ok(host) => host,
            Err(e) => {
                let why = format!("Gossamr couldn't open its GitHub connection: {e}");
                let landing: Vec<PrLanding> = found.iter().map(|f| yours(&f.id, f.number, &why)).collect();
                self.note_wave_landing(&wave.id, &landing).await?;
                return Ok(true);
            }
        };
        for f in &found {
            let landed = self.land_found(host.as_ref(), &connection_id, &repo, f).await;
            let id = wave.id.clone();
            self.with_app_db(move |db| db.note_pr_landing(&id, &landed)).await?;
        }
        Ok(true)
    }

    async fn note_wave_landing(&self, id: &str, landing: &[PrLanding]) -> Result<()> {
        let (id, landing) = (id.to_owned(), landing.to_vec());
        self.with_app_db(move |db| db.note_wave_landing(&id, &landing)).await
    }

    /// Records and lands one pull request of a wave, unless the journal or GitHub leaves it unclear which one it is or
    /// which commit was verified.
    async fn land_found(&self, host: &dyn CodeHost, connection_id: &str, repo: &str, f: &Found) -> PrLanding {
        let wait = |number: Option<u64>, why: String| PrLanding { pr: f.id.clone(), number, merged: false, said: format!("You merge it: {why}"), sha: None, blocked: None };
        let (Some(number), Some(verified_sha)) = (f.number, f.verified_sha.clone()) else {
            return wait(f.number, f.unverified.clone().unwrap_or_else(|| "the wave didn't check it for landing.".into()));
        };
        let pull = match host.pull_head(repo, number).await {
            Ok(pull) => pull,
            Err(e) => return wait(Some(number), format!("Gossamr couldn't read #{number}: {e}")),
        };
        if pull.head_branch != f.branch || !pull.head_repo.as_deref().is_some_and(|head| head.eq_ignore_ascii_case(repo)) {
            return wait(Some(number), format!("#{number} isn't the pull request of {} in {repo}.", f.branch));
        }
        let c = Candidate { repo: repo.to_owned(), number, verified_sha: verified_sha.clone(), verdict: f.verdict.clone() };
        let recorded = self.with_app_db({
            let connection_id = connection_id.to_owned();
            move |db| db.record_landing_candidate(&connection_id, &c)
        });
        if let Err(e) = recorded.await {
            return wait(Some(number), format!("Gossamr couldn't keep what the wave verified: {e}"));
        }
        let landed = match self.land(connection_id, repo, number).await {
            Ok(Outcome::Merged { sha }) => PrLanding { pr: f.id.clone(), number: Some(number), merged: true, said: format!("Merged as {}.", &sha[..sha.len().min(7)]), sha: None, blocked: None },
            Ok(Outcome::Blocked { condition, why }) => PrLanding { blocked: Some(condition.to_string()), ..wait(Some(number), format!("{condition} doesn't hold: {why}.")) },
            Ok(Outcome::WaitsForYou(why)) => wait(Some(number), why),
            Ok(Outcome::Refused(why)) => wait(Some(number), format!("GitHub refused the merge: {why}")),
            Ok(Outcome::Unsure(why)) => wait(Some(number), format!("it may have merged, so check it on GitHub first: {why}")),
            Err(e) => wait(Some(number), e.to_string()),
        };
        PrLanding { sha: Some(verified_sha), ..landed }
    }

    /// Your own Merge of pull request `pr` of wave `wave_id`, from its card or Needs you, after you confirmed `sha`, the
    /// head the wave verified. It merges through the same call as `land`, only while GitHub's head is that commit and the
    /// pull request merges into the default branch, both read again just before the merge. Only a merge that succeeds
    /// here records that you have landed a wave in the repo, which "merge when all five hold" waits for: a merge seen on
    /// GitHub never counts, since every agent holds `gh` as you. Pip and agents have no tool that reaches this.
    pub async fn merge_yourself(&self, wave_id: &str, pr: &str, sha: &str) -> Result<PrLanding> {
        let scope = self.wave_scope(wave_id).await?;
        let wave = self.wave_in(&scope, wave_id).await?;
        let entry = wave.landing.into_iter().find(|l| l.pr == pr && !l.merged).ok_or_else(|| Error::Input(format!("{pr} of this wave doesn't wait for your merge.")))?;
        let (Some(number), Some(verified)) = (entry.number, entry.sha.clone()) else {
            if entry.said.ends_with(UNSURE_LANDING) {
                return Err(Error::Input(format!("Gossamr hasn't finished landing {pr}: it may still be at it, or it stopped while it was. Check it on GitHub.")));
            }
            return Err(Error::Input(format!("Gossamr kept no verified head for {pr}, so merge it on GitHub if you want it. That doesn't count as landing a wave here.")));
        };
        if verified != sha {
            return Err(Error::Input(format!("You confirmed {sha}, which isn't the verified head {verified}.")));
        }
        let (connection_id, repo) = self.code_connection_for(&wave.repo)?;
        let host = self.code_host(&connection_id).await?;
        let refused = |why: String| Error::Input(format!("Gossamr didn't merge #{number}: {why}."));
        let pull = host.pull_head(&repo, number).await.map_err(|e| refused(format!("it couldn't be read: {e}")))?;
        head_holds(&pull, &verified).map_err(|(_, why)| refused(why))?;
        // Only its name: the gates are the wave's own landing's to check, and your Merge goes past them.
        let default_branch = host.default_branch(&repo).await.map_err(|e| refused(format!("the default branch couldn't be read: {e}")))?;
        if pull.base != default_branch {
            return Err(refused(format!("it merges into {}, not the default branch {default_branch}", pull.base)));
        }
        let c = Candidate { repo: repo.clone(), number, verified_sha: verified.clone(), verdict: None };
        still_holds(host.as_ref(), &c, &default_branch).await.map_err(|(_, why)| refused(why))?;
        let cleared = Cleared { repo: repo.clone(), number, sha: verified.clone() };
        let merged = match host.merge(&cleared).await {
            Ok(Merge::Merged(commit)) => Ok(Some(commit)),
            // An answer lost on the way: GitHub's own record of the pull request says whether this merge went through.
            Ok(Merge::Unknown(why)) => match host.pull_head(&repo, number).await {
                Ok(p) if p.merged && p.head_sha == verified && p.base == default_branch => Ok(p.merge_commit),
                _ => Err(why),
            },
            Err(Error::CodeHost { status: 409, message }) => return Err(refused(format!("its head moved: {message}"))),
            Err(e) => return Err(refused(format!("GitHub refused the merge: {e}"))),
        };
        let entry = match merged {
            Ok(commit) => {
                let commit = commit.map(|c| format!(" as {}", &c[..c.len().min(7)])).unwrap_or_default();
                let (id, landed, at) = (connection_id.clone(), Landed { repo: repo.clone() }, chrono::Utc::now().to_rfc3339());
                let said = match self.with_app_db(move |db| db.record_person_landing(&id, &landed, &at)).await {
                    Ok(()) => format!("You merged it{commit}."),
                    Err(e) => format!("You merged it{commit}, but Gossamr couldn't record that you landed a wave in {repo}, so it doesn't count yet: {e}"),
                };
                PrLanding { merged: true, said, blocked: None, ..entry }
            }
            Err(why) => PrLanding { said: format!("You merge it: it may have merged, so check it on GitHub first: {why}"), ..entry },
        };
        let (id, kept) = (wave_id.to_owned(), entry.clone());
        self.with_app_db(move |db| db.note_pr_landing(&id, &kept)).await?;
        Ok(entry)
    }

    /// The review bot set for `repo`, for a wave there to wait for and count. None when none is set or it can't be read,
    /// which leaves the pipeline's own bots.
    pub async fn review_bot_of(&self, repo: &str) -> Option<String> {
        let (connection_id, repo) = self.code_connection_for(repo).ok()?;
        self.with_app_db(move |db| db.repo_landing(&connection_id, &repo)).await.ok()?.review_bot
    }

    /// The landing settings of the repos of GitHub connection `connection_id` that have any.
    pub async fn landing_settings(&self, connection_id: &str) -> Result<Vec<RepoLanding>> {
        self.code.session(connection_id)?;
        self.with_app_db(|db| db.landing_settings(connection_id)).await
    }

    /// Sets who merges in `repo` and the review bot whose approval counts. No account `gh` holds on this Mac can be the
    /// bot, since agents may act as any of them.
    pub async fn set_landing_settings(&self, connection_id: &str, repo: &str, mode: LandingMode, review_bot: Option<&str>) -> Result<()> {
        let owner = self.code.session(connection_id)?.login;
        let repo = repo.trim();
        if repo.split('/').count() != 2 || repo.split('/').any(|part| part.is_empty()) {
            return Err(Error::Input(format!("{repo:?} isn't an owner/name repository.")));
        }
        let bot = review_bot.map(str::trim).filter(|b| !b.is_empty());
        if let Some(bot) = bot {
            if let Some(problem) = bot_problem(bot) {
                return Err(Error::Input(problem));
            }
            let gh = self.github_gh_accounts().await;
            if gh.accounts.is_empty() {
                let why = gh.message.unwrap_or_default();
                return Err(Error::Input(format!("Gossamr couldn't ask gh which accounts this Mac holds, so it can't tell {bot} isn't one of them. {why}")));
            }
            if std::iter::once(owner.as_str()).chain(gh.accounts.iter().map(|a| a.login.as_str())).any(|mine| mine.eq_ignore_ascii_case(bot)) {
                return Err(Error::Input(format!("{bot} is an account gh holds on this Mac. Agents can act as it, so its approval can't count.")));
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
