//! The stack engine against a stub runtime whose container state is a
//! file: trust gate, compose lifecycle, ports, env, override, hooks, the
//! detached launch and its watcher, container entry, routes, Caddy,
//! secrets, and the script driver.

mod fixture;

use fixture::{as_refs, compose_files, Fixture};
use predicates::prelude::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

fn contains(s: &str) -> predicates::str::ContainsPredicate {
    predicate::str::contains(s)
}

/// A one-shot HTTP server on `port` answering 200 with `body`, `n` times.
fn serve_once(port: u16, body: &'static str, n: usize) -> std::thread::JoinHandle<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("port free for the test server");
    std::thread::spawn(move || {
        for _ in 0..n {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    })
}

fn wait_for<F: Fn() -> bool>(what: &str, f: F) {
    for _ in 0..100 {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn up_refuses_an_untrusted_dev_directory() {
    let f = Fixture::new();
    let files = compose_files(23010);
    f.project_with("alpha", &as_refs(&files));
    f.task("alpha", "t1");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("not trusted").and(contains("rickyard trust alpha t1")));
    assert!(f.calls().is_empty(), "nothing ran");
    assert!(!f.root.join("alpha/t1/log/stack-up.run").exists());
}

#[test]
fn a_task_holding_files_the_project_approved_runs_without_asking() {
    let f = Fixture::new();
    let files = compose_files(24410);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    // the task's own worktree was never approved; its files were, in t1
    f.task("alpha", "t2");
    f.cmd()
        .args(["task", "alpha", "t2"])
        .assert()
        .success()
        .stdout(contains("trust     ok (same as approved in alpha/t1)\n"));
    f.cmd().args(["up", "alpha", "t2"]).assert().success();
    f.cmd()
        .args(["sh", "alpha", "t2", "--", "sh", "-c", "echo $DEV_SLUG"])
        .assert()
        .success()
        .stdout(contains("t2\n"));
    f.native_agent("fake-agent", "1.0.0");
    f.write_config("[agent]\ncommand = \"fake-agent\"\ncarry = true\n");
    f.cmd()
        .env("STUB_PLATFORM", fixture::host_platform())
        .args(["agent", "alpha", "t2"])
        .assert()
        .success()
        .stdout(contains("fake-agent 1.0.0").and(contains("slug=t2")));
    // and a change in it is still refused, before anything runs
    f.cmd().args(["down", "alpha", "t2"]).assert().success();
    let before = f.calls();
    let t2 = f.root.join("alpha/t2");
    let stack = f.read(&t2.join(".dev/stack.toml"));
    f.write(
        &t2.join(".dev/stack.toml"),
        &format!("{stack}\n# changed\n"),
    );
    f.cmd()
        .args(["up", "alpha", "t2"])
        .assert()
        .failure()
        .stderr(contains("modified  .dev/stack.toml"));
    assert_eq!(f.calls(), before, "nothing ran");
}

#[test]
fn up_runs_the_compose_lifecycle_in_order() {
    let f = Fixture::new();
    let files = compose_files(23110);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");

    let out = f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    // the watcher relayed the worker's steps in order
    let steps: Vec<usize> = [
        "==> allocating ports",
        "==> generating the compose override",
        "==> hook pre-up",
        "==> docker compose up --build",
        "==> provision: echo provisioned",
        "==> provision: echo again",
        "==> hook post-provision",
        "==> serve:",
        "==> publishing routes",
        "==> hook post-up",
        "==> alpha/t1 is up at https://alpha-t1.localhost",
    ]
    .iter()
    .map(|s| {
        stderr
            .find(s)
            .unwrap_or_else(|| panic!("missing step {s:?} in:\n{stderr}"))
    })
    .collect();
    assert!(
        steps.windows(2).all(|w| w[0] < w[1]),
        "steps out of order:\n{stderr}"
    );
    assert!(stdout.contains("Hand the url to your reviewer beside the PR link, not in the PR body"));
    assert!(stdout.contains("url       https://alpha-t1.localhost "));

    // env file: template copied, our keys written, template's stale port overwritten
    let env = f.read(&t.join(".env"));
    assert!(env.contains("KEEP=1\n"), "{env}");
    assert!(env.contains("WEB_PORT=23110\n"), "{env}");
    assert!(env.contains("API_PORT=23111\n"), "{env}");
    assert!(env.contains("HOST=http://alpha-t1.localhost\n"), "{env}");
    assert!(env.contains("NAME=alpha-t1\n"), "{env}");
    assert!(env.contains("API=23111\n"), "{env}");
    assert!(!env.contains("WANTED_TOKEN"), "a declaration reads nothing");
    assert!(stderr.contains("this project wants WANTED_TOKEN and you have not provided one"));

    // generated override: the .bare mount at its own path, loopback publish, extra mount
    let override_text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let bare = f.root.join("alpha/.bare").canonicalize().unwrap();
    assert!(
        override_text.contains(&format!("\"{0}:{0}\"", bare.display())),
        "{override_text}"
    );
    assert!(
        override_text.contains("\"127.0.0.1:23110:3000\""),
        "{override_text}"
    );
    assert!(override_text.contains(":/extra\""), "{override_text}");
    assert!(t.join("extra").is_dir(), "mount source pre-created");
    if cfg!(target_os = "linux") {
        assert!(override_text.contains("user: \""), "{override_text}");
    }

    // the runtime saw what it should
    let calls = f.calls();
    assert!(calls.contains("compose -p alpha-t1 -f "), "{calls}");
    assert!(calls.contains("up --build -d --remove-orphans"), "{calls}");
    assert!(calls.contains("volume create shared_cache"), "{calls}");
    assert!(
        calls.contains("exec alpha-t1.app: sh -c echo provisioned > provisioned.txt"),
        "{calls}"
    );
    assert_eq!(f.read(&t.join("provisioned.txt")), "provisioned\nagain\n");
    assert!(
        calls.contains("exec -d -w /app"),
        "serve is detached: {calls}"
    );

    // hooks ran in the worktree with the task env
    for hook in ["pre-up", "post-provision", "post-up"] {
        let marker = f.read(&t.join(format!("hook-{hook}.txt")));
        assert_eq!(marker.trim(), "t1 alpha-t1.localhost 23110", "{hook}");
    }
    assert!(!t.join("hook-pre-down.txt").exists());

    // routes: preview first, extra host after; marker says done=0
    let record = f.read(&f.state.join("stacks/alpha--t1"));
    assert_eq!(
        record,
        "alpha-t1.localhost 23110\nalpha-t1-mail.localhost 23111\n"
    );
    assert!(f.read(&t.join("log/stack-up.run")).contains("done=0"));
    assert!(f
        .read(&t.join("log/stack-up.log"))
        .contains("==> publishing routes"));

    // up again: ports kept, fresh provision step skipped, still idempotent
    f.write(&t.join("node_modules/.package-lock.json"), "{}");
    let out = f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(stderr.contains("(fresh, skipped)"), "{stderr}");
    assert_eq!(f.read(&t.join("provisioned.txt")), "provisioned\n");
    assert!(f.read(&t.join(".env")).contains("WEB_PORT=23110\n"));

    // a second task takes the next slot
    f.trusted_task("alpha", "t2");
    f.cmd().args(["up", "alpha", "t2"]).assert().success();
    assert!(f
        .read(&f.root.join("alpha/t2/.env"))
        .contains("WEB_PORT=23120\n"));
    assert!(f
        .read(&f.root.join("alpha/t2/.env"))
        .contains("API_PORT=23121\n"));
}

#[test]
fn sh_enters_the_app_container_by_state() {
    let f = Fixture::new();
    let files = compose_files(23210);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "true"])
        .assert()
        .failure()
        .stderr(contains("has no app container").and(contains("rickyard up alpha t1")));
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd()
        .args([
            "sh",
            "alpha",
            "t1",
            "--",
            "sh",
            "-c",
            "echo $STUB_CONTAINER $STUB_WORKDIR $DEV_SLUG $DEV_PROJECT; pwd",
        ])
        .assert()
        .success()
        .stdout(contains("alpha-t1.app /app t1 alpha\n").and(contains("alpha/t1\n")));
    // -it only with a terminal: piped, the exec had none, and -i alone
    // carries the pipe in
    assert!(!f.calls().contains("exec -it"), "{}", f.calls());
    assert!(
        f.calls().contains("docker exec -i -w /app"),
        "{}",
        f.calls()
    );
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "cat"])
        .write_stdin("piped in\n")
        .assert()
        .success()
        .stdout(contains("piped in\n"));
    std::fs::write(f.runtime.join("alpha-t1.app.state"), "created\n").unwrap();
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "true"])
        .assert()
        .failure()
        .stderr(contains("created but not running").and(contains("rickyard down alpha t1")));
    std::fs::write(f.runtime.join("alpha-t1.app.state"), "exited\n").unwrap();
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "true"])
        .assert()
        .failure()
        .stderr(contains("container is exited").and(contains("rickyard up alpha t1")));
}

