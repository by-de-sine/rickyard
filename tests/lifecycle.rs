//! The forge provider through a stub `gh`, lifecycle words and
//! attention flags, `reap` with its guards and the veto seam, the annotate
//! seam, and the generated Caddyfile.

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
        &format!("alpha-t-empty.localhost {}\n", fixture::free_port()),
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
fn a_branch_name_alone_does_not_claim_a_pull_request() {
    let f = Fixture::new();
    let p = f.init_project("alpha");
    // an old PR from a branch called `reused`, whose commits are not here
    let old = "0123456789012345678901234567890123456789";
    f.task("alpha", "reused");
    // a fork's open PR from a branch of the same name as ours
    f.task("alpha", "forked");
    // a finished PR that went on past where this worktree stopped
    let behind = f.task("alpha", "behind");
    f.write(&behind.join("one.txt"), "x\n");
    f.git(&behind, &["add", "."]);
    f.git(&behind, &["commit", "-q", "-m", "one"]);
    f.write(&behind.join("two.txt"), "x\n");
    f.git(&behind, &["add", "."]);
    f.git(&behind, &["commit", "-q", "-m", "two"]);
    let tip = f.git(&behind, &["rev-parse", "HEAD"]);
    f.git(&behind, &["push", "-q", "origin", "behind"]);
    f.git(&behind, &["reset", "-q", "--hard", "HEAD~1"]);
    assert!(p.join("behind").exists());
    let pr = |n: u8, state: &str, branch: &str, sha: &str, fork: bool| {
        format!(
            r#"{{"number":{n},"state":"{state}","url":"https://example.invalid/pr/{n}","headRefName":"{branch}","headRefOid":"{sha}","title":"t","isCrossRepository":{fork}}}"#
        )
    };
    let prs = f.tmp.path().join("prs.json");
    f.write(
        &prs,
        &format!(
            "[{},{},{}]",
            pr(1, "MERGED", "reused", old, false),
            pr(2, "OPEN", "forked", old, true),
            pr(3, "MERGED", "behind", &tip, false),
        ),
    );
    f.stub_gh(&prs);
    f.write_config("forge = \"github\"\n");
    let out = f.cmd().args(["ls", "--json"]).assert().success();
    let doc: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let rows = doc["tasks"].as_array().unwrap();
    let row = |slug: &str| {
        rows.iter()
            .find(|r| r["task"] == slug)
            .unwrap_or_else(|| panic!("no row for {slug}: {doc}"))
    };
    assert_eq!(row("behind")["pr"]["number"], 3);
    assert!(row("reused")["pr"].is_null());
    assert!(row("forked")["pr"].is_null());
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
        .args(["reap", "--destroy"])
        .assert()
        .failure()
        .stderr(contains("say --yes"));
    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "t-review"])
        .assert()
        .failure()
        .stderr(contains("only reclaim-flagged tasks are reaped"));

    f.cmd()
        .current_dir(p.join("t-merged"))
        .args(["reap", "--destroy", "--yes", "alpha", "t-merged"])
        .assert()
        .success()
        .stderr(
            contains("branch t-merged deleted (merged)")
                .and(contains("reclaimed 1"))
                .and(contains("this shell was in alpha/t-merged, which is gone")),
        );
    assert!(!p.join("t-merged").exists());
    assert!(!f.git_ok(
        &p.join(".bare"),
        &["show-ref", "--verify", "-q", "refs/heads/t-merged"]
    ));

    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "t-closed"])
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
        .args(["reap", "--destroy", "--yes", "alpha", "t-empty"])
        .assert()
        .success()
        .stderr(contains("compose down -v").and(contains("branch t-empty deleted (empty)")));
    assert!(!f.runtime.join("alpha-t-empty.app.state").exists());
    assert!(f.runtime.join("alpha-t-empty.volumes-removed").exists());
    assert!(!f.state.join("stacks/alpha--t-empty").exists());
    assert!(!p.join("t-empty").exists());

    // the veto seam keeps a row
    f.write_config("forge = \"github\"\n[reap]\nveto = \"echo still handing this over; test $DEV_SLUG/$DEV_LIFECYCLE != t-detached/merged\"\n");
    f.cmd()
        .args(["reap", "--destroy", "--yes"])
        .assert()
        .success()
        .stderr(
            contains("alpha/t-detached kept: still handing this over").and(contains("reclaimed 0")),
        );
    assert!(p.join("t-detached").exists());
    f.write_config("forge = \"github\"\n");
    f.cmd()
        .args(["reap", "--destroy", "--yes"])
        .assert()
        .success()
        .stderr(contains("reclaimed 1"));
    assert!(!p.join("t-detached").exists());
    f.cmd()
        .args(["reap", "--destroy", "--yes"])
        .assert()
        .success()
        .stderr(contains("nothing to delete"));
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
        .args(["reap", "--destroy", "--yes", "gamma", "t1"])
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
        .args(["reap", "--destroy", "--yes", "gamma", "t2"])
        .assert()
        .failure()
        .stderr(
            contains("gamma/t2 not reclaimed")
                .and(contains("no longer in the worktree"))
                .and(contains("reclaimed 0")),
        );
    assert!(t2.join(".git").exists());
    assert!(f.runtime.join("gamma-t2.app.state").exists());

    // shelving is best effort and does not refuse, but it says what is still running
    f.cmd()
        .args(["reap", "--yes", "gamma", "t2"])
        .assert()
        .success()
        .stderr(contains("its stack is still running").and(contains("shelved 1")));
    assert!(f.runtime.join("gamma-t2.app.state").exists());
}

