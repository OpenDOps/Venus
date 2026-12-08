#!/usr/bin/env bash
# slot.sh: the environment slots of an implement-fixes run. A slot is one isolated copy of the
# e2e environment: every service of the compose file(s), under a compose project of its own, with
# volumes, networks and host ports of its own, so that any number of slots run at the same time,
# one per parallel agent. A slot is released as soon as the test run that holds it ends, however
# it ends.
#
#   slot.sh [--slots <dir>] new <fix-id> --dir <worktree> --files "<compose file>…" --port-vars "<VAR>…" --base <port> [--index <k>] [--stride <n>]
#       carve a free block of host ports, one per published port of the compose file (the `${VAR:-…}`
#       placeholders, in the file's order); write the slot's env file (<VAR>=<port>) and its spec
#   slot.sh [--slots <dir>] new <fix-id> --dir <worktree> --files "<compose file>…" --ports <lo-hi> [--env <env file>]
#       a slot whose port block is fixed by hand
#   slot.sh pool --base <port> --count <n>       which ports of a range are free on this host
#   slot.sh [--slots <dir>] up <fix-id>          start the project's services without building
#   slot.sh [--slots <dir>] ready <fix-id> [<s>] wait until every service runs and is healthy (default 180 s)
#   slot.sh [--slots <dir>] logs <fix-id> <file> follow the services' logs into a file, in the background
#   slot.sh [--slots <dir>] status <fix-id>      print free, up (<n> containers) or leftover (<what is left>)
#   slot.sh [--slots <dir>] down <fix-id>        tear the project down (-v, orphans) and verify nothing remains
#   slot.sh [--slots <dir>] sweep                down every slot that is up or left over; one line per slot
#
# Ports. Slot k takes the contiguous block base + k × stride … base + k × stride + P − 1, where P is
# the number of port variables (the default stride). Every port of a block is checked before the
# block is given: nothing may listen on it, and no port already given to another slot of the run is
# used again; a block with a taken port is skipped for the next one. Four slots of four services
# take sixteen host ports. A port is checked by a connection attempt and, when lsof or ss exists,
# by the list of the host's listeners.
# A slot is described by <dir>/<fix-id>.slot, written by `new`: FIX, PROJECT (fix-<id> in lower
# case), DIR, FILES, ENV, PORTS. `down` can be repeated: it exits 0 when nothing of the project
# remains (containers, networks and volumes by the project's label, and nothing listening on the
# port range) and 1 with what is left. `new` and `pool` need bash only; the rest docker compose.
# macOS and Linux.
set -u

usage() { sed -n '2,31p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

slots="${FIX_SLOTS:-}"
if [[ "${1:-}" == "--slots" ]]; then slots="${2:?--slots needs a directory}"; shift 2; fi
cmd="${1:-}"; [[ -n "$cmd" ]] || usage
fix="${2:-}"
case "$cmd" in
    new|pool|-h|--help|help) ;;
    *)
        [[ -n "$slots" ]] || { echo "slot.sh: no slots directory: pass --slots <dir> or set FIX_SLOTS" >&2; exit 2; }
        command -v docker >/dev/null 2>&1 || { echo "slot.sh: docker is not installed" >&2; exit 2; }
        ;;
esac

lower() { printf '%s' "$1" | tr 'A-Z' 'a-z'; }

load() {                       # the slot's spec: FIX, PROJECT, DIR, FILES, ENV, PORTS
    local f="$slots/$(lower "$1").slot"
    [[ -f "$f" ]] || { echo "slot.sh: no such slot: $f" >&2; exit 2; }
    PROJECT=""; DIR=""; FILES=""; ENV=""; PORTS=""
    # shellcheck source=/dev/null
    . "$f"
    FIX="${FIX:-$1}"
    [[ -n "$PROJECT" && -n "$DIR" && -n "$FILES" && -n "$PORTS" ]] || { echo "slot.sh: incomplete slot file: $f" >&2; exit 2; }
}

