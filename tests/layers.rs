//! What enters a task, in two layers. Shared settings (top-level
//! `[secrets]`, `[carry.*]`, `[agent]`) reach every project's tasks; a
//! project's own (`[projects.<name>.*]`) reach only that project's, on top
//! and winning by name.

mod fixture;

use fixture::{as_refs, compose_files, Fixture};
use predicates::prelude::*;

fn contains(s: &str) -> predicates::str::ContainsPredicate {
    predicate::str::contains(s)
}

#[test]
fn a_shared_secret_reaches_every_project_and_a_projects_own_only_that_one() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28010)));
    f.project_with("beta", &as_refs(&compose_files(28020)));
    let a = f.trusted_task("alpha", "t1");
    let b = f.trusted_task("beta", "u1");
    f.write(&f.tmp.path().join("secrets/crm"), "crm-key\n");
    f.write_config(
        "[secrets]\nCRM_KEY = \"file:crm\"\nTRACKER = \"env:SHARED_TRACKER\"\n\
         [projects.alpha.secrets]\nTRACKER = \"env:ALPHA_TRACKER\"\nALPHA_ONLY = \"env:ALPHA_ONLY\"\n",
    );
    // the first time for a project names every secret and where it comes from
    f.cmd()
        .env("SHARED_TRACKER", "shared-t")
        .env("ALPHA_TRACKER", "alpha-t")
        .env("ALPHA_ONLY", "a-only")
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(
            contains("CRM_KEY  from file:crm (shared)")
                .and(contains("TRACKER  from env:ALPHA_TRACKER (project)"))
                .and(contains("SHARED_TRACKER").not())
                .and(contains("need a yes")),
        );
    f.cmd()
        .env("SHARED_TRACKER", "shared-t")
        .env("ALPHA_TRACKER", "alpha-t")
        .env("ALPHA_ONLY", "a-only")
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("seeded CRM_KEY from file:crm (shared)")
                .and(contains("seeded TRACKER from env:ALPHA_TRACKER (project)")),
        );
    let env = f.read(&a.join(".env"));
    assert!(env.contains("CRM_KEY=crm-key\n"), "{env}");
    assert!(env.contains("TRACKER=alpha-t\n"), "{env}");
    assert!(env.contains("ALPHA_ONLY=a-only\n"), "{env}");
    // beta gets the shared layer and nothing of alpha's
    f.cmd()
        .env("SHARED_TRACKER", "shared-t")
        .env("ALPHA_TRACKER", "alpha-t")
        .env("ALPHA_ONLY", "a-only")
        .env("DEV_YES", "1")
        .args(["up", "beta", "u1"])
        .assert()
        .success()
        .stderr(contains("ALPHA").not());
    let env = f.read(&b.join(".env"));
    assert!(env.contains("CRM_KEY=crm-key\n"), "{env}");
    assert!(env.contains("TRACKER=shared-t\n"), "{env}");
    assert!(!env.contains("a-only") && !env.contains("alpha-t"), "{env}");
    // a shared source that cannot be read says which table it is in
    f.cmd()
        .env_remove("SHARED_TRACKER")
        .env("ALPHA_TRACKER", "alpha-t")
        .env("ALPHA_ONLY", "a-only")
        .args(["up", "beta", "u1"])
        .assert()
        .failure()
        .stderr(contains(
            "secret TRACKER ([secrets]): environment variable SHARED_TRACKER is not set",
        ));
}

#[test]
fn a_wanted_name_says_both_places_it_can_be_provided() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28030)));
    f.trusted_task("alpha", "t1");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("this project wants WANTED_TOKEN")
                .and(contains("[projects.alpha.secrets]"))
                .and(contains("secret set alpha WANTED_TOKEN"))
                .and(contains("[secrets] for every project")),
        );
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