#[test]
fn down_keeps_and_destroy_drops() {
    let f = Fixture::new();
    let files = compose_files(23310);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    assert!(f.runtime.join("alpha-t1.app.state").exists());

    f.cmd()
        .args(["down", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("hook pre-down")
                .and(contains("hook post-down"))
                .and(contains("port claim are kept")),
        );
    assert!(!f.runtime.join("alpha-t1.app.state").exists());
    assert!(!f.runtime.join("alpha-t1.volumes-removed").exists());
    assert!(
        f.state.join("stacks/alpha--t1").exists(),
        "route record kept"
    );
    assert!(
        f.read(&t.join(".env")).contains("WEB_PORT=23310"),
        "port claim kept"
    );
    assert_eq!(
        f.read(&t.join("hook-pre-down.txt")).trim(),
        "t1 alpha-t1.localhost 23310"
    );

    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd()
        .args(["down", "--destroy", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("route record removed"));
    assert!(f.runtime.join("alpha-t1.volumes-removed").exists());
    assert!(!f.state.join("stacks/alpha--t1").exists());
    assert!(!f.state.join("tasks/alpha--t1").exists());
    assert!(t.join(".git").exists(), "never the worktree");
    assert!(
        f.runtime.join("volume.shared_cache").exists(),
        "never the shared caches"
    );
}

#[test]
fn a_failed_launch_is_reported_with_its_log() {
    let f = Fixture::new();
    let files = compose_files(23410);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd()
        .env("STUB_UP_MODE", "die")
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(
            contains("failed to come up (rc=1)").and(contains("boom: the stub was told to die")),
        )
        .stderr(contains("up failed (rc=1)"));
    assert!(f.read(&t.join("log/stack-up.run")).contains("done=1"));
    assert!(
        !f.state.join("stacks/alpha--t1").exists(),
        "nothing published"
    );
}

#[test]
fn detach_reattach_and_sh_wait_on_the_marker() {
    let f = Fixture::new();
    let files = compose_files(23510);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd()
        .env("STUB_UP_MODE", "slow")
        .env("STUB_UP_DELAY", "3")
        .args(["up", "--detach", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("launch running as pid"));
    let marker = f.read(&t.join("log/stack-up.run"));
    assert!(
        marker.starts_with("pid=") && !marker.contains("done="),
        "{marker}"
    );
    // sh waits the same way instead of refusing, then enters
    f.cmd()
        .args([
            "sh",
            "alpha",
            "t1",
            "--",
            "sh",
            "-c",
            "echo entered $STUB_CONTAINER",
        ])
        .assert()
        .success()
        .stderr(contains("still coming up; waiting").and(contains("alpha/t1 is up")))
        .stdout("entered alpha-t1.app\n");
    assert!(f.read(&t.join("log/stack-up.run")).contains("done=0"));
    // up on a finished launch just runs again
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
}

#[test]
fn down_stops_a_launch_in_progress() {
    let f = Fixture::new();
    let files = compose_files(23610);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd()
        .env("STUB_UP_MODE", "hang")
        .args(["up", "-d", "alpha", "t1"])
        .assert()
        .success();
    // a second up attaches rather than starting another
    f.cmd()
        .env("STUB_UP_MODE", "hang")
        .args(["up", "-d", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("already coming up"));
    // the worker has to have reached its compose up, or there is no child
    // yet for `down` to be shown to have stopped
    wait_for("the worker's compose up to start", || {
        f.runtime.join("alpha-t1.up.pid").is_file()
    });
    let pid: i32 = f
        .read(&t.join("log/stack-up.run"))
        .trim()
        .strip_prefix("pid=")
        .unwrap()
        .parse()
        .unwrap();
    f.cmd()
        .args(["down", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("stopping the launch in progress"));
    let gone = |pid: i32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(true)
    };
    wait_for("worker to die", || gone(pid));
    // and what it was running: a compose up left behind would go on
    // starting containers after `down` said the task is down
    let child: i32 = f
        .read(&f.runtime.join("alpha-t1.up.pid"))
        .trim()
        .parse()
        .unwrap();
    wait_for("the worker's compose up to die", || gone(child));
}

#[test]
fn the_watcher_relays_a_log_that_is_not_utf8() {
    let f = Fixture::new();
    let files = compose_files(24110);
    f.project_with("alpha", &as_refs(&files));
    let t = f.task("alpha", "t1");
    // bytes that are no character at all, and a character cut in two by a pause
    f.write(
        &t.join(".dev/hooks/pre-up"),
        "#!/bin/sh\necho '==> before'\nsleep 0.5\nprintf '\\377\\376 caf\\303'\nsleep 0.5\nprintf '\\251\\n'\necho '==> after'\n",
    );
    f.cmd().args(["trust", "alpha", "t1"]).assert().success();
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("==> before")
                .and(contains("café"))
                .and(contains("==> after"))
                .and(contains("alpha/t1 is up")),
        );
}

#[test]
fn a_manifest_with_no_env_section_writes_dot_env() {
    let f = Fixture::new();
    let files = vec![
        (
            ".dev/stack.toml",
            "[stack]\ndriver = \"script\"\n[ports]\nweb = { from = 24310, env = \"PORT\", preview = true }\n",
            false,
        ),
        (".dev/hooks/up", "#!/bin/sh\ntrue\n", true),
        (".dev/hooks/down", "#!/bin/sh\ntrue\n", true),
        // present but not executable: named, not run, not an error
        (".dev/hooks/post-up", "#!/bin/sh\nexit 1\n", false),
    ];
    f.project_with("beta", &files);
    let t = f.trusted_task("beta", "t1");
    f.cmd()
        .args(["up", "beta", "t1"])
        .assert()
        .success()
        .stderr(contains("wrote PORT into .env"));
    assert_eq!(f.read(&t.join(".env")), "PORT=24310\n");
    // a second up keeps the slot and rewrites nothing
    f.cmd()
        .args(["up", "beta", "t1"])
        .assert()
        .success()
        .stderr(contains("24310 (kept)").and(contains("wrote PORT").not()));
    f.cmd()
        .args(["test", "beta", "t1"])
        .assert()
        .failure()
        .stderr(contains("no .dev/hooks/test hook"));
}

#[test]
fn a_port_in_the_template_is_not_a_claim() {
    let f = Fixture::new();
    let files = vec![
        (
            ".dev/stack.toml",
            "[stack]\ndriver = \"script\"\n[ports]\nweb = { from = 24410, step = 10, env = \"PORT\", preview = true }\n[env]\ntemplate = \".env.sample\"\n",
            false,
        ),
        (".env.sample", "PORT=3000\nTOKEN=\n", false),
        (".dev/hooks/up", "#!/bin/sh\ntrue\n", true),
        (".dev/hooks/down", "#!/bin/sh\ntrue\n", true),
    ];
    f.project_with("beta", &files);
    let t1 = f.trusted_task("beta", "t1");
    let t2 = f.trusted_task("beta", "t2");
    f.write_config("[projects.beta.secrets]\nTOKEN = \"env:FIXTURE_TOKEN\"\n");
    for t in ["t1", "t2"] {
        f.cmd()
            .env("FIXTURE_TOKEN", "tok")
            .env("DEV_YES", "1")
            .args(["up", "beta", t])
            .assert()
            .success();
    }
    // the template's 3000 was never ours; each task got a slot of its own,
    // and the template's empty placeholder was seeded
    assert_eq!(f.read(&t1.join(".env")), "PORT=24410\nTOKEN=tok\n");
    assert_eq!(f.read(&t2.join(".env")), "PORT=24420\nTOKEN=tok\n");
}

#[test]
fn up_starts_its_own_caddy_and_reloads_one_that_is_running() {
    let f = Fixture::new();
    let files = compose_files(23710);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("caddy started from"));
    let log = f.read(&f.caddy_log());
    assert!(log.contains("caddy start --adapter caddyfile"), "{log}");
    assert!(!log.contains("reload"), "{log}");
    let text = f.caddyfile();
    assert!(
        text.contains(&format!("admin 127.0.0.1:{}", f.admin_port)),
        "{text}"
    );
    assert!(text.contains("default_bind 127.0.0.1"), "{text}");
    assert!(text.contains("\nalpha-t1.localhost {"), "{text}");

    let running = TcpListener::bind(("127.0.0.1", f.admin_port)).unwrap();
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("caddy reloaded from"));
    assert!(f
        .read(&f.caddy_log())
        .contains(&format!("--address 127.0.0.1:{}", f.admin_port)));
    drop(running);
}

#[test]
fn a_caddy_that_cannot_start_fails_up_in_the_foreground() {
    let f = Fixture::new();
    let files = compose_files(23750);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.stub("caddy", "echo 'bind: permission denied' >&2; exit 1\n");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("caddy did not start").and(contains("caddy.log")));
    assert!(!t.join("log/stack-up.run").exists(), "nothing was launched");
}

