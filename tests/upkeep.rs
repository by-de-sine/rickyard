//! Upkeep and the user's seams. `which` and `sync`; the
//! `gh` command prefix; `reap --empty-after` and what is kept of a
//! destroyed task's agent sessions; `sleep`; `doctor` and its user checks;
//! the carry list; `share`.

mod fixture;

use fixture::{as_refs, compose_files, Fixture};
use predicates::prelude::*;

fn contains(s: &str) -> predicates::str::ContainsPredicate {
    predicate::str::contains(s)
}

/// The stdout of a command that succeeded.
fn stdout_of(cmd: &mut assert_cmd::Command) -> String {
    let out = cmd.output().expect("runs");
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Everything about a task looks last used long ago: its newest commit and
/// the launch files `up` wrote.
fn age(f: &Fixture, dir: &std::path::Path) {
    f.write(&dir.join("old.txt"), "x\n");
    f.git(dir, &["add", "old.txt"]);
    f.git_with_env(
        dir,
        &["commit", "-q", "-m", "old"],
        &[
            ("GIT_COMMITTER_DATE", "2020-01-01T00:00:00"),
            ("GIT_AUTHOR_DATE", "2020-01-01T00:00:00"),
        ],
    );
    for file in ["log/stack-up.run", "log/stack-up.log"] {
        set_age(&dir.join(file), 6 * 365 * 86_400);
    }
}

/// Make a file look last modified `secs` ago (`touch -d` is not portable).
fn set_age(path: &std::path::Path, secs: u64) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(when))
        .unwrap_or_else(|e| panic!("dating {}: {e}", path.display()));
}

#[test]
fn which_prints_the_task_the_names_mean_and_fails_like_every_verb() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.init_project("beta");
    let t = f.task("alpha", "t1");
    f.task("alpha", "both");
    f.task("beta", "both");
    f.cmd()
        .args(["which", "alpha", "t1"])
        .assert()
        .success()
        .stdout("alpha t1\n");
    // one name is a slug to find
    f.cmd()
        .args(["which", "t1"])
        .assert()
        .success()
        .stdout("alpha t1\n");
    // no names: where you stand, however deep
    std::fs::create_dir_all(t.join("a/b")).unwrap();
    f.cmd()
        .current_dir(t.join("a/b"))
        .arg("which")
        .assert()
        .success()
        .stdout("alpha t1\n");
    // ambiguous, and it says so on stderr with nothing on stdout
    f.cmd()
        .current_dir(&f.root)
        .args(["which", "both"])
        .assert()
        .failure()
        .stdout("")
        .stderr(contains("alpha").and(contains("beta")));
    f.cmd()
        .args(["which", "alpha", "nope"])
        .assert()
        .failure()
        .stderr(contains("no task nope in alpha"));
}

#[test]
fn sync_regenerates_the_router_config_from_the_records() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.write(
        &f.state.join("stacks/alpha--t1"),
        "alpha-t1.localhost 26555\n",
    );
    assert!(f.caddyfile().is_empty());
    f.cmd()
        .arg("sync")
        .assert()
        .success()
        .stderr(contains("routes published: 1 hostname from 1 stack"));
    assert!(
        f.caddyfile().contains("alpha-t1.localhost"),
        "{}",
        f.caddyfile()
    );
    assert!(
        f.read(&f.caddy_log()).contains("caddy "),
        "caddy was not asked"
    );
}