#[test]
fn a_projects_agent_arguments_and_variables_reach_only_its_tasks() {
    let f = Fixture::new();
    f.native_agent("fake-agent", "1.0.0");
    // alpha runs a stack, so its agent is in the container; beta has none
    f.project_with("alpha", &as_refs(&compose_files(28110)));
    f.init_project("beta");
    f.trusted_task("alpha", "t1");
    f.task("beta", "u1");
    f.write_config(
        "[agent]\ncommand = \"fake-agent --shared-flag\"\nargs = [\"--everywhere\"]\n\
         env = { FAKE_ENV = \"shared\" }\n\
         [projects.alpha.agent]\nargs = [\"--alpha-only\", \"value\"]\nenv = { FAKE_ENV = \"alpha\" }\n",
    );
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let out = stdout_of(f.cmd().args(["agent", "alpha", "t1", "--typed"]));
    assert!(
        out.contains("args=[--shared-flag --everywhere --alpha-only value --typed]"),
        "{out}"
    );
    assert!(out.contains("env=alpha"), "{out}");
    let out = stdout_of(f.cmd().args(["agent", "beta", "u1", "--typed"]));
    assert!(
        out.contains("args=[--shared-flag --everywhere --typed]"),
        "{out}"
    );
    assert!(out.contains("env=shared"), "{out}");
    // a project's command starts from nothing: the shared args go with it
    f.write_config(
        "[agent]\ncommand = \"fake-agent --shared-flag\"\nargs = [\"--everywhere\"]\n\
         [projects.beta.agent]\ncommand = \"fake-agent\"\nargs = [\"--beta\"]\n",
    );
    let out = stdout_of(f.cmd().args(["agent", "beta", "u1"]));
    assert!(out.contains("args=[--beta]"), "{out}");
}

#[test]
fn a_projects_own_session_folder_is_the_one_its_tasks_mount() {
    let f = Fixture::new();
    f.native_agent("fake-agent", "1.0.0");
    f.project_with("alpha", &as_refs(&compose_files(28120)));
    let t = f.trusted_task("alpha", "t1");
    let folder = f.tmp.path().join("alpha-sessions");
    f.write_config(&format!(
        "[agent]\ncommand = \"fake-agent\"\n\
         [projects.alpha.agent]\nsessions = \"{}/{{cwd}}\"\n",
        folder.display()
    ));
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let dashed: String = t
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    assert!(
        text.contains(&format!("{}/{dashed}:", folder.display())),
        "{text}"
    );
    assert!(folder.join(&dashed).is_dir());
}

#[test]
fn a_projects_carry_entries_reach_only_its_tasks_and_replace_shared_ones_by_name() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28210)));
    f.project_with("beta", &as_refs(&compose_files(28220)));
    f.trusted_task("alpha", "t1");
    f.trusted_task("beta", "u1");
    // a relative source is relative to the config directory
    f.write(&f.tmp.path().join("tools/kb"), "#!/bin/sh\necho kb\n");
    f.write(
        &f.tmp.path().join("tools/tracker"),
        "#!/bin/sh\necho tracker\n",
    );
    f.write(
        &f.tmp.path().join("alpha-login.json"),
        "{\"who\":\"alpha\"}\n",
    );
    f.write(
        &f.tmp.path().join("shared-login.json"),
        "{\"who\":\"anyone\"}\n",
    );
    f.write_config(
        "[carry.kb]\nsource = \"tools/kb\"\n\
         [carry.login]\nsource = \"shared-login.json\"\ndest = \"~/.tracker/auth.json\"\n\
         [carry.mode]\nsource = \"env:SHARED_MODE\"\ndest = \"TRACKER_MODE\"\n\
         [projects.alpha.carry.tracker]\nsource = \"tools/tracker\"\n\
         [projects.alpha.carry.login]\nsource = \"alpha-login.json\"\ndest = \"~/.tracker/auth.json\"\n\
         [projects.alpha.carry.mode]\nsource = \"env:ALPHA_MODE\"\ndest = \"TRACKER_MODE\"\n",
    );
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd().args(["up", "beta", "u1"]).assert().success();
    // only alpha's containers mount alpha's own tools
    let ours = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let theirs = f.read(&f.state.join("tasks/beta--u1/override.yml"));
    let alpha_dir = f.state.join("carry-projects/alpha");
    assert!(
        ours.contains(&format!(
            "{}:/opt/rickyard/carry-project:ro",
            alpha_dir.display()
        )),
        "{ours}"
    );
    assert!(!theirs.contains("carry-projects/alpha"), "{theirs}");

    let probe = "echo path=$PATH; echo mode=$TRACKER_MODE";
    let out = stdout_of(
        f.cmd()
            .env("SHARED_MODE", "shared")
            .env("ALPHA_MODE", "alpha")
            .args(["sh", "alpha", "t1", "--", "sh", "-c", probe]),
    );
    assert!(out.contains("path=/opt/rickyard/carry-project"), "{out}");
    assert!(out.contains("mode=alpha"), "{out}");
    let login = f.home.join(".tracker/auth.json");
    assert_eq!(f.read(&login), "{\"who\":\"alpha\"}\n");
    assert_eq!(
        f.read(&alpha_dir.join("tracker")),
        "#!/bin/sh\necho tracker\n"
    );
    assert_eq!(
        f.read(&f.state.join("carry/kb")),
        "#!/bin/sh\necho kb\n",
        "a shared tool goes where every project looks"
    );
    assert!(
        !f.state.join("carry/tracker").exists(),
        "alpha's tool is in every project's carry directory"
    );

    let out = stdout_of(
        f.cmd()
            .env("SHARED_MODE", "shared")
            .env("ALPHA_MODE", "alpha")
            .args(["sh", "beta", "u1", "--", "sh", "-c", probe]),
    );
    assert!(out.contains("mode=shared"), "{out}");
    assert_eq!(f.read(&login), "{\"who\":\"anyone\"}\n");
}

