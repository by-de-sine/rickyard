#!/bin/sh
# Stub container runtime for the integration suite. Container state is a
# file per container under $STUB_RUNTIME_DIR; `exec` runs the command on
# the host in the directory `compose up` was called from (the worktree),
# which is what `-w /app` means in the real thing. Knobs:
#   STUB_UP_MODE=ok|die|hang|slow   STUB_UP_DELAY=<secs>   STUB_SERVICES="app db"
#   STUB_CREATED_ONCE=1 (first up leaves app wedged in `created`)
#   STUB_PLATFORM="linux amd64"
d="${STUB_RUNTIME_DIR:?}"; mkdir -p "$d"
echo "docker $*" >> "$d/calls.log"
cmd=$1; shift
case "$cmd" in
  compose)
    project=""
    while [ $# -gt 0 ]; do
      case "$1" in
        -p) project=$2; shift 2;;
        -f) [ -f "$2" ] || { echo "compose file $2 missing" >&2; exit 1; }; shift 2;;
        *) break;;
      esac
    done
    sub=$1; shift
    case "$sub" in
      up)
        case "${STUB_UP_MODE:-ok}" in
          die) echo "boom: the stub was told to die" >&2; exit 1;;
          hang) echo $$ > "$d/$project.up.pid"; exec sleep 3600;;
          slow) sleep "${STUB_UP_DELAY:-2}";;
        esac
        for svc in ${STUB_SERVICES:-app}; do
          echo running > "$d/$project.$svc.state"
          pwd > "$d/$project.$svc.dir"
        done
        if [ -n "$STUB_CREATED_ONCE" ] && [ ! -f "$d/$project.wedged" ]; then
          echo created > "$d/$project.app.state"; touch "$d/$project.wedged"
        fi
        echo "stub compose up $project"
        ;;
      down)
        rm -f "$d/$project".*.state "$d/$project".*.dir
        for a in "$@"; do [ "$a" = "-v" ] && touch "$d/$project.volumes-removed"; done
        echo "stub compose down $project"
        ;;
      *) echo "stub compose: unknown $sub" >&2; exit 1;;
    esac;;
  ps)
    project=""; service=""
    for a in "$@"; do
      case "$a" in
        label=com.docker.compose.project=*) project=${a#label=com.docker.compose.project=};;
        label=com.docker.compose.service=*) service=${a#label=com.docker.compose.service=};;
      esac
    done
    if [ -n "$project" ] && [ -f "$d/$project.$service.state" ]; then echo "$project.$service"; fi
    ;;
  inspect)
    fmt=$2; id=$3
    case "$fmt" in
      *State.Status*) [ -f "$d/$id.state" ] && cat "$d/$id.state" || { echo "no such container" >&2; exit 1; };;
      *Image*) echo "img-$id";;
    esac;;
  image)
    echo "${STUB_PLATFORM:-linux amd64}";;
  exec)
    detach=0; workdir=""
    while [ $# -gt 0 ]; do
      case "$1" in
        -it|-i|-t) shift;;
        -d) detach=1; shift;;
        -w) workdir=$2; shift 2;;
        -e) export "$2"; shift 2;;
        *) break;;
      esac
    done
    id=$1; shift
    [ -f "$d/$id.state" ] || { echo "no such container $id" >&2; exit 1; }
    [ "$(cat "$d/$id.state")" = running ] || { echo "container $id is not running" >&2; exit 1; }
    dir=$(cat "$d/$id.dir")
    echo "exec $id: $*" >> "$d/calls.log"
    export STUB_CONTAINER="$id" STUB_WORKDIR="$workdir"
    cd "$dir" || exit 1
    if [ "$detach" = 1 ]; then ( "$@" ) >/dev/null 2>&1 & exit 0; fi
    exec "$@"
    ;;
  volume)
    case "$1" in
      inspect) [ -e "$d/volume.$2" ] && echo "$2" || { echo "no such volume" >&2; exit 1; } ;;
      *) [ -e "$d/volume.$2" ] && { echo "volume already exists" >&2; exit 125; }
         touch "$d/volume.$2"; echo "$2" ;;
    esac;;
  healthcheck) exit 0;;
  version) echo "stub";;
  *) echo "stub docker: unknown $cmd" >&2; exit 1;;
esac