#[test]
fn the_caddyfile_follows_the_route_records() {
    let f = Fixture::new();
    let files = compose_files(26110);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    let caddyfile = f.tmp.path().join("Caddyfile");
    f.write_config(&format!(
        "[router]\nzone = \"dev.example.test\"\ncaddyfile = \"{}\"\nhttps_port = 8443\n",
        caddyfile.display()
    ));
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains(
            "url       https://alpha-t1.dev.example.test:8443 (:26110",
        ));
    let text = f.read(&caddyfile);
    assert!(text.contains("https_port 8443"), "{text}");
    assert!(text.contains("alpha-t1.dev.example.test {"), "{text}");
    assert!(text.contains("alpha-t1-mail.dev.example.test {"), "{text}");
    assert!(text.contains("reverse_proxy 127.0.0.1:26110"), "{text}");
    assert!(text.contains("`rickyard up alpha t1`"), "{text}");
    // a dead upstream is a proxy error, so that is where the 503 is said
    assert!(
        text.contains("handle_errors {") && !text.contains("handle_response"),
        "{text}"
    );
    assert!(!text.contains("\\n"), "newlines as they are: {text}");
    // serving TLS itself: no wildcard site, so each preview gets its own certificate
    assert!(!text.contains("*.dev.example.test {"), "{text}");
    f.cmd()
        .args(["url", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("https://alpha-t1.dev.example.test:8443\n"));
    let before = f.read(&f.caddy_log()).lines().count();
    let out = f
        .cmd()
        .args(["down", "--destroy", "alpha", "t1"])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("caddy started"));
    assert!(!f.read(&caddyfile).contains("alpha-t1.dev.example.test"));
    assert_eq!(f.read(&f.caddy_log()).lines().count(), before + 1);
}

