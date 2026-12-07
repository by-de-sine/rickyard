//! Bringing a stack up, and watching it.
//!
//! The launch runs detached in its own session, so Esc, `q`, Ctrl-C, or
//! closing the tab stop the *watching* and can never reach the stack. The
//! worker writes `log/stack-up.run` (`pid=…`, then `done=<rc>`) and narrates
//! into `log/stack-up.log`; the watcher reads the marker, never the process
//! table by regex, because the exit status outranks "the container is
//! running". The spinner shows the last `==>` line as the current step,
//! trimmed to the terminal width, and changes its hint at 15 s and 5 min.
//! Without a terminal the whole log is relayed as it grows instead.

use anyhow::{anyhow, bail, Context, Result};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::layout::Task;
use crate::term;
use crate::ui::{self, BIN};

pub const RUN_FILE: &str = "log/stack-up.run";
pub const LOG_FILE: &str = "log/stack-up.log";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Marker {
    pub pid: Option<u32>,
    pub done: Option<i32>,
}

pub fn run_path(worktree: &Path) -> PathBuf {
    worktree.join(RUN_FILE)
}

pub fn log_path(worktree: &Path) -> PathBuf {
    worktree.join(LOG_FILE)
}

pub fn read_marker(worktree: &Path) -> Marker {
    let mut m = Marker::default();
    if let Ok(text) = std::fs::read_to_string(run_path(worktree)) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("pid=") {
                m.pid = v.trim().parse().ok();
            } else if let Some(v) = line.strip_prefix("done=") {
                m.done = v.trim().parse().ok();
            }
        }
    }
    m
}

/// Worker side: claim the marker.
pub fn write_pid(worktree: &Path) -> Result<()> {
    let path = run_path(worktree);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, format!("pid={}\n", std::process::id()))
        .with_context(|| format!("writing {}", path.display()))
}

/// Worker side: the verdict.
pub fn write_done(worktree: &Path, rc: i32) -> Result<()> {
    let path = run_path(worktree);
    let mut f = std::fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(f, "done={rc}")?;
    Ok(())
}

fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 checks existence only.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Alive, and still our worker rather than a reused pid.
fn worker_alive(pid: u32) -> bool {
    process_runs(pid, "_worker")
}

/// Is `pid` alive with `arg` on its command line? A pid read back from a
/// file may have been reused since, so nothing is signalled on the pid alone.
pub fn process_runs(pid: u32, arg: &str) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
            return cmdline.split(|&b| b == 0).any(|a| a == arg.as_bytes());
        }
    }
    Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .any(|a| a == arg)
        })
        .unwrap_or(false)
}

/// The pid of a launch still running for this worktree.
pub fn in_progress(worktree: &Path) -> Option<u32> {
    let m = read_marker(worktree);
    match (m.pid, m.done) {
        (Some(pid), None) if worker_alive(pid) => Some(pid),
        _ => None,
    }
}

