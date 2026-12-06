//! Slice 3: `agent` on the host and in the container, carry-in with its
//! version stamp and platform check, presets, and `copy`.

mod fixture;

use fixture::{as_refs, compose_files, host_platform, Fixture};
use predicates::prelude::*;

fn contains(s: &str) -> predicates::str::ContainsPredicate {
    predicate::str::contains(s)
}

#[test]
fn agent_must_be_configured() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("no agent configured").and(contains("preset = \"claude\"")));
}

#[test]
fn agent_runs_on_the_host_when_there_is_no_stack_and_passes_the_line_through() {
    let f = Fixture::new();
    f.init_project("alpha");
    let t = f.task("alpha", "t1");
    f.native_agent("fake-agent", "1.0.0");
    f.write_config("[agent]\ncommand = \"fake-agent\"\nenv = { FAKE_ENV = \"yes\" }\n");
    f.cmd()
        .args(["agent", "t1", "--resume", "-p", "hi"])
        .assert()
        .success()
        .stderr(
            contains("inferred project alpha").and(contains("fake-agent on the host in alpha/t1")),
        )
        .stdout(contains(&format!(
            "fake-agent 1.0.0 args=[--resume -p hi] cwd={} slug=t1",
            t.canonicalize().unwrap().display()
        )))
        .stdout(contains("env=yes"));
}

#[test]
fn agent_command_may_carry_arguments_as_a_line_or_a_list() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.native_agent("fake-agent", "1.0.0");
    for command in [
        "\"fake-agent --mode 'two words'\"",
        "[\"fake-agent\", \"--mode\", \"two words\"]",
    ] {
        f.write_config(&format!("[agent]\ncommand = {command}\n"));
        f.cmd()
            .args(["agent", "alpha", "t1", "--resume"])
            .assert()
            .success()
            .stdout(contains("args=[--mode two words --resume]"));
    }
    f.write_config("[agent]\ncommand = \"\"\n");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("names no program"));
}

#[test]
fn agent_enters_the_container_and_carries_the_host_binary_in() {
    let f = Fixture::new();
    let files = compose_files(25010);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.native_agent("fake-agent", "1.2.3");
    let cfg_dir = f.tmp.path().join("agent-config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    f.write_config(&format!(
        "[agent]\ncommand = \"fake-agent\"\ncarry = true\nmounts = [\"{}\", \"{}\"]\nenv = {{ FAKE_ENV = \"yes\" }}\ninstall = \"curl -fsSL https://example.invalid/install | sh\"\n",
        cfg_dir.display(),
        f.tmp.path().join("missing.json").display()
    ));
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("has no app container").and(contains("offshoot up alpha t1")));
    f.cmd()
        .args(["up", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains(
            "missing.json does not exist on this host; skipped",
        ));
    let override_text = f.read(&f.state.join("tasks/alpha--t1/override.yml"));
    let cfg_real = cfg_dir.canonicalize().unwrap();
    assert!(
        // host side resolved, container side where the user said it lives
        override_text.contains(&format!("\"{}:{}\"", cfg_real.display(), cfg_dir.display())),
        "{override_text}"
    );
    assert!(
        override_text.contains(":/opt/offshoot/carry:ro\""),
        "{override_text}"
    );
    assert!(!override_text.contains("missing.json"), "{override_text}");

    let out = f
        .cmd()
        .env("STUB_PLATFORM", host_platform())
        .args(["agent", "alpha", "t1", "--", "--resume"])
        .assert()
        .success()
        .stderr(contains(
            "carrying the host's fake-agent (1.2.3) into the container",
        ))
        .stderr(contains("fake-agent in alpha/t1's app container"));
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    assert!(
        stdout.contains("fake-agent 1.2.3 args=[--resume]"),
        "{stdout}"
    );
    assert!(stdout.contains("slug=t1"), "{stdout}");
    assert!(
        stdout.contains(&format!("home={}", f.home.display())),
        "HOME is the host home: {stdout}"
    );
    assert!(stdout.contains("env=yes"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "path=/opt/offshoot/carry-project/{p}:/opt/offshoot/carry-project:\
             /opt/offshoot/carry/{p}:/opt/offshoot/carry:",
            p = host_platform().replace(' ', "-")
        )),
        "the carried copies come first, the project's own ahead: {stdout}"
    );
    // a native binary is kept under its platform's directory
    let carry = f
        .state
        .join("carry")
        .join(host_platform().replace(' ', "-"));
    assert!(carry.join("fake-agent").is_file());
    assert_eq!(f.read(&carry.join("fake-agent.version")).trim(), "1.2.3");
    assert!(
        carry.join("offshoot").is_file(),
        "the tool itself rides along for `copy`"
    );

    // current: nothing copied again
    f.cmd()
        .env("STUB_PLATFORM", host_platform())
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("carrying").not());
    // a new version on the host is carried on the next entry
    f.native_agent("fake-agent", "1.2.4");
    f.cmd()
        .env("STUB_PLATFORM", host_platform())
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("carrying the host's fake-agent (1.2.4)"))
        .stdout(contains("fake-agent 1.2.4"));
    assert_eq!(f.read(&carry.join("fake-agent.version")).trim(), "1.2.4");
}

#[test]
fn carry_is_skipped_when_the_container_is_another_platform() {
    let f = Fixture::new();
    let files = compose_files(25110);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.native_agent("fake-agent", "2.0.0");
    f.write_config(
        "[agent]\ncommand = \"fake-agent\"\ncarry = true\ninstall = \"curl -fsSL https://example.invalid/install | sh\"\n",
    );
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd()
        .env("STUB_PLATFORM", "linux mips")
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains("container is linux/mips")
                .and(contains("the image's own copy is what runs"))
                .and(contains(
                    "run `curl -fsSL https://example.invalid/install | sh`",
                )),
        )
        .stdout(contains("path=/opt/offshoot/carry").not());
    assert!(!f.state.join("carry/fake-agent").exists());
}

#[test]
fn presets_fill_in_the_defaults() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.write_config("[agent]\npreset = \"claude\"\n");
    f.native_agent("claude", "9.9.9");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains("claude on the host in alpha/t1"))
        .stdout(contains("claude 9.9.9"));
    f.write_config("[agent]\npreset = \"codex\"\ncommand = \"fake-agent\"\n");
    f.native_agent("fake-agent", "3.0.0");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("fake-agent 3.0.0"));
    f.write_config("[agent]\npreset = \"other\"\n");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("one of claude, codex"));
}

#[test]
fn copy_emits_osc52() {
    let f = Fixture::new();
    let file = f.tmp.path().join("note.txt");
    std::fs::write(&file, "hello").unwrap();
    f.detached_cmd()
        .args(["copy", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout("\x1b]52;c;aGVsbG8=\x07")
        .stderr(contains("copied 5 bytes"));
    f.detached_cmd()
        .args(["copy"])
        .write_stdin("foobar")
        .assert()
        .success()
        .stdout("\x1b]52;c;Zm9vYmFy\x07");
    std::fs::write(&file, vec![b'x'; 80 * 1024]).unwrap();
    f.detached_cmd()
        .args(["copy", file.to_str().unwrap()])
        .assert()
        .success()
        .stderr(contains("over ~75 KB"));
}
