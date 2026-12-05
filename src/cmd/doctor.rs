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
    /// The containers, and the directory they were started from: gone when
    /// this was found, and looked at again before anything is removed.
    Containers {
        ids: Vec<String>,
        dir: String,
    },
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
            .filter_map(|f| std::fs::symlink_metadata(worktree.join(file_name(f))).ok())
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

/// `capture` for a whole section's scan: a runtime that would not answer
/// is a finding of its own, since "nothing found" would be a claim this
/// cannot make.
fn scan(runtime: &Runtime, args: &[&str], what: &str, out: &mut Vec<Finding>) -> Option<String> {
    let failed = match runtime.cmd().args(args).output() {
        Ok(o) if o.status.success() => {
            return Some(String::from_utf8_lossy(&o.stdout).into_owned())
        }
        Ok(o) => String::from_utf8_lossy(&o.stderr)
            .lines()
            .next()
            .unwrap_or("it failed")
            .trim()
            .to_string(),
        Err(e) => e.to_string(),
    };
    out.push(Finding {
        section: "not checked: the runtime did not answer",
        subject: what.to_string(),
        detail: failed,
        fix: None,
    });
    None
}

/// Containers whose compose project was started with one of this tool's
/// generated overrides, and whose working directory no longer exists. The
/// override's path is the evidence that the stack is ours; a compose
/// project that merely has a similar name is never touched.
fn orphan_stacks(paths: &Paths, runtime: &Runtime, out: &mut Vec<Finding>) {
    let Some(ids) = scan(
        runtime,
        &[
            "ps",
            "-a",
            "-q",
            "--filter",
            "label=com.docker.compose.project",
        ],
        "stacks",
        out,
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
    let Some(text) = scan(runtime, &args, "stacks", out) else {
        return;
    };
    // a stack is this tool's when one of its compose files is an override
    // this tool generated: a path under <state>/tasks, component by
    // component, not any path that happens to contain that text
    let ours = paths.state.join("tasks");
    let generated = |files: &str| {
        files
            .split(',')
            .any(|f| Path::new(f.trim()).starts_with(&ours))
    };
    let mut by_project: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(4, '|');
        let (Some(id), Some(project), Some(dir), Some(files)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if dir.is_empty() || !generated(files) || Path::new(dir).exists() {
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
                "{} container{}, started from {}",
                ids.len(),
                if ids.len() == 1 { "" } else { "s" },
                dir
            ),
            fix: Some((
                "remove the containers (volumes are listed on their own)".to_string(),
                Fix::Containers { ids, dir },
            )),
        });
    }
}

fn images(runtime: &Runtime, out: &mut Vec<Finding>) {
    let Some(text) = scan(
        runtime,
        &["image", "ls", "-q", "--filter", "dangling=true"],
        "images",
        out,
    ) else {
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
    let Some(text) = scan(
        runtime,
        &["volume", "ls", "-q", "--filter", "dangling=true"],
        "volumes",
        out,
    ) else {
        return;
    };
    // a named volume is somebody's, whatever its name looks like; only one
    // the runtime itself says is anonymous is listed
    let anonymous: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|n| !n.is_empty() && is_anonymous(runtime, n))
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

/// Whether the runtime records this volume as anonymous: podman's
/// `Anonymous` field, or the label Docker puts on one. No evidence is "no".
fn is_anonymous(runtime: &Runtime, name: &str) -> bool {
    let Some(text) = capture(
        runtime,
        &["volume", "inspect", "--format", "{{json .}}", name],
    ) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return false;
    };
    v.get("Anonymous").and_then(|a| a.as_bool()) == Some(true)
        || v.get("Labels")
            .and_then(|l| l.as_object())
            .is_some_and(|l| l.contains_key("com.docker.volume.anonymous"))
}