#[test]
fn behind_a_proxy_caddy_serves_plain_http_and_urls_stay_https() {
    let f = Fixture::new();
    let files = compose_files(23760);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.write_config("[router]\nzone = \"dev.example.test\"\nbehind_proxy = \"127.0.0.1:7070\"\n");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains(
            "url       https://alpha-t1.dev.example.test (:23760",
        ));
    let text = f.caddyfile();
    for want in [
        "auto_https off",
        "trusted_proxies static private_ranges",
        "http://alpha-t1.dev.example.test:7070 {",
        "http://*.dev.example.test:7070 {",
    ] {
        assert!(text.contains(want), "missing {want:?} in {text}");
    }
}

#[test]
fn a_second_up_stops_the_server_the_first_one_started() {
    // the stub runs `exec` on this host, and the marker is found in /proc
    if !Path::new("/proc/self/environ").exists() {
        return;
    }
    let f = Fixture::new();
    let mut files = compose_files(23780);
    files[0].1 = files[0].1.replace(
        "sh -c 'echo serving; sleep 30'",
        "sh -c 'echo $$ >> serve.pids; exec sleep 30'",
    );
    f.project_with("gamma", &as_refs(&files));
    let t = f.trusted_task("gamma", "serve");
    let pids = || -> Vec<String> {
        f.read(&t.join("serve.pids"))
            .lines()
            .map(str::to_string)
            .collect()
    };
    // a killed child nobody has reaped yet is a zombie, not a running server
    let running = |pid: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
    };
    f.cmd().args(["up", "gamma", "serve"]).assert().success();
    wait_for("the first server", || pids().len() == 1);
    f.cmd()
        .args(["restart", "gamma", "serve"])
        .assert()
        .success();
    wait_for("the second server", || pids().len() == 2);
    let pids = pids();
    assert!(!running(&pids[0]), "the first server still runs");
    assert!(running(&pids[1]), "the second server is not running");
    let _ = std::process::Command::new("kill").arg(&pids[1]).output();
}

