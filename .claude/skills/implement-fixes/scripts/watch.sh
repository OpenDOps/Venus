#!/usr/bin/env bash
# watch.sh: read the logs tlog.sh writes and print one line per event while the commands run.
#
#   watch.sh <logs-dir> <stall-seconds> <poll-seconds> [summary-every-n-polls]
#
# Events, one per line on stdout:
#   STALL <name> silent=<s>s cpu=<n>s pgid=<g> cmd=<command>
#       a running command has printed nothing for <stall-seconds>. Printed once per command.
#       cpu is the time its process group spent on the CPU over the last poll: 0s means idle
#       (hung, or waiting for something); above 0 means busy (slow, or looping).
#   ENDED <name> kind=EXIT|INTERRUPTED status=<n> elapsed=<s>s [teardown=<n>]
#       a command ended.
#   SLOT <name> unverified
#       an e2e run (a log named *-e2e-*) ended without teardown=0: its environment slot may still be up.
#   LOST <name> pgid=<g>
#       no process of a running command is left and its log has no EXIT record: the logger was
#       killed. Treat the command as interrupted.
#   RUNNING <n> open: <name>:<silent>s ...
#       a summary every n polls (default 5).
# It never exits on its own: start it in the background for the run and stop it when the run is
# over. Only logs written by tlog.sh belong in the directory. Needs bash, ps and awk. macOS and Linux.
set -u

usage() { sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

dir="${1:-}"; stall="${2:-}"; poll="${3:-}"; every="${4:-5}"
[[ -n "$dir" && -n "$stall" && -n "$poll" ]] || usage
[[ -d "$dir" ]] || { echo "watch.sh: not a directory: $dir" >&2; exit 2; }
case "$stall$poll$every" in *[!0-9]*) echo "watch.sh: seconds and polls must be whole numbers" >&2; exit 2 ;; esac
(( poll > 0 && every > 0 )) || { echo "watch.sh: the poll and the summary interval must be above 0" >&2; exit 2; }
dir="$(cd "$dir" && pwd -P)"
state="$(mktemp -d)"; trap 'rm -rf "$state"' EXIT

secs() { awk -F: '{ print $1 * 3600 + $2 * 60 + $3 }'; }        # HH:MM:SS to seconds of the day
linetime() {                                                     # the time a log line carries
    case "$1" in
        "=== "*) p="${1#=== }"; p="${p%% *}"; p="${p#*T}"; printf '%s\n' "${p%Z}" ;;   # a record: === <date>T<time>Z ...
        *) printf '%s\n' "${1%% *}" ;;                                            # an output line: <time> ...
    esac
}
groupcpu() {                                                     # CPU seconds used by a process group so far
    ps -axo pgid=,time= 2>/dev/null | awk -v g="$1" '
        $1 == g { n = split($2, a, ":"); s = 0
                   if (n == 2) s = a[1] * 60 + a[2]
                   else if (n == 3) s = a[1] * 3600 + a[2] * 60 + a[3]
                   else if (n == 4) s = (a[1] * 24 + a[2]) * 3600 + a[3] * 60 + a[4]
                   t += s }
        END { printf "%d", t }'
}

n=0
while :; do
    n=$(( n + 1 ))
    now=$(date -u +%H:%M:%S | secs)
    open=0; list=""
    for log in "$dir"/*.log; do
        [[ -f "$log" ]] || continue
        name="${log##*/}"; name="${name%.log}"
        last="$(tail -n 1 "$log")"
        [[ -n "$last" ]] || continue
        key="$state/$(printf '%s' "$name" | tr -c 'A-Za-z0-9._-' '_')"

        case "$last" in
            "=== "*EXIT*|"=== "*INTERRUPTED*)
                # One event per command: the key is the START record of the command that ended.
                sid="$(cat "$log.start" 2>/dev/null)"
                if [[ "$(cat "$key.ended" 2>/dev/null)" != "$sid" ]] && (( n == 1 )); then
                    printf '%s\n' "$sid" > "$key.ended"       # ended before the watch began: no replay
                    continue
                fi
                if [[ "$(cat "$key.ended" 2>/dev/null)" != "$sid" ]]; then
                    kind=EXIT
                    case "$last" in *INTERRUPTED*) kind=INTERRUPTED ;; esac
                    st="$(printf '%s\n' "$last" | sed -nE 's/.*status=([0-9]+).*/\1/p')"
                    el="$(printf '%s\n' "$last" | sed -nE 's/.*elapsed=([0-9]+)s.*/\1/p')"
                    td="$(printf '%s\n' "$last" | sed -nE 's/.*teardown=([0-9]+).*/\1/p')"
                    printf 'ENDED %s kind=%s status=%s elapsed=%ss%s\n' "$name" "$kind" "${st:-143}" "${el:-?}" "${td:+ teardown=$td}" || exit 0
                    printf '%s\n' "$sid" > "$key.ended"
                    # An e2e run holds an environment slot: its release is proven by teardown=0.
                    case "$name" in
                        *-e2e-*)
                            [[ "$td" == 0 ]] || printf 'SLOT %s unverified: the run ended without a confirmed release of its slot; run slot.sh down %s\n' "$name" "${name%%-e2e-*}" || exit 0
                        ;;
                    esac
                fi
                continue ;;
        esac

        # A running command. Its silence is the age of its last output line.
        case "$last" in
            "=== "*"HEARTBEAT no output for "*"s")
                h="${last##* for }"; h="${h%s}"
                silent=$(( h + now - $(linetime "$last" | secs) )) ;;
            *) silent=$(( now - $(linetime "$last" | secs) )) ;;
        esac
        if (( silent < 0 )); then
            # A line stamped up to two minutes after the poll began is skew, not another day.
            if (( silent > -120 )); then silent=0; else silent=$(( silent + 86400 )); fi   # the log crossed midnight
        fi
        pgid="$(cat "$log.pid" 2>/dev/null)"
        if [[ -n "$pgid" ]] && ! pgrep -g "$pgid" >/dev/null 2>&1; then
            # No process of the command is left and the log has no EXIT record: the logger was killed.
            if [[ ! -f "$key.lost" ]]; then
                printf 'LOST %s pgid=%s: no process of the command is left and no EXIT record was written; treat it as interrupted\n' "$name" "$pgid" || exit 0
                : > "$key.lost"
            fi
            continue
        fi
        rm -f "$key.lost"
        open=$(( open + 1 ))
        cpu="$(groupcpu "${pgid:-0}")"
        prev="$(cat "$key.cpu" 2>/dev/null)"
        printf '%s\n' "$cpu" > "$key.cpu"
        if (( silent >= stall )); then
            if [[ ! -f "$key.stalled" ]]; then
                cmd="$(sed -n 's/^=== cmd: //p' "$log" | tail -n 1)"
                delta="?"; [[ -n "$prev" ]] && delta=$(( cpu - prev ))
                printf 'STALL %s silent=%ss cpu=%ss pgid=%s cmd=%s\n' "$name" "$silent" "$delta" "${pgid:-?}" "$cmd" || exit 0
                : > "$key.stalled"
            fi
        else
            rm -f "$key.stalled"
        fi
        list="$list $name:${silent}s"
    done
    if (( n == 1 || n % every == 1 )); then printf 'RUNNING %s open:%s\n' "$open" "${list:- none}" || exit 0; fi   # a closed output ends the watch
    sleep "$poll"
done
