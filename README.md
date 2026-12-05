# offshoot

One git worktree per task, one containerised stack per worktree, one preview
hostname per stack, and a coding agent started where the toolchain is.

`offshoot` is a portable reimplementation, for Linux and macOS, of a task
toolbox that grew up as a thousand-line bash script on one dev box. It ships
as a single static binary, drives `git`, `docker`/`podman` and `docker compose`
as subprocesses, and keeps everything a team would want to share in a
manifest committed with the project.

**Status:** all four slices of the extraction are in (worktrees and
resolution; the stack engine; the agent; lifecycle and reclaim), tested
against stub runtimes and forges, not yet against a real project. The name
is provisional (see [Name](#name)). Licensed under Apache-2.0.

## What it is

The model every verb operates on:

```
<root>/<project>/            a project: bare clone + one worktree per task
  .bare/                     the object store (its presence makes a project)
  .git                       "gitdir: ./.bare", so git works at the project dir
  main/                      integration worktree, never a task
  <slug>/                    one task: worktree, branch == slug, optional stack
    log/stack-up.log         what the stack said while coming up
    log/stack-up.run         pid=… while it comes up, done=<rc> after
```

A **task** is a worktree plus, when the project has a stack driver, a running
stack with a port and a hostname. A **project** is anything under the root
laid out that way. Everything the CLI does is: resolve which task you mean
from what you typed and where you stand, then act on its worktree, its stack,
or its pull request. That is the whole tool.

## Install

```sh
cargo build --release
install -d ~/.local/bin
install -m 755 target/release/offshoot ~/.local/bin/
offshoot complete --shell bash >> ~/.bashrc      # or: --shell zsh
```

Stable Rust; at runtime `git`, and for stacks a container runtime with
compose (`docker compose` v2 or `podman compose`), and `caddy` for the
preview hostnames. `gh` or a `GITHUB_TOKEN` lets `ls` and `reap` see pull
requests.

## Verbs

| verb | what |
|---|---|
| `init <url> [--name n]` | lay a project out: bare clone as `.bare`, the remote's default branch as `main/`, a fetch refspec so `origin/<branch>` exists |
| `init <name> [--owner o] [--public] [--no-remote] [--remote url]` | start a project that does not exist yet: one commit on `main`, a GitHub repository created through `gh` (private unless `--public`) and the commit pushed to it. A bare word (no `/` or `:`, and no such path) is a new name; anything else is a clone |
| `task [<project>] <slug> [--branch b]` | start a task (or return to it): a worktree on a branch named after it, or on an existing branch `b` (local or on origin) when the slug cannot be that name |
| `ls [project] [--all] [--json] [--no-fetch]` | every task: lifecycle word, PR, preview, attention flags |
| `url [--all] [<project>] [<task>]` | one task's preview URL, or every live preview narrowed to the project you stand in (`--all` for every project) |
| `up [--detach]` | bring the stack up, detached, and watch it come up |
| `down [--destroy]` | take it down; `--destroy` drops its volumes and route too |
| `restart` | the project's restart hook, else `up` again |
| `logs [-- args]` | the project's logs hook, else a tail of `log/*.log` |
| `test [-- args]` | the project's test hook; no hook, no `test` |
| `sh [-- cmd…]` | a shell, or a command, in the task's app container when it has one, on the host otherwise |
| `agent [-- args]` | the configured coding agent, in the container or on the host, the rest of the line passed through |
| `copy [file]` | a file (or stdin) to the terminal clipboard over OSC 52 |
| `reap [--list] [--yes] [--expired\|--destroy] [<project>] [<task>]` | put finished tasks away: stop the stack and shelve; nothing is deleted unless `--expired` or `--destroy` says so |
| `unreap [<project>] [<task>]` | take a shelved task back |
| `trust [<project>] [<task>] [--check]` | approve a worktree's `.dev/` and compose files to execute |
| `complete <what> [project]` / `complete line <n> <word>...` / `complete --shell <sh>` | completion candidates from one source, and the table of which verb takes what; a script that holds no rules and asks it |

Every verb that takes names takes them the same way.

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
after belongs to the subcommand (`agent 404 --resume` hands `--resume` to
the agent; `sh 404 -- make test` runs `make`).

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
as is, not rebranched. A branch that is only on origin (somebody else's, or
yours from another machine) is checked out tracking it. `init` keeps only the
default branch local, so no clone-day copy stands in the way.

### Slugs

Lowercase letters, digits, single dashes, not at either end: a slug becomes
a DNS label, a Compose project name and a directory. Project names follow the
same rule, because a preview hostname is `<project>-<slug>`. Two pairs can
spell one name (`a-b`/`c` and `a`/`b-c`): whichever is brought up holds it,
and the other is refused until `down --destroy`.

## The stack

A project declares its stack in `.dev/stack.toml`, committed with the
project, so a team shares one description of how it comes up:

```toml
[stack]
driver   = "compose"                       # or "script"
compose  = [".devcontainer/docker-compose.yml"]
app      = "app"                           # the service to exec into
workdir  = "/app"                          # where the worktree is mounted in it
ready    = { url = "{url}/healthz", status = 200, timeout = "5m" }
volumes  = ["iag_shared_bundle"]           # external named volumes to make sure exist
mounts   = ["../crm:/crm:ro"]              # extra binds for app, host side relative to the worktree

[ports]                                    # host-side, one slot per task
web = { from = 42010, step = 10, env = "WEB_PORT", preview = true, container = 3000 }
api = { from = 42011, step = 10, env = "API_PORT" }

[env]                                      # the task's env file
file     = ".env"
template = ".env.sample"                   # copied when the file does not exist yet
set      = { PUBLIC_URL = "{url}", COMPOSE_PROJECT_NAME = "{project}-{slug}" }

[hosts]                                    # extra hostnames -> ports
mail = { port = "api", suffix = "-mail" }

[needs]                                    # what the project wants; a declaration reads nothing
env = ["GH_TOKEN"]

[[provision]]                              # run in app after up, in order
run  = "npm ci --no-audit"
when = { stale = ["package-lock.json", "node_modules/.package-lock.json"] }
lock = "shared-npm"                        # serialise where a shared cache is written to

[[provision]]
run  = "npm run migrate:up"

[serve]                                    # a process started after provisioning
run = "bin/dev"
log = "log/dev-server.log"
```

Placeholders: `{host}`, `{url}`, `{project}`, `{slug}`, `{port.<name>}`.

`[serve] run` is a shell script, all of it logged.

`up` again (and so `restart`) first stops the `[serve]` process the last one
started, if the container survived: it and its children carry `OFFSHOOT_SERVE`
in their environment, get TERM, and ten seconds later KILL. `ready` on the
preview URL is asked of the app's own port, with `X-Forwarded-Proto: https`,
so it does not depend on certificates.

Two drivers divide the lifecycle differently, and no step ever has two
implementations:

- **`driver = "compose"`**: the tool owns the lifecycle, in this order:
  worktree, ports, env file, generated override, `compose up --build`
  (because compose otherwise builds only when the image is missing),
  `[[provision]]` steps in `app`, `[serve]`, republish routes, `ready` check,
  summary. Hooks in `.dev/hooks/` augment at `pre-up`, `post-provision`,
  `post-up`, `pre-down`, `post-down`. Three hooks replace a default rather
  than add to it: `test` (default: no `test` for this project), `logs`
  (default: tail `log/*.log`), `restart` (default: rerun `up`, which is
  therefore idempotent).
- **`driver = "script"`**: the hooks `up` and `down` (which receives
  `--destroy`) are the lifecycle. This is the host-process case (a process
  under `systemd-run`, say), and it is a hook rather than a driver because
  `systemd-run` has no macOS equivalent. The tool still does what is generic
  before calling `up` (ports, env file, secrets) and hands the results over
  as `DEV_PORT_<NAME>`, `DEV_HOST`, `DEV_URL`, `DEV_SLUG`, `DEV_PROJECT`,
  `DEV_WORKTREE`; it writes the route record itself after `up` exits 0, so
  a hook never writes state files. `[[provision]]`, `[serve]` and `ready`
  are a config error under this driver.

Hooks get `<slug>` as their first argument, then the verb's own options, and
narrate with `==>` like everything else. A hook that is there but not
executable is named and not run.

### Ports, env, override

Ports are allocated one slot per task under a lock file per project: slot
`k` gives every port `from + k*step`. A port is claimed when a sibling
task's env file carries it or when something really listens on it (a bind,
because `ss` is Linux-only); a claim of our own is honoured only while the
sibling scan still says it is ours and it really is a slot (a template's
`PORT=3000` is not). The lock is held until the claim is in the env file.
The env file is rewritten for only the keys the tool owns, through a temp
file beside the target, `0600`, atomic rename; everything else in it is left
alone, and a file that cannot be read is an error, not a rewrite. Values are
written bare when plain, in single quotes otherwise, so nothing in them is
interpolated, and always on one line.

What the tool and the stack write into a worktree is the project's to
ignore: the env file, `log/`, the sources of `[stack] mounts`. Left
untracked they make every task `dirty`, and a dirty task is never reclaimed.

The host-side compose override is generated per task into the state
directory and passed as a second `-f`. It holds everything that is "because
of this machine": uid mapping (`userns_mode: keep-id` plus `user:` on
rootless podman, `user:` on docker for Linux, nothing on Docker Desktop),
loopback-only publishing of `[ports]` entries that name a `container` port,
the `.bare` mount at the same absolute path so a worktree's `.git` file
resolves inside, the manifest's extra mounts, the agent's mounts, and the
carry directory. Nothing for the user to write, and nothing that drifts.