#[test]
fn url_reports_one_task_or_every_preview() {
    let f = Fixture::new();
    let files = compose_files(23810);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    let t2 = f.trusted_task("alpha", "t2");
    f.cmd()
        .args(["url", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("published no preview").and(contains("rickyard up alpha t1")));
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd().args(["up", "alpha", "t2"]).assert().success();
    let url = "https://alpha-t1.localhost";
    f.cmd()
        .args(["url", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains(url).and(contains("alpha-t1-mail.localhost")))
        .stderr(contains("down"));
    // zero names in a task means that task; elsewhere, the list
    f.cmd()
        .current_dir(&t2)
        .args(["url"])
        .assert()
        .success()
        .stdout(contains("alpha-t2.localhost"));
    f.cmd()
        .current_dir(&f.root)
        .args(["url"])
        .assert()
        .success()
        .stdout(
            contains("alpha/t1")
                .and(contains("alpha/t2"))
                .and(contains("down")),
        );
    let server = serve_once(23810, "up", 1);
    f.cmd()
        .current_dir(f.root.join("alpha/main"))
        .args(["url"])
        .assert()
        .success()
        .stdout(contains("alpha/t1                 up"));
    drop(server);
    // narrowed to the project you stand in, with a pointer to the rest
    let files_b = compose_files(23820);
    f.project_with("beta", &as_refs(&files_b));
    f.trusted_task("beta", "u1");
    f.cmd().args(["up", "beta", "u1"]).assert().success();
    f.cmd()
        .current_dir(f.root.join("alpha/main"))
        .args(["url"])
        .assert()
        .success()
        .stdout(contains("beta/u1").not())
        .stderr(contains("alpha only: 1 more in other projects").and(contains("url --all")));
    f.cmd()
        .current_dir(f.root.join("alpha/main"))
        .args(["url", "--all"])
        .assert()
        .success()
        .stdout(contains("alpha/t1").and(contains("beta/u1")));
}

#[test]
fn secrets_come_from_the_users_config_and_ask_once() {
    let f = Fixture::new();
    let files = compose_files(23910);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.write(&f.tmp.path().join("secrets/other"), "from-a-file\n");
    f.write_config(
        "[projects.alpha.secrets]\nGH_TOKEN = \"env:FIXTURE_TOKEN\"\nOTHER = \"file:other\"\n",
    );
    // a source that is missing is an error naming it
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("environment variable FIXTURE_TOKEN is not set"));
    // the first seed asks once; without a terminal that is a refusal
    f.cmd()
        .env("FIXTURE_TOKEN", "tok-1")
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("GH_TOKEN  from env:FIXTURE_TOKEN").and(contains("need a yes")));
    assert!(!t.join(".env").exists());
    f.cmd()
        .env("FIXTURE_TOKEN", "tok-1")
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("seeded GH_TOKEN from env:FIXTURE_TOKEN")
                .and(contains("seeded OTHER from file:other")),
        );
    let env = f.read(&t.join(".env"));
    assert!(
        env.contains("GH_TOKEN=tok-1\n") && env.contains("OTHER=from-a-file\n"),
        "{env}"
    );
    // what rickyard seeded follows its source; later tasks seed silently
    f.cmd()
        .env("FIXTURE_TOKEN", "tok-2")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("seeded")
                .not()
                .and(contains("updated GH_TOKEN in .env: its source changed")),
        );
    assert!(f.read(&t.join(".env")).contains("GH_TOKEN=tok-2\n"));
    f.trusted_task("alpha", "t2");
    f.cmd()
        .env("FIXTURE_TOKEN", "tok-2")
        .args(["up", "alpha", "t2"])
        .assert()
        .success()
        .stderr(contains("need a yes").not());
    assert!(f
        .read(&f.root.join("alpha/t2/.env"))
        .contains("GH_TOKEN=tok-2\n"));
}