#[test]
fn every_gh_call_goes_through_the_configured_command() {
    let f = Fixture::new();
    let hub = f.tmp.path().join("hub");
    std::fs::create_dir_all(&hub).unwrap();
    let mut cfg = f.read(&f.tmp.path().join("gitconfig"));
    cfg.push_str(&format!(
        "[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n",
        hub.display()
    ));
    f.write(&f.tmp.path().join("gitconfig"), &cfg);
    let log = f.tmp.path().join("wrap.log");
    // a bare `gh` is a failure: only the wrapped one answers
    f.stub("gh", "echo \"bare gh: $*\" >&2; exit 97\n");
    f.stub(
        "real-gh",
        &format!(
            "case \"$1 $2\" in\n\
             \"api user\") echo someone;;\n\
             \"repo create\") mkdir -p '{hub}'/$(dirname $3) && git init -q --bare '{hub}'/$3.git;;\n\
             \"config get\") echo https;;\n\
             \"pr list\") echo '[]';;\n\
             *) exit 1;; esac\n",
            hub = hub.display()
        ),
    );
    f.stub(
        "with-token",
        &format!(
            "echo \"owner=${{RICKYARD_GH_OWNER:-}} flag=$1 $3 $4\" >> '{}'\nshift\nexec \"$@\"\n",
            log.display()
        ),
    );
    f.write_config("[forge]\nprovider = \"github\"\ngh = \"with-token --quiet real-gh\"\n");

    f.cmd()
        .args(["init", "fresh"])
        .assert()
        .success()
        .stderr(contains(
            "created https://github.com/someone/fresh.git (private)",
        ));
    let calls = f.read(&log);
    assert!(calls.contains("owner= flag=--quiet api user"), "{calls}");
    assert!(
        calls.contains("owner=someone flag=--quiet repo create"),
        "the owner the call is for is in its environment: {calls}"
    );
    assert!(
        calls.contains("owner=someone flag=--quiet config get"),
        "{calls}"
    );

    // the pull request list, too
    f.task("fresh", "t1");
    f.cmd()
        .args(["ls", "fresh"])
        .assert()
        .success()
        .stderr(contains("unavailable").not());
    assert!(f.read(&log).contains("pr list"), "{}", f.read(&log));

    // the bare word still works, and means plain `gh`
    f.write_config("forge = \"github\"\n");
    f.cmd()
        .args(["ls", "fresh"])
        .assert()
        .success()
        .stderr(contains("github unavailable").and(contains("bare gh: pr list")));

    f.write_config("[forge]\ngh = \"\"\n");
    f.cmd()
        .args(["ls", "fresh"])
        .assert()
        .failure()
        .stderr(contains("[forge] gh names no program"));
}

#[test]
fn an_empty_task_is_finished_only_after_empty_after_days() {
    let f = Fixture::new();
    f.init_project("alpha");
    let t = f.task("alpha", "fresh");
    f.cmd()
        .args(["reap", "--list"])
        .assert()
        .success()
        .stdout(contains("alpha/fresh  empty"));
    f.cmd()
        .args(["reap", "--list", "--empty-after", "1"])
        .assert()
        .success()
        .stdout(contains("alpha/fresh").not())
        .stderr(contains("nothing to reclaim"));
    // the config says the same, and the flag overrides it
    f.write_config("[reap]\nempty_after = 1\n");
    f.cmd()
        .args(["reap", "--list"])
        .assert()
        .success()
        .stdout(contains("alpha/fresh").not());
    let rows = stdout_of(f.cmd().args(["ls", "--json"]));
    assert!(!rows.contains("\"reclaim\""), "{rows}");
    f.cmd()
        .args(["reap", "--list", "--empty-after", "0"])
        .assert()
        .success()
        .stdout(contains("alpha/fresh  empty"));
    // old enough: the worktree was added two days ago
    set_age(&t.join(".git"), 2 * 86_400);
    f.cmd()
        .args(["reap", "--list"])
        .assert()
        .success()
        .stdout(contains("alpha/fresh  empty"));
}

fn sessions_dir(f: &Fixture, task: &std::path::Path) -> std::path::PathBuf {
    let dashed: String = task
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    f.home.join(".claude/projects").join(dashed)
}

#[test]
fn a_destroyed_tasks_agent_sessions_are_kept_for_a_while_and_never_read() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.write_config("[agent]\npreset = \"claude\"\n");
    let t = f.task("alpha", "gone");
    let kept = f.task("alpha", "kept");
    let sessions = sessions_dir(&f, &t);
    f.write(&sessions.join("one.jsonl"), "a conversation\n");
    f.write(&sessions.join("sub/two.jsonl"), "another\n");
    let other = sessions_dir(&f, &kept);
    f.write(&other.join("mine.jsonl"), "x\n");
    // something kept long ago, and something with no readable age
    f.write(&f.state.join("history/alpha--old.1000/x.jsonl"), "x\n");
    f.write(&f.state.join("history/alpha--odd/x.jsonl"), "x\n");

    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "gone"])
        .assert()
        .success()
        .stderr(contains("agent sessions kept for 30 days in"));
    assert!(!t.exists());
    assert!(!sessions.exists(), "the folder moved with the task");
    let stored: Vec<_> = std::fs::read_dir(f.state.join("history"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let ours = stored
        .iter()
        .find(|n| n.starts_with("alpha--gone."))
        .unwrap_or_else(|| panic!("not kept: {stored:?}"));
    let dir = f.state.join("history").join(ours);
    assert_eq!(f.read(&dir.join("one.jsonl")), "a conversation\n");
    assert_eq!(f.read(&dir.join("sub/two.jsonl")), "another\n");
    assert!(
        !stored.iter().any(|n| n == "alpha--old.1000"),
        "what was kept past its days is pruned: {stored:?}"
    );
    assert!(stored.iter().any(|n| n == "alpha--odd"), "{stored:?}");
    assert!(
        other.join("mine.jsonl").is_file(),
        "another task's is untouched"
    );

    // 0 keeps none
    f.write_config("[agent]\npreset = \"claude\"\n[reap]\nhistory_days = 0\n");
    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "kept"])
        .assert()
        .success()
        .stderr(contains("agent sessions removed with the task"));
    assert!(!other.exists());
    assert!(std::fs::read_dir(f.state.join("history"))
        .unwrap()
        .flatten()
        .all(|e| e.file_name() == "alpha--odd"));
}