#[test]
fn a_bad_entry_in_any_projects_carry_list_is_named_before_a_stack_comes_up() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28230)));
    f.trusted_task("alpha", "t1");
    f.write_config("[projects.beta.carry.bad]\nsource = \"/opt/tool\"\nrun = \"filter\"\n");
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains(
            "[projects.beta.carry.bad] run needs a path for dest",
        ));
    assert!(!f.runtime.join("alpha-t1.app.state").exists());
}

#[test]
fn a_session_gets_the_projects_secrets_fresh_and_never_on_a_command_line() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28310)));
    f.init_project("beta");
    f.trusted_task("alpha", "t1");
    f.task("beta", "u1");
    let tracker = f.tmp.path().join("secrets/alpha-tracker");
    f.write(&tracker, "tracker-v1\n");
    f.write_config(
        "[secrets]\nKB_TOKEN = \"env:HOST_KB\"\n\
         [projects.alpha.secrets]\nTRACKER_TOKEN = \"file:alpha-tracker\"\n",
    );
    f.cmd()
        .env("HOST_KB", "kb-value")
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success();
    let probe = "echo kb=[$KB_TOKEN] tracker=[$TRACKER_TOKEN]";
    let out = stdout_of(
        f.cmd()
            .env("HOST_KB", "kb-value")
            .args(["sh", "alpha", "t1", "--", "sh", "-c", probe]),
    );
    assert!(out.contains("kb=[kb-value] tracker=[tracker-v1]"), "{out}");
    let calls = f.calls();
    assert!(calls.contains("-e TRACKER_TOKEN "), "{calls}");
    assert!(
        !calls.contains("tracker-v1") && !calls.contains("kb-value"),
        "a secret's value was on a command line: {calls}"
    );
    // rotated at the source: the next session has the new one at once
    f.write(&tracker, "tracker-v2\n");
    let out = stdout_of(
        f.cmd()
            .env("HOST_KB", "kb-value")
            .args(["sh", "alpha", "t1", "--", "sh", "-c", probe]),
    );
    assert!(out.contains("tracker=[tracker-v2]"), "{out}");
    // a source that cannot be read is named, and the session still starts
    let out = f
        .cmd()
        .env_remove("HOST_KB")
        .args(["sh", "alpha", "t1", "--", "sh", "-c", probe])
        .output()
        .unwrap();
    assert!(out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("not in this session: secret KB_TOKEN ([secrets])"),
        "{err}"
    );

    // a project with no stack: a host shell, with the shared layer only, and
    // the first time for it asks first
    f.cmd()
        .env("HOST_KB", "kb-value")
        .args(["sh", "beta", "u1", "--", "sh", "-c", probe])
        .assert()
        .failure()
        .stderr(contains("KB_TOKEN  from env:HOST_KB (shared)").and(contains("need a yes")));
    // a host shell inherits the caller's environment, so a TRACKER_TOKEN of
    // the developer's own must not be mistaken for alpha's
    let out = stdout_of(
        f.cmd()
            .env("HOST_KB", "kb-value")
            .env("DEV_YES", "1")
            .env_remove("TRACKER_TOKEN")
            .args(["sh", "beta", "u1", "--", "sh", "-c", probe]),
    );
    assert!(out.contains("kb=[kb-value] tracker=[]"), "{out}");

    // the agent gets them too, on the host
    f.native_agent("fake-agent", "1.0.0");
    f.write_config("[secrets]\nFAKE_ENV = \"env:HOST_KB\"\n[agent]\ncommand = \"fake-agent\"\n");
    let out = stdout_of(
        f.cmd()
            .env("HOST_KB", "kb-value")
            .args(["agent", "beta", "u1"]),
    );
    assert!(out.contains("env=kb-value"), "{out}");
}