#[test]
fn a_merged_task_whose_branch_origin_deleted_is_still_reclaimable() {
    let f = Fixture::new();
    f.init_project("alpha");
    let t = f.task("alpha", "squashed");
    f.write(&t.join("one.txt"), "x\n");
    f.git(&t, &["add", "."]);
    f.git(&t, &["commit", "-q", "-m", "one"]);
    f.git(&t, &["push", "-q", "origin", "squashed"]);
    let tip = f.git(&t, &["rev-parse", "HEAD"]);
    f.git(&t, &["push", "-q", "origin", "--delete", "squashed"]);
    let prs = f.tmp.path().join("prs.json");
    f.write(
        &prs,
        &format!(
            r#"[{{"number":1,"state":"MERGED","url":"u","headRefName":"squashed","headRefOid":"{tip}","title":"t"}}]"#
        ),
    );
    f.stub_gh(&prs);
    f.write_config("forge = \"github\"\n");
    f.cmd()
        .args(["reap", "--destroy", "--yes"])
        .assert()
        .success()
        .stderr(contains("branch squashed deleted (merged)"));
    assert!(!t.exists());
}

#[test]
fn reap_shelves_and_the_shelf_is_undone_by_working_on_the_task() {
    let f = Fixture::new();
    let p = lifecycle_project(&f);
    // up, so there is a stack to stop and volumes to keep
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
        .stderr(contains("shelving alpha/t-empty").and(contains("shelved 1")));
    // stopped, not destroyed: nothing is deleted
    assert!(!f.runtime.join("alpha-t-empty.app.state").exists());
    assert!(!f.runtime.join("alpha-t-empty.volumes-removed").exists());
    assert!(f.state.join("stacks/alpha--t-empty").exists());
    assert!(p.join("t-empty/.git").exists());
    assert!(f.git_ok(
        &p.join(".bare"),
        &["show-ref", "--verify", "-q", "refs/heads/t-empty"]
    ));
    assert!(f.state.join("shelved/alpha--t-empty").exists());

    // off the table, still in the document, and back with --all
    f.cmd()
        .args(["ls", "--no-fetch"])
        .assert()
        .success()
        .stdout(contains("t-empty").not())
        .stderr(contains("1 shelved"));
    f.cmd()
        .args(["ls", "--no-fetch", "--all"])
        .assert()
        .success()
        .stdout(contains("t-empty").and(contains("shelved 0d")));
    f.cmd()
        .args(["ls", "--no-fetch", "--json"])
        .assert()
        .success()
        .stdout(contains("\"shelved\""));

    // a shelved task is not offered again, nor named into a second shelving
    f.cmd()
        .args(["reap", "--list"])
        .assert()
        .success()
        .stdout(contains("t-empty").not());
    f.cmd()
        .args(["reap", "--yes", "alpha", "t-empty"])
        .assert()
        .failure()
        .stderr(contains("already shelved"));
    // --expired waits out the term
    f.cmd()
        .args(["reap", "--expired", "--yes"])
        .assert()
        .success()
        .stderr(contains("nothing to delete"));
    f.cmd()
        .args(["reap", "--expired", "--yes", "alpha", "t-empty"])
        .assert()
        .failure()
        .stderr(contains("0 days on the shelf"));

    // unreap, or simply working on it
    f.cmd()
        .args(["unreap", "alpha", "t-empty"])
        .assert()
        .success()
        .stderr(contains("off the shelf"));
    f.cmd()
        .args(["unreap", "alpha", "t-empty"])
        .assert()
        .failure()
        .stderr(contains("is not shelved"));
    f.cmd()
        .args(["reap", "--yes", "alpha", "t-empty"])
        .assert()
        .success();
    f.cmd()
        .args(["task", "alpha", "t-empty"])
        .assert()
        .success()
        .stderr(contains("was shelved; it is back on the list"));
    assert!(!f.state.join("shelved/alpha--t-empty").exists());
}