#[test]
fn test_logs_and_restart_hooks_replace_the_defaults() {
    let f = Fixture::new();
    let mut files = compose_files(24010);
    files.push((
        ".dev/hooks/logs".to_string(),
        "#!/bin/sh\necho \"logs hook $*\"\n".to_string(),
        true,
    ));
    files.push((
        ".dev/hooks/restart".to_string(),
        "#!/bin/sh\necho \"restart hook $1\"\n".to_string(),
        true,
    ));
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd()
        .args(["test", "alpha", "t1", "--", "--fail", "x"])
        .assert()
        .code(3)
        .stdout("test hook for t1 with: t1 --fail x\n");
    f.cmd()
        .args(["test", "alpha", "t1"])
        .assert()
        .success()
        .stdout("test hook for t1 with: t1\n");
    f.cmd()
        .args(["logs", "alpha", "t1", "-n", "5"])
        .assert()
        .success()
        .stdout("logs hook t1 -n 5\n");
    f.cmd()
        .args(["restart", "alpha", "t1"])
        .assert()
        .success()
        .stdout("restart hook t1\n");
    // no hook: no test; logs tails log/*.log
    f.write(&t.join(".dev/hooks/test"), "");
    std::fs::remove_file(t.join(".dev/hooks/test")).unwrap();
    std::fs::remove_file(t.join(".dev/hooks/logs")).unwrap();
    f.cmd().args(["trust", "alpha", "t1"]).assert().success();
    f.cmd()
        .args(["test", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("no .dev/hooks/test hook"));
    f.cmd()
        .args(["logs", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("no log/*.log yet"));
}

#[test]
fn the_ready_check_asks_the_app_behind_the_preview() {
    let f = Fixture::new();
    let base = 24110;
    let files = compose_files(base);
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let manifest = fixture::compose_manifest(base).replace(
        "app = \"app\"\n",
        "app = \"app\"\nready = { url = \"{url}/healthz\", status = 200, timeout = \"3s\" }\n",
    );
    f.write(&t.join(".dev/stack.toml"), &manifest);
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("not trusted").and(contains("modified  .dev/stack.toml")));
    f.cmd().args(["trust", "alpha", "t1"]).assert().success();
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("did not answer 200 within 3s"));
    let server = serve_once(base, "ok", 4);
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("https://alpha-t1.localhost/healthz answered 200"));
    drop(server);
}