#[test]
fn a_rotated_source_reaches_the_env_file_but_a_hand_edit_is_kept() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28410)));
    let t = f.trusted_task("alpha", "t1");
    let source = f.tmp.path().join("secrets/token");
    f.write(&source, "v1\n");
    f.write_config("[projects.alpha.secrets]\nTOKEN = \"file:token\"\nOTHER = \"file:token\"\n");
    let up = || {
        f.cmd()
            .env("DEV_YES", "1")
            .args(["up", "alpha", "t1"])
            .assert()
            .success()
    };
    up();
    let env = || f.read(&t.join(".env"));
    assert!(env().contains("TOKEN=v1\n"), "{}", env());
    // rotated: what rickyard wrote follows
    f.write(&source, "v2\n");
    up().stderr(contains(
        "updated TOKEN in .env: its source changed (file:token (project))",
    ));
    assert!(env().contains("TOKEN=v2\n") && env().contains("OTHER=v2\n"));
    // edited by hand: kept, and said once
    let text = env().replace("TOKEN=v2\n", "TOKEN=mine\n");
    f.write(&t.join(".env"), &text);
    f.write(&source, "v3\n");
    up().stderr(
        contains("TOKEN in .env was edited by hand, so it is kept")
            .and(contains("updated OTHER in .env")),
    );
    assert!(env().contains("TOKEN=mine\n") && env().contains("OTHER=v3\n"));
    up().stderr(contains("edited by hand").not());
    // the record outlives `down --destroy`, as the worktree does
    f.cmd()
        .args(["down", "--destroy", "alpha", "t1"])
        .assert()
        .success();
    let record = f.state.join("seeds/alpha--t1.json");
    assert!(record.is_file());
    f.write(&source, "v4\n");
    up().stderr(contains("updated OTHER in .env").and(contains("edited by hand").not()));
    assert!(env().contains("TOKEN=mine\n") && env().contains("OTHER=v4\n"));
    // a value no record speaks for, already the source's, is adopted silently
    std::fs::remove_file(&record).unwrap();
    up().stderr(contains("OTHER").not());
    f.write(&source, "v5\n");
    up().stderr(contains("updated OTHER in .env"));
    // and none of it is ever printed
    assert!(!f.read(&record).contains("v5"));
}

#[test]
fn reaping_a_task_for_good_takes_its_seed_record() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28420)));
    f.trusted_task("alpha", "t1");
    f.write(&f.tmp.path().join("secrets/token"), "v1\n");
    f.write_config("[projects.alpha.secrets]\nTOKEN = \"file:token\"\n");
    f.cmd()
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success();
    let record = f.state.join("seeds/alpha--t1.json");
    assert!(record.is_file());
    // a task with no commits is finished at once
    f.cmd()
        .args(["reap", "--destroy", "--yes", "alpha", "t1"])
        .assert()
        .success();
    assert!(!f.root.join("alpha/t1").exists());
    assert!(!record.exists());
}

