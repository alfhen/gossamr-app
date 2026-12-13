//! Clones of a workflow run's own folder, one per call, for a role that must not work in that folder: one its provider
//! cannot hold to its tools, or one that asks for a worktree in a run with no `--repo`. They are in
//! `~/Gossamr/role-clones/<harness>/<run>-<call>`, beside the work root and apart from it, so none is ever taken for
//! Gossamr's clone of a repo. `<harness>` stands for the data folder: a second harness with the same home folder
//! knows nothing of this one's sessions and runs, and never sweeps their clones.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::repo::{Git, random_hex};

const CLONE_LIMIT: Duration = Duration::from_secs(600);
/// How long one question of a clone about to go may take. A large one not read for a while is slow.
const READ_LIMIT: Duration = Duration::from_secs(60);
/// What every ref and HEAD named when the clone was made, so what the run's folder already had is not a role's work.
const START: &str = "refs/harness/";

/// The clones being made in this process, by the folder they are made in, which a sweep leaves however old it is: the
/// clone and the fetch each have `CLONE_LIMIT`.
static MAKING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

struct Making(PathBuf);

impl Making {
    fn new(temp: &Path) -> Making {
        MAKING.lock().unwrap_or_else(|e| e.into_inner()).insert(temp.to_owned());
        Making(temp.to_owned())
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        MAKING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// The folder of the role clones of the harness with this data folder.
pub(crate) fn root(home: &Path, data_dir: &Path) -> PathBuf {
    let digest = Sha256::digest(crate::fresh::real(data_dir).as_os_str().as_encoded_bytes());
    let harness: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    crate::fresh::real(home).join("Gossamr/role-clones").join(harness)
}

/// The run of a clone's name, `<run>-<8 hex digits>`; None for a name that is not one.
pub(crate) fn run_of(name: &str) -> Option<&str> {
    let hex = |text: &str| text.len() == 8 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let (run, call) = name.rsplit_once('-')?;
    (hex(call) && run.strip_prefix("wf-").is_some_and(hex)).then_some(run)
}

/// Clones `from` to `root/name`, or answers the clone an earlier try made there. It pushes where `from` pushes. Made
/// under another name and renamed, so a clone cut short is never taken for one.
pub(crate) async fn make(git: &Git, root: &Path, from: &Path, name: &str) -> Result<PathBuf, String> {
    run_of(name).ok_or("a role clone is named after its run and call")?;
    let into = root.join(name);
    if into.symlink_metadata().is_ok() {
        return Ok(into);
    }
    std::fs::create_dir_all(root).map_err(|e| format!("{} can't be made: {e}", root.display()))?;
    let temp = root.join(format!("{name}+{}", random_hex(8)));
    let _making = Making::new(&temp);
    let made = fill(git, from, &temp).await.and_then(|()| std::fs::rename(&temp, &into).map_err(|e| e.to_string()));
    if let Err(why) = made {
        let _ = std::fs::remove_dir_all(&temp);
        return Err(format!("a role works in a clone of the run's folder, and git could not make one of {}: {why}", from.display()));
    }
    Ok(into)
}

async fn fill(git: &Git, from: &Path, into: &Path) -> Result<(), String> {
    let (from_text, into_text) = (from.to_string_lossy(), into.to_string_lossy());
    git.out_or_why_within(from, &["clone", "--quiet", "--no-hardlinks", "--origin", "origin", "--", &from_text, &into_text], CLONE_LIMIT).await?;
    git.out_or_why_within(into, &["fetch", "--quiet", ".", &format!("+refs/*:{START}start/*")], CLONE_LIMIT).await?;
    // A folder with no commit yet has no HEAD to keep.
    if git.out(into, &["rev-parse", "--verify", "--quiet", "HEAD"]).await.is_some() {
        git.out_or_why(into, &["update-ref", &format!("{START}head"), "HEAD"]).await?;
    }
    let (url, push) = remote_urls(git, from).await;
    let Some(url) = url else { return git.out_or_why(into, &["remote", "remove", "origin"]).await.map(drop) };
    git.out_or_why(into, &["remote", "set-url", "origin", &without_credentials(&url)]).await?;
    // A push URL of its own, as SSH beside an HTTPS fetch.
    match push {
        Some(push) => git.out_or_why(into, &["remote", "set-url", "--push", "origin", &without_credentials(&push)]).await.map(drop),
        None => Ok(()),
    }
}

/// The folder's origin URL and its push URL of its own, if any, for its clone. As the folder's config says them, so a
/// rewrite the person set for all their repos, which can put a token in, still applies in the clone and is not written
/// there; but as rewritten when the folder has `insteadOf` rules of its own, which the clone does not get. The caller
/// takes any credential out of either.
async fn remote_urls(git: &Git, from: &Path) -> (Option<String>, Option<String>) {
    let rewrites = r"^url\..*\.(pushinsteadof|insteadof)$";
    let own_rewrites = git.out(from, &["config", "--local", "--get-regexp", rewrites]).await.is_some_and(|found| !found.is_empty());
    let read = async |args: &[&str]| git.out(from, args).await.filter(|url| !url.is_empty());
    if !own_rewrites {
        return (read(&["config", "--get", "remote.origin.url"]).await, read(&["config", "--get", "remote.origin.pushurl"]).await);
    }
    let url = read(&["remote", "get-url", "origin"]).await;
    let push = read(&["remote", "get-url", "--push", "origin"]).await.filter(|push| Some(push) != url.as_ref());
    (url, push)
}

/// `url` with no credential in it, since a kept clone keeps its config on disk: an http or https URL loses its user
/// part, which is often a token, and any other URL loses a password. An scp-like `user@host:path` names only a user.
/// git's credential helper or SSH key then signs in, as it does for the person's own clones.
pub(crate) fn without_credentials(url: &str) -> String {
    // A remote helper's `<transport>::<address>`, whose address can be a URL of its own.
    if let Some((helper, address)) = url.split_once("::")
        && !helper.is_empty()
        && helper.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    {
        return format!("{helper}::{}", without_credentials(address));
    }
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some(at) = rest[..end].rfind('@') else { return url.to_owned() };
    let (user, after) = (&rest[..at], &rest[at + 1..]);
    match user.split_once(':') {
        _ if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => format!("{scheme}://{after}"),
        Some((name, _)) => format!("{scheme}://{name}@{after}"),
        None => url.to_owned(),
    }
}

/// The clones under `root`. Takes away what an earlier clone or removal cut short left, once it is old enough to be
/// nobody's: nothing ever worked in one, or it was already let go.
pub(crate) fn all(root: &Path) -> Vec<PathBuf> {
    let mut clones = vec![];
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let (name, meta) = (entry.file_name().to_string_lossy().into_owned(), entry.path().symlink_metadata());
        if !meta.as_ref().is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        if run_of(&name).is_some() {
            clones.push(entry.path());
        } else if name.split_once('+').is_some_and(|(name, _)| run_of(name).is_some())
            && !MAKING.lock().unwrap_or_else(|e| e.into_inner()).contains(&entry.path())
            && meta.and_then(|meta| meta.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= CLONE_LIMIT))
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    clones
}

/// What a working folder holds that is not committed, said in full whatever the person's git settings hide from a
/// status, and tracked files git was told not to look at (`assume-unchanged`, `skip-worktree`), whose edits no status
/// shows. None when it holds nothing.
pub(crate) async fn unsaved(git: &Git, dir: &Path) -> Result<Option<&'static str>, String> {
    let changes = ["status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none"];
    if !git.out_or_why_within(dir, &changes, READ_LIMIT).await?.is_empty() {
        return Ok(Some("changes that are not committed"));
    }
    // A lowercase tag is assume-unchanged, `S` skip-worktree.
    let tagged = git.out_or_why_within(dir, &["ls-files", "-v", "-z"], READ_LIMIT).await?;
    if tagged.split('\0').any(|entry| entry.starts_with(|tag: char| tag.is_ascii_lowercase() || tag == 'S')) {
        return Ok(Some("files git was told not to look at, whose changes no status shows"));
    }
    Ok(None)
}