#[test]
fn a_session_folder_two_tasks_share_is_not_taken_with_one_of_them() {
    let f = Fixture::new();
    // the agent names a folder for the working directory with every
    // separator a dash, so these two are one name
    f.init_project("a-b");
    f.init_project("a");
    f.write_config("[agent]\npreset = \"claude\"\n[reap]\nhistory_days = 0\n");
    let one = f.task("a-b", "c");
    let two = f.task("a", "b-c");
    let sessions = sessions_dir(&f, &one);
    assert_eq!(sessions, sessions_dir(&f, &two));
    f.write(&sessions.join("theirs.jsonl"), "x\n");
    f.cmd()
        .args(["reap", "--destroy", "--yes", "a-b", "c"])
        .assert()
        .success()
        .stderr(contains("a/b-c keeps its sessions in the same folder"));
    assert!(!one.exists());
    assert!(sessions.join("theirs.jsonl").is_file());
    // the last one to use it takes it
    f.cmd()
        .args(["reap", "--destroy", "--yes", "a", "b-c"])
        .assert()
        .success()
        .stderr(contains("agent sessions removed with the task"));
    assert!(!sessions.exists());
}

#[test]
fn a_shelved_task_keeps_its_sessions_where_they_are() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.write_config("[agent]\npreset = \"claude\"\n");
    let t = f.task("alpha", "t1");
    let sessions = sessions_dir(&f, &t);
    f.write(&sessions.join("one.jsonl"), "x\n");
    f.cmd().args(["reap", "--yes"]).assert().success();
    assert!(t.exists() && sessions.join("one.jsonl").is_file());
    assert!(!f.state.join("history").exists());
}

#[test]
fn the_task_gets_its_own_session_folder_inside_the_container() {
    let f = Fixture::new();
    let files = compose_files(27010);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    std::fs::create_dir_all(f.home.join(".claude")).unwrap();
    f.write_config("[agent]\npreset = \"claude\"\n");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let host = sessions_dir(&f, &t);
    let inside = f.home.join(".claude/projects/-app");
    assert!(
        text.contains(&format!("\"{}:{}\"", host.display(), inside.display())),
        "{text}"
    );
    assert!(
        host.is_dir(),
        "created, so the runtime does not make it root's"
    );
}