### Watching a stack come up

The launch runs detached in its own session, so Esc, `q`, Ctrl-C, or closing
the tab stop the *watching* and can never reach the stack. The worker
writes `log/stack-up.run` (`pid=…`, then `done=<rc>`) and narrates into
`log/stack-up.log`; the watcher reads the marker, never the process table
by regex, because the exit status outranks "the container is running". The
spinner shows the last `==>` line as the current step, trimmed to the
terminal width, and changes its hint at 15 s and 5 min. `up` on a launch in
progress reattaches; `sh` and `agent` wait the same way instead of refusing.
Without a terminal the whole log is relayed as it grows.

### Entering the container

`container exists` is true for a container in any state, so `sh` and
`agent` ask for the state: `running` proceeds; `created` names the
down-and-up cure (a rootless podman wedge, but the message costs nothing on
Docker); anything else names `up`. Exec gets `-it` only when there is a
terminal and `-i` alone otherwise, so `offshoot sh 404 -- make test > out.txt`
and `offshoot sh 404 -- psql < dump.sql` both work.

### Previews

Preview hostnames are flat, `<project>-<slug>.<zone>`, never nested, and the
route records (`<state>/stacks/<project>--<slug>`, `host port` per line,
preview first) are the one source for the router, `url` and `ls`. "Up"
means something answers on the port, the one definition true for a container
and a host process alike.

