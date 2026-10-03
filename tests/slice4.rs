//! Slice 4: the forge provider through a stub `gh`, lifecycle words and
//! attention flags, `reap` with its guards and the veto seam, the annotate
//! seam, and the Caddy router driver through a stub `caddy`.

mod fixture;

use fixture::{as_refs, compose_files, Fixture};
use predicates::prelude::*;
use std::path::PathBuf;

fn contains(s: &str) -> predicates::str::ContainsPredicate {
    predicate::str::contains(s)
}

/// alpha with one task per lifecycle situation, and a PR list to match.
/// Returns the project dir.
fn lifecycle_project(f: &Fixture) -> PathBuf {
    let files = compose_files(26010);
    let p = f.project_with("alpha", &as_refs(&files));
    let mut prs = Vec::new();
    let mut pr_number = 1;
    let mut push_branch = |slug: &str, state: &str, file: &str| -> String {
        let t = f.task("alpha", slug);
        f.write(&t.join(file), "x\n");
        f.git(&t, &["add", "."]);
        f.git(&t, &["commit", "-q", "-m", file]);
        f.git(&t, &["push", "-q", "origin", slug]);
        let sha = f.git(&t, &["rev-parse", "HEAD"]);
        prs.push(format!(
            r#"{{"number":{pr_number},"state":"{state}","url":"https://example.invalid/pr/{pr_number}","headRefName":"{slug}","headRefOid":"{sha}","title":"{slug}"}}"#
        ));
        pr_number += 1;
        sha
    };
    push_branch("t-merged", "MERGED", "merged.txt");
    push_branch("t-review", "OPEN", "review.txt");
    push_branch("t-closed", "CLOSED", "closed.txt");
    let detached_sha = push_branch("t-detached", "MERGED", "detached.txt");
    // detached at the PR's head: found by commit, not branch
    f.git(
        &p.join("t-detached"),
        &["checkout", "-q", "--detach", &detached_sha],
    );
    // active: a local commit nobody has seen, old enough to be quiet
    let t = f.task("alpha", "t-active");
    f.write(&t.join("active.txt"), "x\n");
    f.git(&t, &["add", "."]);
    f.git_with_env(
        &t,
        &["commit", "-q", "-m", "active"],
        &[
            ("GIT_COMMITTER_DATE", "2020-01-01T00:00:00"),
            ("GIT_AUTHOR_DATE", "2020-01-01T00:00:00"),
        ],
    );
    // empty, with a published preview nothing answers on
    f.task("alpha", "t-empty");
    f.write(
        &f.state.join("stacks/alpha--t-empty"),
        "alpha-t-empty.localhost 26990\n",
    );
    // dirty but otherwise empty
    let t = f.task("alpha", "t-dirty");
    f.write(&t.join("scratch.txt"), "x\n");
    let prs_file = f.tmp.path().join("prs.json");
    f.write(&prs_file, &format!("[{}]", prs.join(",")));
    f.stub_gh(&prs_file);
    f.write_config("forge = \"github\"\n[ls]\nannotate = \"echo note-$DEV_SLUG\"\n");
    p
}

