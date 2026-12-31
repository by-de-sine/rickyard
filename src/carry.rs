//! The carry list: what of the user's goes into a task's container.
//! `[carry.<name>]` entries in user config go into every project's tasks;
//! `[projects.<project>.carry.<name>]` entries, the same shape, go into one
//! project's, on top, replacing a shared entry of the same name. `entries`
//! is the one way to get a project's list. The tool ships none.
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
//! A path goes in one of three ways, and each entry is exactly one of
//! them (an `env:` source, below, is a variable):
//!
//! - `mode = "read-only"`: the host path is bind-mounted read-only at `dest`
//!   by the generated override, so it is there from the next `up`.
//! - `mode = "copy"` (the default) with a bare name for `dest`: a tool. It is
//!   copied into the carry directory, which every container already mounts
//!   read-only and has first on `PATH`: one copy for every task, refreshed
//!   on entry when the host's has changed, installed by rename. A project's
//!   own tools go in a directory of that project's, which only its
//!   containers mount, ahead of the shared one on `PATH`.
//! - `mode = "copy"` with a path for `dest`: a file written into the
//!   container on every `agent` and `sh`, owned by the session's user, so
//!   two tasks can each hold their own answer. `~` is the session's home.
//!
//! A relative `source` is relative to the config directory, as a `file:`
//! secret or a user compose file is.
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
use crate::config::{expand_tilde, Layer, Paths};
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Where a project's own tools are mounted: beside the shared carry
/// directory, never inside it, since every project's containers mount that.
pub const PROJECT_CARRY_MOUNT: &str = "/opt/rickyard/carry-project";

/// One entry of a project's list, and the layer it came from.
#[derive(Debug, Clone)]
pub struct Listed {
    pub name: String,
    pub layer: Layer,
    /// As written, but for a relative `source`, which is made absolute.
    pub entry: Entry,
    /// `carry.<name>` or `projects.<project>.carry.<name>`, for a message.
    pub table: String,
}

/// What a project's tasks carry: the shared `[carry.*]`, then the project's
/// own `[projects.<project>.carry.*]`, which replaces a shared entry of the
/// same name. By name, in order.
pub fn entries(paths: &Paths, project: &str) -> Vec<Listed> {
    let mut out: BTreeMap<String, Listed> = BTreeMap::new();
    let own = paths.project_config(project).carry;
    let layers = [
        (Layer::Shared, &paths.user.carry, "carry".to_string()),
        (Layer::Project, &own, format!("projects.{project}.carry")),
    ];
    for (layer, table, prefix) in layers {
        for (name, e) in table {
            out.insert(
                name.clone(),
                Listed {
                    name: name.clone(),
                    layer,
                    entry: anchored(paths, e),
                    table: format!("{prefix}.{name}"),
                },
            );
        }
    }
    out.into_values().collect()
}

/// A relative path source, made relative to the config directory.
fn anchored(paths: &Paths, e: &Entry) -> Entry {
    let mut e = e.clone();
    if !e.source.starts_with("env:") {
        let source = expand_tilde(&e.source);
        if source.is_relative() {
            e.source = paths.config_dir.join(source).to_string_lossy().into_owned();
        }
    }
    e
}

/// How an entry goes in and where it lands, in words, for `env`: `tool`
/// (on `PATH` as), `file` (written at), `read-only` (mounted at) or
/// `variable` (set as). An entry that reads as none of them is the error.
pub fn describe(listed: &Listed) -> Result<(&'static str, String)> {
    Ok(match kind(&listed.table, &listed.entry)? {
        Kind::Mount(_, dest) => ("read-only", dest),
        Kind::Tool(_, dest) => ("tool", dest),
        Kind::File(_, dest) => ("file", dest),
        Kind::Env(_, dest) => ("variable", dest),
    })
}

/// Where a project's own tools are kept on the host.
pub fn project_dir(paths: &Paths, project: &str) -> PathBuf {
    paths.state.join("carry-projects").join(project)
}

