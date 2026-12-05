//! `doctor [--fix [--yes]]`: a sweep for what `reap` does not take. `reap`
//! puts away finished tasks that are clean; this looks for the rest of
//! what a machine accumulates:
//!
//! - **stale**: work with no pull request that nobody has touched in
//!   `[doctor] quiet_days` (14). Reported, never fixed: only its owner knows.
//! - **stray files**: a finished task that `reap` skips because of
//!   untracked files. The fix archives them into the state directory, then
//!   removes them, so the next `reap` takes the task.
//! - **routes**: a route record whose worktree is gone.
//! - **stacks**: containers this tool started whose worktree is gone.
//! - **images**, **volumes**: dangling images, and anonymous volumes
//!   nothing uses.
//! - **branches**: a local branch with no worktree whose commits a merged
//!   pull request already has.
//! - **checks**: the user's own, `[doctor] checks = ["cmd", …]`, run after
//!   the sweep. A non-zero exit is a finding and the first line it prints
//!   is the message. That is where a machine's own health checks attach.
//!
//! Without `--fix` nothing changes. With it, each fixable finding is asked
//! about (`--yes` answers for all). Exit status 1 when findings remain.

use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::cli::DoctorArgs;
use crate::config::Paths;
use crate::forge::PrState;
use crate::layout::{self, Project};
use crate::lifecycle::{self, Row, State};
use crate::runtime::Runtime;
use crate::ui::{self, BIN};
use crate::{forge, git, router, routes};

/// Stray files larger than this in total are left for a person to look at.
const SALVAGE_LIMIT: u64 = 50 * 1024 * 1024;

enum Fix {
    /// Archive a finished task's untracked files, then remove them.
    Salvage {
        worktree: PathBuf,
        key: String,
    },
    Route {
        project: String,
        slug: String,
    },
    Containers(Vec<String>),
    Images,
    Volumes(Vec<String>),
    Branch {
        project: Project,
        branch: String,
        tip: String,
    },
}

struct Finding {
    section: &'static str,
    subject: String,
    detail: String,
    /// What `--fix` would do, in words, and how.
    fix: Option<(String, Fix)>,
}

pub fn run(paths: &Paths, args: DoctorArgs) -> Result<()> {
    let projects = layout::projects(&paths.root)?;
    let rows = lifecycle::scan(
        paths,
        &projects,
        &lifecycle::Options {
            fetch: !args.no_fetch,
            annotate: false,
            empty_after: None,
        },
    )?;
    let mut findings = Vec::new();
    stale(paths, &rows, &mut findings);
    stray(paths, &rows, &mut findings);
    orphan_routes(paths, &mut findings);
    match crate::runtime::detect(&paths.user.runtime) {
        Ok(runtime) => {
            orphan_stacks(paths, &runtime, &mut findings);
            images(&runtime, &mut findings);
            volumes(&runtime, &mut findings);
        }
        Err(_) => ui::note("no container runtime: stacks, images and volumes were not checked"),
    }
    for project in &projects {
        merged_branches(paths, project, &mut findings);
    }
    checks(paths, &mut findings);

    let finished = rows
        .iter()
        .filter(|r| r.shelved.is_none() && r.flags.iter().any(|f| f == "reclaim"))
        .count();

    let mut section = "";
    let mut left = 0;
    for finding in findings {
        if finding.section != section {
            section = finding.section;
            ui::step(section);
        }
        println!("{}  {}", finding.subject, finding.detail);
        let Some((what, fix)) = finding.fix else {
            left += 1;
            continue;
        };
        if !args.fix {
            ui::note(format!("--fix: {what}"));
            left += 1;
            continue;
        }
        if !args.yes && !confirm(&what)? {
            ui::note("left as it is");
            left += 1;
            continue;
        }
        match apply(paths, fix) {
            Ok(done) => ui::note(done),
            Err(e) => {
                ui::note(format!("not fixed: {e:#}"));
                left += 1;
            }
        }
    }
    if finished > 0 {
        ui::step(format!(
            "{finished} finished task{} `{BIN} reap` would put away",
            if finished == 1 { "" } else { "s" }
        ));
    }
    if left == 0 {
        ui::step("nothing else to report");
        return Ok(());
    }
    bail!(
        "{left} finding{} left{}",
        if left == 1 { "" } else { "s" },
        if args.fix {
            ""
        } else {
            "; `--fix` acts on the ones it can"
        }
    )
}