compose() {                    # docker compose in the slot's project: compose <arguments…>
    local f args=()
    for f in $FILES; do args+=(-f "$f"); done
    [[ -n "${ENV:-}" ]] && args+=(--env-file "$ENV")
    ( cd "$DIR" && docker compose -p "$PROJECT" "${args[@]}" "$@" )
}

alive() {                      # the docker daemon answers, or nothing below can be trusted
    docker info >/dev/null 2>&1 || { echo "slot.sh: the docker daemon does not answer" >&2; exit 2; }
}

listeners() {                  # the TCP ports something listens on, one per line (best effort)
    if command -v lsof >/dev/null 2>&1; then
        lsof -nP -iTCP -sTCP:LISTEN -Fn 2>/dev/null | awk '/^n/ { s = substr($0, 2); sub(/^.*:/, "", s); print s }' | sort -nu
    elif command -v ss >/dev/null 2>&1; then
        ss -ltnH 2>/dev/null | awk '{ s = $4; sub(/^.*:/, "", s); print s }' | sort -nu
    fi
}
LISTENERS=""
refresh_listeners() { LISTENERS="$(listeners)"; }

port_free() {                  # nothing listens on the port: a connection attempt, then the listeners' list
    local p="$1"
    (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null && return 1
    if [[ -n "$LISTENERS" ]] && printf '%s\n' "$LISTENERS" | grep -qx "$p"; then return 1; fi
    return 0
}

ports_busy() {                 # the ports of the range that are not free
    local lo hi p busy=""
    refresh_listeners                                  # the list is read again on every call
    lo="${PORTS%-*}"; hi="${PORTS#*-}"
    for (( p = lo; p <= hi; p++ )); do
        port_free "$p" || busy="$busy $p"
    done
    printf '%s\n' "${busy# }"
}

reserved_ports() {             # the ports already given to the slots of this run, from their PORTS ranges
    local f lo hi p range
    for f in "$slots"/*.slot; do
        [[ -f "$f" ]] || continue
        range="$(sed -n 's/^PORTS=//p' "$f")"
        [[ -n "$range" ]] || continue
        lo="${range%-*}"; hi="${range#*-}"
        for (( p = lo; p <= hi; p++ )); do printf '%s\n' "$p"; done
    done
}

state() {                      # free | up <n> containers | leftover: …
    local total=0 running=0 s nets vols rest="" b
    for s in $(docker ps -a --filter "label=com.docker.compose.project=$PROJECT" --format '{{.State}}' 2>/dev/null); do
        total=$(( total + 1 )); [[ "$s" == "running" ]] && running=$(( running + 1 ))
    done
    nets="$(docker network ls --filter "label=com.docker.compose.project=$PROJECT" --format '{{.Name}}' 2>/dev/null | tr '\n' ' ')"
    vols="$(docker volume ls --filter "label=com.docker.compose.project=$PROJECT" --format '{{.Name}}' 2>/dev/null | tr '\n' ' ')"
    b="$(ports_busy)"
    # What must be gone after a down: every container, network and volume of the project, and its ports.
    if (( total == 0 )) && [[ -z "$nets" && -z "$vols" && -z "$b" ]]; then printf 'free'; return; fi
    if (( total > 0 && total == running )); then printf 'up %s containers, port%s %s' "$total" "$([[ "$b" == *' '** ]] && printf 's')" "$(printf '%s' "$b" | tr ' ' ',')"; return; fi
    (( total > 0 )) || rest="$rest no containers"
    [[ -z "$nets" ]] || rest="$rest networks: ${nets% }"
    [[ -z "$vols" ]] || rest="$rest volumes: ${vols% }"
    [[ -z "$b" ]] || rest="$rest ports busy: $(printf '%s' "$b" | tr ' ' ',')"
    printf 'leftover: %s containers (%s running),%s' "$total" "$running" "$rest"
}

case "$cmd" in
    new)
        [[ -n "$fix" ]] || usage
        shift 2
        dir=""; files=""; env=""; ports=""; pvars=""; base=""; index=""; stride=""
        while (( $# )); do
            case "$1" in
                --dir) dir="$2"; shift 2 ;;
                --files) files="$2"; shift 2 ;;
                --env) env="$2"; shift 2 ;;
                --ports) ports="$2"; shift 2 ;;
                --port-vars) pvars="$2"; shift 2 ;;
                --base) base="$2"; shift 2 ;;
                --index) index="$2"; shift 2 ;;
                --stride) stride="$2"; shift 2 ;;
                *) echo "slot.sh new: unknown option $1" >&2; exit 2 ;;
            esac
        done
        [[ -n "$dir" && -n "$files" ]] || { echo "slot.sh new: needs --dir and --files" >&2; exit 2; }
        [[ -d "$dir" ]] || { echo "slot.sh new: not a directory: $dir" >&2; exit 2; }
        mkdir -p "$slots"
        slots="$(cd "$slots" && pwd -P)"              # the spec holds absolute paths: `up` runs in DIR
        dir="$(cd "$dir" && pwd -P)"
        if [[ -n "$env" ]]; then
            mkdir -p "$(dirname "$env")"
            env="$(cd "$(dirname "$env")" && pwd -P)/$(basename "$env")"
        fi
        if [[ -n "$pvars" ]]; then
            # Carve a block: one free host port per port variable, contiguous, at base + k * stride.
            [[ "$base" =~ ^[0-9]+$ ]] || { echo "slot.sh new: --port-vars needs --base <port>" >&2; exit 2; }
            refresh_listeners
            set -- $pvars; n=$#
            stride="${stride:-$n}"
            [[ "$stride" =~ ^[0-9]+$ && "$stride" -ge "$n" ]] || { echo "slot.sh new: --stride must be a number of at least the count of port variables ($n)" >&2; exit 2; }
            for v in $pvars; do
                [[ "$v" =~ ^[A-Z_][A-Z0-9_]*$ ]] || { echo "slot.sh new: not a port variable name: $v" >&2; exit 2; }
            done
            if [[ -z "$index" ]]; then
                index=0
                for f in "$slots"/*.slot; do [[ -f "$f" ]] && index=$(( index + 1 )); done
            fi
            [[ "$index" =~ ^[0-9]+$ ]] || { echo "slot.sh new: --index must be a number" >&2; exit 2; }
            [[ -n "$env" ]] || env="$slots/$(lower "$fix").env"
            reserved="$(reserved_ports)"
            k="$index"; lo=""
            while :; do
                b=$(( base + k * stride )); all_free=1
                for (( p = b; p < b + n; p++ )); do
                    if ! port_free "$p"; then all_free=0; break; fi
                    if [[ -n "$reserved" ]] && printf '%s\n' "$reserved" | grep -qx "$p"; then all_free=0; break; fi
                done
                if (( all_free )); then lo="$b"; break; fi
                if (( b + n > 65535 )); then echo "slot.sh new: no free block of $n ports from $base upwards" >&2; exit 1; fi
                k=$(( k + 1 ))
            done
            hi=$(( lo + n - 1 ))
            : > "$env"; p="$lo"
            for v in $pvars; do printf '%s=%s\n' "$v" "$p" >> "$env"; p=$(( p + 1 )); done
            ports="$lo-$hi"
            printf 'SLOT %s: ports %s-%s checked free for %s (block %s), env file %s\n' "$fix" "$lo" "$hi" "$pvars" "$k" "$env"
        else
            [[ "$ports" =~ ^[0-9]+-[0-9]+$ ]] || { echo "slot.sh new: needs --ports <lo-hi>, or --port-vars with --base" >&2; exit 2; }
        fi
        {
            printf 'FIX=%q\n' "$fix"
            printf 'PROJECT=fix-%s\n' "$(lower "$fix")"
            printf 'DIR=%q\n' "$dir"
            printf 'FILES=%q\n' "$files"
            printf 'ENV=%q\n' "$env"
            printf 'PORTS=%s\n' "$ports"
        } > "$slots/$(lower "$fix").slot"
        printf 'SLOT %s described in %s\n' "$fix" "$slots/$(lower "$fix").slot"
        ;;
    pool)
        shift                                           # no <fix-id> after `pool`
        base=""; count=""
        while (( $# )); do
            case "$1" in
                --base) base="$2"; shift 2 ;;
                --count) count="$2"; shift 2 ;;
                *) echo "slot.sh pool: unknown option $1" >&2; exit 2 ;;
            esac
        done
        [[ "$base" =~ ^[0-9]+$ && "$count" =~ ^[0-9]+$ ]] || { echo "slot.sh pool: needs --base <port> and --count <n>" >&2; exit 2; }
        free_n=0
        refresh_listeners
        for (( p = base; p < base + count; p++ )); do
            if port_free "$p"; then printf '%s free\n' "$p"; free_n=$(( free_n + 1 )); else printf '%s busy\n' "$p"; fi
        done
        printf 'POOL %s of %s ports free, from %s to %s\n' "$free_n" "$count" "$base" "$(( base + count - 1 ))"
        ;;
    up)
        load "$fix"; alive
        compose up -d --no-build
        ;;
    ready)
        load "$fix"; alive
        t="${3:-180}"; deadline=$(( $(date +%s) + t ))
        while :; do
            want="$(compose config --services 2>/dev/null | sort -u)"
            have="$(compose ps --status running --services 2>/dev/null | sort -u)"
            bad="$(compose ps --format json 2>/dev/null | grep -E '"Health" *: *"(starting|unhealthy)"' | head -n 3)"
            if [[ -n "$want" && "$want" == "$have" && -z "$bad" ]]; then
                printf 'SLOT %s ready: %s services\n' "$fix" "$(printf '%s\n' "$want" | wc -l | tr -d ' ')"
                exit 0
            fi
            if (( $(date +%s) >= deadline )); then
                printf 'SLOT %s NOT ready after %ss: services [%s], running [%s]%s\n' "$fix" "$t" \
                    "$(printf '%s' "$want" | tr '\n' ' ')" "$(printf '%s' "$have" | tr '\n' ' ')" \
                    "$([[ -n "$bad" ]] && printf ', unhealthy or starting: %s' "$(printf '%s' "$bad" | tr '\n' ' ')")" >&2
                exit 1
            fi
            sleep 2
        done
        ;;
    logs)
        load "$fix"; alive
        [[ -n "${3:-}" ]] || { echo "slot.sh logs: needs a file" >&2; exit 2; }
        ( compose logs -f --tail=0 >> "$3" 2>&1 & )
        printf 'SLOT %s logs followed into %s\n' "$fix" "$3"
        ;;
    status)
        load "$fix"; alive
        printf 'SLOT %s %s\n' "$fix" "$(state)"
        ;;
    down)
        load "$fix"; alive
        compose down -v --remove-orphans >/dev/null 2>&1 || true
        s="$(state)"; i=0
        while [[ "$s" != "free" && $i -lt 30 ]]; do sleep 1; s="$(state)"; i=$(( i + 1 )); done
        if [[ "$s" == "free" ]]; then printf 'SLOT %s down, nothing left\n' "$fix"; exit 0; fi
        printf 'SLOT %s LEFTOVER after down: %s\n' "$fix" "$s" >&2
        exit 1
        ;;
    sweep)
        [[ -n "$slots" && -d "$slots" ]] || { echo "slot.sh sweep: no slots directory" >&2; exit 2; }
        alive; bad=0
        for f in "$slots"/*.slot; do
            [[ -f "$f" ]] || continue
            fix="$(basename "$f" .slot)"
            load "$fix"
            fix="$FIX"
            s="$(state)"
            if [[ "$s" == "free" ]]; then printf 'SLOT %s free\n' "$fix"; continue; fi
            compose down -v --remove-orphans >/dev/null 2>&1 || true
            s2="$(state)"; i=0
            while [[ "$s2" != "free" && $i -lt 30 ]]; do sleep 1; s2="$(state)"; i=$(( i + 1 )); done
            if [[ "$s2" == "free" ]]; then printf 'SLOT %s down (was %s)\n' "$fix" "$s"; else printf 'SLOT %s LEFTOVER: %s\n' "$fix" "$s2" >&2; bad=1; fi
        done
        exit "$bad"
        ;;
    -h|--help|help) sed -n '2,31p' "$0" | sed 's/^# \{0,1\}//' ;;
    *) usage ;;
esac