#[test]
fn reap_expired_deletes_only_what_waited_and_is_still_finished() {
    let f = Fixture::new();
    let p = lifecycle_project(&f);
    f.cmd()
        .args(["reap", "--yes"])
        .assert()
        .success()
        .stderr(contains("shelved 4"));
    assert!(p.join("t-merged/.git").exists(), "shelving deletes nothing");
    // not old enough: --shelf-days says what the term is
    f.cmd()
        .args(["reap", "--expired", "--yes"])
        .assert()
        .success()
        .stderr(contains("nothing to delete"));
    // age the marker of one; another is dirtied after being shelved
    let old = "shelved: 1000000000\nreason: merged\n";
    f.write(&f.state.join("shelved/alpha--t-merged"), old);
    f.write(
        &f.state.join("shelved/alpha--t-closed"),
        "shelved: 1000000000\nreason: abandoned\n",
    );
    f.write(&p.join("t-closed/scratch.txt"), "edited since\n");
    f.cmd()
        .args(["reap", "--expired", "--yes"])
        .assert()
        .success()
        .stderr(contains("reclaimed 1").and(contains("branch t-merged deleted (merged)")));
    assert!(!p.join("t-merged").exists());
    assert!(!f.state.join("shelved/alpha--t-merged").exists());
    assert!(
        p.join("t-closed/.git").exists(),
        "dirty since: never offered"
    );
    // --destroy is the same step with no waiting (its route record says it
    // was brought up, so taking it down needs the approval like any verb)
    f.cmd()
        .args(["trust", "alpha", "t-empty"])
        .assert()
        .success();
    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "t-empty"])
        .assert()
        .success()
        .stderr(contains("reclaimed 1"));
    assert!(!f.state.join("shelved/alpha--t-empty").exists());
}

#[test]
fn a_marker_with_no_timestamp_is_never_expired() {
    let f = Fixture::new();
    let p = lifecycle_project(&f);
    f.cmd()
        .args(["reap", "--yes", "alpha", "t-merged"])
        .assert()
        .success();
    for broken in ["", "reason: merged\n", "shelved: 0\nreason: merged\n"] {
        f.write(&f.state.join("shelved/alpha--t-merged"), broken);
        f.cmd()
            .args(["reap", "--expired", "--yes"])
            .assert()
            .success()
            .stderr(contains("nothing to delete"));
        assert!(p.join("t-merged/.git").exists());
    }
}

#[test]
fn reap_keeps_the_sessions_of_every_agent() {
    let f = Fixture::new();
    f.init_project("alpha");
    let agents = "[agents.one]\ncommand = \"one\"\nsessions = \"~/.one/{cwd}\"\n\
                  [agents.two]\ncommand = \"two\"\nsessions = \"~/.two/{cwd}/log\"\n\
                  [agents.same]\ncommand = \"same\"\nsessions = \"~/.one/{cwd}\"\n";
    let folders = |f: &Fixture, slug: &str| {
        let task = f.task("alpha", slug);
        let dashed: String = task
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let one = f.home.join(".one").join(&dashed);
        let two = f.home.join(".two").join(&dashed).join("log");
        f.write(&one.join("1.jsonl"), "one's\n");
        f.write(&two.join("2.jsonl"), "two's\n");
        (one, two)
    };
    let reap = |f: &Fixture, slug: &str| {
        f.cmd()
            .args(["reap", "--destroy", "--yes", "alpha", slug])
            .assert()
            .success()
    };
    let kept = |f: &Fixture| -> Vec<PathBuf> {
        std::fs::read_dir(f.state.join("history"))
            .map(|rd| rd.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };

    // one agent that does not resolve: where it files is not known, for this
    // task or another, so no folder is known to be this task's alone
    f.write_config(&format!("{agents}[agents.broken]\npreset = \"nope\"\n"));
    let (one, two) = folders(&f, "unsure");
    reap(&f, "unsure").stderr(contains("could not tell whether another task shares"));
    assert!(one.join("1.jsonl").is_file() && two.join("2.jsonl").is_file());
    assert!(kept(&f).is_empty());

    f.write_config(agents);
    let (one, two) = folders(&f, "gone");
    reap(&f, "gone").stderr(contains("left where they are").not());
    assert!(!one.exists() && !two.exists());
    let kept = kept(&f);
    assert_eq!(kept.len(), 2, "{kept:?}");
    for file in ["1.jsonl", "2.jsonl"] {
        assert!(kept.iter().any(|d| d.join(file).is_file()), "{kept:?}");
    }
}
