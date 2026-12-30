//! The lifecycle of a task, and what needs attention. It depends only on
//! git, the route records and one forge call per project.
//!
//! Lifecycle word, first rule that fits: `merged`, `abandoned` (PR closed,
//! not merged), `review` (PR open), `active` (commits ahead of the base, or
//! dirty), `empty`. Commits are counted against `origin/<base>` after a
//! fetch of that branch. Flags: `reclaim`, `unpushed`, `dirty`,
//! `preview-down`, `quiet`, `detached`, `no-github`; `reclaim` never with
//! `dirty` or `unpushed`.

use anyhow::Result;
use serde::Serialize;
use std::process::Command;

use crate::config::Paths;
use crate::forge::{self, PrState};
use crate::layout::{Project, Task};
use crate::ui;
use crate::{git, router, routes};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Merged,
    Abandoned,
    Review,
    Active,
    Empty,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Merged => "merged",
            State::Abandoned => "abandoned",
            State::Review => "review",
            State::Active => "active",
            State::Empty => "empty",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PrRef {
    pub number: u64,
    pub state: String,
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub url: String,
    pub up: bool,
}

/// One task, everything `ls`, `reap` and a page need. `format: 1`.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub project: String,
    pub task: String,
    pub worktree: String,
    pub branch: Option<String>,
    pub head: String,
    pub base: Option<String>,
    pub dirty: bool,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub unpushed: bool,
    pub state: State,
    pub pr: Option<PrRef>,
    pub flags: Vec<String>,
    pub preview: Option<Preview>,
    /// Days since the last commit on the branch.
    pub quiet_days: Option<u64>,
    /// Days since the worktree was added.
    pub age_days: Option<u64>,
    /// From the user's `annotate` command, when configured.
    pub annotation: Option<String>,
    /// A multiplexer plugin would fill this; nothing does in v1.
    pub agent: Option<String>,
    /// Put away by `reap`; `unreap`, or working on the task, takes it back.
    pub shelved: Option<Shelved>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shelved {
    /// Seconds since the epoch.
    pub since: u64,
    pub days: u64,
    pub reason: String,
    /// Which write of the marker this is; what `reap` checks it is still holding.
    #[serde(skip)]
    pub generation: String,
}

impl Shelved {
    pub fn of(paths: &Paths, project: &str, slug: &str) -> Option<Shelved> {
        crate::shelf::read(paths, project, slug).map(|m| Shelved {
            since: m.shelved_at,
            days: m.age_days(),
            reason: m.reason,
            generation: m.generation,
        })
    }
}

pub const QUIET_AFTER_DAYS: u64 = 14;

pub struct Options {
    pub fetch: bool,
    /// Run `[ls] annotate`; only a listing shows the note.
    pub annotate: bool,
    /// Days before a task with no commits is finished; `None` reads
    /// `[reap] empty_after` (default 0: at once).
    pub empty_after: Option<u64>,
}

pub fn scan(paths: &Paths, projects: &[Project], opts: &Options) -> Result<Vec<Row>> {
    let stacks = paths.stacks_dir();
    let empty_after = opts
        .empty_after
        .or(paths.user.reap.empty_after)
        .unwrap_or(0);
    let mut rows = Vec::new();
    for project in projects {
        let bare = project.bare();
        let has_origin = git::has_remote(&bare, "origin");
        let default =
            git::remote_default_branch(&bare).or_else(|| git::local_default_branch(&bare));
        // Every ref, pruned: "pushed" is judged against what origin has now.
        let mut stale = false;
        if opts.fetch && has_origin {
            if let Err(e) = git::run(&bare, &["fetch", "-q", "--prune", "origin"]) {
                ui::note(format!(
                    "{}: fetch failed, so nothing here is offered for reclaim ({e})",
                    project.name
                ));
                stale = true;
            }
        }
        let base = default.map(|d| {
            let remote = format!("origin/{d}");
            if has_origin && git::commit_exists(&bare, &remote) {
                remote
            } else {
                d
            }
        });
        let forge = forge::select(&paths.user, &project.main_dir())?;
        let (prs, forge_ok) = match forge.prs(&project.main_dir()) {
            Ok(prs) => (prs, forge.name() != "none"),
            Err(e) => {
                ui::note(format!(
                    "{}: {} unavailable ({e:#})",
                    project.name,
                    forge.name()
                ));
                (Vec::new(), false)
            }
        };
        for task in project.tasks()? {
            let mut row = row(
                paths,
                &task,
                &Scan {
                    base: base.as_deref(),
                    has_origin,
                    prs: &prs,
                    forge_ok,
                    stacks: &stacks,
                    empty_after,
                },
            )?;
            if stale {
                row.flags.retain(|f| f != "reclaim");
            }
            if opts.annotate {
                row.annotation = annotate(paths, &task);
            }
            rows.push(row);
        }
    }
    Ok(rows)
}

