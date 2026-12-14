//! What landing reads of a pull request, and the merge. Each read fails rather than guess: a list it can't read to
//! the end is an error, never a shorter list.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;

use super::http::{error_for, Api};
use super::wire::{CheckRun, Pull, PullFile, Review};
use super::GithubHost;
use crate::codehost::{ChangedPaths, Checks, DefaultBranchFile, Merge, PullHead, StatusResult, SubmittedReview};
use crate::error::{Error, Result};
use crate::inbox::landing::Cleared;

/// GitHub lists at most 3000 files of a pull request, 100 to a page.
const FILE_PAGES: usize = 30;
const REVIEW_PAGES: usize = 10;
const CHECK_PAGES: usize = 10;

fn incomplete(what: &str) -> Error {
    Error::CodeHost { status: 507, message: format!("GitHub has more {what} than Gossamr reads, so it can't tell them all.") }
}

/// Every page of a list, or an error when more remain after `max_pages`.
async fn every_page<T: DeserializeOwned>(api: &Api, target: &str, max_pages: usize, what: &str) -> Result<Vec<T>> {
    let mut out = Vec::new();
    let mut next = Some(target.to_string());
    for _ in 0..max_pages {
        let Some(url) = next.take() else { return Ok(out) };
        let (items, page): (Vec<T>, _) = api.json(&url).await?;
        out.extend(items);
        next = page.next;
    }
    match next {
        Some(_) => Err(incomplete(what)),
        None => Ok(out),
    }
}

#[derive(Deserialize)]
struct CheckRunPage {
    total_count: u64,
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct StatusPage {
    state: String,
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    statuses: Vec<StatusEntry>,
}

#[derive(Deserialize)]
struct StatusEntry {
    context: String,
    state: String,
}

#[derive(Deserialize)]
struct DefaultBranch {
    default_branch: String,
}

#[derive(Deserialize)]
struct MergeAnswer {
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    sha: Option<String>,
}

impl GithubHost {
    pub(super) async fn landing_pull(&self, repo: &str, number: u64) -> Result<PullHead> {
        let (pull, _): (Pull, _) = self.api.json(&format!("/repos/{repo}/pulls/{number}")).await?;
        Ok(PullHead {
            head_sha: pull.head.sha,
            base: pull.base.name,
            open: pull.state == "open" && pull.merged_at.is_none(),
            draft: pull.draft,
            changed_files: pull.changed_files,
            head_branch: pull.head.name,
            head_repo: pull.head.repo.map(|repo| repo.full_name),
            merged: pull.merged_at.is_some(),
            merge_commit: pull.merge_commit_sha,
        })
    }

    pub(super) async fn landing_paths(&self, repo: &str, number: u64) -> Result<ChangedPaths> {
        let files: Vec<PullFile> = every_page(&self.api, &format!("/repos/{repo}/pulls/{number}/files?per_page=100"), FILE_PAGES, "changed files").await?;
        let listed = files.len() as u64;
        let paths = files.into_iter().flat_map(|f| std::iter::once(f.filename).chain(f.previous_filename)).collect();
        Ok(ChangedPaths { paths, listed })
    }

    pub(super) async fn landing_checks(&self, repo: &str, sha: &str) -> Result<Checks> {
        let mut runs = Vec::new();
        let mut total = 0;
        for page in 1..=CHECK_PAGES {
            let (found, _): (CheckRunPage, _) = self.api.json(&format!("/repos/{repo}/commits/{sha}/check-runs?per_page=100&page={page}")).await?;
            total = found.total_count;
            let last = found.check_runs.is_empty();
            runs.extend(found.check_runs);
            if last || runs.len() as u64 >= total {
                break;
            }
        }
        if runs.len() as u64 != total {
            return Err(incomplete("check runs"));
        }
        let (status, _): (StatusPage, _) = self.api.json(&format!("/repos/{repo}/commits/{sha}/status?per_page=100")).await?;
        if status.statuses.len() as u64 != status.total_count {
            return Err(incomplete("commit statuses"));
        }
        Ok(Checks {
            runs: runs.into_iter().map(|r| crate::codehost::CheckRunResult { name: r.name, status: r.status, conclusion: r.conclusion }).collect(),
            statuses: status.statuses.into_iter().map(|s| StatusResult { context: s.context, state: s.state }).collect(),
            combined: status.state,
        })
    }