/// `table` is where the entry was written, `carry.<name>` or
/// `projects.<project>.carry.<name>`, for the message that refuses it.
fn kind(table: &str, e: &Entry) -> Result<Kind> {
    if let Some(var) = e.source.strip_prefix("env:") {
        if var.is_empty() {
            bail!("[{table}] source = \"env:\" names no variable");
        }
        if e.mode == Mode::ReadOnly {
            bail!("[{table}] is a variable; mode = \"read-only\" is for paths");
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
                bail!("[{table}] run needs mode = \"copy\": a mount carries the file as it is");
            }
            let dest = match dest {
                None => source.to_string_lossy().into_owned(),
                Some(d) if d.starts_with('/') || d.starts_with("~/") => {
                    expand_tilde(d).to_string_lossy().into_owned()
                }
                Some(d) => {
                    bail!("[{table}] dest = {d:?}: a read-only mount needs a path (/… or ~/…)")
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
                bail!("[{table}] dest = {dest:?}: a bare name puts it on PATH, a path (/… or ~/…) writes it there");
            }
            if e.run.is_some() {
                bail!(
                    "[{table}] run needs a path for dest: what is on PATH is one copy \
                     shared by every task"
                );
            }
            Ok(Kind::Tool(source, dest))
        }
    }
}

/// Check every entry, shared and every project's, reads as one of the
/// three; called where the config is first needed, so a typo is named
/// before a stack comes up around it, whichever project it is in.
pub fn validate(paths: &Paths) -> Result<()> {
    for (name, e) in &paths.user.carry {
        kind(&format!("carry.{name}"), e)?;
    }
    for (project, config) in &paths.user.projects {
        for (name, e) in &config.carry {
            kind(&format!("projects.{project}.carry.{name}"), e)?;
        }
    }
    Ok(())
}

/// The read-only mounts for the generated override. A missing source is
/// skipped and named: bind-mounting a missing file would create a directory
/// in its place.
pub fn mounts(paths: &Paths, project: &str) -> Result<Vec<crate::agent::Mount>> {
    let mut out = Vec::new();
    for Listed {
        name, entry, table, ..
    } in entries(paths, project)
    {
        if let Kind::Mount(host, container) = kind(&table, &entry)? {
            if !host.exists() {
                ui::note(format!(
                    "carry {name}: {} does not exist on this host; skipped",
                    host.display()
                ));
                continue;
            }
            let host = host.canonicalize().unwrap_or(host);
            out.push(crate::agent::Mount {
                host,
                container,
                ro: true,
            });
        }
    }
    Ok(out)
}

/// Where this host's native executables are kept: a directory of the carry
/// directory named for the platform, `linux-amd64`. A native executable
/// only runs on the platform it was built for, and every task's container
/// mounts the same carry directory, so one kept at the top would be first
/// on `PATH` in a container that cannot run it.
pub fn native_dir(dir: &Path) -> PathBuf {
    let (os, arch) = crate::agent::host_platform();
    dir.join(format!("{os}-{arch}"))
}

/// What goes first on `PATH` in a container of `platform`: the project's
/// own tools ahead of the shared ones, and in each, its own native
/// directory, then what runs anywhere.
pub fn path_prefix(platform: Option<&(String, String)>) -> String {
    [PROJECT_CARRY_MOUNT, CARRY_MOUNT]
        .iter()
        .map(|dir| match platform {
            Some((os, arch)) => format!("{dir}/{os}-{arch}:{dir}"),
            None => dir.to_string(),
        })
        .collect::<Vec<_>>()
        .join(":")
}

/// Remove `<dir>/<name>` and its stamp: a copy left where this name used
/// to be kept, which would otherwise still be found on `PATH`. A running
/// copy keeps its inode. The caller holds `lock`.
pub fn retire(dir: &Path, name: &str) {
    let old = dir.join(name);
    if old.is_symlink() || old.is_file() {
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::remove_file(dir.join(format!("{name}.version")));
    }
}

/// `retire`, for a copy that is a native executable: the one kind that
/// must not sit where every container looks.
pub fn retire_native(dir: &Path, name: &str) {
    let old = dir.join(name);
    if old.is_file() && !old.is_symlink() && native_binary(&old) {
        retire(dir, name);
    }
}