/// What every row of one project is judged against.
struct Scan<'a> {
    base: Option<&'a str>,
    has_origin: bool,
    prs: &'a [forge::Pr],
    forge_ok: bool,
    stacks: &'a std::path::Path,
    empty_after: u64,
}

fn row(paths: &Paths, task: &Task, scan: &Scan) -> Result<Row> {
    let Scan {
        base,
        has_origin,
        prs,
        forge_ok,
        stacks,
        empty_after,
    } = *scan;
    let bare = task.project.bare();
    let branch = git::head_branch(&task.dir);
    let head = git::probe(&task.dir, &["rev-parse", "HEAD"]).unwrap_or_default();
    // What git cannot tell us is never evidence that a task is finished: an
    // unreadable status is dirty, an uncountable branch is ahead.
    let dirty = git::is_dirty(&task.dir).unwrap_or(true);
    let counts = base.and_then(|b| git::ahead_behind(&task.dir, b));
    let ahead = counts.map(|c| c.0);
    // A finished PR is this task's when HEAD is its head, or is a commit of
    // its own that the PR went on from. A HEAD the base already has proves
    // nothing: a reused slug starts there.
    let own_commits = ahead.is_some_and(|a| a > 0);
    let pr = forge::find(prs, branch.as_deref(), &head, |p| {
        p.head_sha == head || (own_commits && git::is_ancestor(&bare, &head, &p.head_sha))
    });
    // unpushed: ahead of the remote branch when it has one, else ahead of the base
    let remote_branch = branch.clone().or_else(|| pr.map(|p| p.head_ref.clone()));
    // what a PR has, the forge has, even once its branch is deleted
    let in_pr =
        pr.is_some_and(|p| p.head_sha == head || git::is_ancestor(&bare, &head, &p.head_sha));
    let unpushed = !in_pr
        && match &remote_branch {
            Some(b) if has_origin && git::commit_exists(&bare, &format!("origin/{b}")) => {
                git::ahead_behind(&task.dir, &format!("origin/{b}"))
                    .map(|c| c.0 > 0)
                    .unwrap_or(true)
            }
            _ => ahead.is_none_or(|a| a > 0),
        };
    let state = classify(pr.map(|p| p.state), ahead, dirty);
    let quiet_days = git::probe(&task.dir, &["log", "-1", "--format=%ct"])
        .and_then(|t| t.trim().parse::<u64>().ok())
        .map(|t| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(t);
            now.saturating_sub(t) / 86_400
        });
    let preview = routes::read(stacks, &task.project.name, &task.slug).and_then(|r| {
        r.preview().map(|(host, port)| Preview {
            url: router::url(paths, host),
            up: routes::port_answers(*port),
        })
    });

    let mut flags = Vec::new();
    let age_days = age_days(&task.dir);
    // an empty task started a minute ago is not finished; one whose age
    // cannot be read is not old
    let reclaimable = match state {
        State::Merged | State::Abandoned => true,
        State::Empty => empty_after == 0 || age_days.is_some_and(|d| d >= empty_after),
        _ => false,
    };
    let asleep = crate::cmd::sleep::asleep(paths, task);
    if reclaimable && !dirty && !unpushed {
        flags.push("reclaim".to_string());
    }
    if unpushed {
        flags.push("unpushed".to_string());
    }
    if dirty {
        flags.push("dirty".to_string());
    }
    if asleep {
        // stopped by `sleep`, not broken: `up` (or `sh`, or `agent`) wakes it
        flags.push("asleep".to_string());
    } else if let Some(p) = &preview {
        if !p.up {
            flags.push("preview-down".to_string());
        }
    }
    if matches!(state, State::Active | State::Review) && quiet_days.unwrap_or(0) >= QUIET_AFTER_DAYS
    {
        flags.push("quiet".to_string());
    }
    if branch.is_none() {
        flags.push("detached".to_string());
    }
    if !forge_ok {
        flags.push("no-github".to_string());
    }
    Ok(Row {
        project: task.project.name.clone(),
        task: task.slug.clone(),
        worktree: task.dir.to_string_lossy().into_owned(),
        branch,
        head,
        base: base.map(str::to_string),
        dirty,
        ahead,
        behind: counts.map(|c| c.1),
        unpushed,
        state,
        pr: pr.map(|p| PrRef {
            number: p.number,
            state: match p.state {
                PrState::Open => "open",
                PrState::Merged => "merged",
                PrState::Closed => "closed",
            }
            .to_string(),
            url: p.url.clone(),
            title: p.title.clone(),
        }),
        flags,
        preview,
        quiet_days,
        age_days,
        annotation: None,
        agent: None,
        shelved: Shelved::of(paths, &task.project.name, &task.slug),
    })
}