#[test]
fn sleep_stops_what_nobody_uses_and_the_stack_comes_back() {
    let f = Fixture::new();
    let files = compose_files(27110);
    f.project_with("alpha", &as_refs(&files));
    let idle = f.trusted_task("alpha", "idle");
    let busy = f.trusted_task("alpha", "busy");
    f.task("alpha", "never-up");
    f.cmd().args(["up", "alpha", "idle"]).assert().success();
    f.cmd().args(["up", "alpha", "busy"]).assert().success();
    age(&f, &idle);

    // nothing is stopped without --apply
    f.cmd()
        .arg("sleep")
        .assert()
        .success()
        .stdout(contains("alpha/idle").and(contains("alpha/busy")))
        .stdout(contains("never-up").not())
        .stderr(contains("1 would be stopped"));
    assert!(f.runtime.join("alpha-idle.app.state").exists());

    let json = stdout_of(f.cmd().args(["sleep", "--json"]));
    let doc: serde_json::Value = serde_json::from_str(&json).expect(&json);
    assert_eq!(doc["format"], 1);
    assert_eq!(doc["applied"], false);
    let stacks = doc["stacks"].as_array().unwrap();
    let row = |task: &str| stacks.iter().find(|s| s["task"] == task).unwrap().clone();
    assert_eq!(row("idle")["action"], "stop");
    assert!(
        row("idle")["idle_hours"].as_f64().unwrap() > 1000.0,
        "{json}"
    );
    assert!(row("idle")["signal"].is_string(), "{json}");
    assert!(row("busy")["idle_hours"].as_f64().unwrap() < 1.0, "{json}");
    assert_eq!(row("busy")["action"], "keep");

    // a stack someone is in stays up, however idle it looks
    f.write_config("[sleep]\nbusy = \"test $DEV_SLUG = idle\"\n");
    f.cmd()
        .args(["sleep", "--apply"])
        .assert()
        .success()
        .stdout(contains("in use ([sleep] busy)"))
        .stderr(contains("nothing to stop"));
    assert!(f.runtime.join("alpha-idle.app.state").exists());
    // nor one whose agent is configured but does not resolve: its sessions
    // cannot be found, which is not the same as there being none
    f.write_config("[projects.alpha.agent]\npreset = \"nope\"\n");
    f.cmd()
        .args(["sleep", "--apply"])
        .assert()
        .success()
        .stdout(contains("its last use could not be read").and(contains("one of claude, codex")))
        .stderr(contains("nothing to stop"));
    assert!(f.runtime.join("alpha-idle.app.state").exists());
    f.write_config("");

    f.cmd()
        .args(["sleep", "--apply"])
        .assert()
        .success()
        .stderr(contains("stopping alpha/idle").and(contains("1 stopped; nothing was deleted")));
    assert!(!f.runtime.join("alpha-idle.app.state").exists());
    assert!(f.runtime.join("alpha-busy.app.state").exists());
    assert!(
        !f.runtime.join("alpha-idle.volumes-removed").exists(),
        "sleep never deletes"
    );
    assert!(idle.is_dir() && f.state.join("stacks/alpha--idle").is_file());
    assert!(f.state.join("asleep/alpha--idle").is_file());
    let rows = stdout_of(f.cmd().args(["ls", "--json", "--no-fetch"]));
    let doc: serde_json::Value = serde_json::from_str(&rows).expect(&rows);
    let flags = doc["tasks"]
        .as_array()
        .unwrap_or_else(|| panic!("{rows}"))
        .iter()
        .find(|t| t["task"] == "idle")
        .map(|t| t["flags"].to_string())
        .unwrap_or_default();
    assert!(flags.contains("asleep"), "{flags}");
    assert!(
        !flags.contains("preview-down"),
        "asleep is not a dead preview: {flags}"
    );

    // a verb that needs the stack wakes it
    f.cmd()
        .args(["sh", "alpha", "idle", "--", "pwd"])
        .assert()
        .success()
        .stderr(contains("alpha/idle was asleep; waking it"))
        .stdout(contains(idle.to_string_lossy().as_ref()));
    assert!(f.runtime.join("alpha-idle.app.state").exists());
    assert!(!f.state.join("asleep/alpha--idle").exists());

    // one taken down by hand is not woken
    f.cmd().args(["down", "alpha", "busy"]).assert().success();
    f.cmd()
        .args(["sh", "alpha", "busy", "--", "pwd"])
        .assert()
        .failure()
        .stderr(contains("rickyard up alpha busy"));
    let _ = busy;
}

#[test]
fn sleep_idlest_takes_one_stack_and_never_one_just_used() {
    let f = Fixture::new();
    let files = compose_files(27210);
    f.project_with("alpha", &as_refs(&files));
    let a = f.trusted_task("alpha", "a");
    let b = f.trusted_task("alpha", "b");
    f.trusted_task("alpha", "c");
    for slug in ["a", "b", "c"] {
        f.cmd().args(["up", "alpha", slug]).assert().success();
    }
    // a is the oldest; b is old, but under the default threshold's reach
    // either way; c was used just now
    age(&f, &a);
    age(&f, &b);
    set_age(&b.join("log/stack-up.log"), 3 * 3600);

    f.cmd()
        .args(["sleep", "--idlest", "--apply"])
        .assert()
        .success()
        .stdout(contains("the idlest"))
        .stderr(contains("stopping alpha/a").and(contains("1 stopped")));
    assert!(!f.runtime.join("alpha-a.app.state").exists());
    assert!(f.runtime.join("alpha-b.app.state").exists());
    assert!(f.runtime.join("alpha-c.app.state").exists());

    // next in line is b, though it is under the eight hours
    f.cmd()
        .args(["sleep", "--idlest", "--apply"])
        .assert()
        .success()
        .stderr(contains("stopping alpha/b"));
    // and c, used minutes ago, is never taken
    f.cmd()
        .args(["sleep", "--idlest", "--apply"])
        .assert()
        .success()
        .stdout(contains("minutes ago"))
        .stderr(contains("nothing to stop"));
    assert!(f.runtime.join("alpha-c.app.state").exists());
}

