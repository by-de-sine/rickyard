//! The carry list: what of the user's goes into every task's container.
//! `[carry.<name>]` entries in user config; the tool ships none.
//!
//! ```toml
//! [carry.review]
//! source = "~/.local/bin/review"       # a host path, or "env:NAME"
//! dest   = "review"                    # a bare name: on PATH inside
//! mode   = "copy"                      # or "read-only"
//!
//! [carry.review-login]
//! source = "~/.review/auth.json"
//! dest   = "~/.review/auth.json"       # a path: written there on entry
//! run    = "pick-org"                  # per task, on the host; prints what is carried
//! env    = { REVIEW_NO_UPDATE = "1" }  # set in the session
//! ```
//!
//! Three ways in, and each entry is exactly one of them:
//!
//! - `mode = "read-only"`: the host path is bind-mounted read-only at `dest`
//!   by the generated override, so it is there from the next `up`.
//! - `mode = "copy"` (the default) with a bare name for `dest`: a tool. It is
//!   copied into the carry directory, which every container already mounts
//!   read-only and has first on `PATH`: one copy for every task, refreshed
//!   on entry when the host's has changed, installed by rename.
//! - `mode = "copy"` with a path for `dest`: a file written into the
//!   container on every `agent` and `sh`, owned by the session's user, so
//!   two tasks can each hold their own answer. `~` is the session's home.
//!
//! `source = "env:NAME"` carries a host environment variable instead, as the
//! variable `dest`. `run` is a host command run per task (`DEV_PROJECT`,
//! `DEV_SLUG`, `DEV_WORKTREE`, `DEV_CARRY_SOURCE`): what it prints is what is
//! carried instead of the source, and a non-zero exit means "not for this
//! task", which also removes a copy an earlier entry left behind.
//!
//! Carrying never fails a session: an entry that cannot be carried is named
//! in one line and the shell or the agent still starts.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::agent::CARRY_MOUNT;
use crate::config::{expand_tilde, Paths};
use crate::layout::Task;
use crate::runtime::Runtime;
use crate::ui;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// A host path (`~` works), or `env:NAME`.
    pub source: String,
    /// Where it lands; see the module comment. Default: the source's file
    /// name (on `PATH`), its own path (`read-only`), or `NAME` (`env:`).
    pub dest: Option<String>,
    #[serde(default)]
    pub mode: Mode,
    /// A host command run per task whose output replaces the source.
    pub run: Option<String>,
    /// Set in the session whenever the entry is carried.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum Mode {
    #[default]
    #[serde(rename = "copy")]
    Copy,
    #[serde(rename = "read-only", alias = "ro")]
    ReadOnly,
}

/// What an entry is, once its fields are read together.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    /// Bind-mounted read-only: `(host, container)`.
    Mount(PathBuf, String),
    /// Into the shared carry directory under this name.
    Tool(PathBuf, String),
    /// Written into the container at this path on entry.
    File(PathBuf, String),
    /// A host variable, as this variable inside.
    Env(String, String),
}