#[test]
fn the_script_driver_hands_the_lifecycle_to_hooks() {
    let f = Fixture::new();
    let files = vec![
        (
            ".dev/stack.toml",
            "[stack]\ndriver = \"script\"\n[ports]\nweb = { from = 24210, env = \"PORT\", preview = true }\n[env]\nfile = \".env\"\n",
            false,
        ),
        (
            ".dev/hooks/up",
            "#!/bin/sh\necho \"==> script up $1 on $DEV_PORT_WEB at $DEV_HOST ($DEV_URL)\"\necho \"$DEV_PORT_WEB $DEV_HOST $DEV_SLUG $DEV_PROJECT\" > up.txt\n",
            true,
        ),
        (
            ".dev/hooks/down",
            "#!/bin/sh\necho \"down $*\" > down.txt\n",
            true,
        ),
    ];
    f.project_with("beta", &files);
    let t = f.trusted_task("beta", "t1");
    f.cmd()
        .args(["up", "beta", "t1"])
        .assert()
        .success()
        .stderr(contains("==> script up t1 on 24210 at beta-t1.localhost"));
    assert_eq!(
        f.read(&t.join("up.txt")).trim(),
        "24210 beta-t1.localhost t1 beta"
    );
    assert_eq!(
        f.read(&f.state.join("stacks/beta--t1")),
        "beta-t1.localhost 24210\n"
    );
    assert!(f.calls().is_empty(), "no runtime for a script stack");
    assert!(f.read(&t.join(".env")).contains("PORT=24210\n"));
    // sh on a script stack is a host shell
    f.cmd()
        .args(["sh", "beta", "t1", "--", "pwd"])
        .assert()
        .success()
        .stderr(contains("host shell"))
        .stdout(contains("beta/t1"));
    f.cmd().args(["down", "beta", "t1"]).assert().success();
    assert_eq!(f.read(&t.join("down.txt")).trim(), "down t1");
    f.cmd()
        .args(["down", "--destroy", "beta", "t1"])
        .assert()
        .success();
    assert_eq!(f.read(&t.join("down.txt")).trim(), "down t1 --destroy");
    assert!(!f.state.join("stacks/beta--t1").exists());
    // [serve] is a config error under the script driver
    f.write(
        &t.join(".dev/stack.toml"),
        "[stack]\ndriver = \"script\"\n[serve]\nrun = \"x\"\n",
    );
    f.cmd().args(["trust", "beta", "t1"]).assert().success();
    f.cmd()
        .args(["up", "beta", "t1"])
        .assert()
        .failure()
        .stderr(contains("belong in the hook under driver = \"script\""));
    // a script project with no up hook is refused, not silently up
    f.write(&t.join(".dev/stack.toml"), "[stack]\ndriver = \"script\"\n");
    std::fs::remove_file(t.join(".dev/hooks/up")).unwrap();
    f.cmd().args(["trust", "beta", "t1"]).assert().success();
    f.cmd()
        .args(["up", "beta", "t1"])
        .assert()
        .failure()
        .stderr(contains("no .dev/hooks/up hook"));
    let _ = Path::new("");
}

#[test]
fn two_tasks_that_would_share_a_name_cannot_both_hold_it() {
    let f = Fixture::new();
    let files = compose_files(24310);
    for project in ["a-b", "a"] {
        f.project_with(project, &as_refs(&files));
    }
    f.trusted_task("a-b", "c");
    f.trusted_task("a", "b-c");
    f.cmd().args(["up", "a-b", "c"]).assert().success();
    for verb in ["up", "down", "sh"] {
        f.cmd()
            .args([verb, "a", "b-c"])
            .assert()
            .failure()
            .stderr(contains("would share the name a-b-c"));
    }
    f.cmd()
        .args(["down", "--destroy", "a-b", "c"])
        .assert()
        .success();
    f.cmd().args(["up", "a", "b-c"]).assert().success();
}

#[test]
fn serve_runs_the_whole_command_and_logs_all_of_it() {
    let f = Fixture::new();
    let mut files = compose_files(24350);
    files[0].1 = files[0].1.replace(
        "sh -c 'echo serving; sleep 30'",
        "echo first && echo second",
    );
    f.project_with("alpha", &as_refs(&files));
    let t = f.trusted_task("alpha", "t1");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    wait_for("both commands in the log", || {
        f.read(&t.join("log/serve.log")) == "first\nsecond\n"
    });
    f.cmd()
        .args(["sh", "alpha", "t1", "-c", "echo ok"])
        .assert()
        .success()
        .stdout("ok\n");
}

#[test]
fn a_relative_root_is_the_one_you_stand_beside() {
    let f = Fixture::new();
    let remote = f.make_remote("alpha", "main");
    f.cmd()
        .current_dir(f.tmp.path())
        .env("DEV_SRC", "rel")
        .args(["init", remote.to_str().unwrap()])
        .assert()
        .success();
    assert!(f.tmp.path().join("rel/alpha/main/README.md").is_file());
}

#[test]
fn a_users_own_compose_file_is_merged_last_and_needs_no_trust() {
    let f = Fixture::new();
    let files = compose_files(23410);
    f.project_with("alpha", &as_refs(&files));
    let mine = f.config.parent().unwrap().join("alpha.box.yml");
    std::fs::write(&mine, "services: {}\n").unwrap();
    f.write_config("[projects.alpha]\ncompose = [\"alpha.box.yml\"]\n");
    f.trusted_task("alpha", "t1");

    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let calls = f.calls();
    let up = calls
        .lines()
        .find(|l| l.contains("up --build"))
        .unwrap_or_else(|| panic!("no up in {calls}"));
    let override_at = up.find("override.yml").expect("override passed");
    let mine_at = up.find("alpha.box.yml").expect("the user's file passed");
    assert!(override_at < mine_at, "the user's file goes last: {up}");
}

