//! Slice 6: what enters a task, in two layers. Shared settings (top-level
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
            "{}:/opt/offshoot/carry-project:ro",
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
    assert!(out.contains("path=/opt/offshoot/carry-project"), "{out}");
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
    let out = stdout_of(
        f.cmd()
            .env("HOST_KB", "kb-value")
            .env("DEV_YES", "1")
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
    // rotated: what offshoot wrote follows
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
