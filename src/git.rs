//! Thin `git` subprocess helpers. Everything the tool knows about a
//! repository comes through here, and nothing here knows about the layout.

use anyhow::{anyhow, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};

/// Run git in `dir`; stdout on success, stderr in the error otherwise.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        return Err(anyhow!(
            "git {} failed in {}: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Like `run`, but a non-zero exit is `None`: for questions, not actions.
pub fn probe(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Run with the terminal attached, for clones whose progress is worth seeing.
pub fn run_inherit(dir: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("git {} failed", args.join(" ")))
    }
}

/// The checked-out branch, or `None` when HEAD is detached.
pub fn head_branch(worktree: &Path) -> Option<String> {
    probe(worktree, &["symbolic-ref", "--short", "-q", "HEAD"])
}

pub fn head_short(worktree: &Path) -> Result<String> {
    run(worktree, &["rev-parse", "--short", "HEAD"])
}

/// Anything `git status` would show, untracked files included.
pub fn is_dirty(worktree: &Path) -> Result<bool> {
    Ok(!run(worktree, &["status", "--porcelain"])?.is_empty())
}

/// `(ahead, behind)` of HEAD against `base`, or `None` if `base` is unknown.
pub fn ahead_behind(worktree: &Path, base: &str) -> Option<(u32, u32)> {
    let out = probe(
        worktree,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{base}"),
        ],
    )?;
    let mut it = out.split_whitespace();
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Does `rev` name a commit in this repository?
pub fn commit_exists(repo: &Path, rev: &str) -> bool {
    probe(
        repo,
        &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")],
    )
    .is_some()
}

pub fn branch_exists(repo: &Path, name: &str) -> bool {
    probe(
        repo,
        &["show-ref", "--verify", "-q", &format!("refs/heads/{name}")],
    )
    .is_some()
}

pub fn local_branches(repo: &Path) -> Result<Vec<String>> {
    let out = run(
        repo,
        &["for-each-ref", "--format=%(refname:strip=2)", "refs/heads/"],
    )?;
    Ok(out.lines().map(str::to_string).collect())
}

/// Is `rev` an ancestor of (or equal to) `of`? `false` when either is unknown.
pub fn is_ancestor(repo: &Path, rev: &str, of: &str) -> bool {
    probe(repo, &["merge-base", "--is-ancestor", rev, of]).is_some()
}

pub fn has_remote(repo: &Path, name: &str) -> bool {
    probe(repo, &["remote", "get-url", name]).is_some()
}

/// The remote's default branch. First the `origin/HEAD` symbolic ref, then
/// `ls-remote --symref` because a bare clone writes no `origin/HEAD`, else
/// nothing (no remote, or a remote with no commits).
pub fn remote_default_branch(repo: &Path) -> Option<String> {
    if let Some(r) = probe(repo, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]) {
        if let Some(b) = r.strip_prefix("refs/remotes/origin/") {
            return Some(b.to_string());
        }
    }
    let out = probe(repo, &["ls-remote", "--symref", "origin", "HEAD"])?;
    out.lines().find_map(|line| {
        let rest = line.strip_prefix("ref: ")?;
        let (target, _) = rest.split_once('\t')?;
        target.strip_prefix("refs/heads/").map(str::to_string)
    })
}

/// The repository's own HEAD branch: what to start from when there is no
/// remote to ask.
pub fn local_default_branch(repo: &Path) -> Option<String> {
    probe(repo, &["symbolic-ref", "--short", "-q", "HEAD"])
}

/// The first seven characters of a sha, for messages.
pub fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// Write `data` as a blob into `repo`'s object store; its id.
pub fn hash_object(repo: &Path, data: &[u8]) -> Result<String> {
    with_stdin(repo, &["hash-object", "-w", "--stdin"], data)
}

/// Write a tree from `git mktree` input; its id.
pub fn mktree(repo: &Path, listing: &str) -> Result<String> {
    with_stdin(repo, &["mktree"], listing.as_bytes())
}

fn with_stdin(dir: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    use std::io::Write;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    child
        .stdin
        .take()
        .context("git stdin")?
        .write_all(input)
        .with_context(|| format!("writing to git {}", args.join(" ")))?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(anyhow!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}