fn kind(name: &str, e: &Entry) -> Result<Kind> {
    if let Some(var) = e.source.strip_prefix("env:") {
        if var.is_empty() {
            bail!("[carry.{name}] source = \"env:\" names no variable");
        }
        if e.mode == Mode::ReadOnly {
            bail!("[carry.{name}] is a variable; mode = \"read-only\" is for paths");
        }
        let dest = e.dest.clone().unwrap_or_else(|| var.to_string());
        return Ok(Kind::Env(var.to_string(), dest));
    }
    let source = expand_tilde(&e.source);
    let file_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match (e.mode, e.dest.as_deref()) {
        (Mode::ReadOnly, dest) => {
            if e.run.is_some() {
                bail!(
                    "[carry.{name}] run needs mode = \"copy\": a mount carries the file as it is"
                );
            }
            let dest = match dest {
                None => source.to_string_lossy().into_owned(),
                Some(d) if d.starts_with('/') || d.starts_with("~/") => {
                    expand_tilde(d).to_string_lossy().into_owned()
                }
                Some(d) => {
                    bail!("[carry.{name}] dest = {d:?}: a read-only mount needs a path (/… or ~/…)")
                }
            };
            Ok(Kind::Mount(source, dest))
        }
        (Mode::Copy, Some(d)) if d.starts_with('/') || d.starts_with("~/") => {
            Ok(Kind::File(source, d.to_string()))
        }
        (Mode::Copy, dest) => {
            let dest = dest.map(str::to_string).unwrap_or(file_name);
            if dest.is_empty() || dest.contains('/') || dest.starts_with('.') {
                bail!("[carry.{name}] dest = {dest:?}: a bare name puts it on PATH, a path (/… or ~/…) writes it there");
            }
            if e.run.is_some() {
                bail!(
                    "[carry.{name}] run needs a path for dest: what is on PATH is one copy \
                     shared by every task"
                );
            }
            Ok(Kind::Tool(source, dest))
        }
    }
}

/// Check every entry reads as one of the three; called where the config is
/// first needed, so a typo is named before a stack comes up around it.
pub fn validate(paths: &Paths) -> Result<()> {
    for (name, e) in &paths.user.carry {
        kind(name, e)?;
    }
    Ok(())
}

/// The read-only mounts for the generated override, `host:container:ro`. A
/// missing source is skipped and named: bind-mounting a missing file would
/// create a directory in its place.
pub fn mounts(paths: &Paths) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (name, e) in &paths.user.carry {
        if let Kind::Mount(host, container) = kind(name, e)? {
            if !host.exists() {
                ui::note(format!(
                    "carry {name}: {} does not exist on this host; skipped",
                    host.display()
                ));
                continue;
            }
            let host = host.canonicalize().unwrap_or(host);
            out.push(format!("{}:{container}:ro", host.display()));
        }
    }
    Ok(out)
}

/// One writer at a time, so a carried file and its version stamp stay a pair.
pub fn lock(dir: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::File::create(dir.join(".lock"))?;
    lock.lock().context("locking the carry directory")?;
    Ok(lock)
}

/// Install `source` as `<dir>/<name>` when the stamp beside it differs:
/// copied next to the name and renamed onto it, so a running copy keeps its
/// old inode. True when something was copied. The caller holds `lock`.
pub fn install_file(dir: &Path, name: &str, source: &Path, want: &str) -> Result<bool> {
    let dest = dir.join(name);
    let stamp_path = dir.join(format!("{name}.version"));
    let have = std::fs::read_to_string(&stamp_path).unwrap_or_default();
    if dest.is_file() && have.trim() == want {
        return Ok(false);
    }
    // a directory of the same name from an earlier config
    if dest.is_symlink() {
        std::fs::remove_file(&dest)?;
    }
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::copy(source, &tmp).with_context(|| format!("copying {}", source.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, &dest)?;
    std::fs::write(&stamp_path, format!("{want}\n"))?;
    Ok(true)
}

/// Install the directory `source` as `<dir>/<name>`: copied whole into a
/// directory named for its stamp, and the name is a symlink renamed onto
/// it, so the swap is one step. The version it replaces is kept, since
/// something may still be running from it; older ones go.
fn install_dir(dir: &Path, name: &str, source: &Path, want: &str) -> Result<bool> {
    let link = dir.join(name);
    let stamp_path = dir.join(format!("{name}.version"));
    let have = std::fs::read_to_string(&stamp_path).unwrap_or_default();
    let have = have.trim();
    if link.is_dir() && have == want {
        return Ok(false);
    }
    let safe = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let store = format!(".{name}.d");
    let version = safe(want);
    let target = dir.join(&store).join(&version);
    let partial = dir.join(&store).join(format!(".in.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&partial);
    copy_tree(source, &partial)?;
    let _ = std::fs::remove_dir_all(&target);
    std::fs::rename(&partial, &target)?;
    let tmp_link = dir.join(format!(".{name}.{}.lnk", std::process::id()));
    let _ = std::fs::remove_file(&tmp_link);
    std::os::unix::fs::symlink(Path::new(&store).join(&version), &tmp_link)?;
    if link.is_dir() && !link.is_symlink() {
        std::fs::remove_dir_all(&link)?;
    }
    std::fs::rename(&tmp_link, &link)?;
    std::fs::write(&stamp_path, format!("{want}\n"))?;
    let previous = safe(have);
    if let Ok(rd) = std::fs::read_dir(dir.join(&store)) {
        for old in rd.flatten() {
            let n = old.file_name().to_string_lossy().into_owned();
            if n != version && n != previous {
                let _ = std::fs::remove_dir_all(old.path());
            }
        }
    }
    Ok(true)
}

/// Copy a directory as it is: files with their modes, symlinks as symlinks.
/// Nothing is followed out of the tree and nothing in it is read as
/// anything but bytes.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let target = std::fs::read_link(&from)?;
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("linking {}", to.display()))?;
        } else if kind.is_dir() {
            copy_tree(&from, &to)?;
        } else if kind.is_file() {
            std::fs::copy(&from, &to).with_context(|| format!("copying {}", from.display()))?;
        }
    }
    Ok(())
}

