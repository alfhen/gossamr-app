//! Reading Gossamr's clones, and names for new worktrees.
//!
//! Git is read here, and writes only to remove a finished run's worktree and branch. Every call runs with the settings that could run a program switched off, the captured shell
//! environment and a time limit, because a clone's own config can be changed by the agents working in it.

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;

use serde::Serialize;

use crate::env::RunEnv;
use crate::fresh::{agents_root, contained, is_work_path, newest_clone_per_owner, real};

/// How long one git command that reads may take. Git runs one repository at a time, where 5 seconds is generous; a
/// test suite runs hundreds of tests at once on a loaded runner, where a plain `git remote get-url` has taken longer,
/// so tests give `Git::with_read_limit` a longer one rather than fail on the machine's load.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// What the reads that make a call's worktree may take. Many agents of a workflow start at once, and on a machine that
/// busy a plain `git branch --list` has taken longer than `GIT_TIMEOUT`, which refused the worktree.
pub const WORKTREE_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// `git worktree remove` and `git branch -d` write. Killing one partway leaves a half-deleted worktree that git then refuses to remove.
const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(120);
const WORD_LIMIT: usize = 16;
const NAME_LIMIT: usize = 70;
/// The start of a GitHub project item's node id, which is its key.
const PROJECT_ITEM_PREFIX: &str = "PVTI_";
const CONFIG_VALUE_LIMIT: usize = 200;
/// How many owners' folders Settings reads an address in.
const OWNERS_SHOWN: usize = 6;

/// What git does in Gossamr's work folder, for Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkFolderGit {
    /// The address in the person's global git settings; none when there is none.
    pub global_email: Option<String>,
    /// The address git commits with inside the newest clone of each owner. Empty until Gossamr has made a clone.
    pub owners: Vec<OwnerAddress>,
    /// Their git settings choose an address by folder, and no clone in the work folder gets anything but the global one.
    pub include_if: bool,
}

/// Who git commits as inside one owner's clones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerAddress {
    pub owner: String,
    pub commit_email: Option<String>,
}

/// Who git commits as in a folder. Either part is `None` when git has no setting for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitIdentity {
    pub email: Option<String>,
    pub signing_key: Option<String>,
}

const REPO_VARIABLES: [&str; 5] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"];

/// Switches off what a repository's own config could use to run a program, on every call Gossamr makes in a clone.
pub const PINNED: [&str; 6] = ["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-c", "protocol.ext.allow=never"];

#[derive(Clone)]
pub struct Git {
    program: PathBuf,
    env: Arc<RunEnv>,
    read_limit: Duration,
}

impl Git {
    /// The variables that point git at another repository than the `-C` folder are dropped: one exported in the
    /// person's shell would make every call read or change that repository instead.
    pub fn new(env: Arc<RunEnv>) -> Self {
        let program = find_in_path(&env, "git").unwrap_or_else(|| PathBuf::from("/usr/bin/git"));
        let env = match REPO_VARIABLES.iter().any(|name| env.get(name).is_some()) {
            true => {
                let mut own = (*env).clone();
                REPO_VARIABLES.iter().for_each(|name| own.remove(name));
                Arc::new(own)
            }
            false => env,
        };
        Self { program, env, read_limit: GIT_TIMEOUT }
    }

    /// The same git with `limit` for each command that reads, in place of `GIT_TIMEOUT`.
    pub fn with_read_limit(self, limit: Duration) -> Self {
        Self { read_limit: limit, ..self }
    }

    /// The same git with at least `WORKTREE_READ_TIMEOUT` for each command that reads, for making a worktree.
    pub fn making_worktrees(self) -> Self {
        let limit = self.read_limit.max(WORKTREE_READ_TIMEOUT);
        self.with_read_limit(limit)
    }

    /// Trimmed stdout, or `None` when git fails, times out or can't start.
    pub(crate) async fn out(&self, dir: &Path, args: &[&str]) -> Option<String> {
        self.out_or_why(dir, args).await.ok()
    }

    /// Like `out`, but says why it failed: git couldn't start, ran past the limit, or exited with this last stderr line.
    pub(crate) async fn out_or_why(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        self.out_or_why_within(dir, args, self.read_limit).await
    }

    pub(crate) async fn out_or_why_within(&self, dir: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(PINNED).arg("-C").arg(dir).arg("--no-optional-locks").args(args);
        self.env.apply(cmd.as_std_mut());
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| format!("{} didn't start: {e}", self.program.display()))?;
        let out = tokio::time::timeout(limit, child.wait_with_output())
            .await
            .map_err(|_| format!("git took longer than {} seconds", limit.as_secs()))?
            .map_err(|e| format!("git couldn't be waited for: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let last = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no message");
        Err(format!("git {}: {last}", out.status))
    }

    pub async fn origin(&self, dir: &Path) -> Option<String> {
        self.origin_or_why(dir).await.ok()
    }

    /// The origin URL as the clone's config has it. `git remote get-url` would give it rewritten by an `insteadOf`
    /// rule, which may name another host.
    /// One URL only, and no push URL: `git config --get` gives the last of several and `git fetch` uses the first,
    /// and a push URL sends pushes to a remote the fetch never reads, so either could make a check trust another host.
    pub async fn origin_or_why(&self, dir: &Path) -> Result<String, String> {
        let urls = self.out_or_why(dir, &["config", "--get-all", "remote.origin.url"]).await?;
        let mut urls = urls.lines();
        let (Some(url), None) = (urls.next(), urls.next()) else { return Err("the clone's origin has more than one URL".into()) };
        match self.config_all(dir, "remote.origin.pushurl").await {
            Ok(push) if push.is_empty() => Ok(url.to_owned()),
            Ok(_) => Err("the clone's origin has a push URL of its own".into()),
            Err(why) => Err(format!("the clone's push URL couldn't be read ({why})")),
        }
    }