#[test]
fn ls_says_the_lifecycle_word_and_what_needs_attention() {
    let f = Fixture::new();
    lifecycle_project(&f);
    let out = f.cmd().args(["ls", "--json"]).assert().success();
    let doc: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(doc["format"], 1);
    let rows: std::collections::BTreeMap<String, &serde_json::Value> = doc["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["task"].as_str().unwrap().to_string(), r))
        .collect();
    let flags = |slug: &str| -> Vec<String> {
        rows[slug]["flags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(rows["t-merged"]["state"], "merged");
    assert_eq!(rows["t-merged"]["pr"]["number"], 1);
    assert_eq!(flags("t-merged"), vec!["reclaim"]);
    assert_eq!(rows["t-review"]["state"], "review");
    assert_eq!(rows["t-review"]["pr"]["state"], "open");
    assert!(flags("t-review").is_empty(), "{:?}", flags("t-review"));
    assert_eq!(rows["t-closed"]["state"], "abandoned");
    assert_eq!(flags("t-closed"), vec!["reclaim"]);
    assert_eq!(
        rows["t-detached"]["state"], "merged",
        "matched by head commit"
    );
    assert!(rows["t-detached"]["branch"].is_null());
    assert_eq!(flags("t-detached"), vec!["reclaim", "detached"]);
    assert_eq!(rows["t-active"]["state"], "active");
    assert_eq!(flags("t-active"), vec!["unpushed", "quiet"]);
    assert!(rows["t-active"]["quiet_days"].as_u64().unwrap() > 1000);
    assert_eq!(rows["t-empty"]["state"], "empty");
    assert_eq!(flags("t-empty"), vec!["reclaim", "preview-down"]);
    assert_eq!(rows["t-empty"]["preview"]["up"], false);
    assert_eq!(rows["t-dirty"]["state"], "active");
    assert_eq!(flags("t-dirty"), vec!["dirty"], "reclaim never with dirty");
    assert_eq!(rows["t-dirty"]["annotation"], "note-t-dirty");
    assert!(rows["t-dirty"]["agent"].is_null());

    f.cmd().args(["ls"]).assert().success().stdout(
        contains("STATE")
            .and(contains("NOTE"))
            .and(contains("t-merged"))
            .and(contains("merged"))
            .and(contains("#1"))
            .and(contains("reclaim,detached"))
            .and(contains("note-t-empty"))
            .and(contains("down")),
    );
    // no forge: every row says so, and nothing is merged
    let out = f
        .cmd()
        .env("DEV_FORGE", "none")
        .args(["ls", "--json"])
        .assert()
        .success();
    let doc: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    for row in doc["tasks"].as_array().unwrap() {
        assert!(
            row["flags"]
                .as_array()
                .unwrap()
                .contains(&"no-github".into()),
            "{row}"
        );
        assert_ne!(row["state"], "merged");
    }
}

#[test]
fn reap_offers_only_reclaim_rows_and_keeps_what_it_should() {
    let f = Fixture::new();
    let p = lifecycle_project(&f);
    f.cmd().args(["reap", "--list"]).assert().success().stdout(
        contains("alpha/t-merged  merged #1")
            .and(contains("alpha/t-closed  abandoned #3"))
            .and(contains("alpha/t-detached  merged"))
            .and(contains("alpha/t-empty  empty"))
            .and(contains("t-review").not())
            .and(contains("t-active").not())
            .and(contains("t-dirty").not()),
    );
    assert!(p.join("t-merged/.git").exists(), "--list touches nothing");
    f.cmd()
        .args(["reap"])
        .assert()
        .failure()
        .stderr(contains("say --yes"));
    f.cmd()
        .args(["reap", "--yes", "alpha", "t-review"])
        .assert()
        .failure()
        .stderr(contains("only reclaim-flagged tasks are reaped"));

    f.cmd()
        .args(["reap", "--yes", "alpha", "t-merged"])
        .assert()
        .success()
        .stderr(contains("branch t-merged deleted (merged)").and(contains("reclaimed 1")));
    assert!(!p.join("t-merged").exists());
    assert!(!f.git_ok(
        &p.join(".bare"),
        &["show-ref", "--verify", "-q", "refs/heads/t-merged"]
    ));

    f.cmd()
        .args(["reap", "--yes", "alpha", "t-closed"])
        .assert()
        .success()
        .stderr(contains("branch t-closed kept (closed, not merged)"));
    assert!(!p.join("t-closed").exists());
    assert!(f.git_ok(
        &p.join(".bare"),
        &["show-ref", "--verify", "-q", "refs/heads/t-closed"]
    ));

    // an empty task with a stack: down --destroy first, route record gone
    f.cmd()
        .args(["trust", "alpha", "t-empty"])
        .assert()
        .success();
    f.cmd().args(["up", "alpha", "t-empty"]).assert().success();
    assert!(f.runtime.join("alpha-t-empty.app.state").exists());
    f.cmd()
        .args(["reap", "--yes", "alpha", "t-empty"])
        .assert()
        .success()
        .stderr(contains("compose down -v").and(contains("branch t-empty deleted (empty)")));
    assert!(!f.runtime.join("alpha-t-empty.app.state").exists());
    assert!(f.runtime.join("alpha-t-empty.volumes-removed").exists());
    assert!(!f.state.join("stacks/alpha--t-empty").exists());
    assert!(!p.join("t-empty").exists());

    // the veto seam keeps a row
    f.write_config("forge = \"github\"\n[reap]\nveto = \"echo still handing this over; test $DEV_SLUG/$DEV_LIFECYCLE != t-detached/merged\"\n");
    f.cmd().args(["reap", "--yes"]).assert().success().stderr(
        contains("alpha/t-detached kept: still handing this over").and(contains("reclaimed 0")),
    );
    assert!(p.join("t-detached").exists());
    f.write_config("forge = \"github\"\n");
    f.cmd()
        .args(["reap", "--yes"])
        .assert()
        .success()
        .stderr(contains("reclaimed 1"));
    assert!(!p.join("t-detached").exists());
    f.cmd()
        .args(["reap", "--yes"])
        .assert()
        .success()
        .stderr(contains("nothing to reclaim"));
}

#[test]
fn reap_takes_down_a_stack_that_publishes_no_preview() {
    let f = Fixture::new();
    let files = vec![
        (
            ".dev/stack.toml",
            "[stack]\ncompose = [\"docker-compose.yml\"]\n",
            false,
        ),
        (
            "docker-compose.yml",
            "services:\n  app:\n    image: stub\n",
            false,
        ),
        (".gitignore", ".env\nlog/\n", false),
    ];
    let p = f.project_with("gamma", &files);
    f.trusted_task("gamma", "t1");
    f.write_config("forge = \"none\"\n");
    f.cmd().args(["up", "gamma", "t1"]).assert().success();
    assert!(f.runtime.join("gamma-t1.app.state").exists());
    assert!(
        !f.state.join("stacks/gamma--t1").exists(),
        "no preview port"
    );
    f.cmd()
        .args(["reap", "--yes", "gamma", "t1"])
        .assert()
        .success()
        .stderr(contains("compose down -v").and(contains("reclaimed 1")));
    assert!(!f.runtime.join("gamma-t1.app.state").exists());
    assert!(f.runtime.join("gamma-t1.volumes-removed").exists());
    assert!(!p.join("t1").exists());
    assert!(!f.state.join("tasks/gamma--t1").exists());

    // "or nothing": a branch that brought its stack up and then deleted its
    // own manifest cannot be taken down from here, so it is kept, running
    let t2 = f.trusted_task("gamma", "t2");
    f.cmd().args(["up", "gamma", "t2"]).assert().success();
    f.git(&t2, &["rm", "-q", "-r", ".dev"]);
    f.git(&t2, &["commit", "-q", "-m", "no stack"]);
    f.git(&t2, &["push", "-q", "origin", "HEAD:main"]);
    f.cmd()
        .args(["reap", "--yes", "gamma", "t2"])
        .assert()
        .success()
        .stderr(
            contains("gamma/t2 kept")
                .and(contains("no longer in the worktree"))
                .and(contains("reclaimed 0")),
        );
    assert!(t2.join(".git").exists());
    assert!(f.runtime.join("gamma-t2.app.state").exists());
}

#[test]
fn the_caddy_driver_regenerates_and_reloads() {
    let f = Fixture::new();
    let files = compose_files(26110);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    let caddyfile = f.tmp.path().join("Caddyfile");
    let log = f.tmp.path().join("caddy.log");
    f.stub(
        "caddy",
        &format!("echo \"caddy $*\" >> '{}'\n", log.display()),
    );
    f.write_config(&format!(
        "[router]\ndriver = \"caddy\"\nzone = \"dev.example.test\"\ncaddyfile = \"{}\"\nadmin = \"localhost:2019\"\n",
        caddyfile.display()
    ));
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("caddy reloaded from").and(contains("router listening").not()))
        .stdout(contains(
            "url       http://alpha-t1.dev.example.test (:26110",
        ));
    assert!(
        !f.state.join("router.pid").exists(),
        "no built-in proxy for the caddy driver"
    );
    let text = f.read(&caddyfile);
    assert!(text.contains("alpha-t1.dev.example.test {"), "{text}");
    assert!(text.contains("alpha-t1-mail.dev.example.test {"), "{text}");
    assert!(text.contains("reverse_proxy 127.0.0.1:26110"), "{text}");
    assert!(text.contains("`offshoot up alpha t1`"), "{text}");
    // a dead upstream is a proxy error, so that is where the 503 is said
    assert!(
        text.contains("handle_errors {") && !text.contains("handle_response"),
        "{text}"
    );
    assert!(!text.contains("\\n"), "newlines as they are: {text}");
    assert!(text.contains("*.dev.example.test {"), "{text}");
    assert!(f.read(&log).contains(&format!(
        "caddy reload --adapter caddyfile --config {} --address localhost:2019",
        caddyfile.display()
    )));
    f.cmd()
        .args(["url", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("http://alpha-t1.dev.example.test\n"));
    let out = f
        .cmd()
        .args(["down", "--destroy", "alpha", "t1"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("caddy reloaded"));
    assert!(!f.read(&caddyfile).contains("alpha-t1.dev.example.test"));
    assert_eq!(
        f.read(&log).lines().count(),
        2,
        "reloaded on publish and on destroy"
    );
}