#[test]
fn doctor_finds_what_reap_does_not_take_and_fixes_only_when_told() {
    let f = Fixture::new();
    let files = compose_files(27310);
    let p = f.project_with("alpha", &as_refs(&files));
    // merged, with litter in it
    let stray = f.task("alpha", "stray");
    f.write(&stray.join("work.txt"), "x\n");
    f.git(&stray, &["add", "."]);
    f.git(&stray, &["commit", "-q", "-m", "work"]);
    f.git(&stray, &["push", "-q", "origin", "stray"]);
    let stray_sha = f.git(&stray, &["rev-parse", "HEAD"]);
    f.write(&stray.join("notes/todo.md"), "remember\n");
    f.write(&stray.join("scratch.txt"), "scratch\n");
    // merged, and edited since: that is work, not litter
    let edited = f.task("alpha", "edited");
    f.write(&edited.join("e.txt"), "x\n");
    f.git(&edited, &["add", "."]);
    f.git(&edited, &["commit", "-q", "-m", "e"]);
    f.git(&edited, &["push", "-q", "origin", "edited"]);
    let edited_sha = f.git(&edited, &["rev-parse", "HEAD"]);
    f.write(&edited.join("e.txt"), "changed\n");
    // a merged branch with no worktree, and an unmerged one
    let bare = p.join(".bare");
    f.git(&bare, &["branch", "left-behind", &stray_sha]);
    f.git(&bare, &["branch", "still-mine", &stray_sha]);
    // a route record for a task that is gone
    f.write(
        &f.state.join("stacks/alpha--ghost"),
        "alpha-ghost.localhost 27399\n",
    );
    // a stack whose worktree went away under it
    let orphan = f.trusted_task("alpha", "orphan");
    f.cmd().args(["up", "alpha", "orphan"]).assert().success();
    f.git(
        &bare,
        &["worktree", "remove", "--force", orphan.to_str().unwrap()],
    );
    f.write(
        &f.runtime.join("dangling-images"),
        "sha256:aaa\nsha256:bbb\n",
    );
    f.write(
        &f.runtime.join("dangling-volumes"),
        &format!(
            "{}\n{}\nalpha_named_cache\n",
            "a".repeat(64),
            "b".repeat(64)
        ),
    );
    // the second is named by someone, for all that its name looks generated
    f.write(
        &f.runtime.join("anonymous-volumes"),
        &format!("{}\n", "a".repeat(64)),
    );
    let prs = f.tmp.path().join("prs.json");
    let pr = |n: u32, branch: &str, sha: &str| {
        format!(
            r#"{{"number":{n},"state":"MERGED","url":"https://example.invalid/pr/{n}","headRefName":"{branch}","headRefOid":"{sha}","title":"{branch}"}}"#
        )
    };
    f.write(
        &prs,
        &format!(
            "[{},{},{}]",
            pr(1, "stray", &stray_sha),
            pr(2, "edited", &edited_sha),
            pr(3, "left-behind", &stray_sha)
        ),
    );
    f.stub_gh(&prs);
    f.write_config(
        "forge = \"github\"\n[doctor]\nchecks = [\"echo the battery is low; echo more; exit 3\", \"true\", \"exit 4\"]\n",
    );

    let out = f.cmd().arg("doctor").assert().failure();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(
        stdout.contains("alpha/stray  merged; 2 untracked files"),
        "{stdout}"
    );
    assert!(!stdout.contains("alpha/edited"), "{stdout}");
    assert!(
        stdout.contains("alpha/ghost  alpha-ghost.localhost -> :27399"),
        "{stdout}"
    );
    // the orphaned stack's own record is one more
    assert!(
        stdout.contains("alpha/orphan  alpha-orphan.localhost"),
        "{stdout}"
    );
    assert!(stdout.contains("alpha-orphan  1 container"), "{stdout}");
    assert!(stdout.contains("2 images"), "{stdout}");
    assert!(
        stdout.contains("1 volume "),
        "a named volume is somebody's: {stdout}"
    );
    assert!(
        stdout.contains("alpha/left-behind  #3 is merged"),
        "{stdout}"
    );
    assert!(!stdout.contains("still-mine"), "{stdout}");
    assert!(
        stdout.contains("exit 3  the battery is low"),
        "a failing check is a finding, its first line the message: {stdout}"
    );
    assert!(
        stdout.contains("exit 4  exited 4 and said nothing"),
        "{stdout}"
    );
    assert!(
        stderr.contains("9 findings left; `--fix` acts on the ones it can"),
        "{stderr}"
    );
    // nothing changed
    assert!(stray.join("scratch.txt").is_file());
    assert!(f.state.join("stacks/alpha--ghost").is_file());
    assert!(f.runtime.join("alpha-orphan.app.state").exists());

    // --fix without a terminal needs --yes
    f.cmd()
        .args(["doctor", "--fix"])
        .assert()
        .failure()
        .stderr(contains("say --yes to fix without a terminal"));

    let out = f
        .cmd()
        .args(["doctor", "--fix", "--yes"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    // the user's checks are the only findings a fix cannot touch
    assert!(stderr.contains("2 findings left"), "{stderr}");
    assert!(!stray.join("scratch.txt").exists() && !stray.join("notes").exists());
    assert!(
        stray.join("work.txt").is_file(),
        "tracked files are not litter"
    );
    let archives: Vec<_> = std::fs::read_dir(f.state.join("salvage"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(archives.len(), 1, "{archives:?}");
    let listing = std::process::Command::new("tar")
        .arg("-tzf")
        .arg(&archives[0])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&listing.stdout).to_string();
    assert!(
        listing.contains("notes/todo.md") && listing.contains("scratch.txt"),
        "{listing}"
    );
    assert!(!f.state.join("stacks/alpha--ghost").exists());
    assert!(!f.runtime.join("alpha-orphan.app.state").exists());
    assert!(!f.runtime.join("dangling-images").exists());
    // only the anonymous one went: the two that someone named are still there
    assert_eq!(
        f.read(&f.runtime.join("dangling-volumes")),
        format!("{}\nalpha_named_cache\n", "b".repeat(64))
    );
    assert!(!f.git_ok(
        &bare,
        &["rev-parse", "--verify", "-q", "refs/heads/left-behind"]
    ));
    assert!(f.git_ok(
        &bare,
        &["rev-parse", "--verify", "-q", "refs/heads/still-mine"]
    ));

    // and now reap takes the task the litter was keeping
    f.cmd()
        .args(["reap", "--list"])
        .assert()
        .success()
        .stdout(contains("alpha/stray  merged #1"));

    // a clean machine exits zero
    f.write_config("forge = \"github\"\n");
    f.cmd()
        .arg("doctor")
        .assert()
        .success()
        .stderr(contains("nothing else to report"));
}

#[test]
fn doctor_leaves_a_stack_it_did_not_start() {
    let f = Fixture::new();
    f.init_project("alpha");
    // a compose project of the same shape, started by hand from a directory
    // that is gone: not ours, so not ours to remove
    f.write(&f.runtime.join("alpha-byhand.app.state"), "running\n");
    f.write(
        &f.runtime.join("alpha-byhand.app.dir"),
        "/nonexistent/place\n",
    );
    f.write(
        &f.runtime.join("alpha-byhand.app.files"),
        "/somewhere/docker-compose.yml\n",
    );
    f.cmd()
        .args(["doctor", "--fix", "--yes"])
        .assert()
        .success()
        .stdout(contains("alpha-byhand").not());
    assert!(f.runtime.join("alpha-byhand.app.state").exists());
}

#[test]
fn the_carry_list_brings_tools_files_and_variables_into_a_task() {
    let f = Fixture::new();
    let files = compose_files(27410);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.trusted_task("alpha", "t2");
    let tool = f.tmp.path().join("host-tools/review");
    f.write(&tool, "#!/bin/sh\necho review v1\n");
    let login = f.tmp.path().join("host-login/auth.json");
    f.write(&login, "{\"orgs\":[\"alpha\",\"beta\"]}\n");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&login, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let shared = f.tmp.path().join("host-shared");
    std::fs::create_dir_all(&shared).unwrap();
    let config = |filter: &str| {
        format!(
            "[carry.review]\nsource = \"{tool}\"\ndest = \"cr\"\nenv = {{ REVIEW_NO_UPDATE = \"1\" }}\n\
             [carry.login]\nsource = \"{login}\"\ndest = \"~/.review/auth.json\"\nrun = \"{filter}\"\n\
             [carry.shared]\nsource = \"{shared}\"\nmode = \"read-only\"\n\
             [carry.absent]\nsource = \"{missing}\"\nmode = \"read-only\"\n\
             [carry.token]\nsource = \"env:HOST_TOKEN\"\ndest = \"INSIDE_TOKEN\"\n\
             [carry.unset]\nsource = \"env:NOT_SET_ANYWHERE\"\n",
            tool = tool.display(),
            login = login.display(),
            shared = shared.display(),
            missing = f.tmp.path().join("nope").display(),
        )
    };
    // the filter sees which task it is for, and the source
    f.write_config(&config(
        "test $DEV_SLUG = t1 && echo for-$DEV_PROJECT-$DEV_SLUG && cat $DEV_CARRY_SOURCE",
    ));
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("carry absent:").and(contains("does not exist on this host; skipped")));
    f.cmd().args(["up", "alpha", "t2"]).assert().success();
    let text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let shared_real = shared.canonicalize().unwrap();
    assert!(
        text.contains(&format!(
            "\"{}:{}:ro\"",
            shared_real.display(),
            shared.display()
        )),
        "{text}"
    );
    assert!(!text.contains("nope"), "{text}");

    let out = stdout_of(
        f.cmd().env("HOST_TOKEN", "s3cret").args([
            "sh",
            "alpha",
            "t1",
            "--",
            "sh",
            "-c",
            "echo path=$PATH; echo tok=$INSIDE_TOKEN; echo upd=$REVIEW_NO_UPDATE; echo unset=[$NOT_SET_ANYWHERE]",
        ]),
    );
    assert!(out.contains("/opt/rickyard/carry:"), "{out}");
    assert!(out.contains("tok=s3cret"), "{out}");
    assert!(out.contains("upd=1"), "{out}");
    assert!(out.contains("unset=[]"), "{out}");
    let carry = f.state.join("carry");
    assert_eq!(f.read(&carry.join("cr")), "#!/bin/sh\necho review v1\n");
    let inside = f.home.join(".review/auth.json");
    assert_eq!(
        f.read(&inside),
        "for-alpha-t1\n{\"orgs\":[\"alpha\",\"beta\"]}\n"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&inside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the file keeps the mode it has on the host");
    }
    // the secret was never on a command line
    assert!(!f.calls().contains("orgs"), "{}", f.calls());

    // not for this task: nothing is carried, and what an earlier entry left goes
    f.cmd()
        .args(["sh", "alpha", "t2", "--", "true"])
        .assert()
        .success();
    assert!(
        !inside.exists(),
        "a login for another task was left in place"
    );

    // a new version on the host is carried on the next entry
    f.write(&tool, "#!/bin/sh\necho review v2 with more\n");
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "true"])
        .assert()
        .success()
        .stderr(contains("carrying the host's cr into /opt/rickyard/carry"));
    assert!(f.read(&carry.join("cr")).contains("v2"));
    assert!(inside.is_file());

    // gone from the host: gone from the task
    std::fs::remove_file(&login).unwrap();
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "true"])
        .assert()
        .success();
    assert!(!inside.exists());

    // the agent gets the same list
    f.native_agent("fake-agent", "1.0.0");
    f.write(&login, "{}\n");
    let mut with_agent = config("cat $DEV_CARRY_SOURCE");
    with_agent.push_str("[agent]\ncommand = \"fake-agent\"\n");
    f.write_config(&with_agent);
    let out = stdout_of(f.cmd().args(["agent", "alpha", "t1"]));
    assert!(out.contains("/opt/rickyard/carry:"), "{out}");
    assert_eq!(f.read(&inside), "{}\n");
}

