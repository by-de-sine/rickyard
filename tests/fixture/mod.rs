//! The selftest fixture: a throwaway root built with real `git`, stub
//! helper scripts first on `PATH`, and the binary under test run with its
//! own root, state and config so nothing of the developer's leaks in.
//! Later slices add a stub runtime whose container state is a file, a stub
//! agent binary laid out like a native installer, and env knobs to make a
//! stub `up` die, hang or eventually succeed; they all hang off this struct.

#![allow(dead_code)]

use assert_cmd::Command;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub struct Fixture {
    pub tmp: TempDir,
    /// `DEV_SRC`
    pub root: PathBuf,
    /// `DEV_STATE`
    pub state: PathBuf,
    /// `DEV_CONFIG`; absent unless a test writes it
    pub config: PathBuf,
    /// First on `PATH`, for stub helpers
    pub bin: PathBuf,
    /// Bare "remotes" and their working clones
    pub remotes: PathBuf,
    pub home: PathBuf,
    gitconfig: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = tmp.path().to_path_buf();
        let f = Fixture {
            root: base.join("src"),
            state: base.join("state"),
            config: base.join("config.toml"),
            bin: base.join("bin"),
            remotes: base.join("remotes"),
            home: base.join("home"),
            gitconfig: base.join("gitconfig"),
            tmp,
        };
        for d in [&f.root, &f.state, &f.bin, &f.remotes, &f.home] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            &f.gitconfig,
            "[user]\n\tname = Fixture\n\temail = fixture@example.invalid\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        f
    }

    fn env_pairs(&self) -> Vec<(&'static str, String)> {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        vec![
            ("DEV_SRC", self.root.display().to_string()),
            ("DEV_STATE", self.state.display().to_string()),
            ("DEV_CONFIG", self.config.display().to_string()),
            ("HOME", self.home.display().to_string()),
            ("PATH", path),
            ("GIT_CONFIG_GLOBAL", self.gitconfig.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM", "1".to_string()),
            ("GIT_TERMINAL_PROMPT", "0".to_string()),
            ("SHELL", "/bin/sh".to_string()),
            ("LC_ALL", "C".to_string()),
        ]
    }

    /// The binary under test with the fixture's environment.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_offshoot"));
        c.env_remove("DEV_YES");
        for (k, v) in self.env_pairs() {
            c.env(k, v);
        }
        c
    }

    /// Real git in the fixture's environment; panics on failure.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.git_raw(dir, args);
        assert!(
            out.status.success(),
            "git {} in {} failed: {}",
            args.join(" "),
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// Real git; `true` when it exits zero.
    pub fn git_ok(&self, dir: &Path, args: &[&str]) -> bool {
        self.git_raw(dir, args).status.success()
    }

    fn git_raw(&self, dir: &Path, args: &[&str]) -> std::process::Output {
        let mut c = std::process::Command::new("git");
        c.arg("-C").arg(dir).args(args);
        for (k, v) in self.env_pairs() {
            c.env(k, v);
        }
        c.output().expect("git runs")
    }

    /// A bare "remote" with one commit on `branch`, plus a working clone
    /// beside it that later pushes come from.
    pub fn make_remote(&self, name: &str, branch: &str) -> PathBuf {
        let remote = self.remotes.join(format!("{name}.git"));
        let work = self.remotes.join(format!("{name}-work"));
        self.git(
            &self.remotes,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                branch,
                remote.to_str().unwrap(),
            ],
        );
        self.git(
            &self.remotes,
            &["init", "-q", "-b", branch, work.to_str().unwrap()],
        );
        std::fs::write(work.join("README.md"), format!("# {name}\n")).unwrap();
        self.git(&work, &["add", "."]);
        self.git(&work, &["commit", "-q", "-m", "c1"]);
        self.git(
            &work,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        self.git(&work, &["push", "-q", "origin", branch]);
        remote
    }

    /// Another commit on the remote's `branch`; returns its sha.
    pub fn push_commit(&self, name: &str, branch: &str, file: &str) -> String {
        let work = self.remotes.join(format!("{name}-work"));
        std::fs::write(work.join(file), "x\n").unwrap();
        self.git(&work, &["add", "."]);
        self.git(&work, &["commit", "-q", "-m", file]);
        self.git(&work, &["push", "-q", "origin", branch]);
        self.git(&work, &["rev-parse", "HEAD"])
    }

    /// `init` a project from a fresh remote whose default branch is `main`.
    pub fn init_project(&self, name: &str) -> PathBuf {
        let remote = self.make_remote(name, "main");
        self.cmd()
            .args(["init", remote.to_str().unwrap(), "--name", name])
            .assert()
            .success();
        self.root.join(name)
    }

    pub fn task(&self, project: &str, slug: &str) -> PathBuf {
        self.cmd().args(["task", project, slug]).assert().success();
        self.root.join(project).join(slug)
    }

    /// An executable stub on the fixture's `PATH`.
    pub fn stub(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub fn write(&self, path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
}