#[test]
fn a_secret_set_with_the_verb_needs_no_config_line_and_is_never_shown() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28510)));
    f.project_with("beta", &as_refs(&compose_files(28520)));
    let t = f.trusted_task("alpha", "t1");
    f.trusted_task("alpha", "t2");
    f.trusted_task("beta", "u1");
    let config = f.tmp.path();
    // a source file a config line reads is not a secret of its own
    f.write(&config.join("secrets/alpha/tracker"), "from-a-line\n");
    f.write_config("[projects.alpha.secrets]\nTRACKER = \"file:alpha/tracker\"\n");

    // the value comes from stdin, never an argument
    f.cmd()
        .args(["secret", "set", "alpha", "ALPHA_TOKEN"])
        .write_stdin("alpha-value\n")
        .assert()
        .success()
        .stderr(contains("stored ALPHA_TOKEN for alpha's tasks"));
    f.cmd()
        .args(["secret", "set", "--shared", "KB_TOKEN"])
        .write_stdin("kb-value")
        .assert()
        .success();
    let stored = config.join("secrets/alpha/ALPHA_TOKEN");
    assert_eq!(f.read(&stored), "alpha-value\n");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&stored), 0o600);
        assert_eq!(mode(stored.parent().unwrap()), 0o700);
        assert_eq!(mode(&config.join("secrets/_shared")), 0o700);
    }
    // the project you stand in is the one meant; outside one, say which
    f.cmd()
        .current_dir(&t)
        .args(["secret", "set", "OTHER"])
        .write_stdin("o\n")
        .assert()
        .success()
        .stderr(contains("stored OTHER for alpha's tasks"));
    f.cmd()
        .current_dir(f.tmp.path())
        .args(["secret", "set", "OTHER"])
        .write_stdin("o\n")
        .assert()
        .failure()
        .stderr(contains("not in a project"));
    f.cmd()
        .args(["secret", "set", "alpha", "lower"])
        .write_stdin("x\n")
        .assert()
        .failure()
        .stderr(contains("not a secret name"));
    f.cmd()
        .args(["secret", "set", "alpha", "EMPTY"])
        .write_stdin("\n")
        .assert()
        .failure()
        .stderr(contains("nothing stored"));

    // stored secrets reach the env file and the session like configured ones
    f.cmd()
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("seeded ALPHA_TOKEN from file:alpha/ALPHA_TOKEN (project)")
                .and(contains(
                    "seeded KB_TOKEN from file:_shared/KB_TOKEN (shared)",
                ))
                .and(contains("seeded tracker").not()),
        );
    let out = stdout_of(f.cmd().args([
        "sh",
        "alpha",
        "t1",
        "--",
        "sh",
        "-c",
        "echo a=[$ALPHA_TOKEN] kb=[$KB_TOKEN] t=[$TRACKER]",
    ]));
    assert!(
        out.contains("a=[alpha-value] kb=[kb-value] t=[from-a-line]"),
        "{out}"
    );
    f.cmd()
        .env("DEV_YES", "1")
        .args(["up", "beta", "u1"])
        .assert()
        .success()
        .stderr(contains("ALPHA_TOKEN").not());

    // ls: names, layers, sources and how each task holds them; no value
    f.cmd()
        .args(["secret", "set", "alpha", "ALPHA_TOKEN"])
        .write_stdin("rotated\n")
        .assert()
        .success();
    let out = stdout_of(f.cmd().args(["secret", "ls", "alpha"]));
    let row = |name: &str| {
        out.lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no {name} row: {out}"))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(row("NAME"), "NAME LAYER SOURCE t1 t2");
    assert_eq!(
        row("ALPHA_TOKEN"),
        "ALPHA_TOKEN project file:alpha/ALPHA_TOKEN stale not seeded"
    );
    assert_eq!(
        row("KB_TOKEN"),
        "KB_TOKEN shared file:_shared/KB_TOKEN seeded not seeded"
    );
    assert_eq!(
        row("TRACKER"),
        "TRACKER project file:alpha/tracker seeded not seeded"
    );
    for value in ["alpha-value", "rotated", "kb-value", "from-a-line"] {
        assert!(!out.contains(value), "{out}");
    }
    let edited = f
        .read(&t.join(".env"))
        .replace("KB_TOKEN=kb-value", "KB_TOKEN=mine");
    f.write(&t.join(".env"), &edited);
    let out = stdout_of(f.cmd().current_dir(&t).args(["secret", "ls"]));
    assert!(out.contains("hand-edited"), "{out}");
    let out = stdout_of(f.cmd().current_dir(f.tmp.path()).args(["secret", "ls"]));
    assert!(
        out.contains("KB_TOKEN") && !out.contains("ALPHA_TOKEN"),
        "{out}"
    );

    // within a layer a config line wins, and setting says so
    f.cmd()
        .args(["secret", "set", "alpha", "TRACKER"])
        .write_stdin("stored\n")
        .assert()
        .success()
        .stderr(contains(
            "[projects.alpha.secrets] TRACKER = \"file:alpha/tracker\" in your config wins",
        ));

    // rm takes what is stored, and nothing else
    f.cmd()
        .args(["secret", "rm", "alpha", "ALPHA_TOKEN"])
        .assert()
        .success()
        .stderr(contains("removed ALPHA_TOKEN for alpha's tasks"));
    assert!(!stored.exists());
    f.cmd()
        .args(["secret", "rm", "alpha", "ALPHA_TOKEN"])
        .assert()
        .failure()
        .stderr(contains("no stored secret ALPHA_TOKEN"));
    f.cmd()
        .args(["secret", "rm", "--shared", "KB_TOKEN"])
        .assert()
        .success();
    let out = stdout_of(f.cmd().args(["secret", "ls", "alpha"]));
    assert!(
        !out.contains("ALPHA_TOKEN") && !out.contains("KB_TOKEN"),
        "{out}"
    );
}

