//! `init <url>`: lay a project out. Bare clone as `.bare`, a `.git` file
//! pointing at it, the remote's default branch checked out as `main/`, and
//! a fetch refspec so `origin/<branch>` exists (a bare clone sets none).
//! Nothing in the clone is trusted.

use anyhow::{anyhow, bail, Result};
use std::path::PathBuf;

use crate::cli::InitArgs;
use crate::config::Paths;
use crate::layout::{self, Project, RESERVED};
use crate::ui::{self, BIN};
use crate::{git, manifest};

pub fn run(paths: &Paths, args: InitArgs) -> Result<()> {
    let name = match args.name {
        Some(n) => {
            layout::validate_slug(&n)?;
            n
        }
        None => {
            let derived = derive_name(&args.url)?;
            if let Err(e) = layout::validate_slug(&derived) {
                bail!("{e}\n  derived from the URL; say --name <name>");
            }
            derived
        }
    };
    if RESERVED.contains(&name.as_str()) {
        bail!("{name} is reserved for the integration worktree; pick another --name");
    }
    let project = Project::at(&paths.root, &name);
    std::fs::create_dir_all(&paths.root)?;
    // Claimed here, so that a run which loses a race never reaches the
    // rollback and removes the winner's project.
    match std::fs::create_dir(&project.dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!(
            "{} already exists; pick another --name or move it aside",
            project.dir.display()
        ),
        Err(e) => return Err(e.into()),
    }
    // All or nothing: a half-laid-out project would be listed as one, and
    // would make the rerun refuse with "already exists".
    let (default, main_dir) = match lay_out(&project, &args.url) {
        Ok(done) => done,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&project.dir);
            return Err(e);
        }
    };

    println!("==> project ready");
    println!("    project   {name}");
    println!("    dir       {}", project.dir.display());
    println!("    main      {} ({default})", main_dir.display());
    println!("    next      {BIN} task {name} <slug>");
    if manifest::dev_dir(&main_dir).is_some() {
        ui::note(format!(
            "this project ships a {}/ directory; nothing in it runs until you review it \
             and run `{BIN} trust {name}`",
            manifest::DIR
        ));
    }
    Ok(())
}

/// Clone, fetch, check out; returns the default branch and the `main/` worktree.
fn lay_out(project: &Project, url: &str) -> Result<(String, PathBuf)> {
    let bare = project.bare();
    ui::step(format!("cloning {url} into {}", bare.display()));
    // From where the user stands, not from the root: a relative path is theirs.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    git::run_inherit(&cwd, &["clone", "--bare", url, &bare.to_string_lossy()])?;
    std::fs::write(project.dir.join(".git"), "gitdir: ./.bare\n")?;
    git::run(
        &bare,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    )?;
    git::run(&bare, &["fetch", "-q", "origin"])?;
    // Best effort: writes origin/HEAD so later lookups need no network.
    let _ = git::probe(&bare, &["remote", "set-head", "origin", "-a"]);

    let default = git::remote_default_branch(&bare)
        .or_else(|| git::local_default_branch(&bare))
        .ok_or_else(|| {
            anyhow!("could not tell the default branch of {url}; does the remote have any commits?")
        })?;
    if !git::commit_exists(&bare, &format!("refs/heads/{default}")) {
        bail!("{url} has no commits on {default} yet; push one and rerun");
    }
    // A bare clone copies every remote branch to a local one that nothing
    // keeps current, so `task <their-branch>` would check out the clone-day
    // copy. Only the default branch stays local.
    for branch in git::local_branches(&bare)? {
        if branch != default {
            git::run(&bare, &["branch", "-q", "-D", &branch])?;
        }
    }
    let main_dir = project.main_dir();
    ui::step(format!(
        "checking out {default} into {}",
        main_dir.display()
    ));
    git::run(
        &bare,
        &["worktree", "add", &main_dir.to_string_lossy(), &default],
    )?;
    let _ = git::probe(
        &main_dir,
        &[
            "branch",
            "--set-upstream-to",
            &format!("origin/{default}"),
            &default,
        ],
    );
    Ok((default, main_dir))
}

/// `https://host/org/repo.git`, `git@host:org/repo.git`, `/path/to/repo` -> `repo`
fn derive_name(url: &str) -> Result<String> {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next().unwrap_or(trimmed);
    let name = last.strip_suffix(".git").unwrap_or(last);
    if name.is_empty() {
        bail!("cannot derive a project name from {url}; say --name <name>");
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::derive_name;

    #[test]
    fn names_from_urls() {
        assert_eq!(
            derive_name("https://github.com/o/repo.git").unwrap(),
            "repo"
        );
        assert_eq!(derive_name("git@github.com:o/repo.git").unwrap(), "repo");
        assert_eq!(derive_name("/tmp/x/repo").unwrap(), "repo");
        assert_eq!(derive_name("https://github.com/o/repo/").unwrap(), "repo");
    }
}
