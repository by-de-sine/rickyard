//! `init <url>`: lay a project out. Bare clone as `.bare`, a `.git` file
//! pointing at it, the remote's default branch checked out as `main/`, and
//! a fetch refspec so `origin/<branch>` exists (a bare clone sets none).
//! Nothing in the clone is trusted.
//!
//! `init <name>`: the same layout for a project that does not exist yet. A
//! bare word (no `/` or `:`, and no such path on disk) is a new project:
//! one commit on `main`, then, unless told otherwise, a GitHub repository
//! created through `gh` and the commit pushed to it. A remote that cannot
//! be made leaves the finished local project behind and says what is left.

use anyhow::{anyhow, bail, Result};
use std::path::PathBuf;

use crate::cli::InitArgs;
use crate::config::Paths;
use crate::layout::{self, Project, RESERVED};
use crate::ui::{self, BIN};
use crate::{forge, git, manifest};

pub fn run(paths: &Paths, args: InitArgs) -> Result<()> {
    if is_new_name(&args.source) {
        return create(paths, args);
    }
    let extra = [
        args.owner.is_some(),
        args.public,
        args.private,
        args.no_remote,
        args.remote.is_some(),
    ];
    if extra.iter().any(|x| *x) {
        bail!(
            "--owner, --public, --private, --no-remote and --remote are for a new project; \
             {} is a clone",
            args.source
        );
    }
    let url = args.source.clone();
    let name = match args.name {
        Some(n) => {
            layout::validate_slug(&n)?;
            n
        }
        None => {
            let derived = derive_name(&url)?;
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
    let (default, main_dir) = match lay_out(&project, &url) {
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

/// A word that names a project to create, not somewhere to clone from.
fn is_new_name(source: &str) -> bool {
    !source.contains(['/', ':']) && !std::path::Path::new(source).exists()
}

/// A new project: a repository of one commit, laid out like any other, and
/// by default a GitHub repository to push it to.
fn create(paths: &Paths, args: InitArgs) -> Result<()> {
    if let Some(n) = &args.name {
        if *n != args.source {
            bail!("a new project is named by its argument; drop --name {n}");
        }
    }
    let name = args.source.clone();
    layout::validate_slug(&name)?;
    if RESERVED.contains(&name.as_str()) {
        bail!("{name} is reserved for the integration worktree; pick another name");
    }
    let project = Project::at(&paths.root, &name);
    std::fs::create_dir_all(&paths.root)?;
    match std::fs::create_dir(&project.dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!(
            "{} already exists; `{BIN} task {name} <slug>` works in a project, \
             or `{BIN} init <url>` clones one that exists",
            project.dir.display()
        ),
        Err(e) => return Err(e.into()),
    }
    ui::step(format!("creating {}", project.dir.display()));
    let main_dir = match seed(&project) {
        Ok(dir) => dir,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&project.dir);
            return Err(e);
        }
    };
    ui::step(format!("{name} ready: {} on main", main_dir.display()));

    let left = publish(paths, &project, &name, &args);
    println!("==> project ready");
    println!("    project   {name}");
    println!("    dir       {}", project.dir.display());
    println!("    main      {} (main)", main_dir.display());
    for line in &left {
        println!("    left      {line}");
    }
    println!("    next      {BIN} task {name} <slug>");
    Ok(())
}

/// The bare repository and its one commit, by plumbing, so no git version
/// has to know `worktree add --orphan`, then `main/` checked out from it.
fn seed(project: &Project) -> Result<PathBuf> {
    let bare = project.bare();
    let name = &project.name;
    git::run(
        &project.dir,
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            ".bare",
        ],
    )?;
    std::fs::write(project.dir.join(".git"), "gitdir: ./.bare\n")?;
    // What `up` and a stack write beside the code are not source.
    let readme = git::hash_object(&bare, format!("# {name}\n").as_bytes())?;
    let ignore = git::hash_object(
        &bare,
        b"# what the stack writes beside the code (rickyard logs)\n/log/\n",
    )?;
    let tree = git::mktree(
        &bare,
        &format!("100644 blob {ignore}\t.gitignore\n100644 blob {readme}\tREADME.md\n"),
    )?;
    let commit = git::run(
        &bare,
        &["commit-tree", &tree, "-m", &format!("Initialize {name}")],
    )
    .map_err(|e| anyhow!("{e}\n  git needs user.name and user.email to make the first commit"))?;
    git::run(&bare, &["update-ref", "refs/heads/main", &commit])?;
    let main_dir = project.main_dir();
    git::run(
        &bare,
        &["worktree", "add", &main_dir.to_string_lossy(), "main"],
    )?;
    Ok(main_dir)
}

/// Give the new project somewhere to push, and push. Returns what is left to
/// do by hand; a failure here never undoes the local project.
fn publish(paths: &Paths, project: &Project, name: &str, args: &InitArgs) -> Vec<String> {
    let bare = project.bare();
    let main_dir = project.main_dir();
    // two lines, the second a comment: pasted, nothing on them is a syntax error
    let retry = |url: &str| {
        format!(
            "git -C '{}' push -u origin main\n    # origin is {url}",
            main_dir.display()
        )
    };
    let url = if args.no_remote {
        ui::note(
            "no remote (--no-remote): the layout is complete, the branch has nowhere to go yet",
        );
        return vec![format!(
            "a remote: git -C '{}' remote add origin <url> && git -C '{}' push -u origin main",
            main_dir.display(),
            main_dir.display()
        )];
    } else if let Some(url) = &args.remote {
        // a path is the caller's, from where they stand; the push runs in main/
        if std::path::Path::new(url).exists() {
            std::path::absolute(url)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| url.clone())
        } else {
            url.clone()
        }
    } else {
        let choice =
            std::env::var("DEV_FORGE").unwrap_or_else(|_| paths.user.forge.provider().to_string());
        if choice == "none" {
            ui::note("forge = none: no repository created; the layout is complete");
            return vec![format!(
                "a remote: git -C '{}' remote add origin <url> && git -C '{}' push -u origin main",
                main_dir.display(),
                main_dir.display()
            )];
        }
        let created = forge::Gh::from_config(&paths.user).and_then(|gh| {
            forge::create_github_repo(&gh, args.owner.as_deref(), name, args.public, &main_dir)
        });
        match created {
            Ok(url) => {
                ui::step(format!(
                    "created {url} ({})",
                    if args.public { "public" } else { "private" }
                ));
                url
            }
            Err(e) => {
                ui::note(format!("remote: SKIPPED: {e:#}"));
                return vec![
                    format!(
                        "create the repository, then: git -C '{}' remote add origin <url>",
                        main_dir.display()
                    ),
                    format!("git -C '{}' push -u origin main", main_dir.display()),
                ];
            }
        }
    };
    // `remote add` writes the fetch refspec a bare clone would have left out
    if let Err(e) = git::run(&bare, &["remote", "add", "origin", &url]) {
        ui::note(format!("remote: could not add origin ({e:#})"));
        // origin is not registered, so a push alone has nowhere to go
        return vec![
            format!("git -C '{}' remote add origin '{url}'", main_dir.display()),
            retry(&url),
        ];
    }
    match git::run(&main_dir, &["push", "--quiet", "-u", "origin", "main"]) {
        Ok(_) => {
            let _ = git::probe(&bare, &["remote", "set-head", "origin", "--auto"]);
            ui::step(format!("pushed main to {url}"));
            Vec::new()
        }
        Err(e) => {
            ui::note(format!("push: FAILED: {e:#}"));
            vec![retry(&url)]
        }
    }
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
    use super::{derive_name, is_new_name};

    #[test]
    fn a_bare_word_is_a_new_project_and_anything_else_a_clone() {
        assert!(is_new_name("brand-new-thing-nobody-has"));
        assert!(!is_new_name("https://github.com/o/r.git"));
        assert!(!is_new_name("git@github.com:o/r.git"));
        assert!(!is_new_name("./r"));
        assert!(!is_new_name("/tmp"));
        // a word that is also a directory here is a path to clone
        assert!(!is_new_name("src"));
    }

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