    /// Every value of `key`; none when it is unset, which git says with exit code 1 and no message.
    async fn config_all(&self, dir: &Path, key: &str) -> Result<Vec<String>, String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(PINNED).arg("-C").arg(dir).arg("--no-optional-locks").args(["config", "--get-all", key]);
        self.env.apply(cmd.as_std_mut());
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| format!("git didn't start: {e}"))?;
        let out = tokio::time::timeout(self.read_limit, child.wait_with_output()).await.map_err(|_| "git took too long".to_owned())?.map_err(|e| e.to_string())?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_owned).collect()),
            Some(1) if out.stderr.is_empty() => Ok(Vec::new()),
            _ => Err(format!("git {}", out.status)),
        }
    }

    pub(crate) fn git_program(&self) -> &Path {
        &self.program
    }

    /// A program on the captured PATH, such as `gh`.
    pub(crate) fn tool(&self, name: &str) -> Option<PathBuf> {
        find_in_path(&self.env, name)
    }

    /// Runs `program` with the captured environment plus `extra` (for this process only) and a time limit. The error
    /// is the last line of stderr.
    pub(crate) async fn run(&self, program: &Path, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>, extra: &[(&str, &str)], limit: Duration) -> Result<(), String> {
        self.run_stdout(program, args, extra, limit).await.map(drop)
    }

    /// `run`, but a failure gives everything the program wrote on stderr, at most 1,000 characters.
    pub(crate) async fn run_telling_all(&self, program: &Path, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>, extra: &[(&str, &str)], limit: Duration) -> Result<(), String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        self.env.apply(cmd.as_std_mut());
        cmd.envs(extra.iter().copied());
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| e.to_string())?;
        let out = tokio::time::timeout(limit, child.wait_with_output()).await.map_err(|_| format!("took longer than {} seconds", limit.as_secs()))?.map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let said: Vec<String> = String::from_utf8_lossy(&out.stderr).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
        let said = if said.is_empty() { "it exited without a message".to_owned() } else { said.join(" ") };
        Err(said.chars().take(1000).collect())
    }

    /// `run`, with what the program printed.
    pub(crate) async fn run_stdout(&self, program: &Path, args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>, extra: &[(&str, &str)], limit: Duration) -> Result<String, String> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        self.env.apply(cmd.as_std_mut());
        cmd.envs(extra.iter().copied());
        let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| e.to_string())?;
        let out = tokio::time::timeout(limit, child.wait_with_output())
            .await
            .map_err(|_| format!("took longer than {} seconds", limit.as_secs()))?
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it exited without a message").to_owned())
    }

    /// Removes a linked worktree the way `git worktree remove` does without `--force`: git refuses one with changes
    /// that were never committed, or that is locked. A worktree folder that is already gone is only forgotten.
    pub async fn remove_worktree(&self, clone: &Path, worktree: &Path) -> Result<(), String> {
        if worktree.symlink_metadata().is_err() {
            return self.out_or_why(clone, &["worktree", "prune"]).await.map(drop);
        }
        let path = worktree.to_string_lossy();
        self.out_or_why_within(clone, &["worktree", "remove", "--", &path], GIT_WRITE_TIMEOUT).await.map(drop)
    }

    /// Makes the worktree at `worktree` on a new `branch` from `start`. Refuses a folder or a branch that exists, except
    /// the worktree of an earlier try at this launch: that one is on `branch`, still at `start`, with nothing changed.
    pub async fn add_worktree(&self, clone: &Path, worktree: &Path, branch: &str, start: &str) -> Result<(), String> {
        let git = self.clone().making_worktrees();
        git.add_worktree_reading_slowly(clone, worktree, branch, start).await
    }

    async fn add_worktree_reading_slowly(&self, clone: &Path, worktree: &Path, branch: &str, start: &str) -> Result<(), String> {
        let folder = worktree.symlink_metadata().is_ok();
        let branch_there = self.branch_exists(clone, branch).await?;
        if folder || branch_there {
            return if folder && branch_there && self.is_untouched_worktree(clone, worktree, branch, start).await { Ok(()) } else { Err(format!("{} or the branch '{branch}' is already there", worktree.display())) };
        }
        let path = worktree.to_string_lossy();
        self.out_or_why_within(clone, &["worktree", "add", "--no-track", "-b", branch, "--", &path, start], GIT_WRITE_TIMEOUT).await.map(drop)
    }

    async fn is_untouched_worktree(&self, clone: &Path, worktree: &Path, branch: &str, start: &str) -> bool {
        let listed = self.out(clone, &["worktree", "list", "--porcelain"]).await.unwrap_or_default();
        let here = listed.split("\n\n").any(|entry| {
            entry.lines().any(|l| l.strip_prefix("worktree ").is_some_and(|p| real(Path::new(p)) == real(worktree)))
                && entry.lines().any(|l| l.strip_prefix("branch ").is_some_and(|b| b == format!("refs/heads/{branch}")))
        });
        here && self.at_start(clone, branch, start).await && self.out(worktree, &["status", "--porcelain"]).await.is_some_and(|s| s.is_empty())
    }

    async fn at_start(&self, clone: &Path, branch: &str, start: &str) -> bool {
        let tip = self.out(clone, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).await;
        tip.is_some() && tip == self.out(clone, &["rev-parse", "--verify", "--quiet", &format!("{start}^{{commit}}")]).await
    }

    /// Removes a worktree made by `add_worktree` and its branch, when nothing was committed or changed in it. Does
    /// nothing otherwise, so work is never lost.
    pub async fn discard_untouched_worktree(&self, clone: &Path, worktree: &Path, branch: &str, start: &str) {
        if !self.is_untouched_worktree(clone, worktree, branch, start).await {
            return;
        }
        let local = format!("refs/heads/{branch}");
        let Some(tip) = self.out(clone, &["rev-parse", "--verify", "--quiet", &local]).await else { return };
        if self.remove_worktree(clone, worktree).await.is_ok() {
            // Given the tip, git deletes the branch only while it is still the one this launch made.
            let _ = self.out_or_why_within(clone, &["update-ref", "-d", &local, &tip], GIT_WRITE_TIMEOUT).await;
        }
    }

    pub(crate) async fn branch_exists(&self, clone: &Path, branch: &str) -> Result<bool, String> {
        let found = self.out_or_why(clone, &["branch", "--list", "--format=%(refname:short)", "--", branch]).await?;
        Ok(!found.trim().is_empty())
    }

    /// Where every commit of `branch` is kept besides the branch itself, asked before the worktree goes so a refusal
    /// leaves both in place: its upstream, its namesake on origin (a push without `-u`), or `origin/<base>`, which it
    /// started from or was merged into. None when the branch isn't there; a refusal when no such place holds it all.
    pub async fn check_branch_deletable(&self, clone: &Path, branch: &str, base: &str) -> Result<Option<String>, String> {
        if !self.branch_exists(clone, branch).await? {
            return Ok(None);
        }
        let local = format!("refs/heads/{branch}");
        // Only refs of the origin, which `remove_with_git` has just fetched; another remote's may be out of date.
        let upstream = self.out(clone, &["rev-parse", "--verify", "--quiet", "--symbolic-full-name", &format!("{branch}@{{upstream}}")]).await;
        let upstream = upstream.filter(|name| name.starts_with("refs/remotes/origin/"));
        for into in upstream.into_iter().chain([format!("refs/remotes/origin/{branch}"), format!("refs/remotes/origin/{base}")]) {
            let there = self.out(clone, &["rev-parse", "--verify", "--quiet", &into]).await.is_some();
            if there && self.out_or_why(clone, &["merge-base", "--is-ancestor", &local, &into]).await.is_ok() {
                return Ok(Some(into));
            }
        }
        Err(format!("nothing was removed: the branch '{branch}' is not fully merged into anything origin has, so its commits would be lost"))
    }

    /// `git branch -d`, never `-D`, once its upstream is `kept_in`, the place `check_branch_deletable` found: git then
    /// checks again that nothing on the branch is lost. A branch that isn't there counts as removed.
    pub async fn delete_branch(&self, clone: &Path, branch: &str, kept_in: Option<&str>) -> Result<(), String> {
        if !self.branch_exists(clone, branch).await? {
            return Ok(());
        }
        if let Some(kept_in) = kept_in {
            let upstream = format!("--set-upstream-to={kept_in}");
            self.out_or_why_within(clone, &["branch", &upstream, "--", branch], GIT_WRITE_TIMEOUT).await?;
        }
        self.out_or_why_within(clone, &["branch", "-d", "--", branch], GIT_WRITE_TIMEOUT).await.map(drop)
    }

    /// How many commits `branch` has in `dir` that no remote-tracking branch has: the work a push hasn't sent. The
    /// branch, not HEAD, so a pull request checked out detached is none. None when git can't say, as in a folder that is
    /// gone.
    pub async fn unpushed(&self, dir: &Path, branch: &str) -> Option<u32> {
        let local = format!("refs/heads/{branch}");
        self.out(dir, &["rev-list", "--count", &local, "--not", "--remotes", "--"]).await?.parse().ok()
    }

    /// What `origin/HEAD` points at in the clone, when it knows.
    pub async fn default_branch(&self, clone: &Path) -> Option<String> {
        let name = self.out(clone, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).await?;
        Some(name.strip_prefix("origin/").unwrap_or(&name).to_owned()).filter(|b| !b.is_empty())
    }

    /// Who git commits as in the work folder under `home`, and whether the person's git settings pick that by folder.
    /// `includeIf` rules apply only inside a repository, so the address is read inside the newest clone of each owner,
    /// never at the folder itself or in `~`. None when git can't be run.
    pub async fn work_folder_git(&self, home: &Path) -> Option<WorkFolderGit> {
        if !self.runs(home).await {
            return None;
        }
        let global_email = self.global_email().await;
        let mut owners = Vec::new();
        for (owner, clone) in newest_clone_per_owner(&agents_root(home)).into_iter().take(OWNERS_SHOWN) {
            owners.push(OwnerAddress { owner, commit_email: self.commit_email(&clone).await });
        }
        let include_if = self.picks_settings_by_folder(home).await && owners.iter().all(|o| o.commit_email == global_email);
        Some(WorkFolderGit { global_email, owners, include_if })
    }

    /// The address and signing key git would commit with in `dir`: the local settings first, then the global ones the
    /// folder's `includeIf` rules choose. Reading them runs no program.
    pub async fn commit_identity(&self, dir: &Path) -> CommitIdentity {
        CommitIdentity { email: self.config_value(dir, &["user.email"]).await, signing_key: self.config_value(dir, &["user.signingkey"]).await }
    }

    /// The address git would commit with in the repository at `dir`.
    pub async fn commit_email(&self, dir: &Path) -> Option<String> {
        self.config_value(dir, &["user.email"]).await
    }

    /// The address in the person's global git settings, which `includeIf` rules can override inside a repository.
    pub async fn global_email(&self) -> Option<String> {
        // `--global` turns `[include]` off unless `--includes` is given. The root has no repository, so no `includeIf` rule applies.
        self.config_value(Path::new("/"), &["--global", "--includes", "user.email"]).await
    }

    /// Whether git runs at all, so a missing address can be told from a git that couldn't be asked.
    pub async fn runs(&self, dir: &Path) -> bool {
        self.out(dir, &["version"]).await.is_some()
    }

    /// Whether `~/.gitconfig` has `includeIf "gitdir:…"` rules, which pick settings by the folder a repository is in.
    /// `dir` is any existing folder.
    pub async fn picks_settings_by_folder(&self, dir: &Path) -> bool {
        self.out(dir, &["config", "--global", "--get-regexp", "^includeif\\.gitdir"]).await.is_some_and(|rules| !rules.is_empty())
    }

    async fn config_value(&self, dir: &Path, args: &[&str]) -> Option<String> {
        let value = self.out(dir, &[&["config", "--get"], args].concat()).await?;
        let value: String = value.chars().filter(|c| !c.is_control()).take(CONFIG_VALUE_LIMIT).collect();
        Some(value).filter(|v| !v.is_empty())
    }

    /// The names, never the values, of the settings in the clone's own `.git/config`. They are read NUL-separated and
    /// by name only, so text inside a value can never be taken for a name.
    pub async fn local_config_keys(&self, clone: &Path) -> Option<Vec<String>> {
        let list = self.out(clone, &["config", "--local", "--list", "--name-only", "-z"]).await?;
        Some(list.split('\0').filter(|k| !k.is_empty()).map(str::to_owned).collect())
    }

    /// Every value `key` has in the clone's own `.git/config`; none when it is unset.
    pub async fn local_config_values(&self, clone: &Path, key: &str) -> Vec<String> {
        let list = self.out(clone, &["config", "--local", "--get-all", key]).await.unwrap_or_default();
        list.lines().map(str::to_owned).collect()
    }
}