/// A native executable for another platform would shadow the image's own
/// copy on `PATH` and then not run. Scripts and data cross anywhere.
fn native_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    matches!(
        magic,
        [0x7f, b'E', b'L', b'F']
            | [0xcf, 0xfa, 0xed, 0xfe]
            | [0xce, 0xfa, 0xed, 0xfe]
            | [0xca, 0xfe, 0xba, 0xbe]
    )
}

/// What a session gets from the carry list.
#[derive(Debug, Default)]
pub struct Session {
    pub env: Vec<(String, String)>,
}

/// Who the session runs as, and where its home is.
struct Identity {
    owner: String,
    home: String,
}

fn identity(runtime: &Runtime, id: &str, home: Option<&str>) -> Option<Identity> {
    let out = runtime
        .cmd()
        .args([
            "exec",
            id,
            "sh",
            "-c",
            r#"printf '%s:%s\n%s\n' "$(id -u)" "$(id -g)" "$HOME""#,
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let owner = lines.next()?.trim().to_string();
    let own_home = lines.next().unwrap_or("").trim().to_string();
    Some(Identity {
        owner,
        home: home.map(str::to_string).unwrap_or(own_home),
    })
}

/// `run`: the host command whose output is carried. `None` when it says no.
fn filter(task: &Task, cmd: &str, source: Option<&Path>) -> Option<Vec<u8>> {
    let mut c = Command::new("sh");
    c.args(["-c", cmd])
        .env("DEV_PROJECT", &task.project.name)
        .env("DEV_SLUG", &task.slug)
        .env("DEV_WORKTREE", &task.dir)
        .current_dir(&task.dir)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(s) = source {
        c.env("DEV_CARRY_SOURCE", s);
    }
    let out = c.output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Written beside the destination and renamed onto it, as root so that a
/// home the runtime created for a mount point can still be written to, then
/// handed to the session's user.
const WRITE: &str = r#"set -e
dest=$1; owner=$2; mode=$3
dir=$(dirname "$dest")
[ -d "$dir" ] || { mkdir -p "$dir"; chown "$owner" "$dir" 2>/dev/null || true; }
tmp="$dir/.carry.$$"
umask 077
cat > "$tmp" && chmod "$mode" "$tmp" && { chown "$owner" "$tmp" 2>/dev/null || true; } \
  && mv -f "$tmp" "$dest" || { rm -f "$tmp"; exit 1; }"#;

fn write_into(
    runtime: &Runtime,
    id: &str,
    dest: &str,
    owner: &str,
    mode: u32,
    bytes: &[u8],
) -> Result<()> {
    let mut child = runtime
        .exec_root(id)
        .args(["sh", "-c", WRITE, "sh", dest, owner, &format!("{mode:o}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("running exec")?;
    child
        .stdin
        .take()
        .context("exec stdin")?
        .write_all(bytes)
        .context("sending the file")?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.lines().next().unwrap_or("exec failed").trim());
    }
    Ok(())
}

fn remove_from(runtime: &Runtime, id: &str, dest: &str) {
    let _ = runtime
        .exec_root(id)
        .args(["rm", "-f", dest])
        .stdin(Stdio::null())
        .output();
}

/// Carry everything on the list into a running container, on the way into
/// it. `home` is the session's home when the verb sets one (the agent's is
/// the host's); otherwise the container user's own.
pub fn enter(
    paths: &Paths,
    task: &Task,
    runtime: &Runtime,
    id: &str,
    home: Option<&str>,
) -> Session {
    let mut session = Session::default();
    if paths.user.carry.is_empty() {
        return session;
    }
    let dir = crate::agent::carry_dir(paths);
    let platform = runtime.platform(id);
    let mut who: Option<Option<Identity>> = None;
    for (name, e) in &paths.user.carry {
        let carried = match kind(name, e) {
            Err(err) => Err(err),
            // mounted by the override at `up`; nothing to do on entry
            Ok(Kind::Mount(host, _)) => Ok(host.exists()),
            Ok(Kind::Env(var, dest)) => {
                let value = std::env::var(&var).ok();
                // `run` sees the variable in its own environment and prints what is carried
                let value = match &e.run {
                    Some(cmd) => filter(task, cmd, None)
                        .map(|b| String::from_utf8_lossy(&b).trim().to_string()),
                    None => value,
                };
                match value {
                    Some(v) => {
                        session.env.push((dest, v));
                        Ok(true)
                    }
                    None => Ok(false),
                }
            }
            Ok(Kind::Tool(source, dest)) => tool(&dir, name, &source, &dest, platform.as_ref()),
            Ok(Kind::File(source, dest)) => {
                let who = who.get_or_insert_with(|| identity(runtime, id, home));
                match who {
                    None => Err(anyhow::anyhow!(
                        "could not ask the container who the session runs as"
                    )),
                    Some(who) => file(task, runtime, id, e, &source, &dest, who),
                }
            }
        };
        match carried {
            Ok(true) => {
                for (k, v) in &e.env {
                    session.env.push((k.clone(), v.clone()));
                }
            }
            Ok(false) => {}
            Err(err) => ui::note(format!("carry {name}: not carried ({err:#})")),
        }
    }
    session
}

fn tool(
    dir: &Path,
    name: &str,
    source: &Path,
    dest: &str,
    platform: Option<&(String, String)>,
) -> Result<bool> {
    if !source.exists() {
        ui::note(format!(
            "carry {name}: {} does not exist on this host; skipped",
            source.display()
        ));
        return Ok(false);
    }
    let real = source.canonicalize().unwrap_or(source.to_path_buf());
    if real.is_file() && native_binary(&real) {
        let host = crate::agent::host_platform();
        if platform != Some(&host) {
            ui::note(format!(
                "carry {name}: a {}/{} binary cannot run in this container; skipped",
                host.0, host.1
            ));
            return Ok(false);
        }
    }
    let _lock = lock(dir)?;
    let want = crate::agent::stamp(&real);
    let copied = if real.is_dir() {
        install_dir(dir, dest, &real, &want)?
    } else {
        install_file(dir, dest, &real, &want)?
    };
    if copied {
        ui::step(format!(
            "carrying the host's {dest} into {CARRY_MOUNT} ({want})"
        ));
    }
    Ok(true)
}

fn file(
    task: &Task,
    runtime: &Runtime,
    id: &str,
    e: &Entry,
    source: &Path,
    dest: &str,
    who: &Identity,
) -> Result<bool> {
    let dest = match dest.strip_prefix("~/") {
        Some(rest) if who.home.is_empty() => bail!("the session has no HOME for ~/{rest}"),
        Some(rest) => format!("{}/{rest}", who.home.trim_end_matches('/')),
        None => dest.to_string(),
    };
    if !source.is_file() {
        // gone from the host: what an earlier entry left must not outlive it
        remove_from(runtime, id, &dest);
        return Ok(false);
    }
    let bytes = match &e.run {
        Some(cmd) => match filter(task, cmd, Some(source)) {
            Some(bytes) => bytes,
            None => {
                remove_from(runtime, id, &dest);
                return Ok(false);
            }
        },
        None => std::fs::read(source).with_context(|| format!("reading {}", source.display()))?,
    };
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(source)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600)
    };
    if let Err(err) = write_into(runtime, id, &dest, &who.owner, mode, &bytes) {
        // a failed write must not leave the last entry's copy standing
        remove_from(runtime, id, &dest);
        return Err(err);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: &str, dest: Option<&str>, mode: Mode, run: Option<&str>) -> Entry {
        Entry {
            source: source.to_string(),
            dest: dest.map(str::to_string),
            mode,
            run: run.map(str::to_string),
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn an_entry_is_exactly_one_of_the_ways_in() {
        let k = kind("t", &entry("/opt/tool", None, Mode::Copy, None)).unwrap();
        assert_eq!(k, Kind::Tool("/opt/tool".into(), "tool".into()));
        let k = kind("t", &entry("/opt/tool", Some("cr"), Mode::Copy, None)).unwrap();
        assert_eq!(k, Kind::Tool("/opt/tool".into(), "cr".into()));
        let k = kind(
            "t",
            &entry("/a/login", Some("~/.x/login"), Mode::Copy, Some("f")),
        )
        .unwrap();
        assert_eq!(k, Kind::File("/a/login".into(), "~/.x/login".into()));
        let k = kind("t", &entry("/a/dir", None, Mode::ReadOnly, None)).unwrap();
        assert_eq!(k, Kind::Mount("/a/dir".into(), "/a/dir".into()));
        let k = kind("t", &entry("env:TOKEN", None, Mode::Copy, None)).unwrap();
        assert_eq!(k, Kind::Env("TOKEN".into(), "TOKEN".into()));
        let k = kind("t", &entry("env:TOKEN", Some("OTHER"), Mode::Copy, None)).unwrap();
        assert_eq!(k, Kind::Env("TOKEN".into(), "OTHER".into()));
    }

    #[test]
    fn what_cannot_mean_anything_is_refused() {
        // a per-task answer cannot live in the one shared copy on PATH
        assert!(kind("t", &entry("/opt/tool", None, Mode::Copy, Some("f"))).is_err());
        assert!(kind("t", &entry("/a/x", None, Mode::ReadOnly, Some("f"))).is_err());
        assert!(kind("t", &entry("/a/x", Some("name"), Mode::ReadOnly, None)).is_err());
        assert!(kind("t", &entry("env:X", None, Mode::ReadOnly, None)).is_err());
        assert!(kind("t", &entry("env:", None, Mode::Copy, None)).is_err());
        assert!(kind("t", &entry("/opt/tool", Some("a/b"), Mode::Copy, None)).is_err());
    }

    #[test]
    fn a_directory_is_swapped_in_whole_and_the_last_version_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("pkg");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(src.join("bin/run"), "one").unwrap();
        let dir = tmp.path().join("carry");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(install_dir(&dir, "pkg", &src, "1.0").unwrap());
        assert!(!install_dir(&dir, "pkg", &src, "1.0").unwrap());
        std::fs::write(src.join("bin/run"), "two").unwrap();
        assert!(install_dir(&dir, "pkg", &src, "2.0").unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("pkg/bin/run")).unwrap(),
            "two"
        );
        assert!(
            dir.join(".pkg.d/1.0").is_dir(),
            "the previous version stays"
        );
        assert!(install_dir(&dir, "pkg", &src, "3.0").unwrap());
        assert!(!dir.join(".pkg.d/1.0").exists(), "older ones go");
        assert!(dir.join(".pkg.d/2.0").is_dir());
    }
}