#[test]
fn completion_knows_the_secret_verb() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.cmd()
        .args(["secret", "set", "alpha", "STORED"])
        .write_stdin("x\n")
        .assert()
        .success();
    let words = |line: &[&str]| -> Vec<String> {
        let mut args = vec!["complete", "line"];
        args.extend_from_slice(line);
        stdout_of(f.cmd().args(&args))
            .lines()
            .map(str::to_string)
            .collect()
    };
    assert!(words(&["1", ""]).contains(&"secret".to_string()));
    assert_eq!(words(&["2", "secret", ""]), ["set", "ls", "rm"]);
    assert_eq!(words(&["3", "secret", "rm", ""]), ["alpha"]);
    assert_eq!(words(&["4", "secret", "rm", "alpha", ""]), ["STORED"]);
    f.cmd()
        .args(["secret", "set", "--shared", "COMMON"])
        .write_stdin("y\n")
        .assert()
        .success();
    // `--shared` stands where the project would, and one NAME is all it takes
    assert_eq!(words(&["4", "secret", "rm", "--shared", ""]), ["COMMON"]);
    assert!(words(&["5", "secret", "rm", "--shared", "COMMON", ""]).is_empty());
    assert_eq!(words(&["3", "secret", "set", "--"]), ["--shared"]);
}

#[test]
fn env_says_what_enters_a_task_and_from_where_but_never_a_value() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28610)));
    f.init_project("beta");
    let t = f.trusted_task("alpha", "t1");
    f.task("beta", "u1");
    f.write(&f.tmp.path().join("secrets/crm"), "crm-value\n");
    f.write(&f.tmp.path().join("tools/kb"), "#!/bin/sh\n");
    f.write(&f.tmp.path().join("alpha.box.yml"), "services: {}\n");
    f.write_config(
        "[secrets]\nCRM_KEY = \"file:crm\"\n\
         [projects.alpha.secrets]\nTRACKER = \"env:ALPHA_TRACKER\"\n\
         [carry.kb]\nsource = \"tools/kb\"\n\
         [projects.alpha.carry.login]\nsource = \"~/.tracker/alpha.json\"\ndest = \"~/.tracker/auth.json\"\nrun = \"pick\"\n\
         [agent]\ncommand = \"fake-agent --x\"\nenv = { SHARED_SETTING = \"s3cret-ish\" }\n\
         [projects.alpha.agent]\nargs = [\"--mcp-config\", \"~/mcp/alpha.json\"]\nmounts = [\"~/mcp:ro\"]\n\
         [projects.alpha]\ncompose = [\"alpha.box.yml\"]\n",
    );
    f.cmd()
        .env("ALPHA_TRACKER", "tracker-value")
        .env("DEV_YES", "1")
        .args(["up", "alpha", "t1"])
        .assert()
        .success();
    let out = stdout_of(
        f.cmd()
            .env("ALPHA_TRACKER", "tracker-value")
            .current_dir(&t)
            .args(["env"]),
    );
    let flat: Vec<String> = out
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    for want in [
        "==> what of yours enters alpha/t1",
        "NAME LAYER SOURCE IN .env",
        "CRM_KEY shared file:crm seeded",
        "TRACKER project env:ALPHA_TRACKER seeded",
        "kb shared tool kb",
        "login project file ~/.tracker/auth.json ~/.tracker/alpha.json (through `pick`)",
        "command fake-agent",
        "args --x --mcp-config ~/mcp/alpha.json",
        "env SHARED_SETTING",
        "mounts ~/mcp:ro",
    ] {
        assert!(
            flat.iter().any(|l| l.contains(want)),
            "no {want:?} in:\n{out}"
        );
    }
    assert!(
        out.contains(&f.tmp.path().join("alpha.box.yml").display().to_string()),
        "{out}"
    );
    for value in ["crm-value", "tracker-value", "s3cret-ish"] {
        assert!(!out.contains(value), "a value was shown: {out}");
    }

    let json = stdout_of(
        f.cmd()
            .env("ALPHA_TRACKER", "rotated")
            .args(["env", "alpha", "t1", "--json"]),
    );
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(doc["format"], 1);
    assert_eq!(doc["task"], "t1");
    assert_eq!(doc["secrets"][1]["name"], "TRACKER");
    assert_eq!(doc["secrets"][1]["layer"], "project");
    assert_eq!(doc["secrets"][1]["state"], "stale");
    assert_eq!(doc["carry"][1]["kind"], "file");
    assert_eq!(doc["agent"]["env"][0], "SHARED_SETTING");
    assert!(
        !json.contains("rotated") && !json.contains("s3cret-ish"),
        "{json}"
    );

    // another project's task: nothing of alpha's, and no env file to hold secrets
    let json = stdout_of(f.cmd().args(["env", "beta", "u1", "--json"]));
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(doc["secrets"].as_array().unwrap().len(), 1);
    assert_eq!(doc["secrets"][0]["state"], serde_json::Value::Null);
    assert_eq!(doc["carry"].as_array().unwrap().len(), 1);
    assert_eq!(doc["agent"]["args"], serde_json::json!(["--x"]));
    assert_eq!(doc["compose"], serde_json::json!([]));
}

