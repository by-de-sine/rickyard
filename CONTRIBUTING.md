# Contributing

rickyard has had one user on one machine: Linux, rootless podman, Claude Code
as the agent. Everything else is tested against stubs or not at all, so the
most useful contribution is trying it on a different setup and saying where
it did not fit.

## Reporting what did not fit

Open an issue. Include:

- the OS, the container runtime and its version (`docker version` or
  `podman version`), and whether it is rootless;
- the command you ran and everything it printed, on stdout and stderr;
- for a stack that did not come up, `log/stack-up.log` from the worktree;
- `rickyard env` for the task, which names what enters it and never prints a
  value.

Check the output for hostnames, paths and token names you would rather not
publish before you paste it.

A design that assumes too much about one person's machine is a bug here.
"This default only makes sense on your box" is a welcome issue.

## Changing the code

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

CI runs those three on Linux and macOS. The integration tests in `tests/`
run the real binary against real `git` in a throwaway root, with stub
`docker`, `gh`, `caddy` and agents first on `PATH` (`tests/fixture/`), so
they need no container runtime and touch nothing of yours. One file per
area:

| file | covers |
|---|---|
| `tests/tasks.rs` | layout, `init`, `task`, name resolution, trust, `ls`, `complete` |
| `tests/stack.rs` | the stack engine: ports, env file, override, hooks, launch, routes, secrets |
| `tests/agent.rs` | `agent` and agents by name, carry-in, presets, `copy` |
| `tests/lifecycle.rs` | the forge, lifecycle words and flags, `reap`, the Caddyfile |
| `tests/upkeep.rs` | `which`, `sync`, `sleep`, `doctor`, the carry list, `share` |
| `tests/layers.rs` | shared and per-project secrets, carry and agent settings |

A change in behaviour comes with a test in the matching file and, where a
user would see it, a line in the README, which is the reference. The pages
in `docs/` are the short version and are published with GitHub Pages; keep
them in step when a command or a default they show changes.

For anything larger than a fix, open an issue first so the shape can be
agreed before the work is done.

## Security

rickyard executes project-controlled files after an approval and has no
sandbox (see "Trust" in the README). If you find a way around the approval,
or a way a secret's value reaches a command line, a log or a file it should
not, please report it privately through the repository's "Report a
vulnerability" button, not in a public issue.