fn find_in_path(env: &RunEnv, program: &str) -> Option<PathBuf> {
    let path = env.get("PATH")?.to_str()?;
    path.split(':')
        .map(|dir| Path::new(dir).join(program))
        .find(|p| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// A worktree of a clone of `repo`, and the branch it is on.
#[derive(Debug, Clone, Copy)]
pub struct Worktree<'a> {
    pub repo: &'a str,
    pub clone: &'a Path,
    pub path: &'a Path,
    pub branch: &'a str,
    /// The remote branch it started from.
    pub base: &'a str,
}

/// Removes a worktree and its branch through git alone. Anything git refuses stays, in git's own words, as `Ok(Some)`.
/// The clone and the worktree must lie in `~/Gossamr/agents`; otherwise the refusal is the `Err`.
pub async fn remove_with_git(git: &Git, home: Option<&Path>, worktree: Worktree<'_>) -> Result<Option<String>, String> {
    let (clone, branch) = (worktree.clone, worktree.branch);
    let (worktree, kept_in) = match deletable(git, home, worktree).await? {
        Ok(found) => found,
        Err(kept) => return Ok(Some(kept)),
    };
    if let Err(message) = git.remove_worktree(clone, &worktree).await {
        return Ok(Some(message));
    }
    Ok(git.delete_branch(clone, branch, kept_in.as_deref()).await.err())
}

/// What `remove_with_git` would keep, asked before anything is stopped or removed: `Some` with why, or `None` when it
/// would remove the worktree and branch. It fetches as `remove_with_git` does, and also asks the worktree for changes
/// not committed, which git's removal refuses.
pub async fn kept_by_git(git: &Git, home: Option<&Path>, worktree: Worktree<'_>) -> Result<Option<String>, String> {
    let (worktree, _) = match deletable(git, home, worktree).await? {
        Ok(found) => found,
        Err(kept) => return Ok(Some(kept)),
    };
    if worktree.symlink_metadata().is_err() {
        return Ok(None);
    }
    match git.out_or_why(&worktree, &["status", "--porcelain", "--untracked-files=normal"]).await {
        Ok(changes) if changes.trim().is_empty() => Ok(None),
        Ok(_) => Ok(Some("nothing was removed: the worktree has changes that are not committed".into())),
        Err(why) => Ok(Some(format!("nothing was removed: {why}"))),
    }
}

/// The checks `remove_with_git` makes before it removes anything: the worktree's real path and where its branch's
/// commits are kept, or why nothing would be removed.
async fn deletable(git: &Git, home: Option<&Path>, worktree: Worktree<'_>) -> Result<Result<(PathBuf, Option<String>), String>, String> {
    let home = home.ok_or("Gossamr doesn't know your home folder.")?;
    let Worktree { repo, clone, path: expected, branch, base } = worktree;
    let in_work_folder = contained(&agents_root(home), clone).is_some() || is_work_path(home, repo, clone);
    if !in_work_folder {
        return Err("Its clone isn't in ~/Gossamr/agents, so Gossamr leaves it where it is.".into());
    }
    let outside = || "Its worktree isn't in ~/Gossamr/agents, so Gossamr leaves it where it is.".to_owned();
    let worktree = if expected.symlink_metadata().is_ok() {
        contained(&agents_root(home), expected).ok_or_else(outside)?
    } else {
        let missing = real(expected);
        if !missing.starts_with(real(&agents_root(home))) {
            return Err(outside());
        }
        missing
    };
    // The remote-tracking refs say what the last fetch saw. A branch deleted on the remote since, or a base pushed
    // over, would pass for kept: so the origin is asked now, and a clone that can't be fetched keeps its branch.
    // The fetch below and the refs it updates prove something only for the one origin on GitHub.
    match git.origin_or_why(clone).await {
        Ok(url) if origin_matches(&url, repo) => {}
        Ok(_) => return Ok(Err(format!("nothing was removed: the clone's origin isn't {repo} on GitHub"))),
        Err(why) => return Ok(Err(format!("nothing was removed: {why}"))),
    }
    if let crate::fresh::Fetched::Not(why) = crate::fresh::fetch(git, clone).await {
        return Ok(Err(format!("nothing was removed: the clone couldn't be fetched to check that the branch's commits are on the remote, because {why}")));
    }
    Ok(git.check_branch_deletable(clone, branch, base).await.map(|kept_in| (worktree, kept_in)))
}

/// Whether a remote URL names `repo` (`owner/name`) on GitHub, over https or ssh, with or without `.git`: the host is
/// exactly `github.com`, in `https://[user@]github.com[:port]/`, `ssh://[user@]github.com[:port]/` or the
/// `[user@]github.com:` form.
pub fn origin_matches(url: &str, repo: &str) -> bool {
    let url = url.trim();
    let path = match ["https://", "http://", "ssh://"].iter().find_map(|scheme| url.strip_prefix(scheme)) {
        Some(rest) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            let host = host.split_once(':').map_or(host, |(host, port)| if port.bytes().all(|b| b.is_ascii_digit()) { host } else { "" });
            if !host.eq_ignore_ascii_case("github.com") {
                return false;
            }
            path
        }
        None if url.contains("://") => return false,
        None => {
            let Some((at, path)) = url.split_once(':') else { return false };
            let host = at.rsplit_once('@').map_or(at, |(_, host)| host);
            if !host.eq_ignore_ascii_case("github.com") || at.contains('/') {
                return false;
            }
            path
        }
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<&str> = path.split('/').collect();
    let want: Vec<&str> = repo.split('/').collect();
    parts.len() == 2 && want.len() == 2 && parts.iter().zip(&want).all(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
}

/// Worktree folder names and local branches already in the clone, a `worktree-*` branch without its prefix. A branch
/// left behind by a removed worktree would otherwise be reused at its old commit; a harness run's branch is its bare
/// name, so every branch counts, not only `worktree-*` ones.
pub async fn existing_names(git: &Git, clone: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    if let Some(list) = git.out(clone, &["worktree", "list", "--porcelain"]).await {
        names.extend(
            list.lines()
                .filter_map(|l| l.strip_prefix("worktree "))
                .filter_map(|p| Path::new(p).file_name())
                .map(|n| n.to_string_lossy().into_owned()),
        );
    }
    if let Some(list) = git.out(clone, &["branch", "--format=%(refname:short)"]).await {
        names.extend(list.lines().map(str::trim).filter(|b| !b.is_empty()).map(|b| b.strip_prefix("worktree-").unwrap_or(b).to_owned()));
    }
    names
}

fn words(text: &str, limit: usize) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(limit)
        .map(|w| w.to_ascii_lowercase().chars().take(WORD_LIMIT).collect())
        .collect()
}

pub fn random_hex(digits: usize) -> String {
    let mut bytes = vec![0u8; digits.div_ceil(2)];
    // Without randomness the name falls back to a clock-derived value; the collision check still applies.
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        bytes.iter_mut().enumerate().for_each(|(i, b)| *b = (nanos >> (i % 4 * 8)) as u8);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect::<String>().chars().take(digits).collect()
}

/// `<key>-<up to three words of the title>-<4 hex>`, made of `[a-z0-9-]` and not in `existing`. A project item's key
/// is a long node id that reads as nothing, so its name is up to five words of the title instead. A run stores its
/// name, so this shapes only new runs' worktrees and branches.
pub fn new_name(key: &str, title: &str, existing: &HashSet<String>) -> String {
    let stem = if key.starts_with(PROJECT_ITEM_PREFIX) {
        words(title, 5)
    } else {
        words(key, 2).into_iter().chain(words(title, 3)).collect()
    };
    let mut stem = stem.join("-");
    // Room for `-` and eight hex digits within a run's name limit.
    stem.truncate(NAME_LIMIT - 9);
    suffixed(stem.trim_end_matches('-'), existing)
}

/// `name` with its hex suffix drawn again, not in `existing`.
pub fn another_name(name: &str, existing: &HashSet<String>) -> String {
    suffixed(name.rsplit_once('-').map_or("", |(stem, _)| stem), existing)
}

fn suffixed(stem: &str, existing: &HashSet<String>) -> String {
    for attempt in 0.. {
        let digits = if attempt < 20 { 4 } else { 8 };
        let name = if stem.is_empty() { format!("agent-{}", random_hex(digits)) } else { format!("{stem}-{}", random_hex(digits)) };
        if !existing.contains(&name) {
            return name;
        }
    }
    unreachable!("the loop only ends by returning")
}

#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// The read limit for git in tests, which run hundreds at once on a loaded machine.
    pub const READ_LIMIT: Duration = Duration::from_secs(30);

    /// A `git` that answers from `.fake-*` files in the directory it is given with `-C`, and logs every call.
    pub const FAKE_GIT: &str = r#"#!/bin/sh
[ -n "$FAKE_GIT_LOG" ] && echo "$*" >> "$FAKE_GIT_LOG"
while [ "$1" = -c ]; do shift 2; done
if [ "$1" = clone ]; then
  for last; do :; done
  parent=$(dirname "$last")
  [ -f "$parent/.slow" ] && sleep 1
  if [ -f "$parent/.clone-fails" ]; then mkdir -p "$last/.git"; echo "fatal: unable to access: Could not resolve host" >&2; exit 128; fi
  mkdir -p "$last/.git" && echo "$3" > "$last/.fake-origin"
  exit 0
fi
dir=.
[ "$1" = -C ] && { dir=$2; shift 2; }
[ "$1" = --no-optional-locks ] && shift
case "$*" in
  "config --get-all remote.origin.url") cat "$dir/.fake-origin" 2>/dev/null || exit 1 ;;
  "config --get-all remote.origin.pushurl") [ ! -f "$dir/.fake-pushurl-fails" ] || exit 3; exit 1 ;;
  "rev-parse --abbrev-ref HEAD") cat "$dir/.fake-branch" 2>/dev/null || echo main ;;
  "status --porcelain") cat "$dir/.fake-dirty" 2>/dev/null ;;
  "symbolic-ref --short refs/remotes/origin/HEAD") echo origin/main ;;
  "fetch --prune --quiet origin +refs/heads/*:refs/remotes/origin/*") [ ! -f "$dir/.fake-fetch-fails" ] || { echo "fatal: unable to access: Could not resolve host" >&2; exit 128; } ;;
  "ls-remote --symref -- "*) printf 'ref: refs/heads/main\tHEAD\nabc\tHEAD\n' ;;
  "config --get user.email") cat "$dir/.fake-email" 2>/dev/null || exit 1 ;;
  "config --get user.signingkey") cat "$dir/.fake-signingkey" 2>/dev/null || exit 1 ;;
  "config --get --global --includes user.email") cat "$(dirname "$FAKE_GIT_LOG")/.fake-global-email" 2>/dev/null || exit 1 ;;
  "version") echo "git version 2.0" ;;
  "config --global --get-regexp ^includeif\\.gitdir") cat "$dir/.fake-includeif" 2>/dev/null || exit 1 ;;
  "config --local --list --name-only -z") sed 's/=.*//' "$dir/.fake-config" 2>/dev/null | tr '\n' '\0' ;;
  "config --local --get-all "*) sed -n "s/^$4=//p" "$dir/.fake-config" 2>/dev/null; true ;;
  "worktree list --porcelain") cat "$dir/.fake-worktrees" 2>/dev/null ;;
  "branch --format=%(refname:short)") cat "$dir/.fake-branches" 2>/dev/null ;;
  "worktree prune") ;;
  "worktree remove -- "*) [ ! -f "$dir/.fake-worktree-dirty" ] || { echo "fatal: '$4' contains modified or untracked files, use --force to delete it" >&2; exit 128; }; rm -rf "$4" ;;
  "worktree add --no-track -b "*) mkdir -p "$7" ;;
  "branch --list --format=%(refname:short) -- "*) [ -f "$dir/.fake-slow-reads" ] && sleep 1; cat "$dir/.fake-branches" 2>/dev/null | grep -Fx -- "$5"; true ;;
  "rev-parse --verify --quiet refs/remotes/origin/"*) echo abc ;;
  "rev-list --count refs/heads/"*" --not --remotes --") cat "$dir/.fake-unpushed" 2>/dev/null || echo 0 ;;
  "rev-parse --verify --quiet "*) exit 1 ;;
  "merge-base --is-ancestor "*) [ ! -f "$dir/.fake-branch-unmerged" ] || exit 1 ;;
  "branch -d -- "*) [ ! -f "$dir/.fake-branch-unmerged" ] || { echo "error: the branch '$4' is not fully merged." >&2; exit 1; } ;;
  "branch --set-upstream-to="*) ;;
  *) echo "unexpected git call: $*" >&2; exit 99 ;;