fn confirm(what: &str) -> Result<bool> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        bail!("say --yes to fix without a terminal");
    }
    eprint!("    {what}? [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn stale(paths: &Paths, rows: &[Row], out: &mut Vec<Finding>) {
    let quiet = paths
        .user
        .doctor
        .quiet_days
        .unwrap_or(lifecycle::QUIET_AFTER_DAYS);
    for row in rows {
        let days = row.quiet_days.unwrap_or(0);
        if row.state == State::Active && row.shelved.is_none() && days >= quiet {
            out.push(Finding {
                section: "stale: work with no pull request, untouched",
                subject: format!("{}/{}", row.project, row.task),
                detail: format!(
                    "no commit for {days} days{}{}",
                    if row.dirty { ", uncommitted edits" } else { "" },
                    if row.unpushed {
                        ", commits that exist only here"
                    } else {
                        ""
                    }
                ),
                fix: None,
            });
        }
    }
}

/// The untracked files of a worktree (ignored ones are the project's to
/// regenerate and are not listed), NUL-separated as git prints them.
fn untracked(worktree: &Path) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn stray(paths: &Paths, rows: &[Row], out: &mut Vec<Finding>) {
    for row in rows {
        let finished = matches!(row.state, State::Merged | State::Abandoned);
        if !finished || !row.dirty || row.unpushed {
            continue;
        }
        let worktree = PathBuf::from(&row.worktree);
        // edits to tracked files are work, not litter
        let tracked = git::probe(&worktree, &["status", "--porcelain", "-uno"]);
        if tracked.as_deref() != Some("") {
            continue;
        }
        let Some(list) = untracked(&worktree) else {
            continue;
        };
        let files: Vec<&[u8]> = list.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
        if files.is_empty() {
            continue;
        }
        let size: u64 = files
            .iter()
            .filter_map(|f| {
                std::fs::symlink_metadata(worktree.join(String::from_utf8_lossy(f).as_ref())).ok()
            })
            .map(|m| m.len())
            .sum();
        let detail = format!(
            "{}; {} untracked file{} ({}) keep `{BIN} reap` from taking it",
            row.state.word(),
            files.len(),
            if files.len() == 1 { "" } else { "s" },
            human(size)
        );
        let key = format!("{}--{}", row.project, row.task);
        let fix = if size > SALVAGE_LIMIT {
            None
        } else if let Some(why) = lifecycle::vetoed(paths, row) {
            ui::note(format!("{}/{} kept: {why}", row.project, row.task));
            None
        } else {
            Some((
                format!(
                    "archive them under {} and remove them",
                    salvage_dir(paths).display()
                ),
                Fix::Salvage { worktree, key },
            ))
        };
        out.push(Finding {
            section: "stray files: finished tasks reap will not take",
            subject: format!("{}/{}", row.project, row.task),
            detail,
            fix,
        });
    }
}

fn salvage_dir(paths: &Paths) -> PathBuf {
    paths.state.join("salvage")
}

fn human(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MB", b as f64 / 1_048_576.0),
        b if b >= 1024 => format!("{} KB", b / 1024),
        b => format!("{b} B"),
    }
}

fn orphan_routes(paths: &Paths, out: &mut Vec<Finding>) {
    for record in routes::list(&paths.stacks_dir()) {
        let gone = layout::project(&paths.root, &record.project)
            .and_then(|p| p.task(&record.slug))
            .is_none();
        if gone {
            out.push(Finding {
                section: "routes: records with no worktree",
                subject: format!("{}/{}", record.project, record.slug),
                detail: record
                    .entries
                    .iter()
                    .map(|(host, port)| format!("{host} -> :{port}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                fix: Some((
                    "remove the record and republish".to_string(),
                    Fix::Route {
                        project: record.project.clone(),
                        slug: record.slug.clone(),
                    },
                )),
            });
        }
    }
}