#[test]
fn a_relative_config_path_still_mounts_at_an_absolute_path() {
    // `up` hands its work to a worker in the worktree, so the path is
    // pinned before it is handed over, and the mount target is absolute
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(28710)));
    f.trusted_task("alpha", "t1");
    std::fs::create_dir_all(f.tmp.path().join("data")).unwrap();
    f.write_config("[carry.data]\nsource = \"data\"\nmode = \"read-only\"\n");
    let out = f
        .cmd()
        .current_dir(f.tmp.path())
        .env("DEV_CONFIG", "config.toml")
        .args(["up", "alpha", "t1"])
        .assert()
        .success();
    let err = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    let text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    // absolute, either as written or as the working directory reports it
    // (macOS's /var is /private/var)
    let data = f.tmp.path().join("data");
    let targets = [
        std::path::absolute(&data).unwrap(),
        data.canonicalize().unwrap(),
    ];
    assert!(
        targets
            .iter()
            .any(|t| text.contains(&format!(":{}:ro\"", t.display()))),
        "{text}\n{err}"
    );
}

#[test]
fn a_projects_named_agents_sit_on_the_shared_ones_or_are_its_own() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.init_project("beta");
    f.task("alpha", "t1");
    f.task("beta", "u1");
    for name in ["one-cli", "two-cli", "own-cli"] {
        f.native_agent(name, "1.0.0");
    }
    f.write_config(
        "[agent]\ndefault = \"one\"\n\
         [agents.one]\ncommand = \"one-cli\"\nargs = [\"--shared\"]\nenv = { FAKE_ENV = \"shared\" }\n\
         [agents.two]\ncommand = \"two-cli\"\n\
         [projects.alpha.agent]\ndefault = \"two\"\n\
         [projects.alpha.agents.one]\nargs = [\"--alpha\"]\nenv = { FAKE_ENV = \"alpha\" }\n\
         [projects.alpha.agents.own]\ncommand = \"own-cli\"\n",
    );
    let out = stdout_of(f.cmd().args(["one", "alpha", "t1"]));
    assert!(out.contains("args=[--shared --alpha]"), "{out}");
    assert!(out.contains("env=alpha"), "{out}");
    let out = stdout_of(f.cmd().args(["one", "beta", "u1"]));
    assert!(out.contains("args=[--shared]"), "{out}");
    assert!(out.contains("env=shared"), "{out}");
    // the project's default, else the shared one
    let out = stdout_of(f.cmd().args(["agent", "alpha", "t1"]));
    assert!(out.contains("two-cli"), "{out}");
    let out = stdout_of(f.cmd().args(["agent", "beta", "u1"]));
    assert!(out.contains("one-cli"), "{out}");
    // an agent only one project has
    let out = stdout_of(f.cmd().args(["own", "alpha", "t1"]));
    assert!(out.contains("own-cli"), "{out}");
    f.cmd()
        .args(["own", "beta", "u1"])
        .assert()
        .failure()
        .stderr(contains("own is not an agent of beta's; it has one, two"));
}