#[test]
fn a_carry_entry_that_means_nothing_is_refused_before_the_stack_comes_up() {
    let f = Fixture::new();
    let files = compose_files(27510);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.write_config("[carry.bad]\nsource = \"/opt/tool\"\nrun = \"filter\"\n");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("[carry.bad] run needs a path for dest"));
    f.write_config("[carry.bad]\nsource = \"/opt/tool\"\nmode = \"sideways\"\n");
    f.cmd().args(["ls"]).assert().failure();
    assert!(!f.runtime.join("alpha-t1.app.state").exists());
}

#[test]
fn share_bundles_a_page_and_says_what_it_still_loads() {
    let f = Fixture::new();
    let site = f.tmp.path().join("site");
    f.write(&site.join("style.css"), "body{margin:0}\n");
    f.write(&site.join("app.js"), "console.log(1)\n");
    f.write(
        &site.join("deck.html"),
        "<html><head><link rel=\"stylesheet\" href=\"style.css\"></head>\
         <body><script src=\"app.js\"></script><a href=\"https://example.com\">a link</a></body></html>\n",
    );
    let out = f.tmp.path().join("out");
    f.cmd()
        .args(["share"])
        .arg(site.join("deck.html"))
        .arg("--dir")
        .arg(&out)
        .assert()
        .success()
        .stdout(contains("network requests: 0"));
    let html = f.read(&out.join("deck.html"));
    assert!(
        html.contains("<style>\nbody{margin:0}\n\n</style>"),
        "{html}"
    );
    assert!(html.contains("console.log(1)"), "{html}");
    assert!(!html.contains("href=\"style.css\""), "{html}");

    // the page itself is never written over, by a link of either kind
    std::fs::create_dir_all(site.join("links")).unwrap();
    std::fs::hard_link(site.join("deck.html"), site.join("links/hard.html")).unwrap();
    std::os::unix::fs::symlink(site.join("deck.html"), site.join("links/soft.html")).unwrap();
    for alias in ["hard.html", "soft.html"] {
        f.cmd()
            .args(["share"])
            .arg(site.join("deck.html"))
            .arg(alias)
            .arg("--dir")
            .arg(site.join("links"))
            .assert()
            .failure()
            .stderr(contains("is the page itself"));
    }
    assert!(f
        .read(&site.join("deck.html"))
        .contains("href=\"style.css\""));

    // [share] dir, a name, and a page that is not self-contained
    f.write_config(&format!(
        "[share]\ndir = \"{}\"\n",
        f.tmp.path().join("cfg-out").display()
    ));
    f.write(
        &site.join("remote.html"),
        "<p>hi</p><script src=\"https://cdn.example.invalid/x.js\"></script><img src=\"missing.png\">\n",
    );
    f.cmd()
        .args(["share"])
        .arg(site.join("remote.html"))
        .arg("talk.html")
        .assert()
        .failure()
        .stdout(
            contains("network requests: 1")
                .and(contains("https://cdn.example.invalid/x.js"))
                .and(contains("local files not inlined: 1")),
        )
        .stderr(contains("not self-contained"));
    let html = f.read(&f.tmp.path().join("cfg-out/talk.html"));
    assert!(
        html.starts_with("<!doctype html>"),
        "a fragment becomes a document: {html}"
    );
    f.cmd()
        .args(["share", "/no/such/page.html"])
        .assert()
        .failure()
        .stderr(contains("no such file"));
}