/// A project whose dev image is published, whose code runs in three services
/// and whose env file is not beside its compose file.
fn published_image_project(f: &Fixture, port: u16) -> std::path::PathBuf {
    let stack = format!(
        "[stack]\ncompose = [\".devcontainer/compose.yml\"]\ncode = [\"api\", \"web\"]\nimages = \"pull\"\n\
         [ports]\nweb = {{ from = {port}, step = 10, env = \"WEB_PORT\", preview = true }}\n"
    );
    f.project_with(
        "alpha",
        &[
            (".dev/stack.toml", stack.as_str(), false),
            (".devcontainer/compose.yml", "services: {}\n", false),
        ],
    );
    f.trusted_task("alpha", "t1")
}

#[test]
fn a_published_image_is_pulled_and_never_built_over() {
    let f = Fixture::new();
    published_image_project(&f, 23510);
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let calls = f.calls();
    let pull = calls
        .find("pull --quiet --ignore-pull-failures app api web")
        .expect("a pull");
    let up = calls.find("up -d --remove-orphans").expect("an up");
    assert!(pull < up, "{calls}");
    assert!(!calls.contains("--build"), "{calls}");
    // an unpublished tag, or no network, is compose's to settle
    f.cmd()
        .env("STUB_PULL_FAILS", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("manifest unknown").and(contains("not pulled;")));
}

#[test]
fn every_code_service_gets_the_user_and_the_bare_mount() {
    let f = Fixture::new();
    published_image_project(&f, 23610);
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let bare = f.root.join("alpha/.bare").canonicalize().unwrap();
    let mount = format!("\"{0}:{0}\"", bare.display());
    assert_eq!(text.matches(&mount).count(), 3, "{text}");
    if cfg!(target_os = "linux") {
        assert_eq!(text.matches("    user: \"").count(), 3, "{text}");
    }
}

#[test]
fn compose_reads_the_env_file_wherever_it_is() {
    let f = Fixture::new();
    let t = published_image_project(&f, 23710);
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let own = format!("--env-file {}", t.join(".env").display());
    let calls = f.calls();
    for line in calls.lines().filter(|l| l.starts_with("docker compose")) {
        assert_eq!(line.matches("--env-file").count(), 1, "{line}");
        assert!(line.contains(&own), "{line}");
    }
    // the file compose would have read by itself still counts, first
    f.write(&t.join(".devcontainer/.env"), "MINE=1\n");
    f.cmd().args(["down", "alpha", "t1"]).assert().success();
    let calls = f.calls();
    let down = calls.lines().rfind(|l| l.contains(" down ")).unwrap();
    let theirs = down.find(".devcontainer/.env").expect("its own .env");
    assert!(theirs < down.rfind(&own).expect("the task's"), "{down}");

    // beside the compose file it is compose's default, and is not named
    let f = Fixture::new();
    let files = compose_files(23810);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    assert!(!f.calls().contains("--env-file"), "{}", f.calls());
}

#[test]
fn git_in_the_container_is_told_where_the_gitconfig_is() {
    let f = Fixture::new();
    f.write_config("[agent]\npreset = \"codex\"\n");
    published_image_project(&f, 24110);
    let text = |f: &Fixture| f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    assert!(!text(&f).contains("GIT_CONFIG_GLOBAL"), "{}", text(&f));
    f.write(&f.home.join(".gitconfig"), "[user]\nname = A\n");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let path = f.home.join(".gitconfig");
    let line = format!("      GIT_CONFIG_GLOBAL: \"{}\"\n", path.display());
    assert!(text(&f).contains(&line), "{}", text(&f));
}

/// The stub under podman's name, for what only happens there.
fn on_podman(f: &Fixture) {
    std::os::unix::fs::symlink(f.bin.join("docker"), f.bin.join("podman")).unwrap();
    f.write_config("runtime = \"podman\"\n");
}

fn ups(f: &Fixture) -> usize {
    let up = |l: &&str| l.starts_with("podman compose") && l.contains(" up ");
    f.calls().lines().filter(up).count()
}