fn capture(runtime: &Runtime, args: &[&str]) -> Option<String> {
    let out = runtime.cmd().args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Containers whose compose project was started with one of this tool's
/// generated overrides, and whose working directory no longer exists. The
/// override's path is the evidence that the stack is ours; a compose
/// project that merely has a similar name is never touched.
fn orphan_stacks(paths: &Paths, runtime: &Runtime, out: &mut Vec<Finding>) {
    let Some(ids) = capture(
        runtime,
        &[
            "ps",
            "-a",
            "-q",
            "--filter",
            "label=com.docker.compose.project",
        ],
    ) else {
        return;
    };
    let ids: Vec<&str> = ids.lines().filter(|l| !l.trim().is_empty()).collect();
    if ids.is_empty() {
        return;
    }
    const FORMAT: &str = "{{.ID}}|{{index .Config.Labels \"com.docker.compose.project\"}}|\
                          {{index .Config.Labels \"com.docker.compose.project.working_dir\"}}|\
                          {{index .Config.Labels \"com.docker.compose.project.config_files\"}}";
    let mut args = vec!["inspect", "-f", FORMAT];
    args.extend(ids.iter().copied());
    let Some(text) = capture(runtime, &args) else {
        return;
    };
    let ours = paths.state.join("tasks");
    let ours = ours.to_string_lossy();
    let mut by_project: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(4, '|');
        let (Some(id), Some(project), Some(dir), Some(files)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if dir.is_empty() || !files.contains(ours.as_ref()) || Path::new(dir).exists() {
            continue;
        }
        let entry = by_project
            .entry(project.to_string())
            .or_insert_with(|| (dir.to_string(), Vec::new()));
        entry.1.push(id.to_string());
    }
    for (project, (dir, ids)) in by_project {
        out.push(Finding {
            section: "stacks: containers whose worktree is gone",
            subject: project,
            detail: format!(
                "{} container{}, started from {dir}",
                ids.len(),
                if ids.len() == 1 { "" } else { "s" }
            ),
            fix: Some((
                "remove the containers (volumes are listed on their own)".to_string(),
                Fix::Containers(ids),
            )),
        });
    }
}

fn images(runtime: &Runtime, out: &mut Vec<Finding>) {
    let Some(text) = capture(runtime, &["image", "ls", "-q", "--filter", "dangling=true"]) else {
        return;
    };
    let n = text.lines().filter(|l| !l.trim().is_empty()).count();
    if n > 0 {
        out.push(Finding {
            section: "images: dangling",
            subject: format!("{n} image{}", if n == 1 { "" } else { "s" }),
            detail: "untagged layers no container uses".to_string(),
            fix: Some(("prune them".to_string(), Fix::Images)),
        });
    }
}

fn volumes(runtime: &Runtime, out: &mut Vec<Finding>) {
    let Some(text) = capture(
        runtime,
        &["volume", "ls", "-q", "--filter", "dangling=true"],
    ) else {
        return;
    };
    // an anonymous volume's name is 64 hex digits; a named one is somebody's
    let anonymous: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|n| n.len() == 64 && n.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect();
    if !anonymous.is_empty() {
        let n = anonymous.len();
        out.push(Finding {
            section: "volumes: anonymous, unused",
            subject: format!("{n} volume{}", if n == 1 { "" } else { "s" }),
            detail: "no container mounts them and nothing names them".to_string(),
            fix: Some(("remove them".to_string(), Fix::Volumes(anonymous))),
        });
    }
}

/// Local branches with no worktree whose tip a merged pull request has.
fn merged_branches(paths: &Paths, project: &Project, out: &mut Vec<Finding>) {
    let bare = project.bare();
    let Ok(branches) = git::local_branches(&bare) else {
        return;
    };
    let default = git::remote_default_branch(&bare).or_else(|| git::local_default_branch(&bare));
    let held: BTreeSet<String> = git::run(&bare, &["worktree", "list", "--porcelain"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("branch refs/heads/"))
        .map(str::to_string)
        .collect();
    let candidates: Vec<String> = branches
        .into_iter()
        .filter(|b| Some(b) != default.as_ref() && !held.contains(b))
        .collect();
    if candidates.is_empty() {
        return;
    }
    let Ok(forge) = forge::select(&paths.user, &project.main_dir()) else {
        return;
    };
    let Ok(prs) = forge.prs(&project.main_dir()) else {
        return;
    };
    for branch in candidates {
        let Some(tip) = git::probe(&bare, &["rev-parse", &format!("refs/heads/{branch}")]) else {
            continue;
        };
        let covered = prs.iter().find(|p| {
            p.state == PrState::Merged
                && !p.fork
                && p.head_ref == branch
                && (p.head_sha == tip || git::is_ancestor(&bare, &tip, &p.head_sha))
        });
        if let Some(pr) = covered {
            out.push(Finding {
                section: "branches: merged, with no worktree",
                subject: format!("{}/{branch}", project.name),
                detail: format!("#{} is merged and has its commits", pr.number),
                fix: Some((
                    "delete the local branch".to_string(),
                    Fix::Branch {
                        project: project.clone(),
                        branch,
                        tip,
                    },
                )),
            });
        }
    }
}

/// `[doctor] checks`: the user's own. Nothing here knows what they look at.
fn checks(paths: &Paths, out: &mut Vec<Finding>) {
    for cmd in &paths.user.doctor.checks {
        let result = Command::new("sh")
            .args(["-c", cmd])
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output();
        let detail = match result {
            Ok(o) if o.status.success() => continue,
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stdout);
                match text.lines().map(str::trim).find(|l| !l.is_empty()) {
                    Some(line) => line.to_string(),
                    None => match o.status.code() {
                        Some(rc) => format!("exited {rc} and said nothing"),
                        None => "was killed by a signal".to_string(),
                    },
                }
            }
            Err(e) => format!("could not be run: {e}"),
        };
        out.push(Finding {
            section: "checks: your own ([doctor] checks)",
            subject: cmd.clone(),
            detail,
            fix: None,
        });
    }
}

