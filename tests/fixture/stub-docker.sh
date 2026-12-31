#!/bin/sh
# Stub container runtime for the integration suite. Container state is a
# file per container under $STUB_RUNTIME_DIR; `exec` runs the command on
# the host in the directory `compose up` was called from (the worktree),
# which is what `-w /app` means in the real thing. Knobs:
#   STUB_UP_MODE=ok|die|hang|slow   STUB_UP_DELAY=<secs>   STUB_SERVICES="app db"
#   STUB_CREATED_ONCE=1 (first up leaves app wedged in `created`)
#   STUB_SETUP_FAILS=1 (a one-shot service exits 1, app waits for it in `created`)
#   STUB_PULL_FAILS=1 (the image is not published)
#   STUB_PLATFORM="linux amd64"
# For `doctor`: dangling images and volumes are the lines of the files
# dangling-images and dangling-volumes (the anonymous ones are also in
# anonymous-volumes), and a container's compose labels are
# what `compose up` was called with.
d="${STUB_RUNTIME_DIR:?}"; mkdir -p "$d"
echo "${0##*/} $*" >> "$d/calls.log"
cmd=$1; shift
case "$cmd" in
  compose)
    project=""; files=""
    while [ $# -gt 0 ]; do
      case "$1" in
        -p) project=$2; shift 2;;
        --env-file) [ -f "$2" ] || { echo "env file $2 missing" >&2; exit 1; }; shift 2;;
        -f) [ -f "$2" ] || { echo "compose file $2 missing" >&2; exit 1; }; files="$files${files:+,}$2"; shift 2;;
        *) break;;
      esac
    done
    sub=$1; shift
    case "$sub" in
      pull)
        [ -z "$STUB_PULL_FAILS" ] || { echo "manifest unknown" >&2; exit 1; };;
      up)
        case "${STUB_UP_MODE:-ok}" in
          die) echo "boom: the stub was told to die" >&2; exit 1;;
          hang) echo $$ > "$d/$project.up.pid"; exec sleep 3600;;
          slow) sleep "${STUB_UP_DELAY:-2}";;
        esac
        for svc in ${STUB_SERVICES:-app}; do
          echo running > "$d/$project.$svc.state"
          pwd > "$d/$project.$svc.dir"
          echo "$files" > "$d/$project.$svc.files"
        done
        if [ -n "$STUB_CREATED_ONCE" ] && [ ! -f "$d/$project.wedged" ]; then
          echo created > "$d/$project.app.state"; touch "$d/$project.wedged"
        fi
        if [ -n "$STUB_SETUP_FAILS" ]; then
          echo created > "$d/$project.app.state"
          echo exited > "$d/$project.setup.state"; echo 1 > "$d/$project.setup.code"
          exit 1
        fi
        echo "stub compose up $project"
        ;;
      down)
        rm -f "$d/$project".*.state "$d/$project".*.dir "$d/$project".*.files
        for a in "$@"; do [ "$a" = "-v" ] && touch "$d/$project.volumes-removed"; done
        echo "stub compose down $project"
        ;;
      *) echo "stub compose: unknown $sub" >&2; exit 1;;
    esac;;
  ps)
    project=""; service=""; every=0
    for a in "$@"; do
      case "$a" in
        label=com.docker.compose.project) every=1;;
        label=com.docker.compose.project=*) project=${a#label=com.docker.compose.project=};;
        label=com.docker.compose.service=*) service=${a#label=com.docker.compose.service=};;
      esac
    done
    if [ -n "$project" ] && [ -f "$d/$project.$service.state" ]; then echo "$project.$service"; fi
    case "$*" in *ExitCode*)
      for s in "$d/$project".*.state; do
        [ -f "$s" ] || continue
        code=0; [ -f "${s%.state}.code" ] && code=$(cat "${s%.state}.code")
        n=${s##*/}; echo "${n%.state} $(cat "$s") $code"
      done; exit 0;;
    esac
    if [ "$every" = 1 ]; then
      for s in "$d"/*.state; do [ -f "$s" ] && basename "$s" .state; done
    fi
    true;;
  rm)
    for id in "$@"; do
      [ "$id" = "-f" ] && continue
      rm -f "$d/$id.state" "$d/$id.dir" "$d/$id.files"
    done;;
  inspect)
    fmt=$2; id=$3
    case "$fmt" in
      *Config.Labels*)
        shift 2
        for id in "$@"; do
          echo "$id|${id%.*}|$(cat "$d/$id.dir" 2>/dev/null)|$(cat "$d/$id.files" 2>/dev/null)"
        done;;
      *State.Status*) [ -f "$d/$id.state" ] && cat "$d/$id.state" || { echo "no such container" >&2; exit 1; };;
      *Image*) echo "img-$id";;
    esac;;
  image)
    case "$1" in
      ls) cat "$d/dangling-images" 2>/dev/null || true;;
      prune) rm -f "$d/dangling-images";;
      *) echo "${STUB_PLATFORM:-linux amd64}";;
    esac;;
  exec)
    detach=0; workdir=""
    while [ $# -gt 0 ]; do
      case "$1" in
        -it|-i|-t) shift;;
        -u) shift 2;;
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
      ls) cat "$d/dangling-volumes" 2>/dev/null || true;;
      rm) shift
          for n in "$@"; do
            grep -vx -- "$n" "$d/dangling-volumes" > "$d/dangling-volumes.n" 2>/dev/null
            mv "$d/dangling-volumes.n" "$d/dangling-volumes"
          done;;
      inspect)
        for n in "$@"; do :; done   # the name is the last argument
        if grep -qx "$n" "$d/dangling-volumes" 2>/dev/null; then
          # anonymous only where the runtime says so, whatever the name
          if grep -qx "$n" "$d/anonymous-volumes" 2>/dev/null; then
            echo "{\"Name\":\"$n\",\"Labels\":{},\"Anonymous\":true}"
          else
            echo "{\"Name\":\"$n\",\"Labels\":{}}"
          fi
        elif [ -e "$d/volume.$n" ]; then echo "$n"
        else echo "no such volume" >&2; exit 1
        fi ;;
      *) [ -e "$d/volume.$2" ] && { echo "volume already exists" >&2; exit 125; }
         touch "$d/volume.$2"; echo "$2" ;;
    esac;;
  healthcheck) exit 0;;
  version) echo "stub";;
  *) echo "stub docker: unknown $cmd" >&2; exit 1;;
esac