/// A stamp for a directory: its files' names, sizes, modes and times, and
/// its links' targets, all the way down. A directory's own time only moves
/// when an entry is added or removed, so it cannot say a file inside was
/// edited.
pub fn tree_stamp(dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    fn walk(dir: &Path, rel: &Path, hash: &mut Sha256) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            hash.update(b"unreadable\0");
            return;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = rel.join(entry.file_name());
            hash.update(rel.as_os_str().as_bytes());
            hash.update([0]);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                if let Ok(target) = std::fs::read_link(&path) {
                    hash.update(target.as_os_str().as_bytes());
                }
            } else if meta.is_dir() {
                walk(&path, &rel, hash);
            } else {
                hash.update(
                    format!(
                        "{}:{}:{}.{}",
                        meta.len(),
                        meta.mode(),
                        meta.mtime(),
                        meta.mtime_nsec()
                    )
                    .as_bytes(),
                );
            }
            hash.update([0]);
        }
    }
    let mut hash = Sha256::new();
    walk(dir, Path::new(""), &mut hash);
    let digest = hash.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("tree-{hex}")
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
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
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
    /// The container's platform, when the carry list had it asked.
    pub platform: Option<(String, String)>,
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

/// Asked as the session's user: nothing when `$1` can already be written
/// to, else who the session runs as.
const WRITABLE: &str = r#"[ -d "$1" ] && [ -w "$1" ] && exit 0
printf '%s:%s\n' "$(id -u)" "$(id -g)""#;

