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
                .and(contains("needs a yes")),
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