#[test]
fn an_agent_block_and_named_tables_meet_across_layers_but_not_in_one() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.native_agent("fake-agent", "1.0.0");
    // a project's named table sits on the shared block of that name
    f.write_config(
        "[agent]\ncommand = \"fake-agent --shared\"\n\
         [projects.alpha.agents.fake-agent]\nargs = [\"--alpha\"]\n",
    );
    let out = stdout_of(f.cmd().args(["agent", "alpha", "t1"]));
    assert!(out.contains("args=[--shared --alpha]"), "{out}");
    // and a project's block on the shared named table
    f.write_config(
        "[agents.fake-agent]\ncommand = \"fake-agent\"\nenv = { FAKE_ENV = \"shared\" }\n\
         [projects.alpha.agent]\ncommand = \"fake-agent --alpha\"\n",
    );
    let out = stdout_of(f.cmd().args(["agent", "alpha", "t1"]));
    assert!(out.contains("args=[--alpha]"), "{out}");
    assert!(out.contains("env=shared"), "{out}");
    // two tables for one agent in one layer: neither is guessed at
    f.write_config(
        "[agent]\ncommand = \"fake-agent\"\n[agents.fake-agent]\ncommand = \"fake-agent --x\"\n",
    );
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains(
            "[agent] and [agents.fake-agent] both set up fake-agent",
        ));
    // settings on a block that names no agent are not dropped in silence
    f.write_config(
        "[agents.one]\ncommand = \"fake-agent\"\n[projects.alpha.agent]\nargs = [\"--lost\"]\n",
    );
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("[projects.alpha.agents.<name>]"))
        .stdout(contains("args=[]"));
    // a table that says nothing to run is named
    f.write_config("[agents.one]\nargs = [\"--x\"]\n");
    f.cmd()
        .args(["one", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("[agents.one] names no program"));
}

#[test]
fn env_lists_every_agent_and_keeps_the_default_where_it_was() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    let agents = "[agents.one]\ncommand = \"one-cli --x\"\nenv = { ONE = \"s3cret-ish\" }\n\
                  [agents.two]\npreset = \"nope\"\n[agents.test]\ncommand = \"three-cli\"\n";
    f.write_config(&format!("{agents}[agent]\ndefault = \"one\"\n"));
    let json = |f: &Fixture| -> serde_json::Value {
        let out = stdout_of(f.cmd().args(["env", "alpha", "t1", "--json"]));
        assert!(!out.contains("s3cret-ish"), "{out}");
        serde_json::from_str(&out).unwrap()
    };
    let doc = json(&f);
    assert_eq!(doc["format"], 1);
    assert_eq!(doc["agent"]["command"], "one-cli");
    assert!(doc["agent_error"].is_null());
    let rows = doc["agents"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["name"], "one");
    assert_eq!(rows[0]["default"], true);
    assert_eq!(rows[0]["settings"], doc["agent"]);
    assert_eq!(rows[1]["start"], "rickyard agent/test");
    assert_eq!(rows[2]["default"], false);
    assert!(rows[2]["settings"].is_null());
    assert!(rows[2]["error"].as_str().unwrap().contains("nope"));
    let out = stdout_of(f.cmd().args(["env", "alpha", "t1"]));
    assert!(
        out.contains("one  `rickyard one`, and `rickyard agent`: the default"),
        "{out}"
    );
    assert!(out.contains("does not resolve"), "{out}");
    // no telling which is the default: said, and every agent still listed
    f.write_config(agents);
    let doc = json(&f);
    assert!(doc["agent"].is_null());
    assert!(doc["agent_error"].as_str().unwrap().contains("no default"));
    assert_eq!(doc["agents"].as_array().unwrap().len(), 3);
}