/// Days since the worktree was added: the age of its `.git` file, which
/// `git worktree add` writes once.
fn age_days(worktree: &std::path::Path) -> Option<u64> {
    let made = std::fs::metadata(worktree.join(".git"))
        .and_then(|m| m.modified())
        .ok()?;
    let age = std::time::SystemTime::now().duration_since(made).ok()?;
    Some(age.as_secs() / 86_400)
}

/// The lifecycle word, first rule that fits. With no PR, a branch whose
/// commits could not be counted is `active`, not `empty`: `empty` is
/// reclaimable, and reclaiming deletes the branch.
fn classify(pr: Option<PrState>, ahead: Option<u32>, dirty: bool) -> State {
    match pr {
        Some(PrState::Merged) => State::Merged,
        Some(PrState::Closed) => State::Abandoned,
        Some(PrState::Open) => State::Review,
        None if ahead.is_none_or(|a| a > 0) || dirty => State::Active,
        None => State::Empty,
    }
}

/// `[ls] annotate = "<command>"`: one line of the user's own per task, run
/// with `DEV_PROJECT`/`DEV_SLUG`/`DEV_WORKTREE`. Where a user's own record of a task (a note, a ticket) shows up in `ls`.
fn annotate(paths: &Paths, task: &Task) -> Option<String> {
    let cmd = paths.user.ls.annotate.as_ref()?;
    let out = Command::new("sh")
        .args(["-c", cmd])
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir)
        .current_dir(&task.dir)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// `[reap] veto = "<command>"`: exit non-zero to keep a row, run with
/// `DEV_PROJECT`/`DEV_SLUG`/`DEV_WORKTREE` and the lifecycle word in
/// `DEV_LIFECYCLE` (not `DEV_STATE`: that is the state directory, and a veto
/// command that calls this tool must not move it). Where a user's own record
/// of unfinished business can hold a task back.
pub fn vetoed(paths: &Paths, row: &Row) -> Option<String> {
    let cmd = paths.user.reap.veto.as_ref()?;
    let out = match Command::new("sh")
        .args(["-c", cmd])
        .env("DEV_PROJECT", &row.project)
        .env("DEV_SLUG", &row.task)
        .env("DEV_WORKTREE", &row.worktree)
        .env("DEV_LIFECYCLE", row.state.word())
        .output()
    {
        Ok(out) => out,
        // a veto that cannot be asked has not said yes
        Err(e) => return Some(format!("could not run `{cmd}`: {e}")),
    };
    if out.status.success() {
        return None;
    }
    let why = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Some(if why.is_empty() {
        format!("vetoed by `{cmd}`")
    } else {
        why
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uncountable_branch_is_never_empty() {
        assert_eq!(classify(None, Some(0), false), State::Empty);
        assert_eq!(classify(None, Some(2), false), State::Active);
        assert_eq!(classify(None, Some(0), true), State::Active);
        assert_eq!(classify(None, None, false), State::Active);
        // a PR outranks the counts either way
        assert_eq!(classify(Some(PrState::Merged), None, false), State::Merged);
        assert_eq!(
            classify(Some(PrState::Closed), Some(3), true),
            State::Abandoned
        );
        assert_eq!(classify(Some(PrState::Open), Some(0), false), State::Review);
    }
}