/// Removes `clone`, unless it holds work nothing else has: a change not committed, a commit of no remote branch that
/// was not there when it was made, or a worktree of its own. What git can't say keeps it too.
pub(crate) async fn remove(git: &Git, clone: &Path) -> Result<(), String> {
    if clone.symlink_metadata().is_err() {
        return Ok(());
    }
    let kept = |why: String| format!("nothing was removed: {why}");
    if let Some(held) = unsaved(git, clone).await.map_err(kept)? {
        return Err(kept(format!("the clone has {held}")));
    }
    let worktrees = git.out_or_why(clone, &["worktree", "list", "--porcelain"]).await.map_err(kept)?;
    if worktrees.lines().filter(|line| line.starts_with("worktree ")).count() != 1 {
        return Err(kept("the clone has a worktree of its own".into()));
    }
    // `--all` holds HEAD and the stash too.
    let only_here = ["rev-list", "--max-count=1", "--all", "--not", "--remotes", &format!("--glob={START}")];
    if !git.out_or_why_within(clone, &only_here, READ_LIMIT).await.map_err(kept)?.is_empty() {
        return Err(kept("the clone has commits that were not pushed".into()));
    }
    // Renamed first, so a removal cut short leaves no half clone under the name.
    let mut gone = clone.as_os_str().to_owned();
    gone.push(format!("+{}", random_hex(8)));
    std::fs::rename(clone, &gone).map_err(|e| kept(e.to_string()))?;
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(gone)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_url_keeps_no_credential() {
        for (url, kept) in [
            ("https://x-access-token:secret@github.com/acme/webshop.git", "https://github.com/acme/webshop.git"),
            ("https://secret@github.com/acme/webshop.git", "https://github.com/acme/webshop.git"),
            ("HTTP://me:secret@example.invalid/a@b", "HTTP://example.invalid/a@b"),
            ("ssh://git:secret@github.com/acme/webshop.git", "ssh://git@github.com/acme/webshop.git"),
            ("ssh://git@github.com/acme/webshop.git", "ssh://git@github.com/acme/webshop.git"),
            ("git@github.com:acme/webshop.git", "git@github.com:acme/webshop.git"),
            ("https://github.com/acme/webshop.git", "https://github.com/acme/webshop.git"),
            ("/a/local/folder", "/a/local/folder"),
            ("https::https://secret@example.invalid/repo", "https::https://example.invalid/repo"),
            ("persistent-https::https://me:secret@example.invalid/repo", "persistent-https::https://example.invalid/repo"),
            ("ext::ssh -i key host %S repo", "ext::ssh -i key host %S repo"),
            ("https://[::1]/repo", "https://[::1]/repo"),
        ] {
            assert_eq!(without_credentials(url), kept, "{url}");
        }
    }

    #[test]
    fn the_sweep_leaves_an_old_clone_still_being_made() {
        let root = tempfile::tempdir().unwrap();
        let temp = root.path().join("wf-00000001-00000001+0123abcd");
        std::fs::create_dir(&temp).unwrap();
        let old = std::time::SystemTime::now() - 3 * CLONE_LIMIT;
        std::fs::File::open(&temp).unwrap().set_modified(old).unwrap();
        let making = Making::new(&temp);
        assert!(all(root.path()).is_empty());
        assert!(temp.exists(), "its clone or fetch may still be within its limit");
        drop(making);
        all(root.path());
        assert!(!temp.exists(), "once nothing makes it");
    }
}
