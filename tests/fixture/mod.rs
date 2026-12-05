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
    /// The stub runtime's container state
    pub runtime: PathBuf,
    /// This fixture's Caddy admin port (free at construction; the stub never
    /// listens, so a test that binds it plays a Caddy that is running)
    pub admin_port: u16,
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
            runtime: base.join("runtime"),
            admin_port: free_port(),
            gitconfig: base.join("gitconfig"),
            tmp,
        };
        for d in [&f.root, &f.state, &f.bin, &f.remotes, &f.home, &f.runtime] {
            std::fs::create_dir_all(d).unwrap();
        }
        f.write_config("");
        std::fs::write(f.bin.join("docker"), include_str!("stub-docker.sh")).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(f.bin.join("docker"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        // never the developer's real caddy
        f.stub(
            "caddy",
            &format!("echo \"caddy $*\" >> '{}'\n", f.caddy_log().display()),
        );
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
            // an ssh remote fails at once instead of opening a connection
            ("GIT_SSH_COMMAND", "false".to_string()),
            ("SHELL", "/bin/sh".to_string()),
            ("LC_ALL", "C".to_string()),
            ("STUB_RUNTIME_DIR", self.runtime.display().to_string()),
            (
                "DOCKER_HOST",
                format!("unix://{}/docker.sock", self.tmp.path().display()),
            ),
        ]
    }

    /// The user config: whatever the test adds, plus the fixture's Caddy
    /// admin address (folded into the test's own `[router]` table when it
    /// has one, appended otherwise).
    pub fn write_config(&self, extra: &str) {
        let router = format!("admin = \"127.0.0.1:{}\"\n", self.admin_port);
        let text = if extra.contains("[router]\n") {
            extra.replacen("[router]\n", &format!("[router]\n{router}"), 1)
        } else {
            format!("{extra}\n[router]\n{router}")
        };
        std::fs::write(&self.config, text).unwrap();
    }

    pub fn caddy_log(&self) -> PathBuf {
        self.tmp.path().join("caddy.log")
    }

    /// The generated Caddyfile.
    pub fn caddyfile(&self) -> String {
        self.read(&self.state.join("Caddyfile"))
    }

    /// The stub runtime's call log.
    pub fn calls(&self) -> String {
        std::fs::read_to_string(self.runtime.join("calls.log")).unwrap_or_default()
    }

    /// `init` a project whose remote already carries these files (path,
    /// content, executable), so every task has them.
    pub fn project_with(&self, name: &str, files: &[(&str, &str, bool)]) -> PathBuf {
        let remote = self.make_remote(name, "main");
        let work = self.remotes.join(format!("{name}-work"));
        for (path, content, exec) in files {
            let p = work.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, content).unwrap();
            if *exec {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        self.git(&work, &["add", "."]);
        self.git(&work, &["commit", "-q", "-m", "stack files"]);
        self.git(&work, &["push", "-q", "origin", "main"]);
        self.cmd()
            .args(["init", remote.to_str().unwrap(), "--name", name])
            .assert()
            .success();
        self.root.join(name)
    }

    /// A task, trusted.
    pub fn trusted_task(&self, project: &str, slug: &str) -> PathBuf {
        let dir = self.task(project, slug);
        self.cmd().args(["trust", project, slug]).assert().success();
        dir
    }

    pub fn read(&self, path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// The binary under test with the fixture's environment.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_offshoot"));
        for name in ["DEV_YES", "DEV_STACKS", "DEV_ZONE", "DEV_FORGE", "TMUX"] {
            c.env_remove(name);
        }
        for (k, v) in self.env_pairs() {
            c.env(k, v);
        }
        c
    }

    /// The binary in a session of its own: no controlling terminal, so
    /// nothing it says to `/dev/tty` reaches the developer's.
    pub fn detached_cmd(&self) -> Command {
        use std::os::unix::process::CommandExt;
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_offshoot"));
        for (k, v) in self.env_pairs() {
            c.env(k, v);
        }
        c.env_remove("TMUX");
        // SAFETY: setsid in the child only.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        Command::from_std(c)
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

    /// Real git with extra environment (dates, for instance).
    pub fn git_with_env(&self, dir: &Path, args: &[&str], extra: &[(&str, &str)]) -> String {
        let mut c = std::process::Command::new("git");
        c.arg("-C").arg(dir).args(args);
        for (k, v) in self.env_pairs() {
            c.env(k, v);
        }
        for (k, v) in extra {
            c.env(k, v);
        }
        let out = c.output().expect("git runs");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    /// A stub `gh` whose `pr list` prints the JSON at `prs` (a file the test
    /// writes), so the forge provider can be exercised without a network.
    pub fn stub_gh(&self, prs: &Path) {
        self.stub(
            "gh",
            &format!("case \"$1 $2\" in \"pr list\") cat '{}';; *) echo \"stub gh: $*\" >&2; exit 1;; esac\n", prs.display()),
        );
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

impl Drop for Fixture {
    /// Nothing the fixture started outlives it: any launch worker still
    /// running (a `hang` test).
    fn drop(&mut self) {
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for project in rd.filter_map(|e| e.ok()) {
                if let Ok(tasks) = std::fs::read_dir(project.path()) {
                    for t in tasks.filter_map(|e| e.ok()) {
                        let run = t.path().join("log/stack-up.run");
                        if let Ok(text) = std::fs::read_to_string(run) {
                            if !text.contains("done=") {
                                if let Some(pid) = text.lines().find_map(|l| l.strip_prefix("pid="))
                                {
                                    // the worker leads a group: take its children too
                                    let _ = std::process::Command::new("kill")
                                        .args(["-TERM", "--", &format!("-{}", pid.trim())])
                                        .output();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A compose-driver manifest whose ports start at `base` (each test picks
/// its own base, because tests share the machine's ports).
pub fn compose_manifest(base: u16) -> String {
    format!(
        r#"[stack]
compose = ["docker-compose.yml"]
app = "app"
volumes = ["shared_cache"]
mounts = ["extra:/extra"]

[ports]
web = {{ from = {base}, step = 10, env = "WEB_PORT", preview = true, container = 3000 }}
api = {{ from = {api}, step = 10, env = "API_PORT" }}

[env]
file = ".env"
template = ".env.sample"
set = {{ HOST = "http://{{host}}", NAME = "{{project}}-{{slug}}", API = "{{port.api}}" }}

[hosts]
mail = {{ port = "api", suffix = "-mail" }}

[needs]
env = ["WANTED_TOKEN"]

[[provision]]
run = "echo provisioned > provisioned.txt"

[[provision]]
run = "echo again >> provisioned.txt"
when = {{ stale = ["package-lock.json", "node_modules/.package-lock.json"] }}
lock = "shared-npm"

[serve]
run = "sh -c 'echo serving; sleep 30'"
log = "log/serve.log"
"#,
        api = base + 1
    )
}

/// The files a compose project ships: manifest, compose file, env template,
/// a marker-writing hook at every augmenting point, a test hook.
pub fn compose_files(base: u16) -> Vec<(String, String, bool)> {
    let mut files = vec![
        (".dev/stack.toml".to_string(), compose_manifest(base), false),
        (
            "docker-compose.yml".to_string(),
            "services:\n  app:\n    image: stub\n".to_string(),
            false,
        ),
        (
            ".env.sample".to_string(),
            "KEEP=1\nWEB_PORT=1\n".to_string(),
            false,
        ),
        ("package-lock.json".to_string(), "{}\n".to_string(), false),
        // what the tool and the stack write into a worktree is the project's to ignore
        (
            ".gitignore".to_string(),
            ".env\nlog/\nextra/\nnode_modules/\nprovisioned.txt\nhook-*.txt\n".to_string(),
            false,
        ),
    ];
    for hook in [
        "pre-up",
        "post-provision",
        "post-up",
        "pre-down",
        "post-down",
    ] {
        files.push((
            format!(".dev/hooks/{hook}"),
            format!(
                "#!/bin/sh\necho \"==> hook {hook} for $1 ($DEV_PROJECT/$DEV_SLUG at $DEV_HOST web=$DEV_PORT_WEB)\"\n\
                 echo \"$1 $DEV_HOST $DEV_PORT_WEB $2\" > hook-{hook}.txt\n"
            ),
            true,
        ));
    }
    files.push((
        ".dev/hooks/test".to_string(),
        "#!/bin/sh\necho \"test hook for $1 with: $*\"\n[ \"$2\" = \"--fail\" ] && exit 3\nexit 0\n"
            .to_string(),
        true,
    ));
    files
}

pub fn as_refs(files: &[(String, String, bool)]) -> Vec<(&str, &str, bool)> {
    files
        .iter()
        .map(|(p, c, x)| (p.as_str(), c.as_str(), *x))
        .collect()
}

/// This host's `(os, arch)` in the runtime's vocabulary, for `STUB_PLATFORM`.
pub fn host_platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    format!("{os} {arch}")
}

impl Fixture {
    /// A stub agent laid out like a native installer:
    /// `home/.local/share/<name>/versions/<version>/<name>`, with
    /// `bin/<name>` a symlink to it. Prints its arguments and environment.
    pub fn native_agent(&self, name: &str, version: &str) -> PathBuf {
        let real = self
            .home
            .join(".local/share")
            .join(name)
            .join("versions")
            .join(version)
            .join(name);
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(
            &real,
            format!(
                "#!/bin/sh\necho \"{name} {version} args=[$*] cwd=$(pwd) slug=$DEV_SLUG home=$HOME env=$FAKE_ENV\"\necho \"path=$PATH\"\n"
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let link = self.bin.join(name);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        real
    }
}