#[test]
fn a_container_podman_left_in_created_gets_a_second_up() {
    let f = Fixture::new();
    on_podman(&f);
    published_image_project(&f, 23910);
    f.cmd()
        .env("STUB_CREATED_ONCE", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("stuck in `created`"));
    assert_eq!(ups(&f), 2, "{}", f.calls());
    assert!(
        f.calls().contains("podman rm -f alpha-t1.app\n"),
        "{}",
        f.calls()
    );
    assert!(!f.calls().contains(" down "), "{}", f.calls());

    // a build stays a build, or a failed one would be hidden by the old image
    let f = Fixture::new();
    on_podman(&f);
    let files = compose_files(24210);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.cmd()
        .env("STUB_CREATED_ONCE", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success();
    assert_eq!(f.calls().matches("up --build").count(), 2, "{}", f.calls());
}

#[test]
fn a_service_that_failed_is_not_run_again() {
    let f = Fixture::new();
    on_podman(&f);
    published_image_project(&f, 24010);
    f.cmd()
        .env("STUB_SETUP_FAILS", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("compose up exited 1"));
    assert_eq!(ups(&f), 1, "{}", f.calls());
}

/// A `$SHELL` that says where it was started, for `task --shell`.
fn stub_shell(f: &Fixture) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let shell = f.root.join("stub-shell");
    std::fs::write(
        &shell,
        "#!/bin/sh\necho \"shell in $(pwd -P) for $DEV_PROJECT/$DEV_SLUG\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    shell
}

#[test]
fn task_goes_on_to_the_stack_and_a_shell_when_asked() {
    let f = Fixture::new();
    let files = compose_files(26110);
    f.project_with("alpha", &as_refs(&files));
    let shell = stub_shell(&f);
    // on its own it stops at the worktree
    f.cmd()
        .env("SHELL", &shell)
        .args(["task", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("shell in").not());
    assert!(f.calls().is_empty(), "nothing ran");
    f.cmd().args(["trust", "alpha", "t1"]).assert().success();
    f.cmd()
        .env("SHELL", &shell)
        .args(["task", "alpha", "t1", "--up", "--shell"])
        .assert()
        .success()
        .stdout(contains("==> stack up").and(contains("/alpha/t1 for alpha/t1")));
}

#[test]
fn a_stack_that_does_not_start_still_leaves_the_shell() {
    let f = Fixture::new();
    let files = compose_files(26130);
    f.project_with("alpha", &as_refs(&files));
    let shell = stub_shell(&f);
    f.cmd()
        .env("SHELL", &shell)
        .args(["task", "alpha", "t1", "--up", "--shell"])
        .assert()
        .success()
        .stderr(contains("not trusted").and(contains("the stack is not up")))
        .stdout(contains("/alpha/t1 for alpha/t1"));
    // with no shell to land in, the failure is the answer
    f.cmd()
        .args(["task", "alpha", "t1", "--up"])
        .assert()
        .failure()
        .stderr(contains("not trusted"));
}

#[test]
fn the_task_table_sets_the_default_and_a_flag_answers_for_one_call() {
    let f = Fixture::new();
    f.write_config("[task]\nup = true\nshell = true\n");
    let files = compose_files(26150);
    f.project_with("alpha", &as_refs(&files));
    let shell = stub_shell(&f);
    // up from the config; no shell, because nobody is at a terminal
    f.cmd()
        .env("SHELL", &shell)
        .args(["task", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("not trusted"))
        .stdout(contains("shell in").not());
    f.cmd()
        .args(["task", "alpha", "t1", "--no-up"])
        .assert()
        .success();
    // a project with no stack is passed by
    let remote = f.make_remote("plain", "main");
    f.cmd()
        .args(["init", remote.to_str().unwrap()])
        .assert()
        .success();
    f.cmd().args(["task", "plain", "t1"]).assert().success();
}

#[test]
fn a_manifest_that_does_not_parse_still_leaves_the_shell() {
    let f = Fixture::new();
    f.project_with("alpha", &[(".dev/stack.toml", "[stack\n", false)]);
    let shell = stub_shell(&f);
    f.cmd()
        .env("SHELL", &shell)
        .args(["task", "alpha", "t1", "--up", "--shell"])
        .assert()
        .success()
        .stderr(contains("stack.toml").and(contains("the stack is not up")))
        .stdout(contains("/alpha/t1 for alpha/t1"));
    f.cmd()
        .args(["task", "alpha", "t1", "--up"])
        .assert()
        .failure()
        .stderr(contains("stack.toml"));
}

#[test]
fn every_agents_files_are_mounted_and_a_shared_path_once() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(24210)));
    f.trusted_task("alpha", "t1");
    for dir in [".claude", ".codex", ".third"] {
        std::fs::create_dir_all(f.home.join(dir)).unwrap();
    }
    f.write(&f.home.join(".gitconfig"), "[user]\nname = A\n");
    let config = "[agents.claude]\npreset = \"claude\"\n[agents.codex]\npreset = \"codex\"\n\
                  [agents.again]\npreset = \"claude\"\n[agents.broken]\npreset = \"nope\"\n\
                  [carry.third]\nsource = \"~/.third\"\nmode = \"read-only\"\n";
    f.write_config(config);
    // what is mounted at a path in the container, whole lines
    let at = |f: &Fixture, path: &str| -> Vec<String> {
        let inside = f.home.join(path).display().to_string();
        f.read(&f.state.join("tasks/alpha--t1/override.yml"))
            .lines()
            .filter(|l| {
                l.ends_with(&format!(":{inside}\"")) || l.ends_with(&format!(":{inside}:ro\""))
            })
            .map(str::to_string)
            .collect()
    };
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("agent broken does not resolve"));
    for path in [
        ".claude",
        ".codex",
        ".gitconfig",
        ".claude/projects/-app",
        ".third",
    ] {
        assert_eq!(at(&f, path).len(), 1, "{path}: {:?}", at(&f, path));
    }
    assert!(at(&f, ".gitconfig")[0].ends_with(":ro\""));

    // writable wins, whichever comes first, and an agent's over the carry list's
    f.write_config(&format!(
        "{config}[agents.writer]\ncommand = \"w\"\nmounts = [\"~/.gitconfig\", \"~/.third/\"]\n"
    ));
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains(".gitconfig is mounted writable: writer asks for that")
                .and(contains(".third is mounted for writer already")),
        );
    for path in [".gitconfig", ".third"] {
        let lines = at(&f, path);
        assert_eq!(lines.len(), 1, "{path}: {lines:?}");
        assert!(!lines[0].ends_with(":ro\""), "{lines:?}");
    }
}
