# offshoot

One git worktree per task, one containerised stack per worktree, one preview
hostname per stack, and a coding agent started where the toolchain is.

`offshoot` is a portable reimplementation, for Linux and macOS, of a task
toolbox that grew up as a thousand-line bash script on one dev box. It ships
as a single static binary, drives `git`, `docker`/`podman` and `docker compose`
as subprocesses, and keeps everything a team would want to share in a
manifest committed with the project.

**Status:** slice 1 of 4. Worktrees, resolution, trust, a host shell, git
signals. No containers yet; that is slice 2. The name is provisional (see
[Name](#name)). Licensed under Apache-2.0.

## What it is

The model every verb operates on:

```
<root>/<project>/            a project: bare clone + one worktree per task
  .bare/                     the object store (its presence makes a project)
  .git                       "gitdir: ./.bare", so git works at the project dir
  main/                      integration worktree, never a task
  <slug>/                    one task: worktree, branch == slug, optional stack
```

A **task** is a worktree plus, when the project has a stack driver, a running
stack with a port and a hostname. A **project** is anything under the root
laid out that way. Everything the CLI does is: resolve which task you mean
from what you typed and where you stand, then act on its worktree, its stack,
or its pull request. That is the whole tool.

## Install

```sh
cargo build --release
install -m 755 target/release/offshoot ~/.local/bin/
offshoot complete --shell bash >> ~/.bashrc      # or: --shell zsh
```

Stable Rust, no runtime dependencies beyond `git` (and, from slice 2, a
container runtime with compose).

## Verbs

In this build:

| verb | what |
|---|---|
| `init <url> [--name n]` | lay a project out: bare clone as `.bare`, the remote's default branch as `main/`, a fetch refspec so `origin/<branch>` exists |
| `task [<project>] <slug>` | start a task (or return to it): a worktree on a branch named after it |
| `ls [project] [--json] [--fetch]` | every task with its git signals |
| `sh [<project>] [<task>] [-- cmd…]` | a shell, or a command, in the task's worktree |
| `trust [<project>] [<task>] [--check]` | record a project's `.dev/` as trusted to execute |
| `complete <what> [project]` / `complete --shell <sh>` | completion candidates from one source; a script that uses them |

Coming, in order: `url up down restart logs test` with the runtime, compose
and router drivers (slice 2); `agent` and `copy` (slice 3); `reap`, the
lifecycle words and the forge provider, plus a Caddy router (slice 4).

### Say as little as you can get away with

Resolution is pure logic over the names you typed, `$PWD` and the root:

| you type | it means |
|---|---|
| `sh iag fix-login` | exactly that task |
| `sh fix-login` | the task `fix-login`, if exactly one project has it (and it says which it inferred) |
| `sh iag` | `iag`'s only task, after a `[Y/n]`; a list if it has several; how to start one if none |
| `sh` | the worktree you stand in |

A slug held by two projects is refused with both spellings listed. `DEV_YES=1`
answers the `[Y/n]` for scripts; when stdin is not a terminal the prompt is
a refusal, not a guess. Names stop at the first `-` option, and everything
after belongs to the subcommand (`sh 404 -c 'make test'` hands `-c …` to
your shell; `sh 404 -- make test` runs `make`).

`main`, `master` and dot-directories are never tasks: they are excluded from
inference and from listings, and still reachable when named outright
(`sh iag main`).

`task` is the one verb that never scans other projects for a slug, because it
can create, and a worktree created in the wrong project is a branch in the
wrong repository. Inside a project, `task <slug>` is enough; outside, say the
project.

### Branch from the fetched remote tip

`task` fetches, resolves the remote's default branch (the `origin/HEAD`
symbolic ref, falling back to `ls-remote --symref` because a bare clone
writes no `origin/HEAD`), and branches from it with `--no-track`, so a
fresh task never reads as "nothing unpushed". It never branches from local
`main`, which may be stale. With no origin at all it starts from the local
HEAD branch and says so. An existing branch of the same name is checked out
as is, not rebranched.

### Slugs

Lowercase letters, digits, single dashes, not at either end: a slug becomes
a DNS label, a Compose project name and a directory. Project names follow the
same rule, because a preview hostname is `<project>-<slug>`.

## Trust

`.dev/` in a project holds the manifest and hook scripts: project-controlled
code that executes as you, and a cloned repository is not you. The tool does
what direnv and mise do. The first time a project's `.dev/` directory is
seen, and whenever its content hash changes afterwards, every verb that would
execute it refuses, prints what changed, and names `offshoot trust`, which
records the hash in your state directory. `init` from a URL trusts nothing.

There is no sandbox in v1. The trust prompt is the boundary.

In this slice nothing executes `.dev/` yet, so the refusal only surfaces
through `trust --check` and the `trust` line of the `task` summary; the stack
verbs wire it in when they arrive.

## Configuration

`<config>/offshoot/config.toml` (`~/.config` on Linux, `~/Library/Application
Support` on macOS):

```toml
root = "~/src"          # where projects live; default ~/src
```

Environment overrides, which the tests rely on and which are inherited from
the original tool, name and all:

| variable | overrides |
|---|---|
| `DEV_SRC` | the root |
| `DEV_STATE` | the state directory (trust records; later route records and launch markers) |
| `DEV_CONFIG` | the config file |
| `DEV_YES` | answers every `[Y/n]` |

`sh` exports `DEV_PROJECT` and `DEV_SLUG` into the shell it opens; hooks get
the same names later.

## `ls --json`

```json
{ "format": 1, "root": "/home/you/src", "tasks": [ { "project": "iag",
  "task": "fix-login", "worktree": "…", "branch": "fix-login", "head": "a1b2c3d",
  "base": "origin/main", "dirty": false, "ahead": 2, "behind": 0,
  "signals": ["ahead 2"] } ] }
```

`format` only goes up and fields are only added, so a page written against it
keeps working. The lifecycle words (merged, abandoned, review, active, empty)
and the attention flags join it with the forge provider.

## What it deliberately does not do

The original grew up on one box run by one owner with unattended agents, a
live ledger and a page reading it. Those parts would be dead weight or a
liability in a team tool, so they are out, and each leaves a seam:

- **A ledger of open loops, handoffs and status files.** A team has an issue
  tracker. The seam: `reap` will consult an optional `veto` command before
  acting on a row, and `ls` can append a column from an optional `annotate`
  command. Anyone can rebuild a ledger on those.
- **A status page and notifications.** `ls --json` is the stable document to
  write one against.
- **Terminal multiplexer integration** (tab renaming, pane matching). A plugin
  at most; the `agent` column in `ls` stays null until one fills it.
- **Deploying from a checkout, a bundler for sharing HTML, syncing a shared
  proxy's service vhosts, TLS, basic auth, file serving, firewall posture.**
  Infrastructure of a box, not of the tool. The Caddy router driver (slice 4)
  emits task vhosts only.
- **A per-owner token store and credential routing.** Replaced by an explicit
  `[secrets]` map in *user* config (slice 2): only names listed there are
  ever read, the ambient environment is never scanned, and a manifest may
  declare what it needs but reads nothing.
- **Per-project middles** (secret key generation, host lists, database
  version pins, service-specific refusals). Exactly what `.dev/hooks/` is
  for, in that project's own repository.
- **`main` as a production checkout** with a timer pulling it. The
  branch-from-fetched-tip rule ports; the reason does not need to.

## Where the seams are

Four small traits with two or three implementations compiled in, no plugin
loading: a **runtime** (podman or docker, chosen by probing sockets), a
**stack driver** (compose by default; a scripted hook as the escape hatch), a
**router** (a built-in reverse proxy on `*.localhost` by default; Caddy for a
shared box with a real zone), and a **forge** (GitHub via `gh` or the REST
API; GitLab later). Hook scripts in `.dev/hooks/` are the language-agnostic
extension point.

What the per-project helpers had in common becomes `.dev/stack.toml`,
committed with the project; what they did not stays a script beside it. This
build only reads the manifest's `driver` to report it.

## Development

```sh
cargo test
```

The integration suite builds a throwaway root with real `git`: bare
"remotes" with commits to push, projects laid out by `init`, a stub `bin/`
first on `PATH`, and the binary run with its own root, state and config so
nothing of yours leaks in. Later slices add a stub runtime whose container
state is a file, a stub agent binary laid out like a native installer, and
env knobs to make a stub `up` die, hang or eventually succeed. CI runs it on
Linux and macOS.

## Name

`offshoot` is provisional: short enough, unregistered on crates.io and
Homebrew at the time of writing, and it says what a task worktree is. `dev`
was not an option (it collides with Rails' `bin/dev` and a dozen tools). The
`DEV_*` environment names predate the binary name and are kept for
compatibility with the original's tests and habits.

## Licence

Apache-2.0. See `LICENSE`.