/// As root. A directory the runtime made as the parent of a mount point is
/// root's and is handed over; anything else there is left as it is. The
/// path is one the session's user may have had a hand in, and `chown`
/// follows links, so every directory above the home must be root's alone:
/// a parent somebody else can write to could be swapped for a link to a
/// directory of the system's between two entries, or between the check
/// and the change.
const CLAIM: &str = r#"set -e
home=$1; owner=$2
case "$home" in /*) ;; *) echo "it is not an absolute path" >&2; exit 1 ;; esac
dir=$home
while :; do
  dir=$(dirname "$dir")
  if [ -e "$dir" ] || [ -L "$dir" ]; then
    [ -n "$(find "$dir" -maxdepth 0 -type d -user 0 ! -perm -020 ! -perm -002)" ] \
      || { echo "$dir, above it, is not root's alone" >&2; exit 1; }
  fi
  [ "$dir" = / ] && break
done
if [ -e "$home" ] || [ -L "$home" ]; then
  [ -n "$(find "$home" -maxdepth 0 -type d -user 0)" ] \
    || { echo "it is not a directory of root's to hand over" >&2; exit 1; }
else
  umask 022
  mkdir -p "$home"
fi
chown -h "$owner" "$home"
chmod u+rwx "$home""#;

/// Make the home a verb gives its session one that session can write to.
/// The agent's home is the host's path, which exists in the container only
/// because the runtime made it for what is mounted beneath it, as root: the
/// mounts can be written to and nothing beside them can, so a package
/// cache, a log or a history file the session keeps in its home fails (an
/// `npx` server cannot make `~/.npm` and never starts). Only the directory
/// itself changes hands, and only when it is root's; the session's user is
/// asked again afterwards, so `Ok` means it can write there.
pub fn claim_home(runtime: &Runtime, id: &str, home: &str) -> Result<()> {
    // who the session runs as, or nothing when it can already write there
    let unable = || -> Result<String> {
        let out = runtime
            .cmd()
            .args(["exec", id, "sh", "-c", WRITABLE, "sh", home])
            .output()
            .context("running exec")?;
        if !out.status.success() {
            bail!("could not ask the container who the session runs as");
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let owner = unable()?;
    if owner.is_empty() {
        return Ok(());
    }
    let out = runtime
        .exec_root(id)
        .args(["sh", "-c", CLAIM, "sh", home, &owner])
        .stdin(Stdio::null())
        .output()
        .context("running exec")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.lines().next().unwrap_or("exec failed").trim());
    }
    if !unable()?.is_empty() {
        bail!("it was handed to the session's user, who still cannot write there");
    }
    Ok(())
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
    let list = entries(paths, &task.project.name);
    let project_dir = project_dir(paths, &task.project.name);
    sweep(&project_dir, &list);
    if list.is_empty() {
        return session;
    }
    let shared_dir = crate::agent::carry_dir(paths);
    let platform = runtime.platform(id);
    let mut who: Option<Option<Identity>> = None;
    // Variables first, files after: a `~/…` destination is under the HOME
    // the session will have, and the list itself may be what sets it. The
    // caller's HOME, when it names one, is the one the session gets.
    let kinds: Vec<(&Listed, Result<Kind>)> =
        list.iter().map(|l| (l, kind(&l.table, &l.entry))).collect();
    let variables = kinds.iter().filter(|(_, k)| matches!(k, Ok(Kind::Env(..))));
    let rest = kinds
        .iter()
        .filter(|(_, k)| !matches!(k, Ok(Kind::Env(..))));
    for (listed, kind) in variables.chain(rest) {
        let (name, e) = (listed.name.as_str(), &listed.entry);
        let (dir, mount) = match listed.layer {
            Layer::Shared => (&shared_dir, CARRY_MOUNT),
            Layer::Project => (&project_dir, PROJECT_CARRY_MOUNT),
        };
        let kind = match kind {
            Ok(k) => Ok(k.clone()),
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        };
        let carried = match kind {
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
            Ok(Kind::Tool(source, dest)) => {
                tool(dir, mount, name, &source, &dest, platform.as_ref())
            }
            Ok(Kind::File(source, dest)) => {
                let who = who.get_or_insert_with(|| {
                    let carried = session
                        .env
                        .iter()
                        .rev()
                        .find(|(k, _)| k == "HOME")
                        .map(|(_, v)| v.as_str());
                    identity(runtime, id, home.or(carried))
                });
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
    session.platform = platform;
    session
}

/// Clear from a project's own carry directory every tool its list no
/// longer names. That directory is the project's alone, so a copy there
/// that nothing lists was left by an earlier list, and would stay first on
/// `PATH`. Nothing is cleared while an entry of the project's cannot be
/// read, since what it would keep is not known.
fn sweep(dir: &Path, list: &[Listed]) {
    if !dir.is_dir() {
        return;
    }
    let mut keep = std::collections::BTreeSet::new();
    for listed in list.iter().filter(|l| l.layer == Layer::Project) {
        match kind(&listed.table, &listed.entry) {
            Ok(Kind::Tool(_, dest)) => {
                keep.insert(dest);
            }
            Ok(_) => {}
            Err(_) => return,
        }
    }
    let Ok(_lock) = lock(dir) else {
        return;
    };
    for d in [dir.to_path_buf(), native_dir(dir)] {
        let Ok(names) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in names.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            // stamps, locks and stores go with their tool; a platform's
            // directory is a real directory, a carried one is a link
            if name.starts_with('.')
                || name.ends_with(".version")
                || !(path.is_symlink() || path.is_file())
                || keep.contains(&name)
            {
                continue;
            }
            retire(&d, &name);
            let _ = std::fs::remove_dir_all(d.join(format!(".{name}.d")));
        }
    }
}

fn tool(
    dir: &Path,
    mount: &str,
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
    let native = real.is_file() && native_binary(&real);
    if native {
        let host = crate::agent::host_platform();
        if platform != Some(&host) {
            ui::note(format!(
                "carry {name}: a {}/{} binary cannot run in this container; skipped",
                host.0, host.1
            ));
            // a copy from before native tools had a directory of their own
            // is on this container's PATH too, and it cannot run here
            let _lock = lock(dir)?;
            retire_native(dir, dest);
            return Ok(false);
        }
    }
    let _lock = lock(dir)?;
    // a native executable is kept under its platform, where only the
    // containers that can run it look; whichever place this name is not
    // kept in is cleared, so an earlier kind of copy cannot shadow it
    let platform_dir = native_dir(dir);
    let (want, copied) = if real.is_dir() {
        let want = tree_stamp(&real);
        retire(&platform_dir, dest);
        let copied = install_dir(dir, dest, &real, &want)?;
        (want, copied)
    } else {
        let want = crate::agent::stamp(&real);
        let (into, other) = if native {
            (platform_dir.as_path(), dir)
        } else {
            (dir, platform_dir.as_path())
        };
        retire(other, dest);
        let copied = install_file(into, dest, &real, &want)?;
        (want, copied)
    };
    if copied {
        ui::step(format!("carrying the host's {dest} into {mount} ({want})"));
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
        None => match std::fs::read(source) {
            Ok(bytes) => bytes,
            Err(err) => {
                // unreadable now: what an earlier entry wrote must not stand in for it
                remove_from(runtime, id, &dest);
                return Err(err).with_context(|| format!("reading {}", source.display()));
            }
        },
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

    #[test]
    fn a_project_tool_its_list_no_longer_names_is_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("carry-projects/alpha");
        let native = native_dir(&dir);
        std::fs::create_dir_all(&native).unwrap();
        for name in ["kept", "kept.version", "gone", "gone.version", ".lock"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        std::fs::write(native.join("old-native"), "x").unwrap();
        std::fs::create_dir_all(dir.join(".tree.d/v1")).unwrap();
        std::os::unix::fs::symlink(".tree.d/v1", dir.join("tree")).unwrap();
        let listed = |name: &str, layer, source: &str| Listed {
            name: name.to_string(),
            layer,
            entry: entry(source, None, Mode::Copy, None),
            table: format!("x.{name}"),
        };
        let list = [
            listed("kept", Layer::Project, "/host/kept"),
            // a shared tool's name says nothing about the project's directory
            listed("gone", Layer::Shared, "/host/gone"),
        ];
        sweep(&dir, &list);
        let left = |d: &Path| -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        let platform = native.file_name().unwrap().to_string_lossy().into_owned();
        // sorted, as `left` is: `darwin-…` and `linux-…` fall either side of `kept`
        let mut want = vec![".lock", "kept", "kept.version", platform.as_str()];
        want.sort();
        assert_eq!(left(&dir), want);
        assert!(left(&native).is_empty());
        // an entry that cannot be read leaves everything where it is
        std::fs::write(dir.join("other"), "x").unwrap();
        let broken = Listed {
            entry: entry("env:", None, Mode::Copy, None),
            ..listed("broken", Layer::Project, "")
        };
        sweep(&dir, &[broken]);
        assert!(dir.join("other").exists() && dir.join("kept").exists());
    }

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
    fn an_edit_inside_a_directory_changes_its_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("pkg");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/run.js"), "one").unwrap();
        let first = tree_stamp(&dir);
        assert_eq!(first, tree_stamp(&dir));
        // same directory entries, another size: the directory's own time
        // does not move for this
        std::fs::write(dir.join("bin/run.js"), "three").unwrap();
        let second = tree_stamp(&dir);
        assert_ne!(first, second);
        // same size, a later time
        let file = std::fs::File::options()
            .write(true)
            .open(dir.join("bin/run.js"))
            .unwrap();
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        assert_ne!(second, tree_stamp(&dir));
    }

    #[test]
    fn a_native_tool_is_kept_where_only_its_platform_looks() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("carry");
        let host = crate::agent::host_platform();
        let elf = tmp.path().join("tool");
        std::fs::write(&elf, [0x7f, b'E', b'L', b'F', 0, 0]).unwrap();
        // a copy from before native tools had a directory of their own
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("t"), "old").unwrap();
        assert!(tool(&dir, CARRY_MOUNT, "t", &elf, "t", Some(&host)).unwrap());
        assert!(native_dir(&dir).join("t").is_file());
        assert!(
            !dir.join("t").exists(),
            "the flat copy would be on every PATH"
        );
        // another platform's container: not carried, and nothing of this
        // host's is on the path it is given
        let other = ("linux".to_string(), "mips".to_string());
        assert!(!tool(&dir, CARRY_MOUNT, "t", &elf, "t", Some(&other)).unwrap());
        // even when that container is the first to enter after an older
        // rickyard left a native copy at the top
        std::fs::copy(&elf, dir.join("u")).unwrap();
        assert!(!tool(&dir, CARRY_MOUNT, "u", &elf, "u", Some(&other)).unwrap());
        assert!(!dir.join("u").exists(), "the flat copy is on that PATH");
        assert_eq!(
            path_prefix(Some(&other)),
            "/opt/rickyard/carry-project/linux-mips:/opt/rickyard/carry-project:\
             /opt/rickyard/carry/linux-mips:/opt/rickyard/carry"
        );
        // a script runs anywhere and stays at the top
        let script = tmp.path().join("s");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        assert!(tool(&dir, CARRY_MOUNT, "s", &script, "s", Some(&other)).unwrap());
        assert!(dir.join("s").is_file());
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