#[test]
fn completion_knows_the_new_verbs_and_flags() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    let verbs = stdout_of(f.cmd().args(["complete", "verbs"]));
    for verb in ["sleep", "doctor", "which", "sync", "share"] {
        assert!(verbs.lines().any(|l| l == verb), "{verb} missing: {verbs}");
    }
    let line = |words: &[&str]| -> String {
        let mut c = f.cmd();
        c.args(["complete", "line", &words.len().to_string()]);
        c.args(words);
        stdout_of(&mut c)
    };
    assert!(line(&["which", ""]).contains("alpha"));
    assert_eq!(line(&["which", "alpha", ""]).trim(), "t1");
    assert!(line(&["reap", "--"]).contains("--empty-after"));
    // the value of a valued flag is free text, not a name
    assert_eq!(line(&["reap", "--empty-after", ""]).trim(), "");
    let sleep = line(&["sleep", "--"]);
    for flag in ["--apply", "--json", "--idlest", "--idle-hours"] {
        assert!(sleep.contains(flag), "{flag} missing: {sleep}");
    }
    assert!(line(&["doctor", "--"]).contains("--fix"));
    assert_eq!(line(&["share", ""]).trim(), ":file");
    assert_eq!(line(&["share", "x.html", "--dir", ""]).trim(), ":file");
    assert_eq!(line(&["sync", ""]).trim(), "");
}