They are served by [Caddy](https://caddyserver.com), and that Caddy is
offshoot's alone. Each publish regenerates its whole Caddyfile from the
records and reloads it; `up` starts it if nothing answers on its admin
address, `localhost:2020`. That is deliberately not Caddy's default of 2019,
so a Caddy you already run is left alone. **Pointing `admin` at a Caddy that
serves anything else replaces its whole configuration**; sharing one instance
is not supported. `caddy stop --address localhost:2020` stops it, and `up`
starts it again (nothing starts it at boot).

A dead upstream answers a 503 that names the fixing command, and the bare
zone an index. Behind a proxy an unknown hostname answers a 404; serving
HTTPS itself there is no catch-all, so that each preview gets a certificate of
its own, and an unknown hostname fails to connect.

- **On your own machine** (the default): HTTPS on `127.0.0.1`, under
  `*.localhost`, which browsers send to loopback with no DNS. Caddy signs
  those certificates with its own local authority, so run
  `caddy trust --address localhost:2020` once after the first `up`. Ports 80
  and 443 need permission on Linux: allow it for Caddy
  (`sudo setcap cap_net_bind_service=+ep $(command -v caddy)`), or set
  `http_port` and `https_port`.
- **Behind another proxy** that terminates TLS: set `behind_proxy =
  "127.0.0.1:7070"` and a `zone`, and have the front proxy forward `*.<zone>`
  there with the `Host` header intact. offshoot's Caddy serves plain HTTP on
  that address, trusts `X-Forwarded-*` from private addresses, and URLs stay
  `https`. In a front Caddy that is
  `*.dev.example.com { reverse_proxy 127.0.0.1:7070 }`, with the wildcard
  certificate being its business.

### What belongs in the project and what in your config

A project's `.dev/` is for what describes the project: how it comes up, its
ports, its provisioning, the settings its tests need. What describes your
machine (resource ceilings, credential mounts, anything another contributor
should not inherit) goes in a compose file of yours, named in
`[projects.<name>] compose` in your config. It is merged after the project's
files and the generated override, and is not covered by trust, since it is
yours.

### Secrets

Secret names and sources are the user's, never the manifest's:

```toml
[projects.iag.secrets]
GH_TOKEN = "env:MY_GH_TOKEN"
ROLLBAR_TOKEN = "file:rollbar"        # <config>/secrets/rollbar, or an absolute path
```

Only names listed there are ever read; the ambient environment is never
scanned. They are seeded into a task's env file once and never overwritten
(a key the template ships empty, `GH_TOKEN=`, counts as not there yet).
The first seed into a project prints each name and its source and asks once;
later tasks seed silently. A manifest may say `[needs] env = ["GH_TOKEN"]`
so the tool can say "this project wants GH_TOKEN and you have not provided
one", but a declaration reads nothing. A team member brings a token however
they like.

## The agent

```toml
[agent]
preset = "claude"           # or "codex": fills in command, mounts, env, carry, install
# command = "claude --model opus"  # or ["claude", "--model", "opus"]
# mounts  = ["~/.claude", "~/.claude.json", "~/.gitconfig:ro"]   # at their host paths; the claude preset
#                                  # drops ~/.claude.json (a file mount goes stale) and sets
#                                  # CLAUDE_CONFIG_DIR when ~/.claude/.claude.json exists
# env     = { DISABLE_AUTOUPDATER = "1" }
# carry   = true
# install = "curl -fsSL https://claude.ai/install.sh | bash"
```

`command` is a program and its arguments, a list or a string split as a shell
would, as in compose. What you type after the task follows them.

`agent` runs the command in the task's app container when the project runs
a compose stack, on the host otherwise, and says which. Its config and
credentials are mounted at their host paths with `HOME` set to match.

**Carry-in.** For agents distributed as a single native binary, the host's
copy is carried into the container on entry, version-stamped from the native
installer's `versions/<x.y.z>` layout, installed by rename onto the name in
a tool-owned directory mounted read-only at `/opt/offshoot/carry`, and put
first on `PATH`, so the image's pinned copy is never what runs. "The
container's copy is too old for the API" is a failure mode every agent
vendor now has. It happens only when the host and the container are the
same OS and architecture; on a mismatch, every macOS host included, the
image's own copy runs and the preset's in-container `install` command is
what to point at. The tool carries itself the same way, so `offshoot copy`
works from inside.

## Lifecycle and reclaim

`ls` says, per task, the first lifecycle word that fits: `merged`,
`abandoned` (PR closed, not merged), `review` (PR open), `active` (commits
ahead of the base, or dirty), `empty`. The PR is matched by branch, then by
head commit, so a detached worktree still finds its PR. A branch name alone
is weak evidence: a fork's PR never matches by it, and a merged or closed one
does only when HEAD is its head, or a commit of the task's own that the PR
went on from. A reused slug therefore starts clean. Commits are counted
against `origin/<base>` after a fetch of that branch. Attention flags:
`reclaim`, `unpushed`, `dirty`, `preview-down`, `quiet` (no commit in two
weeks), `detached`, `no-github`. `reclaim` never with `dirty` or `unpushed`.

`reap` offers only `reclaim`-flagged rows and **shelves** them. "Finished"
is a guess that is sometimes wrong (a PR merged while more work was coming,
an empty task started a minute ago), so the default is the one that can be
undone: the stack stops, because memory is scarce and a stopped stack comes
back in a minute, and a marker in `<state>/shelved/` takes the task off
`ls` (`ls --all` shows it, `ls --json` carries `shelved` on it). The
worktree, the branch and the volumes stay. `unreap`, or simply `task`, `up`,
`sh`, `agent` or `restart` on it, takes the marker away; nobody has to
remember an `unreap` before starting work.

Deleting is a second step with its own word:

- `reap --expired`: what has sat on the shelf for `--shelf-days` (60, or
  `[reap] shelf_days`) and is still finished and clean.
- `reap --destroy`: any finished task, shelved or not, now.

Both delete the stack and its volumes, the worktree and, when the PR merged
or the branch is empty, the branch; a closed-not-merged PR keeps its branch.
A deletion acts on a row only if the worktree still sits at the HEAD it was
scanned at and is clean, and its shelf marker is as it was, so an `unreap`
while the question was open is honoured. Stack down with volumes first, or
nothing; `git worktree remove` refuses dirty on its own; the route record
goes. `--list` only looks; one task or one project by name narrows it. `ls`
and `reap` fetch every ref and prune; when that fetch fails nothing in the
project is offered for reclaim. `reap` exits non-zero if a row it tried
could not be done. Shelving never needs the stack's trust approval to
succeed: a stack that will not stop is named and the task is shelved anyway.

The forge is `auto` (GitHub through `gh` when it is on `PATH`, else the REST
API with `GITHUB_TOKEN` through `curl`, else none), or `forge = "github"` /
`"none"` in config, `DEV_FORGE` in the environment.

## Trust

`.dev/` in a project holds the manifest and hook scripts, and the compose
files decide what a container may reach: project-controlled code, and a cloned
repository is not you. The tool does what
[direnv](https://direnv.net) does. Each of those files needs an approval, the
SHA-256 of its absolute path and its contents, kept in your state directory.
While one is missing, every verb that would execute any of them refuses, names
the files, and names `offshoot trust`, which approves them all. `init` from a
URL trusts nothing.

What follows from copying direnv:

- **Every worktree is approved on its own.** A new task asks once, even when
  its files are identical to `main`'s.
- **Approvals accumulate.** Switching a branch back to contents you approved
  asks nothing, and approving one worktree never revokes another.
- Removing a file asks nothing, and neither does a `chmod`: the contents are
  what you approved.

Covered: every file under `.dev/`, symlinks followed, and the compose files
`[stack] compose` names. Not covered: what those go on to pull in (a compose
`include` or `extends`, a Dockerfile, the env template, a script a hook
calls). direnv has `revoke`, `deny` and a path whitelist; offshoot has none of
them yet.

There is no sandbox. The approval is the boundary.

## Configuration

`<config>/offshoot/config.toml` (`~/.config` on Linux, `~/Library/Application
Support` on macOS):

```toml
root    = "~/src"                 # where projects live
runtime = "auto"                  # docker | podman; auto probes DOCKER_HOST, then the sockets
forge   = "auto"                  # github | none

[router]
zone    = "localhost"             # preview hostnames are <project>-<slug>.<zone>
listen  = "127.0.0.1"
http_port  = 80
https_port = 443
# behind_proxy = "127.0.0.1:7070" # plain HTTP here, TLS terminated in front
loopback = true                   # publish app ports on 127.0.0.1 only
admin   = "localhost:2020"        # offshoot's Caddy, never one you share
# caddyfile = "<state>/Caddyfile"

[ls]
# annotate = "my-ledger note $DEV_PROJECT $DEV_SLUG"   # first stdout line -> a NOTE column

[projects.iag]
# compose = ["iag.box.yml"]       # your own compose files, merged last: what is true of this machine
                                  # (memory ceilings, credential mounts), not of the project

[reap]
# veto = "my-ledger holds $DEV_PROJECT $DEV_SLUG"       # non-zero keeps the row; also gets $DEV_LIFECYCLE
# shelf_days = 60                                      # days on the shelf before `reap --expired` may delete
```

Environment overrides, inherited from the original tool name and all, which
the tests rely on:

| variable | overrides |
|---|---|
| `DEV_SRC` | the root |
| `DEV_STATE` | the state directory |
| `DEV_STACKS` | the route records directory |
| `DEV_CONFIG` | the config file |
| `DEV_ZONE` | the preview zone |
| `DEV_FORGE` | the forge |
| `DEV_YES` | answers every `[Y/n]` |

## `ls --json`

```json
{ "format": 1, "root": "/home/you/src", "tasks": [ {
  "project": "iag", "task": "fix-login", "worktree": "…", "branch": "fix-login",
  "head": "…", "base": "origin/main", "dirty": false, "ahead": 2, "behind": 0,
  "unpushed": false, "state": "review",
  "pr": { "number": 41, "state": "open", "url": "…", "title": "…" },
  "flags": [], "preview": { "url": "https://iag-fix-login.localhost", "up": true },
  "quiet_days": 1, "annotation": null, "agent": null } ] }
```

`format` only goes up and fields are only added, so a page written against it
keeps working.

## What it deliberately does not do

The original grew up on one box run by one owner with unattended agents, a
live ledger and a page reading it. Those parts would be dead weight or a
liability in a team tool, so they are out, and each leaves a seam:

- **A ledger of open loops, handoffs and status files.** A team has an issue
  tracker. The seams: `[reap] veto` is consulted before a row is reaped, and
  `[ls] annotate` appends a column. Anyone can rebuild a ledger on those.
- **A status page and notifications.** `ls --json` is the stable document to
  write one against.
- **Terminal multiplexer integration** (tab renaming, pane matching). A plugin
  at most; the `agent` field in `ls` stays null until one fills it.
- **Deploying from a checkout, a bundler for sharing HTML, serving a box's
  other sites, basic auth, file serving, firewall posture.** Infrastructure of
  a box, not of the tool. offshoot's Caddy serves previews only.
- **A per-owner token store and credential routing.** Replaced by the explicit
  `[projects.<name>.secrets]` map in user config.
- **Per-project middles** (secret key generation, host lists, database
  version pins, service-specific refusals). Exactly what `.dev/hooks/` is
  for, in that project's own repository.
- **`main` as a production checkout** with a timer pulling it. The
  branch-from-fetched-tip rule ports; the reason does not need to.
- **Sibling repository mounts** into every container. `[stack] mounts` covers
  it; the specific mount is the project's.

## Where the seams are

Three small abstractions with two implementations compiled in, no plugin
loading: the **runtime** (podman or docker, chosen by probing sockets), the
**stack driver** (compose; script as the escape hatch), and the **forge**
(GitHub; none). Hook scripts
in `.dev/hooks/` are the language-agnostic extension point, and the two
commands in `[ls]` and `[reap]` are where a ledger plugs in.

Podman-only behaviour lives behind the runtime: the healthcheck nurse (rootless
podman under systemd runs no healthchecks on its own, so `condition:
service_healthy` waits forever; the tool pokes `starting` containers while
`compose up` runs) and the created-wedge retry (one down-and-up when the app
container stays `created`).

## Development

```sh
cargo test
```

The integration suite builds a throwaway root with real `git`: bare
"remotes" with commits to push, projects laid out by `init`, a stub `bin/`
first on `PATH` holding a stub runtime whose container state is a file
(with env knobs to make `up` die, hang or eventually succeed), a stub `gh`
that answers from a JSON file, a stub `caddy` (always, so a real one is never
touched), and stub agents laid out like
a native installer. The binary runs with its own root, state and config so
nothing of yours leaks in. CI runs it on Linux and macOS.

## Name

`offshoot` is provisional: short enough, unregistered on crates.io and
Homebrew at the time of writing, and it says what a task worktree is. `dev`
was not an option (it collides with Rails' `bin/dev` and a dozen tools). The
`DEV_*` environment names predate the binary name and are kept for
compatibility with the original's tests and habits.

## Licence

Apache-2.0. See `LICENSE`.