    pub(super) async fn landing_reviews(&self, repo: &str, number: u64) -> Result<Vec<SubmittedReview>> {
        let reviews: Vec<Review> = every_page(&self.api, &format!("/repos/{repo}/pulls/{number}/reviews?per_page=100"), REVIEW_PAGES, "reviews").await?;
        Ok(reviews.into_iter().map(|r| SubmittedReview { author: r.user.map(|u| u.login), state: r.state, commit_id: r.commit_id }).collect())
    }

    /// `path` on the default branch, named as `refs/heads/<branch>` so a tag of the same name can't stand in for it.
    pub(super) async fn landing_default_file(&self, repo: &str, path: &str) -> Result<DefaultBranchFile> {
        let branch = self.landing_default_branch(repo).await?;
        self.file_on(repo, branch, path).await
    }

    pub(super) async fn landing_default_branch(&self, repo: &str) -> Result<String> {
        let (found, _): (DefaultBranch, _) = self.api.json(&format!("/repos/{repo}")).await?;
        Ok(found.default_branch)
    }

    /// `path` on `branch`. The branch is looked up first, because GitHub answers a file on a missing branch with the
    /// same 404 as a missing file.
    pub(super) async fn landing_branch_file(&self, repo: &str, branch: &str, path: &str) -> Result<DefaultBranchFile> {
        match self.api.json::<serde_json::Value>(&format!("/repos/{repo}/branches/{branch}")).await {
            Ok(_) => self.file_on(repo, branch.to_owned(), path).await,
            Err(Error::CodeHost { status: 404, .. }) => Err(Error::CodeHost { status: 404, message: format!("{repo} has no branch {branch}.") }),
            Err(e) => Err(e),
        }
    }

    async fn file_on(&self, repo: &str, branch: String, path: &str) -> Result<DefaultBranchFile> {
        let reference = format!("refs/heads/{branch}");
        let text = match self.read_file(repo, path, Some(&reference)).await {
            Ok(file) if file.truncated => return Err(Error::CodeHost { status: 413, message: format!("{path} is too long to read whole.") }),
            Ok(file) => Some(file.text),
            Err(Error::CodeHost { status: 404, .. }) => None,
            Err(e) => return Err(e),
        };
        Ok(DefaultBranchFile { branch, text })
    }

    /// Squash-merges the pull request `cleared` names, only while its head is still the commit that was cleared:
    /// GitHub refuses with a 409 when it moved. Sent once: an answer lost in transit, a 5xx or a success that doesn't
    /// say it merged is `Merge::Unknown`, since the merge may have gone through.
    pub(super) async fn landing_merge(&self, cleared: &Cleared) -> Result<Merge> {
        let target = format!("/repos/{}/pulls/{}/merge", cleared.repo(), cleared.number());
        let body = json!({ "sha": cleared.sha(), "merge_method": "squash" });
        let unknown = |why: String| Ok(Merge::Unknown(format!("{why}, so it may have merged. Check {}#{} on GitHub.", cleared.repo(), cleared.number())));
        let (status, h, text) = match self.api.write_json(reqwest::Method::PUT, &target, &body).await {
            Ok(answer) => answer,
            Err(Error::Http(e)) => return unknown(format!("GitHub's answer to the merge was lost ({e})")),
            Err(e) => return Err(e),
        };
        let refused = |message: String| Err(Error::CodeHost { status, message });
        match status {
            200..=299 => match serde_json::from_str::<MergeAnswer>(&text) {
                Ok(MergeAnswer { merged: true, sha }) => Ok(Merge::Merged(sha.unwrap_or_default())),
                _ => unknown("GitHub answered the merge with a success that doesn't say it merged".into()),
            },
            409 => refused("The pull request's head moved after it was checked, so it wasn't merged.".into()),
            405 => refused("GitHub says the pull request can't be merged as it is.".into()),
            500..=599 => unknown(format!("GitHub answered the merge with a {status}")),
            _ => Err(error_for(status, &h, &text, chrono::Utc::now().timestamp())),
        }
    }
}
