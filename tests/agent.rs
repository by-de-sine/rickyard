//! `agent` on the host and in the container, carry-in with its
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
fn agent_claims_a_home_the_session_cannot_write_to() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let files = compose_files(25060);
    f.project_with("alpha", &as_refs(&files));
    f.trusted_task("alpha", "t1");
    f.native_agent("fake-agent", "1.0.0");
    f.write_config("[agent]\ncommand = \"fake-agent\"\n");
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    // the script's last line, with the home and the owner it was given; the
    // stub logs a call once as it arrives and once as it runs
    let last = "chmod u+rwx \"$home\" sh ";
    let claims = |f: &Fixture| f.calls().lines().filter(|l| l.starts_with(last)).count();

    // a home it can write to is left as it is: nothing runs as root
    f.cmd().args(["agent", "alpha", "t1"]).assert().success();
    assert_eq!(claims(&f), 0, "{}", f.calls());

    // root can write anywhere, so there is nothing to see as root
    let home = f.home.display().to_string();
    std::fs::set_permissions(&f.home, std::fs::Permissions::from_mode(0o555)).unwrap();
    let locked = std::fs::write(f.home.join("probe"), "").is_err();
    let out = f.cmd().args(["agent", "alpha", "t1"]).assert().success();
    std::fs::set_permissions(&f.home, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !locked {
        return;
    }
    assert_eq!(claims(&f), 2, "{}", f.calls());
    // the home and who the session runs as follow the script
    let calls = f.calls();
    let line = calls.lines().find_map(|l| l.strip_prefix(last)).unwrap();
    let (dir, owner) = line.rsplit_once(' ').unwrap();
    assert_eq!(dir, home, "{calls}");
    assert!(
        owner.split_once(':').is_some_and(|(u, g)| {
            !u.is_empty() && u.chars().all(|c| c.is_ascii_digit()) && g.parse::<u32>().is_ok()
        }),
        "{calls}"
    );
    // the stub's root is the test's own user and the fixture's directories are
    // that user's: a home under a directory that is not root's alone is
    // refused, named, and left as it was, and the agent still ran
    let stderr = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!("{home} in the container cannot be written to"))
            && stderr.contains("above it, is not root's alone"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    assert!(stdout.contains("fake-agent 1.0.0"), "{stdout}");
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
        .stderr(contains("has no app container").and(contains("rickyard up alpha t1")));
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
        override_text.contains(":/opt/rickyard/carry:ro\""),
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
            "path=/opt/rickyard/carry-project/{p}:/opt/rickyard/carry-project:\
             /opt/rickyard/carry/{p}:/opt/rickyard/carry:",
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
        carry.join("rickyard").is_file(),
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
        .stdout(contains("path=/opt/rickyard/carry").not());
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

#[test]
fn an_agent_starts_by_its_name_and_the_default_by_agent() {
    let f = Fixture::new();
    f.init_project("alpha");
    let t = f.task("alpha", "t1");
    f.native_agent("one-cli", "1.0.0");
    f.native_agent("two-cli", "2.0.0");
    f.write_config(
        "[agents.one]\ncommand = \"one-cli --one\"\nenv = { FAKE_ENV = \"for-one\" }\n\
         [agents.two]\ncommand = \"two-cli\"\n[agent]\ndefault = \"two\"\n",
    );
    // the same names and pass-through as `agent`, `--` included
    f.cmd()
        .args(["one", "alpha", "t1", "--flag", "--", "x"])
        .assert()
        .success()
        .stderr(contains("one-cli on the host in alpha/t1"))
        .stdout(contains("one-cli 1.0.0 args=[--one --flag -- x]").and(contains("env=for-one")));
    f.cmd()
        .args(["one", "t1", "--", "--help"])
        .assert()
        .success()
        .stdout(contains("args=[--one --help]"));
    // one agent's variables do not reach another
    f.cmd()
        .current_dir(&t)
        .arg("agent")
        .assert()
        .success()
        .stdout(contains("two-cli 2.0.0 args=[]").and(contains("for-one").not()));
    f.cmd()
        .args(["one", "--help"])
        .assert()
        .success()
        .stdout(contains("Usage: rickyard one").and(contains("one-cli").not()));
}

#[test]
fn an_agent_block_is_also_started_by_its_name() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    let bin = f.native_agent("fake-agent", "1.0.0");
    f.native_agent("claude", "9.9.9");
    f.write_config("[agent]\npreset = \"claude\"\n");
    f.cmd()
        .args(["claude", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("claude 9.9.9"));
    // a command goes by its file name
    f.write_config(&format!("[agent]\ncommand = \"{} --x\"\n", bin.display()));
    f.cmd()
        .args(["fake-agent", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("args=[--x]"));
    // and beside agents of their own names it is still the default
    f.write_config("[agent]\ncommand = \"fake-agent\"\n[agents.claude]\npreset = \"claude\"\n");
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("fake-agent 1.0.0"));
}

#[test]
fn a_default_that_cannot_be_told_is_an_error_that_lists_the_agents() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.native_agent("one-cli", "1.0.0");
    let agents = "[agents.one]\ncommand = \"one-cli\"\n[agents.two]\ncommand = \"two-cli\"\n";
    f.write_config(agents);
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .code(1)
        .stderr(contains("no default: one, two").and(contains("`rickyard one`")));
    f.write_config(&format!("{agents}[agent]\ndefault = \"three\"\n"));
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .failure()
        .stderr(contains("default = \"three\"").and(contains("it has one, two")));
    // naming one needs no default, and one alone is it
    f.cmd().args(["one", "alpha", "t1"]).assert().success();
    f.write_config("[agents.one]\ncommand = \"one-cli\"\n");
    f.cmd().args(["agent", "alpha", "t1"]).assert().success();
}