/// Start `offshoot _worker <project> <slug> <action…>` in its own session,
/// narrating into the log. Returns once the marker carries its pid.
pub fn spawn_worker(task: &Task, action: &[&str]) -> Result<u32> {
    let exe = std::env::current_exe().context("locating the offshoot binary")?;
    let log = log_path(&task.dir);
    std::fs::create_dir_all(log.parent().unwrap())?;
    let out = std::fs::File::create(&log).with_context(|| format!("creating {}", log.display()))?;
    let err = out.try_clone()?;
    let run = run_path(&task.dir);
    let _ = std::fs::remove_file(&run);
    let mut cmd = Command::new(exe);
    cmd.arg("_worker")
        .arg(&task.project.name)
        .arg(&task.slug)
        .args(action)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .current_dir(&task.dir);
    // a relative override was relative to where it was typed, not to the
    // worktree the worker runs in
    for name in ["DEV_SRC", "DEV_STATE", "DEV_CONFIG"] {
        if let Some(Ok(abs)) = std::env::var_os(name).map(std::path::absolute) {
            cmd.env(name, abs);
        }
    }
    // SAFETY: setsid in the child only; nothing else runs before exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("spawning the launch worker")?;
    let pid = child.id();
    let started = Instant::now();
    while read_marker(&task.dir).pid.is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            bail!("the launch worker did not claim {}", run.display());
        }
        // try_wait, not a signal: an exited child stays signalable until reaped
        if matches!(child.try_wait(), Ok(Some(_))) && read_marker(&task.dir).pid.is_none() {
            bail!(
                "the launch worker exited before claiming {}; see {}",
                run.display(),
                log.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(pid)
}

pub enum Outcome {
    Done(i32),
    /// The user stopped watching; the launch continues.
    Quit,
}

/// Follow the launch in `worktree` until it reports `done=`, or until the
/// user stops watching. Non-interactive callers get each `==>` line as it
/// appears and no keys.
pub fn watch(task: &Task) -> Result<Outcome> {
    let worktree = &task.dir;
    let log = log_path(worktree);
    let interactive = term::interactive();
    let raw = if interactive {
        term::RawMode::enter()
    } else {
        None
    };
    let started = Instant::now();
    let frames = ['|', '/', '-', '\\'];
    let mut frame = 0usize;
    let mut printed = 0usize;
    let mut last_step = String::from("starting");
    let mut drawn = false;
    loop {
        // The verdict is read before the log, so a finished launch's log is whole.
        let marker = read_marker(worktree);
        // Bytes, decoded lossily: the log is whatever compose and hooks said,
        // and a read can land in the middle of a character.
        let bytes = std::fs::read(&log).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        if let Some(step) = text.lines().rev().find(|l| l.starts_with("==> ")) {
            last_step = step[4..].to_string();
        }
        if !interactive {
            // No terminal means a file or CI: relay the whole log as it grows,
            // a complete line at a time.
            if printed > bytes.len() {
                printed = 0;
            }
            let complete = bytes[printed..]
                .iter()
                .rposition(|&b| b == b'\n')
                .map(|i| printed + i + 1)
                .unwrap_or(printed);
            eprint!("{}", String::from_utf8_lossy(&bytes[printed..complete]));
            printed = complete;
        }
        if let Some(rc) = marker.done {
            if drawn {
                eprint!("\r\x1b[2K");
            }
            drop(raw);
            let secs = started.elapsed().as_secs();
            if rc == 0 {
                ui::step(format!("{} is up ({secs}s)", task.label()));
            } else {
                ui::step(format!(
                    "{} failed to come up (rc={rc}); last lines of {}:",
                    task.label(),
                    log.display()
                ));
                for line in text
                    .lines()
                    .rev()
                    .take(20)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    ui::note(line);
                }
            }
            return Ok(Outcome::Done(rc));
        }
        if let Some(pid) = marker.pid {
            if !worker_alive(pid) {
                // The marker was read before the liveness check: a worker
                // that finished in between has left its verdict by now.
                if read_marker(worktree).done.is_some() {
                    continue;
                }
                if drawn {
                    eprint!("\r\x1b[2K");
                }
                drop(raw);
                return Err(anyhow!(
                    "the launch worker (pid {pid}) is gone without a verdict; see {}",
                    log.display()
                ));
            }
        }
        if interactive {
            let secs = started.elapsed().as_secs();
            let hint = if secs >= 300 {
                format!("  {secs}s; this is slow, see {}", log.display())
            } else if secs >= 15 {
                format!("  {secs}s; q stops watching, the stack keeps coming up")
            } else {
                String::new()
            };
            let mut line = format!("{} {last_step}{hint}", frames[frame % frames.len()]);
            let width = term::width().saturating_sub(1);
            if line.chars().count() > width {
                line = line.chars().take(width).collect();
            }
            eprint!("\r\x1b[2K{line}");
            let _ = std::io::stderr().flush();
            drawn = true;
            frame += 1;
            if let Some(key) = term::poll_key(200) {
                if matches!(key, b'q' | b'Q' | 27 | 3) {
                    eprint!("\r\x1b[2K");
                    drop(raw);
                    ui::step(format!(
                        "stopped watching; {} keeps coming up (`{BIN} up {} {}` reattaches, log at {})",
                        task.label(),
                        task.project.name,
                        task.slug,
                        log.display()
                    ));
                    return Ok(Outcome::Quit);
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Stop a launch in progress (for `down`): the worker and whatever it is
/// running, and wait until they are gone. `setsid` made the worker a group
/// leader, so its pid names the group, and `compose up` or a hook left behind
/// would go on starting containers after `down` said the task is down.
pub fn stop(pid: u32) -> Result<()> {
    // SAFETY: TERM to the group of a pid we recorded; a stale pid is guarded
    // by worker_alive.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
    }
    let started = Instant::now();
    while group_runs(pid) {
        if started.elapsed() > Duration::from_secs(15) {
            return Err(anyhow!(
                "the launch (process group {pid}) is still running after TERM; \
                 nothing was taken down"
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Any member of the group that is not a zombie.
fn group_runs(group: u32) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pgid=", "-o", "stat="])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout).lines().any(|l| {
        let mut it = l.split_whitespace();
        it.next().and_then(|g| g.parse::<u32>().ok()) == Some(group)
            && it.next().is_some_and(|s| !s.starts_with('Z'))
    })
}