esac
"#;

    pub fn install_fake_git(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("git");
        std::fs::write(&path, FAKE_GIT).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        wait_until_executable(&path);
        bin
    }

    /// A thread that forks while the script is open for writing keeps that handle until it execs, and running the
    /// script meanwhile fails with ETXTBSY. Try it until it runs.
    pub fn wait_until_executable(path: &Path) {
        for _ in 0..500 {
            match std::process::Command::new(path).arg("--version").output() {
                Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(10)),
                _ => return,
            }
        }
        panic!("{} is still busy for writing after 5 s", path.display());
    }

    pub fn fake_git(dir: &Path) -> Git {
        let bin = install_fake_git(dir);
        let env = RunEnv::from_pairs([
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            ("FAKE_GIT_LOG", dir.join("git.log").to_string_lossy().into_owned()),
        ]);
        Git::new(Arc::new(env)).with_read_limit(READ_LIMIT)
    }

    /// A folder with `.git` that the fake git reports as a clone of `origin`.
    pub fn clone_with_origin(path: &Path, origin: &str) {
        std::fs::create_dir_all(path.join(".git")).unwrap();
        std::fs::write(path.join(".fake-origin"), origin).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gossamr-runs-repo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn origin_urls_match_in_every_common_form_and_nothing_else() {
        for url in [
            "https://github.com/acme/webshop",
            "https://github.com/acme/webshop.git",
            "https://github.com/Acme/WebShop.git/",
            "https://x-access-token:abc@github.com/acme/webshop.git",
            "git@github.com:acme/webshop.git",
            "git@github.com:acme/webshop",
            "ssh://git@github.com/acme/webshop.git",
            "ssh://git@github.com:22/acme/webshop.git",
            "  https://github.com/acme/webshop\n",
        ] {
            assert!(origin_matches(url, "acme/webshop"), "{url}");
        }
        for url in [
            "",
            "https://github.com/acme/other",
            "https://github.com/acme/webshop-extra",
            "https://github.com/other/webshop",
            "https://notgithub.com/acme/webshop",
            "https://github.com.evil.example/acme/webshop",
            "https://gitlab.com/acme/webshop",
            "https://github.com/acme/webshop/extra",
            "https://github.com/acme",
            "/Users/me/Code/webshop",
            "https://evil.example/github.com/acme/webshop.git",
            "ssh://git@evil.example/github.com/acme/webshop",
            "git@evil.example:github.com/acme/webshop",
            "evil.example/github.com:acme/webshop",
            "file:///srv/github.com/acme/webshop.git",
            "https://github.com:evil/acme/webshop",
        ] {
            assert!(!origin_matches(url, "acme/webshop"), "{url}");
        }
    }

    #[tokio::test]
    async fn the_default_branch_and_config_keys_come_from_the_clone_with_unsafe_settings_pinned_off() {
        let dir = scratch("read");
        let git = fake_git(&dir);
        let clone = dir.join("webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop.git");
        std::fs::write(clone.join(".fake-config"), "core.filemode=true\nremote.origin.url=https://github.com/acme/webshop.git\n").unwrap();
        assert_eq!(git.default_branch(&clone).await.as_deref(), Some("main"));
        assert_eq!(git.local_config_keys(&clone).await.unwrap(), ["core.filemode", "remote.origin.url"]);
        let log = std::fs::read_to_string(dir.join("git.log")).unwrap();
        let pinned = PINNED.join(" ");
        assert!(log.lines().all(|l| l.starts_with(&format!("{pinned} -C ")) && l.contains(" --no-optional-locks ")), "{log}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_push_url_that_cannot_be_read_refuses_as_a_url_that_cannot_be_read_does() {
        let dir = scratch("pushurl");
        let git = fake_git(&dir);
        let clone = dir.join("webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop.git");
        assert_eq!(git.origin_or_why(&clone).await.as_deref(), Ok("https://github.com/acme/webshop.git"), "no push URL is git's exit code 1");
        std::fs::write(clone.join(".fake-pushurl-fails"), "").unwrap();
        assert!(git.origin_or_why(&clone).await.is_err_and(|why| why.contains("push URL couldn't be read")));
        assert_eq!(git.origin(&clone).await, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_worktree_is_made_when_its_reads_take_longer_than_the_usual_limit_as_on_a_busy_machine() {
        let dir = scratch("busy");
        let git = fake_git(&dir).with_read_limit(Duration::from_millis(200));
        let clone = dir.join("webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop.git");
        std::fs::write(clone.join(".fake-slow-reads"), "").unwrap();
        assert!(git.branch_exists(&clone, "feat/cart").await.is_err_and(|why| why.starts_with("git took longer than")), "slower than the usual limit");
        let worktree = dir.join("webshop+worktrees").join("feat-cart");
        assert_eq!(git.add_worktree(&clone, &worktree, "feat/cart", "origin/main").await, Ok(()));
        assert!(worktree.is_dir());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn git_in(home: &Path) -> Git {
        let env = RunEnv::from_pairs([
            ("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin".to_string()),
            ("HOME", home.display().to_string()),
            ("GIT_CONFIG_GLOBAL", home.join(".gitconfig").display().to_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ]);
        Git::new(Arc::new(env)).with_read_limit(READ_LIMIT)
    }

    fn init(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        let ok = std::process::Command::new("git").args(["init", "--quiet"]).arg(path).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").status().unwrap().success();
        assert!(ok);
    }

    #[tokio::test]
    async fn the_commit_address_is_read_inside_the_clone_so_a_rule_for_code_does_not_reach_it() {
        let home = scratch("identity");
        std::fs::write(home.join("code.gitconfig"), "[user]\n\temail = alf@code.example\n\tsigningkey = CODEKEY\n").unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            format!("[user]\n\temail = alf@global.example\n[includeIf \"gitdir:{}/Code/\"]\n\tpath = {}/code.gitconfig\n", home.display(), home.display()),
        )
        .unwrap();
        let (own, gossamrs) = (home.join("Code/webshop"), home.join("Gossamr/agents/acme/webshop"));
        init(&own);
        init(&gossamrs);
        let git = git_in(&home);
        let in_code = git.commit_identity(&own).await;
        assert_eq!((in_code.email.as_deref(), in_code.signing_key.as_deref()), (Some("alf@code.example"), Some("CODEKEY")), "the rule is in effect in ~/Code");
        let here = git.commit_identity(&gossamrs).await;
        assert_eq!((here.email.as_deref(), here.signing_key), (Some("alf@global.example"), None));
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn a_setting_in_the_clone_itself_decides_the_commit_address() {
        let home = scratch("identity-local");
        std::fs::write(home.join(".gitconfig"), "[user]\n\temail = alf@global.example\n").unwrap();
        let clone = home.join("Gossamr/agents/acme/webshop");
        init(&clone);
        std::fs::write(clone.join(".git/config"), format!("{}[user]\n\temail = alf@clone.example\n", std::fs::read_to_string(clone.join(".git/config")).unwrap())).unwrap();
        assert_eq!(git_in(&home).commit_identity(&clone).await.email.as_deref(), Some("alf@clone.example"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn no_address_in_git_settings_gives_none_and_a_long_value_is_cut() {
        let home = scratch("identity-none");
        let clone = home.join("clone");
        init(&clone);
        assert_eq!(git_in(&home).commit_identity(&clone).await, CommitIdentity::default());
        std::fs::write(home.join(".gitconfig"), format!("[user]\n\temail = {}\n", "a".repeat(500))).unwrap();
        assert_eq!(git_in(&home).commit_identity(&clone).await.email.unwrap().len(), CONFIG_VALUE_LIMIT);
        let _ = std::fs::remove_dir_all(home);
    }

    fn rule_for(home: &Path, folder: &str, email: &str) -> String {
        std::fs::write(home.join("acme.gitconfig"), format!("[user]\n\temail = {email}\n")).unwrap();
        format!("[includeIf \"gitdir:{}/{folder}\"]\n\tpath = {}/acme.gitconfig\n", home.display(), home.display())
    }

    #[tokio::test]
    async fn settings_show_the_address_a_rule_for_the_work_folder_gives_inside_its_clones() {
        let home = scratch("work-folder-git");
        let global = "[user]\n\temail = alf@global.example\n";
        std::fs::write(home.join(".gitconfig"), format!("{global}{}", rule_for(&home, "Code/acme/", "alf@code.example"))).unwrap();
        init(&home.join("Gossamr/agents/acme/webshop"));
        let git = git_in(&home);
        let before = git.work_folder_git(&home).await.unwrap();
        assert_eq!(before.global_email.as_deref(), Some("alf@global.example"));
        assert_eq!(before.owners, vec![OwnerAddress { owner: "acme".into(), commit_email: Some("alf@global.example".into()) }]);
        assert!(before.include_if, "rules exist and none reaches the work folder");

        std::fs::write(home.join(".gitconfig"), format!("{global}{}", rule_for(&home, "Gossamr/agents/acme/", "alf@acme.example"))).unwrap();
        let after = git.work_folder_git(&home).await.unwrap();
        assert_eq!(after.owners[0].commit_email.as_deref(), Some("alf@acme.example"), "read inside the clone, where the rule applies");
        assert!(!after.include_if, "the rule the warning asks for clears it");
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn settings_do_not_read_the_address_from_the_folder_itself_or_from_a_repository_in_home() {
        let home = scratch("work-folder-home-repo");
        std::fs::write(home.join(".gitconfig"), "[user]\n\temail = alf@global.example\n").unwrap();
        init(&home);
        std::fs::write(home.join(".git/config"), format!("{}[user]\n\temail = alf@dotfiles.example\n", std::fs::read_to_string(home.join(".git/config")).unwrap())).unwrap();
        std::fs::create_dir_all(agents_root(&home)).unwrap();
        let found = git_in(&home).work_folder_git(&home).await.unwrap();
        assert_eq!((found.global_email.as_deref(), found.owners.is_empty(), found.include_if), (Some("alf@global.example"), true, false));
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn settings_read_a_global_address_that_comes_from_an_included_file() {
        let home = scratch("work-folder-included");
        std::fs::write(home.join("identity.gitconfig"), "[user]\n\temail = alf@included.example\n").unwrap();
        let rule = rule_for(&home, "Code/acme/", "alf@code.example");
        std::fs::write(home.join(".gitconfig"), format!("[include]\n\tpath = {}/identity.gitconfig\n{rule}", home.display())).unwrap();
        init(&home.join("Gossamr/agents/acme/webshop"));
        let found = git_in(&home).work_folder_git(&home).await.unwrap();
        assert_eq!(found.global_email.as_deref(), Some("alf@included.example"));
        assert_eq!(found.owners[0].commit_email.as_deref(), Some("alf@included.example"));
        assert!(found.include_if, "no rule reaches the work folder");
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn settings_read_nothing_when_git_cannot_run() {
        let gone = Git { program: PathBuf::from("/nonexistent/git"), env: Arc::new(RunEnv::from_pairs([("PATH", "/nonexistent")])), read_limit: GIT_TIMEOUT };
        assert_eq!(gone.work_folder_git(Path::new("/")).await, None);
    }

    #[test]
    fn the_newest_clone_of_each_owner_is_found_and_links_and_plain_folders_are_not() {
        let root = scratch("newest-clones");
        for clone in ["acme/old", "acme/new", "zeta/only"] {
            std::fs::create_dir_all(root.join(clone).join(".git")).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::create_dir_all(root.join("acme/plain")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        std::os::unix::fs::symlink("/tmp", root.join("linked")).unwrap();
        assert_eq!(newest_clone_per_owner(&root), vec![("acme".to_owned(), root.join("acme/new")), ("zeta".to_owned(), root.join("zeta/only"))]);
        assert!(newest_clone_per_owner(&root.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn rules_that_choose_settings_by_folder_are_found_only_in_the_global_config() {
        let home = scratch("include-if");
        let git = git_in(&home);
        assert!(!git.picks_settings_by_folder(&home).await, "no config file");
        std::fs::write(home.join(".gitconfig"), "[user]\n\temail = a@b.example\n[includeIf \"onbranch:main\"]\n\tpath = x\n").unwrap();
        assert!(!git.picks_settings_by_folder(&home).await, "only gitdir rules count");
        std::fs::write(home.join(".gitconfig"), "[includeIf \"gitdir/i:~/Code/acme/\"]\n\tpath = ~/.gitconfig-acme\n").unwrap();
        assert!(git.picks_settings_by_folder(&home).await);
        let _ = std::fs::remove_dir_all(home);
    }

    #[tokio::test]
    async fn a_git_that_is_missing_reads_nothing() {
        let gone = Git::new(Arc::new(RunEnv::from_pairs([("PATH", "/nonexistent")])));
        assert!(gone.default_branch(Path::new("/tmp")).await.is_none());
    }

    #[tokio::test]
    async fn removing_a_worktree_keeps_unpushed_commits_and_uncommitted_work_and_never_forces() {
        let dir = scratch("unpushed");
        let git = fake_git(&dir);
        let home = dir.join("home");
        let clone = agents_root(&home).join("acme/webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop.git");
        let path = agents_root(&home).join("acme/webshop-w1");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(clone.join(".fake-branches"), "worktree-w1\n").unwrap();
        let worktree = Worktree { repo: "acme/webshop", clone: &clone, path: &path, branch: "worktree-w1", base: "main" };

        std::fs::write(clone.join(".fake-branch-unmerged"), "").unwrap();
        let kept = remove_with_git(&git, Some(&home), worktree).await.unwrap();
        assert!(kept.as_deref().is_some_and(|why| why.starts_with("nothing was removed") && why.contains("not fully merged")), "{kept:?}");
        assert!(path.exists(), "a branch git won't delete keeps its worktree too");

        std::fs::remove_file(clone.join(".fake-branch-unmerged")).unwrap();
        std::fs::write(clone.join(".fake-worktree-dirty"), "").unwrap();
        let kept = remove_with_git(&git, Some(&home), worktree).await.unwrap().unwrap_or_default();
        assert!(kept.contains("contains modified or untracked files"), "git's refusal of the changed worktree was not passed on");
        assert!(path.exists());

        std::fs::remove_file(clone.join(".fake-worktree-dirty")).unwrap();
        assert_eq!(remove_with_git(&git, Some(&home), worktree).await, Ok(None));
        assert!(!path.exists());
        let log = std::fs::read_to_string(dir.join("git.log")).unwrap();
        let forced: Vec<&str> = log.split_whitespace().filter(|word| ["--force", "-f", "-D"].contains(word)).collect();
        assert!(forced.is_empty(), "git was told {forced:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unpushed_counts_a_branchs_commits_no_remote_branch_has_and_never_a_detached_checkout() {
        let dir = scratch("unpushed-count");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let (origin, clone) = (dir.join("origin.git"), dir.join("clone"));
        let run = |at: &Path, args: &[&str]| {
            let out = std::process::Command::new("git").arg("-C").arg(at).args(["-c", "user.name=Sample", "-c", "user.email=sample@example.com", "-c", "commit.gpgsign=false"]).args(args).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        init(&clone);
        run(&dir, &["init", "--quiet", "--bare", "origin.git"]);
        run(&clone, &["remote", "add", "origin", origin.to_str().unwrap()]);
        run(&clone, &["checkout", "--quiet", "-b", "fix"]);
        run(&clone, &["commit", "--quiet", "--allow-empty", "-m", "base"]);
        run(&clone, &["push", "--quiet", "origin", "fix"]);
        let git = git_in(&home);
        assert_eq!(git.unpushed(&clone, "fix").await, Some(0));
        run(&clone, &["commit", "--quiet", "--allow-empty", "-m", "one"]);
        run(&clone, &["commit", "--quiet", "--allow-empty", "-m", "two"]);
        assert_eq!(git.unpushed(&clone, "fix").await, Some(2));
        run(&clone, &["push", "--quiet", "origin", "fix"]);
        assert_eq!(git.unpushed(&clone, "fix").await, Some(0), "pushed");
        run(&clone, &["checkout", "--quiet", "--detach"]);
        run(&clone, &["commit", "--quiet", "--allow-empty", "-m", "someone else's"]);
        assert_eq!(git.unpushed(&clone, "fix").await, Some(0), "a detached checkout's commits are not the branch's");
        assert_eq!(git.unpushed(&clone, "gone").await, None);
        assert_eq!(git.unpushed(&dir.join("nowhere"), "fix").await, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_git_dir_in_the_shell_never_points_git_at_another_repository() {
        let dir = scratch("git-dir");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let clone = dir.join("clone");
        init(&clone);
        let set = std::process::Command::new("git").arg("-C").arg(&clone).args(["remote", "add", "origin", "https://github.com/acme/webshop.git"]).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").status().unwrap();
        assert!(set.success());
        let mut env = (*git_in(&home).env).clone();
        env.set("GIT_DIR", dir.join("elsewhere.git").into_os_string());
        env.set("GIT_WORK_TREE", dir.join("elsewhere").into_os_string());
        let git = Git::new(Arc::new(env));
        assert_eq!(git.origin(&clone).await.as_deref(), Some("https://github.com/acme/webshop.git"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn existing_names_come_from_worktrees_and_leftover_branches() {
        let dir = scratch("names");
        let git = fake_git(&dir);
        let clone = dir.join("webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop");
        std::fs::write(clone.join(".fake-worktrees"), format!("worktree {0}\nHEAD abc\n\nworktree {0}/.claude/worktrees/eng-1-a-0001\nHEAD def\n", clone.display())).unwrap();
        std::fs::write(clone.join(".fake-branches"), "worktree-eng-2-b-0002\nworktree-eng-1-a-0001\neng-3-c-0003\nmain\n").unwrap();
        let names = existing_names(&git, &clone).await;
        assert_eq!(names, ["webshop", "eng-1-a-0001", "eng-2-b-0002", "eng-3-c-0003", "main"].map(String::from).into(), "a harness run's branch is its bare name");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_are_key_words_and_four_hex_in_the_allowed_alphabet() {
        let none = HashSet::new();
        let valid = |n: &str| (3..=70).contains(&n.len()) && !n.starts_with('-') && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let name = new_name("ENG-12", "Fix the cart total on checkout page", &none);
        assert!(name.starts_with("eng-12-fix-the-cart-"), "{name}");
        let hex = name.rsplit('-').next().unwrap();
        assert!(hex.len() == 4 && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{name}");
        for (key, title) in [("", ""), ("ENG-1", "Überraschung: \"quotes\" && $(rm -rf /) `x` ../../etc"), ("  ", "---"), ("A".repeat(200).as_str(), "word ".repeat(40).as_str()), ("ENG-1", "日本語のタイトル")] {
            let n = new_name(key, title, &none);
            assert!(valid(&n), "{n:?}");
        }
    }

    #[test]
    fn a_project_item_is_named_by_five_words_of_its_title_and_none_of_its_node_id() {
        let none = HashSet::new();
        let name = new_name("PVTI_lAHOAFb9PM4Bt9DRzhNXJp0", "Pip's pane, the worktree and the branch name", &none);
        let (stem, hex) = name.rsplit_once('-').unwrap();
        assert_eq!(stem, "pip-s-pane-the-worktree", "{name}");
        assert!(hex.len() == 4 && hex.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        assert!(new_name("PVTI_lAHOAFb9PM4Bt9DRzhNXJp0", "", &none).starts_with("agent-"));
        let long = new_name("PVTI_x", &"abcdefghijklmnopqrstu ".repeat(5), &none);
        assert!(long.len() <= 70 && !long.contains("--"), "{long}");
    }

    #[tokio::test]
    async fn only_new_names_change_and_an_old_project_item_run_is_still_found_by_its_name() {
        let dir = scratch("old-names");
        let git = fake_git(&dir);
        let clone = dir.join("webshop");
        clone_with_origin(&clone, "https://github.com/acme/webshop");
        let old = "pvti-lahoafb9pm4bt9dr-pip-s-pane-35d3";
        std::fs::write(clone.join(".fake-worktrees"), format!("worktree {0}\nHEAD abc\n\nworktree {0}+worktrees/{old}\nHEAD def\n", clone.display())).unwrap();
        std::fs::write(clone.join(".fake-branches"), format!("worktree-{old}\n")).unwrap();
        let taken = existing_names(&git, &clone).await;
        assert!(taken.contains(old), "{taken:?}");
        let fresh = new_name("PVTI_lAHOAFb9PM4Bt9DRzhNXJp0", "Pip's pane", &taken);
        assert!(fresh.starts_with("pip-s-pane-") && !taken.contains(&fresh), "{fresh}");
        let jira = new_name("ENG-12", "Fix the cart total on checkout page", &taken);
        assert!(jira.starts_with("eng-12-fix-the-cart-") && jira.len() == "eng-12-fix-the-cart-".len() + 4, "{jira}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_taken_name_is_never_returned() {
        let first = new_name("ENG-1", "x", &HashSet::new());
        let mut taken = HashSet::new();
        taken.insert(first);
        for _ in 0..200 {
            let n = new_name("ENG-1", "x", &taken);
            assert!(!taken.contains(&n));
            taken.insert(n);
        }
        assert!(taken.len() > 200);
    }

    #[test]
    fn another_name_keeps_the_stem_and_draws_a_suffix_not_taken() {
        let taken: HashSet<String> = ["eng-1-fix-cart-0001".to_owned()].into();
        for _ in 0..50 {
            let n = another_name("eng-1-fix-cart-0001", &taken);
            let (stem, hex) = n.rsplit_once('-').unwrap();
            assert!(stem == "eng-1-fix-cart" && hex.len() == 4 && !taken.contains(&n), "{n}");
        }
        assert!(another_name("agent-0001", &HashSet::new()).starts_with("agent-"));
    }
}