#[test]
fn a_command_of_rickyards_own_wins_and_says_how_to_start_the_agent() {
    let f = Fixture::new();
    f.init_project("alpha");
    f.task("alpha", "t1");
    f.native_agent("fake-agent", "1.0.0");
    f.write_config("[agents.which]\ncommand = \"fake-agent\"\n");
    f.cmd()
        .args(["which", "alpha", "t1"])
        .assert()
        .success()
        .stdout("alpha t1\n")
        .stderr(contains(
            "your agent of that name is `rickyard agent/which`",
        ));
    f.cmd()
        .args(["agent/which", "alpha", "t1", "--x"])
        .assert()
        .success()
        .stdout(contains("fake-agent 1.0.0 args=[--x]"));
    // a name that starts like that itself is not taken for another agent's
    f.write_config(
        "[agents.one]\ncommand = \"false\"\n[agents.\"agent/one\"]\ncommand = \"fake-agent\"\n",
    );
    f.cmd()
        .args(["complete", "verbs"])
        .assert()
        .success()
        .stdout(contains("\nagent/agent/one\n").and(contains("\nagent/one\n").not()));
    f.cmd()
        .args(["agent/agent/one", "alpha", "t1"])
        .assert()
        .success()
        .stdout(contains("fake-agent 1.0.0"));
    // a name taken from an [agent] block's command was nobody's choice, and
    // `agent` starts it: nothing is said
    f.write_config("[agent]\ncommand = \"sh -c 'echo wrapped'\"\n");
    f.cmd()
        .args(["sh", "alpha", "t1", "--", "pwd"])
        .assert()
        .success()
        .stderr(contains("your agent").not());
    f.cmd()
        .args(["agent", "alpha", "t1"])
        .assert()
        .success()
        .stdout("wrapped\n")
        .stderr(contains("your agent").not());
}

#[test]
fn a_word_that_is_no_command_is_claps_error_or_the_config_to_add() {
    let f = Fixture::new();
    f.write_config("[agents.wizard]\ncommand = \"wizard\"\n");
    f.cmd()
        .arg("tsk")
        .assert()
        .code(2)
        .stderr(contains("unrecognized subcommand 'tsk'").and(contains("'task'")));
    f.cmd()
        .arg("wizrd")
        .assert()
        .code(2)
        .stderr(contains("unrecognized subcommand 'wizrd'").and(contains("'wizard'")));
    f.cmd()
        .args(["secret", "wizard"])
        .assert()
        .code(2)
        .stderr(contains("unrecognized subcommand 'wizard'"));
    f.cmd().arg("codex").assert().code(2).stderr(
        contains("[agents.codex]\n    preset = \"codex\"")
            .and(contains(&f.config.display().to_string()))
            .and(contains("unrecognized").not()),
    );
    // agents cannot be known from a config that does not parse
    f.write_config("[agents\n");
    f.cmd()
        .arg("wizard")
        .assert()
        .code(2)
        .stderr(contains("unrecognized subcommand").and(contains("parsing")));
}

#[test]
fn a_stack_brought_up_before_an_agent_was_added_says_so() {
    let f = Fixture::new();
    f.project_with("alpha", &as_refs(&compose_files(25210)));
    f.trusted_task("alpha", "t1");
    f.native_agent("one-cli", "1.0.0");
    f.native_agent("two-cli", "1.0.0");
    std::fs::create_dir_all(f.home.join(".one")).unwrap();
    std::fs::create_dir_all(f.home.join(".two")).unwrap();
    let one = "[agents.one]\ncommand = \"one-cli\"\nmounts = [\"~/.one/\", \"~/.missing\"]\n";
    f.write_config(one);
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    let hint = "this stack came up without";
    f.cmd()
        .args(["one", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains(hint).not());
    f.write_config(&format!(
        "{one}[agents.two]\ncommand = \"two-cli\"\nmounts = [\"~/.two:ro\"]\nsessions = \"~/.two/{{cwd}}\"\n"
    ));
    f.cmd()
        .args(["two", "alpha", "t1"])
        .assert()
        .success()
        .stderr(
            contains(hint)
                .and(contains(&f.home.join(".two").display().to_string()))
                .and(contains("`rickyard up alpha t1` mounts it")),
        );
    f.cmd().args(["up", "alpha", "t1"]).assert().success();
    f.cmd()
        .args(["two", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains(hint).not());
    // mounted read-only is not enough for an agent that writes there
    f.write_config(&format!(
        "{one}[agents.two]\ncommand = \"two-cli\"\nmounts = [\"~/.two\"]\n"
    ));
    f.cmd()
        .args(["two", "alpha", "t1"])
        .assert()
        .success()
        .stderr(contains(hint).and(contains(".two writable, which")));
}