/// A path as git printed it: the bytes of the name, not a reading of them.
fn file_name(bytes: &[u8]) -> &Path {
    use std::os::unix::ffi::OsStrExt;
    Path::new(std::ffi::OsStr::from_bytes(bytes))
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
            // found with no worktree; an `up` since then has written this
            // record again, and removing it would take the task's route
            if layout::project(&paths.root, &project)
                .and_then(|p| p.task(&slug))
                .is_some()
            {
                return Ok(format!(
                    "{project}/{slug} is back; its record was left alone"
                ));
            }
            routes::remove(&paths.stacks_dir(), &project, &slug)?;
            router::publish(paths)?;
            Ok("record removed".to_string())
        }
        Fix::Containers { ids, dir } => {
            // found with its worktree gone; a worktree put back since then
            // has its stack back too, and `rm -f` would stop it
            if Path::new(&dir).exists() {
                return Ok(format!("{dir} is back; its containers were left alone"));
            }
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

/// What a file was when it was listed: enough to tell it has not been
/// written since.
/// What a file was when it was listed: its contents, as a digest (a
/// link's target for a link). The same before the archive is made and
/// before the file is removed means the archive holds what is removed; a
/// size and a time alone would pass an edit that kept both.
fn fingerprint(path: &Path) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    let mut hash = Sha256::new();
    if meta.file_type().is_symlink() {
        hash.update(b"link\0");
        hash.update(std::fs::read_link(path).ok()?.as_os_str().as_bytes());
    } else {
        let mut file = std::fs::File::open(path).ok()?;
        std::io::copy(&mut file, &mut hash).ok()?;
    }
    Some(hash.finalize().to_vec())
}

fn size_of(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Archive a worktree's untracked files, check the archive holds them, and
/// only then remove them. The list is taken once and both steps use it, so
/// a file that appears in between is neither archived nor removed; and each
/// file is removed only if it is still what it was before the archive was
/// made, so one written since stays where it is.
fn salvage(paths: &Paths, worktree: &Path, key: &str) -> Result<String> {
    let list = untracked(worktree).context("listing untracked files")?;
    let files: Vec<&[u8]> = list.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
    if files.is_empty() {
        return Ok("nothing left to archive".to_string());
    }
    // the list approved at the scan may not be this one
    let before: Vec<_> = files
        .iter()
        .map(|f| fingerprint(&worktree.join(file_name(f))))
        .collect();
    let size: u64 = files
        .iter()
        .map(|f| size_of(&worktree.join(file_name(f))))
        .sum();
    if size > SALVAGE_LIMIT {
        bail!(
            "the untracked files are {} now, over the {} this archives; nothing was removed",
            human(size),
            human(SALVAGE_LIMIT)
        );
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
    // a name of its own, claimed before tar writes to it: an earlier
    // archive of the same task may be the only copy of what it holds
    let mut archive = None;
    for n in 0..1000 {
        let name = match n {
            0 => format!("{key}.{stamp}.tar.gz"),
            n => format!("{key}.{stamp}-{n}.tar.gz"),
        };
        let path = dir.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => {
                archive = Some(path);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }
    let archive = archive.context("no free name for the archive")?;
    // the list goes in a file, not down a pipe: tar reports as it reads,
    // and a pipe each side is waiting on the other to drain never ends
    let names = archive.with_extension("list");
    std::fs::write(&names, &list).with_context(|| format!("writing {}", names.display()))?;
    let out = Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(worktree)
        .arg("--null")
        .arg("-T")
        .arg(&names)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("running tar");
    let _ = std::fs::remove_file(&names);
    let out = out?;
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
    let mut changed = Vec::new();
    for (file, was) in files.iter().zip(&before) {
        let path = worktree.join(file_name(file));
        // written after it was listed: the archive holds an older file, and
        // removing this one would lose what was written
        if was.is_none() || fingerprint(&path) != *was {
            changed.push(path.display().to_string());
            continue;
        }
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
    if !changed.is_empty() {
        bail!(
            "{} of {} files changed while they were being archived and were left in place \
             ({}); the rest are in {} and removed",
            changed.len(),
            files.len(),
            changed.join(", "),
            archive.display()
        );
    }
    Ok(format!(
        "{} file{} archived to {} and removed; `{BIN} reap` takes the task now",
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        archive.display()
    ))
}