#[test]
fn sleep_goes_by_whichever_agent_was_used_last() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(27910)));
    let t = f.trusted_task("alpha", "t1");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    age(&f, &t);
    let agents = "[agents.one]\ncommand = \"one\"\nsessions = \"~/.one/{cwd}\"\n\
                  [agents.two]\ncommand = \"two\"\nsessions = \"~/.two/{cwd}\"\n";
    f.write_config(agents);
    let row = |f: &Fixture| -> serde_json::Value {
        let json = stdout_of(f.cmd().args(["sleep", "--json"]));
        let doc: serde_json::Value = serde_json::from_str(&json).expect(&json);
        doc["stacks"][0].clone()
    };
    assert_eq!(row(&f)["action"], "stop");
    // the default is not the only one looked at, nor the first
    let name = sessions_dir(&f, &t);
    let name = name.file_name().unwrap();
    for (used, unused) in [(".two", ".one"), (".one", ".two")] {
        for dir in [used, unused] {
            f.write(&f.home.join(dir).join(name).join("s.jsonl"), "x\n");
        }
        set_age(
            &f.home.join(unused).join(name).join("s.jsonl"),
            6 * 365 * 86_400,
        );
        assert_eq!(row(&f)["action"], "keep", "{used}");
        assert_eq!(row(&f)["signal"], "agent", "{used}");
    }
    // idle by both, but one more agent cannot say
    for dir in [".one", ".two"] {
        set_age(
            &f.home.join(dir).join(name).join("s.jsonl"),
            6 * 365 * 86_400,
        );
    }
    assert_eq!(row(&f)["action"], "stop");
    f.write_config(&format!("{agents}[agents.broken]\npreset = \"nope\"\n"));
    let broken = row(&f);
    assert_eq!(broken["action"], "keep");
    assert!(
        broken["reason"].as_str().unwrap().contains("agent broken"),
        "{broken}"
    );
}
