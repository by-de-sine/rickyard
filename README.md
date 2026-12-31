# rickyard

One git worktree per task, one containerised stack per worktree, one preview
hostname per stack, and a coding agent started where the toolchain is.

`rickyard` is a portable reimplementation, for Linux and macOS, of a task
toolbox that grew up as a thousand-line bash script on one dev box. It ships
as a single static binary, drives `git`, `docker`/`podman` and `docker compose`
as subprocesses, and keeps everything a team would want to share in a
manifest committed with the project.

**Status:** 0.2, in daily use on the Linux box it grew up on (rootless podman,
a Rails app with compose, a Vite site run by hooks). The macOS build passes
the same test suite in CI, against stub container runtimes. The `codex` agent
preset has not been used on real work yet. Licensed under Apache-2.0.

**Docs:** <https://by-de-sine.github.io/rickyard/> has the short version:
[why](https://by-de-sine.github.io/rickyard/), a
[day's workflow](https://by-de-sine.github.io/rickyard/workflow.html),
[installation](https://by-de-sine.github.io/rickyard/install.html) and
[automation](https://by-de-sine.github.io/rickyard/automation.html). This
README is the reference. It has been used by one person on one machine so
far, so reports of where it does not fit yours are what it needs most: see
[CONTRIBUTING.md](CONTRIBUTING.md).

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
curl -fsSL https://raw.githubusercontent.com/by-de-sine/rickyard/main/install.sh | sh
rickyard complete --shell bash >> ~/.bashrc      # or: --shell zsh
```

The script downloads the latest release for this machine (Linux or macOS,
x86-64 or arm64), checks it against the release's `SHA256SUMS` and puts one
file, `rickyard`, in `~/.local/bin`. `RICKYARD_VERSION=v0.1.0` picks a
release and `RICKYARD_BIN_DIR` another directory. The Linux binaries are
static, so the copy that is carried into containers runs in any image.

From a checkout, with stable Rust:

```sh
cargo build --release
install -d ~/.local/bin
install -m 755 target/release/rickyard ~/.local/bin/
```

At runtime it needs `git`, and for stacks a container runtime with
Docker Compose v2: `docker compose`, or `podman compose` with Docker's
`docker-compose` as its provider. The Python `podman-compose` takes other
options and is not supported; `podman compose version` says which one you
have. `caddy` serves the preview hostnames. `gh` or a `GITHUB_TOKEN` lets `ls` and `reap` see pull
requests.

### A first config

There is no config file until you write one, and only starting an agent needs it. In
`~/.config/rickyard/config.toml` (macOS: `~/Library/Application
Support/rickyard/config.toml`):

```toml
root = "~/src"          # where projects live; this is the default

[agents.codex]          # `rickyard codex` starts it; the name is yours
preset = "codex"        # or "claude", or command = "…" for any other tool

[task]
up    = true            # `task` also brings the stack up
shell = true            # and leaves you in the worktree
```

Then:

```sh
rickyard init git@github.com:you/shop.git
rickyard task shop fix-login
```

## Verbs

| verb | what |
|---|---|
| `init <url> [--name n]` | lay a project out: bare clone as `.bare`, the remote's default branch as `main/`, a fetch refspec so `origin/<branch>` exists |
| `init <name> [--owner o] [--public] [--no-remote] [--remote url]` | start a project that does not exist yet: one commit on `main`, a GitHub repository created through `gh` (private unless `--public`) and the commit pushed to it. A bare word (no `/` or `:`, and no such path) is a new name; anything else is a clone |
| `task [<project>] <slug> [--branch b] [--up] [--shell]` | start a task (or return to it): a worktree on a branch named after it, or on an existing branch `b` (local or on origin) when the slug cannot be that name; then, if asked, its stack and a shell (see [Straight to work](#straight-to-work)) |
| `ls [project] [--all] [--json] [--no-fetch]` | every task: lifecycle word, PR, preview, attention flags |
| `url [--all] [<project>] [<task>]` | one task's preview URL, or every live preview narrowed to the project you stand in (`--all` for every project) |
| `up [--detach]` | bring the stack up, detached, and watch it come up |
| `down [--destroy]` | take it down; `--destroy` drops its volumes and route too |
| `restart` | the project's restart hook, else `up` again |
| `logs [-- args]` | the project's logs hook, else a tail of `log/*.log` |
| `test [-- args]` | the project's test hook; no hook, no `test` |
| `sh [-- cmd…]` | a shell, or a command, in the task's app container when it has one, on the host otherwise |
| `<agent> [-- args]` | the coding agent you configured under that name (`claude`, `codex`, whatever you called it), in the container or on the host, the rest of the line passed through; see [The agents](#the-agents) |
| `agent [-- args]` | the default one of them |
| `copy [file]` | a file (or stdin) to the terminal clipboard over OSC 52 |
| `reap [--list] [--yes] [--expired\|--destroy] [--shelf-days days] [--empty-after days] [<project>] [<task>]` | put finished tasks away: stop the stack and shelve; nothing is deleted unless `--expired` or `--destroy` says so |
| `unreap [<project>] [<task>]` | take a shelved task back |
| `trust [<project>] [<task>] [--check]` | approve a worktree's `.dev/` and compose files to execute |
| `secret set [--shared \| <project>] <NAME>` / `secret ls [<project>]` / `secret rm [--shared \| <project>] <NAME>` | store a secret without editing config (the value from stdin, or a prompt that does not echo), list what a project's tasks get and how each task holds it, remove a stored one; never prints a value |
| `sleep [--apply] [--json] [--idlest] [--idle-hours h]` | stop the stacks nobody has used for a while; nothing is deleted, and `up`, `sh` or starting an agent brings one back |
| `doctor [--fix [--yes]] [--no-fetch]` | sweep for what `reap` does not take: stale work, stray files, orphaned routes and stacks, dangling images and volumes, merged branches; then your own checks |
| `env [<project>] [<task>] [--json]` | what of yours enters a task, and from where: its secrets (layer, source, how its env file holds each), carry list, agents (command, arguments, variable names, mounts) and your compose files; never a value |
| `which [<project>] [<task>]` | print `<project> <slug>` for the task the names (or the directory you stand in) mean, for scripts |
| `sync` | regenerate the router's config from the route records and reload it (after a boot, or a record edited by hand) |
| `share <file.html> [name] [--dir d]` | bundle a page and what it loads into one self-contained HTML file |
| `complete <what> [project]` / `complete line <n> <word>...` / `complete --shell <sh>` | completion candidates from one source, and the table of which verb takes what; a script that holds no rules and asks it |

Every verb that takes names takes them the same way.

### Say as little as you can get away with

Resolution is pure logic over the names you typed, `$PWD` and the root:

| you type | it means |
|---|---|
| `sh acme fix-login` | exactly that task |
| `sh fix-login` | the task `fix-login`, if exactly one project has it (and it says which it inferred) |
| `sh acme` | `acme`'s only task, after a `[Y/n]`; a list if it has several; how to start one if none |
| `sh` | the worktree you stand in |

A slug held by two projects is refused with both spellings listed. `DEV_YES=1`
answers the `[Y/n]` for scripts; when stdin is not a terminal the prompt is
a refusal, not a guess. Names stop at the first `-` option, and everything
after belongs to the subcommand (`agent fix-login --resume` hands `--resume` to
the agent; `sh fix-login -- make test` runs `make`).

`main`, `master` and dot-directories are never tasks: they are excluded from
inference and from listings, and still reachable when named outright
(`sh acme main`).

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

### Straight to work

`task` makes the worktree and stops there, which is what a script wants. With
`--up` it goes on to bring the stack up and watch it, and with `--shell` it
ends in a shell on the host, in the worktree. `[task] up = true` and
`shell = true` make those the default; `--no-up` and `--no-shell` turn them
off for one call. A project with no `.dev/stack.toml` has no stack, and `up`
passes it by. When the stack does not start, the shell still opens, with the
reason above it; without the shell, `task` exits non-zero. A shell that only
the config asked for needs a terminal, so a script that calls `task` is never
left inside one.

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
code     = ["api", "web"]                  # other services that run the project's code
images   = "pull"                          # or "build", the default: see below
workdir  = "/app"                          # where the worktree is mounted in it
ready    = { url = "{url}/healthz", status = 200, timeout = "5m" }
volumes  = ["acme_shared_bundle"]          # external named volumes to make sure exist
mounts   = ["../shared:/shared:ro"]        # extra binds for app, host side relative to the worktree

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
started, if the container survived: it and its children carry `RICKYARD_SERVE`
in their environment, get TERM, and ten seconds later KILL. `ready` on the
preview URL is asked of the app's own port, with `X-Forwarded-Proto: https`,
so it does not depend on certificates.

Two drivers divide the lifecycle differently, and no step ever has two
implementations:

- **`driver = "compose"`**: the tool owns the lifecycle, in this order:
  worktree, ports, env file, generated override, `compose up --build`
  (or a pull and a plain `up`, see [Images](#images)),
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

### Images

`images = "build"`, the default, runs `compose up --build`, because compose
on its own builds only when the image is missing and would miss an edited
Dockerfile.

`images = "pull"` is for a project that publishes its dev image, with a
compose file that names it in `image:` and may have a `build:` beside it.
Each `up` pulls the images of `app` and the `code` services, then runs
`compose up` without `--build`. A tag that cannot be pulled is not an error:
the image already here is used, or compose builds one. Give every change to
the Dockerfile a new tag: under the old one the published image wins, and a
local build would be what every other task on the machine runs.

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
interpolated, and always on one line. Compose reads the file for `${...}`
wherever `[env] file` puts it, after the `.env` beside the first compose
file when that is a different one.

What the tool and the stack write into a worktree is the project's to
ignore: the env file, `log/`, the sources of `[stack] mounts`. Left
untracked they make every task `dirty`, and a dirty task is never reclaimed.

The host-side compose override is generated per task into the state
directory and passed as a second `-f`. It holds everything that is "because
of this machine": uid mapping (`userns_mode: keep-id` plus `user:` on
rootless podman, `user:` on docker for Linux, nothing on Docker Desktop;
for `app` and every service listed in `code`),
loopback-only publishing of `[ports]` entries that name a `container` port,
the `.bare` mount at the same absolute path so a worktree's `.git` file
resolves inside (for the same services), the manifest's extra mounts, every agent's mounts, and the
carry directories (the shared one and the project's own). Nothing for the
user to write, and nothing that drifts.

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
terminal and `-i` alone otherwise, so `rickyard sh fix-login -- make test > out.txt`
and `rickyard sh fix-login -- psql < dump.sql` both work. One exception to "names
`up`": a stack that `sleep` stopped is woken first, since nobody asked for it
to be down. Variables reach the session as a bare `-e NAME`, with the value
in the environment of the `docker` or `podman` client, which fills it in, so
no value is on a command line the host's process list shows. (Names the
client reads for itself, `HOME`, `PATH`, `XDG_*`, `DOCKER_*`, `CONTAINER_*`,
`CONTAINERS_*`, `PODMAN_*` and the like, go as `-e NAME=value`, since setting
them would move the client's own config or change how it talks to its
daemon.)

### Previews

Preview hostnames are flat, `<project>-<slug>.<zone>`, never nested, and the
route records (`<state>/stacks/<project>--<slug>`, `host port` per line,
preview first) are the one source for the router, `url` and `ls`. "Up"
means something answers on the port, the one definition true for a container
and a host process alike.

They are served by [Caddy](https://caddyserver.com), and that Caddy is
rickyard's alone. Each publish regenerates its whole Caddyfile from the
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
  there with the `Host` header intact. rickyard's Caddy serves plain HTTP on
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
yours. The same goes for what you bring to a project's tasks: your secrets,
the tools and logins you carry in, how your agent runs there. Those live in
your config, by project (next section), never in the project's repository.

### Shared and per-project settings

What is yours comes in two layers. **Shared** is what every project's tasks
get: the top-level `[secrets]`, `[carry.*]`, `[agents.*]` and `[agent]` tables.
**Per-project** is what one project's tasks get, the same tables under
`[projects.<name>]`, added on top and winning where a name is in both.
Nothing declared for one project ever enters another's task. A knowledge
base every project uses is shared; the error tracker one client uses is
that project's. `rickyard env [<project>] [<task>]` says, for one task,
what enters it from each layer and from where, without a value (`--json`
for a script: `format: 1`, fields only ever added, like `ls --json`; there
`agents` lists every agent and `agent` is the default one).

**An example, with Claude Code as the agent.** Your notes server is one
every project's sessions should have, so it is registered with the agent
itself (`claude mcp add --scope user …`) and rickyard has nothing to do with
it. One client's issue tracker is for that project's sessions alone: its
server is described in a file of yours, its token is a secret of that
project's, and that project's agent is told to load the file.

```toml
[projects.acme.secrets]
TRACKER_TOKEN = "file:acme/TRACKER_TOKEN"    # or: rickyard secret set acme TRACKER_TOKEN

[projects.acme.carry.tracker-mcp]
source = "~/.config/rickyard/mcp/acme.json"  # yours, not the project's
dest   = "~/.config/rickyard/mcp/acme.json"  # the same path in the container (the agent's HOME is yours)

[projects.acme.agents.claude]
args = ["--mcp-config=/home/you/.config/rickyard/mcp/acme.json"]
```

```json
{ "mcpServers": { "tracker": {
    "type": "http", "url": "https://tracker.example.com/mcp",
    "headers": { "Authorization": "Bearer ${TRACKER_TOKEN}" } } } }
```

Claude Code expands `${TRACKER_TOKEN}` from the session's environment,
where `agent` has put acme's secrets; another project's session has neither
the variable, the file nor the argument. Two details of the argument:
`--mcp-config` takes several values, so in the form `--mcp-config <file>` a
prompt typed after it would be read as a second file, while the `=` form
takes exactly one; and no shell is involved, so `~` is not expanded and the
path is written whole. A project that must see nothing shared adds
`--strict-mcp-config`, which loads only the `--mcp-config` servers (as of
Claude Code 2.1.337 that leaves out the claude.ai connectors too). A server login
made through OAuth is kept for the whole config directory, not per
project, so a token in a header, as here, is how to keep one to a project.

### Secrets

Secret names and sources are the user's, never the manifest's:

```toml
[secrets]                             # every project's tasks
NOTES_TOKEN = "env:MY_NOTES_TOKEN"

[projects.acme.secrets]                # acme's tasks only; a name also in [secrets] is replaced
GH_TOKEN = "env:MY_GH_TOKEN"
ROLLBAR_TOKEN = "file:rollbar"        # <config>/secrets/rollbar, or an absolute path
```

Or, with no config line, `rickyard secret set acme GH_TOKEN` (`--shared`
for every project's) reads the value from stdin, or from a prompt that does
not echo, never from an argument, and stores it as
`<config>/secrets/acme/GH_TOKEN` (`_shared/` for the shared layer), `0600`
in `0700` directories. A file there named like a variable (capitals,
digits, underscores) is a secret of that layer as if a line said
`GH_TOKEN = "file:acme/GH_TOKEN"`; a file of any other name is left for a
config line to point at. Within a layer a config line wins over a stored
value of the same name, and `set` says so. With no project named, `set`
and `rm` mean the one you stand in. `secret ls [<project>]` lists each
secret a project's tasks get, its layer and source, and per task whether
its env file holds it as `seeded`, `stale` (the source changed; the next
`up` updates it), `hand-edited` or `not seeded`. `secret rm` removes a
stored value; env files keep what was seeded, since rickyard never removes
a key from one.

Only names in your config or in rickyard's own secrets directory are ever
read; the ambient environment is never scanned. A secret reaches a task two
ways.

`up` seeds it into the task's env file, for the compose services that
forward it (a key the template ships empty, `GH_TOKEN=`, counts as not
there yet). It never overwrites what rickyard did not write: it keeps a
hash of each value it seeded, per task, so on a later `up` a key that still
holds that value and whose source has changed is updated and named, while a
key edited by hand is kept and named once. A key from before there was such
a record that already holds the source's value is taken as rickyard's. The
record outlives `down --destroy`, as the worktree does, and goes when
`reap` deletes the task.

`sh` and `agent` read it fresh from its source and set it in the session's
environment, in the container or on the host, so a project with no stack
gets it too and a rotated token reaches the next session at once. A source
that cannot be read is named and the session still starts.

The first time a project's secrets go anywhere, by whichever verb, each
name, its source and its layer is printed and you are asked once; after
that they go silently. A manifest may say `[needs] env = ["GH_TOKEN"]` so
the tool can say "this project wants GH_TOKEN and you have not provided
one", but a declaration reads nothing. A team member brings a token however
they like.

## The agents

An agent is a command of yours that rickyard starts in a task. Name each one,
and `rickyard <name>` starts it:

```toml
[agents.claude]
preset = "claude"           # fills in command, mounts, env, carry, install, sessions

[agents.codex]
preset = "codex"

[agents.aider]              # any other tool: say what to run
command = "aider"
mounts  = ["~/.aider.conf.yml"]

[agent]
default = "codex"           # what `rickyard agent` starts
```

```sh
rickyard aider                               # in the task you stand in
rickyard codex shop fix-login --some-flag    # names, then the agent's own arguments
rickyard agent                               # the default
```

The names are yours; rickyard has none of its own. An `[agents.<name>]` table
takes these keys:

| key | what |
|---|---|
| `preset` | `claude` or `codex`: fills in whatever the table does not set |
| `command` | a program and its arguments: a list, or a string split as a shell would, as in compose |
| `args` | after the command's own arguments, before what you type |
| `mounts` | files and directories mounted at their host paths, `:ro` allowed; replaces the preset's list |
| `env` | variables set when this agent starts, and for no other agent |
| `carry` | carry the host's binary into the container (below) |
| `install` | how to install it in the container when it cannot be carried |
| `sessions` | where it files one directory's sessions, with `{cwd}` for that directory (below) |

The `claude` preset mounts `~/.claude`, `~/.claude.json` and
`~/.gitconfig:ro`; when `~/.claude/.claude.json` exists it drops
`~/.claude.json` (a file mount goes stale) and sets `CLAUDE_CONFIG_DIR`. The
`codex` preset mounts `~/.codex` and `~/.gitconfig:ro`.

**One agent, the short way.** An `[agent]` block with a `preset` or a
`command` takes the same keys and is an agent too. It is the default, and
goes by its preset's name, else by its command's file name: with only

```toml
[agent]
preset = "claude"           # or "codex"
```

both `rickyard agent` and `rickyard claude` start it.

**Which one is the default.** The project's `[projects.<name>.agent]
default`, then `[agent] default`, then the agent an `[agent]` block defines,
then the only one configured. When none of these settles it, `agent` fails
and lists the names, and so does a `default` that is not one of them.

**One project's own.** `[projects.<project>.agents.<name>]` takes the same
keys for one project's tasks, on top of `[agents.<name>]`, or defines an
agent only that project has. A key it sets replaces the shared one, except
that `env` is merged (the project's winning where both name a variable) and
`mounts` and `args` are added to the shared ones; a project's mount of a path
the shared list already mounts replaces that one, `:ro` or not. A project's
`command` replaces the shared command and the shared `args` with it, so a
project that must can start from nothing. `[projects.<project>.agent]` sits
on the `[agent]` block the same way, and may set the project's `default`:

```toml
[projects.acme.agents.aider]
args  = ["--read", "~/notes/acme.md"]   # after the shared command and args
env   = { TRACKER_PROJECT = "acme" }

[projects.acme.agent]
default = "aider"
```

A project's named table sits on a shared `[agent]` block of that name, and
the other way round. Within one layer an agent is set up in one place: an
`[agent]` block and an `[agents.<name>]` table for the same name is an error.

**A name rickyard uses itself.** Its own commands win, so an agent called
`test` is not what `rickyard test` runs; that says so, and
`rickyard agent/test` starts the agent. `agent/<name>` works for every agent.

**Every agent's files are mounted.** `up` mounts the files of all the agents
configured for the project, so you can switch between them, or run two side
by side, without recreating the stack. It also means that inside the
container each agent can read, and mostly write, the others' configuration
and logins: do not configure an agent for a project where you would not trust
it with those. A path several agents mount is mounted once, and writable if
any of them asks for that (`up` says so). A stack that was already up when
you added an agent does not have its files; starting that agent names what is
missing, and `rickyard up` mounts it, in a new container: whatever still runs in
the old one ends.

An agent runs in the task's app container when the project runs
a compose stack, on the host otherwise, and rickyard says which. Its config and
credentials are mounted at their host paths with `HOME` set to match.
`sh` keeps the container's own `HOME`; a mounted `~/.gitconfig` is named to
git there with `GIT_CONFIG_GLOBAL`, so a commit made by hand has your name.
That directory exists in the container only as the parent of those mounts,
made by the runtime as root, so on the way in it is handed to the session's
user: what the agent and its tools keep beside the mounts (a package cache,
logs, a history file) can then be written. Only a directory of root's is
handed over, and only where every directory above it is root's alone, so
the change cannot be led anywhere else; a home that is another user's, or
that sits under a directory others can write to, is left alone and named.

**Carry-in.** For agents distributed as a single native binary, the host's
copy is carried into the container on entry, version-stamped from the native
installer's `versions/<x.y.z>` layout, installed by rename onto the name in
a tool-owned directory mounted read-only at `/opt/rickyard/carry`, and put
first on `PATH`, so the image's pinned copy is never what runs. Native
binaries sit in a directory of it named for the host's platform
(`linux-amd64`), and a container's `PATH` gets only its own platform's, so a
container of another architecture never finds one it cannot run. "The
container's copy is too old for the API" is a failure mode every agent
vendor now has. It happens only when the host and the container are the
same OS and architecture; on a mismatch, every macOS host included, the
image's own copy runs and the preset's in-container `install` command is
what to point at. The tool carries itself the same way, so `rickyard copy`
works from inside.

**A session folder per task.** `sessions` says where an agent files one
working directory's sessions, with `{cwd}` standing for that directory with
everything but letters and digits as `-` (the `claude` preset:
`~/.claude/projects/{cwd}`). Every task's container works in the same
directory, so without help every task would share one folder; the generated
override mounts the task's own host folder (named for its worktree) over
it. Resuming then offers that task's conversations and nobody
else's, and the folder is the same one whether the agent ran inside or on
the host. rickyard never opens a file in it. (The name is the agent's, with
every separator a dash, so two worktrees whose paths differ only in where
the dashes fall, `a-b/c` and `a/b-c`, are one folder to the agent wherever
it runs, and share it.)

### The carry list

What of yours goes into a task's container, beyond the agent: a review
CLI and its login, a browser CLI, a token. rickyard ships no entries; each
is a table in your config. `[carry.<name>]` goes into every project's
tasks; `[projects.<project>.carry.<name>]`, the same shape, into one
project's, and replaces a shared entry of the same name there.

```toml
[carry.review]
source = "~/.local/bin/review"   # a host path, or "env:NAME"
dest   = "cr"                    # a bare name: on PATH inside (default: the file's name)
env    = { REVIEW_NO_UPDATE = "1" }   # set in the session when the entry is carried

[carry.review-login]
source = "~/.review/auth.json"
dest   = "~/.review/auth.json"   # a path: written there on entry; ~ is the session's home
run    = "review-pick-org"       # per task, on the host; what it prints is what is carried

[carry.fonts]
source = "~/.fonts"
mode   = "read-only"             # bind-mounted read-only (default mode: "copy")

[carry.token]
source = "env:MY_TOKEN"          # a host variable, as the variable `dest` (default: same name)

[projects.acme.carry.review-login]  # acme's tasks get this login instead of the shared one
source = "~/.review/acme.json"
dest   = "~/.review/auth.json"
```

An entry for a path is exactly one of three things (one whose source is
`env:NAME` carries that host variable instead). `mode = "read-only"`
bind-mounts the host path read-only at `dest` (default: the same path) in
the generated override, so it arrives with the next `up`. `mode = "copy"`
with a bare name is a tool: a file, or a whole directory, copied into the
carry directory every container already has first on `PATH`, one copy for
every task, refreshed on entry when the host's has changed and swapped in
by rename; a native binary for another platform is skipped, as the agent's
is. A project's own tools go in a directory of that project's, mounted only
in its containers at `/opt/rickyard/carry-project` and ahead of the shared
one on `PATH`; a tool its list stops naming is cleared from there on the
next `sh` or `agent`. `mode = "copy"` with a path is a file written into the
container on every `sh` and `agent`, with the mode it has on the host and
owned by the session's user, so two tasks can each hold their own answer.

`run` is a command run on the host for each task, with `DEV_PROJECT`,
`DEV_SLUG`, `DEV_WORKTREE` and `DEV_CARRY_SOURCE` set and the worktree as
its directory. What it prints is carried instead of the source (a login
file with one field changed for this repository, say), and a non-zero exit
means "not for this task", which also removes what an earlier entry left.
A carried file travels on stdin, never on a command line. Carrying never
fails a session: an entry that cannot be carried is named in one line and
the shell or the agent still starts. Nothing in the list is a secret store:
a path or a variable name in your config, never a value. A relative
`source` is relative to the config directory, as a `file:` secret is.

## Lifecycle and reclaim

`ls` says, per task, the first lifecycle word that fits: `merged`,
`abandoned` (PR closed, not merged), `review` (PR open), `active` (commits
ahead of the base, or dirty), `empty`. The PR is matched by branch, then by
head commit, so a detached worktree still finds its PR. A branch name alone
is weak evidence: a fork's PR never matches by it, and a merged or closed one
does only when HEAD is its head, or a commit of the task's own that the PR
went on from. A reused slug therefore starts clean. Commits are counted
against `origin/<base>` after a fetch of that branch. Attention flags:
`reclaim`, `unpushed`, `dirty`, `preview-down`, `asleep` (stopped by
`sleep`; shown instead of `preview-down`), `quiet` (no commit in two
weeks), `detached`, `no-github`. `reclaim` never with `dirty` or `unpushed`.
An `empty` task is finished at once unless `[reap] empty_after` (or `reap
--empty-after`) gives it some days first, counted from when its worktree was
added.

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

**What is kept of a deleted task's agent sessions.** When `--expired` or
`--destroy` deletes a task, each agent's session folder for it (see `sessions` in
[The agents](#the-agents)) is moved to `<state>/history/<project>--<slug>.<time>/` and deleted from there
after `[reap] history_days` (30). `history_days = 0` keeps none: the folder
goes with the task. It is moved, never opened; if it cannot be moved it is
left where it was and named. So is a folder another worktree shares: the
folder's name is the agent's own, with every separator a dash, so `a-b/c`
and `a/b-c` are one folder, and it goes with the last of them. Shelving does
not touch it. An archiver that
copies the agent's own directory elsewhere keeps working: it sees the folder
disappear, as it would for any deleted session, and `<state>/history/` is
one more directory it can copy.

### Sleep

`sleep` stops stacks nobody has used for `[sleep] idle_hours` (8). It is
`down`, never `down --destroy`: volumes, worktree, port claim and route
record stay, and the stack comes back as it was on `up`, or on `sh` or
`agent`, which wake a stack that was put to sleep (not one you took down).
Without `--apply` it only reports; `--json` is `format: 1`.

"Used" is the newest of: any agent's last session file for the task
(modification times only), the last commit, the newest uncommitted file,
and when the stack was last brought up. A stack that cannot be dated is
never stopped, and neither is one still coming up. `[sleep] busy` names a
command asked per stack (`DEV_PROJECT`, `DEV_SLUG`, `DEV_WORKTREE`): exit 0
means someone is in it, whatever the timestamps say, which is where a
terminal multiplexer or an editor can answer. `main` worktrees count: an
idle integration stack holds as much as an idle task's.

`--idlest` picks only the one stack that has been idle longest, even under
the threshold, though never one used in the last half hour. It is for a
caller that needs memory back now and decides for itself when that is;
rickyard runs no timer and watches no memory. `rickyard sleep --apply` from
cron or a systemd timer is the whole of scheduling it.

### Doctor

`reap` puts away finished tasks that are clean. `doctor` looks for the rest:

| finding | what | `--fix` |
|---|---|---|
| stale | work with no pull request, no commit for `[doctor] quiet_days` (14) | never: only its owner knows |
| stray files | a merged or closed task `reap` skips because of untracked files (edits to tracked files are work, and are left) | archives them to `<state>/salvage/` (a new archive each time), checks the archive, removes them; a file written while that ran stays; over 50 MB is left for you |
| routes | a route record whose worktree is gone | removes it and republishes |
| stacks | containers started with one of rickyard's generated overrides whose worktree is gone (a compose project that only has a similar name is never touched) | removes the containers |
| images, volumes | dangling images; volumes nothing uses that the runtime itself records as anonymous (a named volume is somebody's, whatever its name) | prunes, removes |
| branches | a local branch with no worktree whose commits a merged pull request has | deletes the branch |
| checks | yours: each `[doctor] checks` command, run after the sweep | never |

Without `--fix` nothing changes. With it each fixable finding is asked
about; `--yes` answers for all. `[reap] veto` is asked before a task's
stray files are touched. The exit status is 1 while findings remain.

`[doctor] checks` is where a machine's own health attaches: a command that
exits non-zero is a finding, and the first line it prints is the message.
rickyard knows nothing about what they look at.

The forge is `auto` (GitHub through `gh` when it is on `PATH`, else the REST
API with `GITHUB_TOKEN` through `curl`, else none), or `forge = "github"` /
`"none"` in config, `DEV_FORGE` in the environment.

`gh` can be called through a command of yours: a wrapper that picks a token
for the repository's owner, say. `[forge] gh = "with-my-token gh"` is split
as a shell would and put in front of every `gh` call rickyard makes (the
pull request list, and everything `init <name>` does to create a
repository). The call runs in a checkout of the repository when there is
one, and gets `RICKYARD_GH_OWNER` when the owner it is for is known. With a
`[forge]` table the provider moves inside it:

```toml
[forge]
provider = "github"              # what `forge = "github"` said
gh = "with-my-token gh"
```

### Share

`share page.html` writes one self-contained file to `[share] dir`
(`~/share`): local stylesheets and scripts inlined, local images as data
URIs, Google Fonts downloaded, cut down to the characters the page uses and
embedded. It opens from a chat upload or an attachment with no network.
Only files beside the page (or below it) are read. Cutting fonts down needs
fonttools' `pyftsubset`, on `PATH` or fetched by `uvx`; without either the
whole latin face is embedded and the file is only larger. Whatever the
bundle would still load is listed and the exit status is 1. Where the file
goes from there (a web server, `scp`) is yours.

## Trust

`.dev/` in a project holds the manifest and hook scripts, and the compose
files decide what a container may reach: project-controlled code, and a cloned
repository is not you. The tool does what
[direnv](https://direnv.net) does. Each of those files needs an approval, the
SHA-256 of its absolute path and its contents, kept in your state directory.
While one is missing, every verb that would execute any of them refuses, names
the files, and names `rickyard trust`, which approves them all. `init` from a
URL trusts nothing.

What follows from copying direnv, and the one place rickyard goes further:

- **An approval reaches the project's other worktrees, file by file.** A file
  is approved when this project approved the same contents at the same name
  (`.dev/hooks/up`, `docker-compose.yml`) in any of its worktrees, one since
  removed included. A new task whose files match what you approved comes up
  without asking; `task` says `ok (same as approved in <project>/<slug>)`,
  naming each worktree it leans on, and `trust --check` passes. This grants nothing new: an
  approved worktree may already check out any branch of the project and stay
  trusted while those files match.
- **What still asks.** A file whose contents you never approved at that name
  in this project (`modified`, measured against every worktree's approvals),
  a name the project never approved (`added`), and every file of a project
  with no approvals at all (`never trusted`). Another project's approvals
  count for nothing, and neither do the same bytes under another name: a
  hook runs, a compose file mounts.
- **Inheriting writes nothing.** Your state directory holds only what you
  approved with `rickyard trust`; running it in an inheriting worktree
  records approvals of that worktree's own.
- **Approvals accumulate.** Switching a branch back to contents you approved
  asks nothing, and approving one worktree never revokes another.
- Removing a file asks nothing, and neither does a `chmod`: the contents are
  what you approved.

Covered: every file under `.dev/`, symlinks followed, and the compose files
`[stack] compose` names. Not covered: what those go on to pull in (a compose
`include` or `extends`, a Dockerfile, the env template, a script a hook
calls). direnv has `revoke`, `deny` and a path whitelist; rickyard has none of
them yet.

There is no sandbox. The approval is the boundary.

## Configuration

`<config>/config.toml`, where `<config>` is `~/.config/rickyard` on Linux and
`~/Library/Application Support/rickyard` on macOS (`DEV_CONFIG` names the
file instead; `<config>` is then the directory it is in):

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
admin   = "localhost:2020"        # rickyard's Caddy, never one you share
# caddyfile = "<state>/Caddyfile"

[task]
# up = true                       # `task` also brings the stack up
# shell = true                    # and ends in a shell in the worktree, at a terminal

[ls]
# annotate = "my-ledger note $DEV_PROJECT $DEV_SLUG"   # first stdout line -> a NOTE column

[secrets]                         # every project's tasks: see "Secrets"
# NOTES_TOKEN = "env:MY_NOTES_TOKEN"

[agent]
# default = "codex"               # what `rickyard agent` starts, when there are several

# [agents.<name>]                  # what `rickyard <name>` starts: see "The agents"
# preset = "codex"                 # or "claude", or command = "…"

[projects.acme]
# compose = ["acme.box.yml"]       # your own compose files, merged last: what is true of this machine
                                  # (memory ceilings, credential mounts), not of the project
# [projects.acme.secrets]          # acme's own secrets, on top of [secrets]
# [projects.acme.agents.<name>]    # acme's own settings for that agent, or an agent only acme has: see "The agents"
# [projects.acme.agent]            # the same on top of [agent]; default = "…" is acme's own default
# [projects.acme.carry.<name>]     # acme's own carry entries, on top of [carry.*]

[reap]
# veto = "my-ledger holds $DEV_PROJECT $DEV_SLUG"       # non-zero keeps the row; also gets $DEV_LIFECYCLE
# shelf_days = 60                                      # days on the shelf before `reap --expired` may delete
# empty_after = 0                                      # days before a task with no commits is finished
# history_days = 30                                    # days a deleted task's agent sessions are kept; 0 keeps none

[sleep]
# idle_hours = 8                                       # hours unused before `sleep` stops a stack
# busy = "my-mux has-pane $DEV_WORKTREE"               # exit 0: someone is in it, leave it up

[doctor]
# checks = ["my-box-health"]                           # non-zero is a finding; first stdout line is the message
# quiet_days = 14                                      # days untouched before work with no PR is stale

[share]
# dir = "~/share"                                      # where `share` writes its bundles

# [forge]                                              # instead of `forge = "…"` above, when gh needs a wrapper
# provider = "auto"
# gh = "with-my-token gh"

# [carry.<name>]                                       # what of yours goes into every project's containers: see "The carry list"
```

Environment overrides. They keep the `DEV_` prefix of the tool's first name
(see [Name](#name)); the tests use them to build throwaway roots:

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
  "project": "acme", "task": "fix-login", "worktree": "…", "branch": "fix-login",
  "head": "…", "base": "origin/main", "dirty": false, "ahead": 2, "behind": 0,
  "unpushed": false, "state": "review",
  "pr": { "number": 41, "state": "open", "url": "…", "title": "…" },
  "flags": [], "preview": { "url": "https://acme-fix-login.localhost", "up": true },
  "quiet_days": 1, "age_days": 3, "annotation": null, "agent": null } ] }
```

`format` only goes up and fields are only added, so a page written against it
keeps working.

## What it deliberately does not do

rickyard replaced a script that also ran one particular machine. What was
about that machine stayed out, and each item leaves a place to attach your
own:

- **A record of open work, handoffs or status.** A team has an issue
  tracker. `[reap] veto` is asked before a row is reaped and `[ls] annotate`
  adds a column, so a record kept elsewhere can hold a task back or show up
  beside it.
- **A status page and notifications.** `ls --json` is the stable document to
  write one against, and `which` gives a script the same task inference the
  verbs use.
- **Terminal multiplexer integration** (tab renaming, pane matching). The
  `agent` field in `ls --json` stays null until something fills it, and
  `[sleep] busy` is where a multiplexer says a stack is in use.
- **Deploying, serving anything but previews, basic auth, firewall
  posture.** rickyard's Caddy serves previews only; the bundles `share`
  writes are yours to host.
- **A timer, a memory watcher, a wake-on-visit page.** `sleep` is a verb;
  when to run it, and what a visitor to a sleeping preview sees, are the
  machine's.
- **Health checks of the machine** (power, monitoring, its other services).
  `[doctor] checks` runs yours and reports them; it ships none.
- **A list of tools and logins to put in every container.** `[carry]` and
  `[projects.<name>.carry]` are the mechanism; the entries are yours.
- **Reading agent conversations.** Session folders are mounted, dated by
  modification time, and moved on delete. Nothing opens one.
- **A token store that picks credentials by repository owner.** The
  explicit `[secrets]` and `[projects.<name>.secrets]` maps replace it, and
  `[forge] gh` takes a wrapper that already does the picking.
- **Steps only one project needs** (generating a key, pinning a database
  version, refusing a service). That is what `.dev/hooks/` is for, in that
  project's own repository.
- **Mounting sibling repositories into every container.** `[stack] mounts`
  covers it; which mount is the project's to say.

## Where the seams are

Three small abstractions with two implementations compiled in, no plugin
loading: the **runtime** (podman or docker, chosen by probing sockets), the
**stack driver** (compose; script as the escape hatch), and the **forge**
(GitHub; none). Hook scripts
in `.dev/hooks/` are the language-agnostic extension point, and the user
config's commands are where a machine plugs in: `[ls] annotate` and `[reap]
veto` for your own record of tasks, `[sleep] busy` for whatever knows a stack is in use,
`[doctor] checks` for its own health, `[forge] gh` for its credentials,
`[carry]` for what its containers need.

Podman-only behaviour lives behind the runtime: the healthcheck nurse (rootless
podman under systemd runs no healthchecks on its own, so `condition:
service_healthy` waits forever; the tool pokes `starting` containers while
`compose up` runs) and the created-wedge retry (when a container stays `created`
and none has failed, the stuck ones are removed and `up` runs again, three
times at most).

## Development

```sh
cargo test
```

The integration suite builds a throwaway root with real `git`: bare
"remotes" with commits to push, projects laid out by `init`, a stub `bin/`
first on `PATH` holding a stub runtime whose container state is a file
(with env knobs to make `up` die, hang or eventually succeed, and files
that say which images and volumes dangle), a stub `gh` that answers from a
JSON file, a stub `caddy` (always, so a real one is never
touched), and stub agents laid out like
a native installer. The binary runs with its own root, state and config so
nothing of yours leaks in. CI runs it on Linux and macOS.

A release is a tag: set `version` in `Cargo.toml`, merge, then push `v<that
version>`. `.github/workflows/release.yml` refuses a tag that is not the
version, builds the four binaries and publishes them with `SHA256SUMS`.

## Contributing

Issues and pull requests are welcome, and the most useful one right now is
"I tried it on my setup and this did not fit". [CONTRIBUTING.md](CONTRIBUTING.md)
says what to include and how the tests run.

## Name

A rickyard is the part of a farm where the ricks, the stacks, are kept. The
`DEV_*` environment names are older than the name, and hooks and scripts
already read them, so they stay.

## Licence

Apache-2.0. See `LICENSE`.