fn run_ok(mut cmd: Command, what: &str) -> Result<()> {
    let out = cmd.output().with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn apply(paths: &Paths, fix: Fix) -> Result<String> {
    match fix {
        Fix::Salvage { worktree, key } => salvage(paths, &worktree, &key),
        Fix::Route { project, slug } => {
            routes::remove(&paths.stacks_dir(), &project, &slug)?;
            router::publish(paths)?;
            Ok("record removed".to_string())
        }
        Fix::Containers(ids) => {
            let runtime = crate::runtime::detect(&paths.user.runtime)?;
            let mut cmd = runtime.cmd();
            cmd.args(["rm", "-f"]).args(&ids);
            run_ok(cmd, "rm")?;
            Ok(format!("{} removed", ids.len()))
        }
        Fix::Images => {
            let runtime = crate::runtime::detect(&paths.user.runtime)?;
            let mut cmd = runtime.cmd();
            cmd.args(["image", "prune", "-f"]);
            run_ok(cmd, "image prune")?;
            Ok("pruned".to_string())
        }
        Fix::Volumes(names) => {
            let runtime = crate::runtime::detect(&paths.user.runtime)?;
            let mut cmd = runtime.cmd();
            cmd.args(["volume", "rm"]).args(&names);
            run_ok(cmd, "volume rm")?;
            Ok(format!("{} removed", names.len()))
        }
        Fix::Branch {
            project,
            branch,
            tip,
        } => {
            super::reap::delete_branch(&project, &branch, &tip)?;
            Ok(format!("branch {branch} deleted"))
        }
    }
}

/// Archive a worktree's untracked files, check the archive holds them, and
/// only then remove them. The list is taken once and both steps use it, so
/// a file that appears in between is neither archived nor removed.
fn salvage(paths: &Paths, worktree: &Path, key: &str) -> Result<String> {
    let list = untracked(worktree).context("listing untracked files")?;
    let files: Vec<&[u8]> = list.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
    if files.is_empty() {
        return Ok("nothing left to archive".to_string());
    }
    let dir = salvage_dir(paths);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let archive = dir.join(format!("{key}.{stamp}.tar.gz"));
    let mut child = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(worktree)
        .args(["--null", "-T", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running tar")?;
    child
        .stdin
        .take()
        .context("tar stdin")?
        .write_all(&list)
        .context("handing tar the list")?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&archive);
        bail!("tar: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let listed = Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .context("reading the archive back")?;
    let held = String::from_utf8_lossy(&listed.stdout).lines().count();
    if !listed.status.success() || held < files.len() {
        bail!(
            "the archive {} holds {held} of {} files; nothing was removed",
            archive.display(),
            files.len()
        );
    }
    for file in &files {
        let path = worktree.join(String::from_utf8_lossy(file).as_ref());
        std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        // directories that held nothing else go too; a non-empty one stays
        let mut parent = path.parent();
        while let Some(dir) = parent {
            if dir == worktree || std::fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    Ok(format!(
        "{} file{} archived to {} and removed; `{BIN} reap` takes the task now",
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        archive.display()
    ))
}
