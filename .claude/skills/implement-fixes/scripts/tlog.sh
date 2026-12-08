#!/usr/bin/env bash
# tlog.sh: run a command and stream its output into a log while it runs.
#
#   tlog.sh <logfile> [--heartbeat <seconds>] [--finally "<shell command>"] -- <command> [argument...]
#
# What the log holds, in order:
#   START               the UTC time, the working directory, the command, and RUNNING with its
#                       process-group id
#   output lines        each prefixed with its UTC time, written as it arrives
#   HEARTBEAT           one every <seconds> (default 60) in which the command printed nothing
#   TEARDOWN            the --finally command and its output, after the command has ended, however
#                       it ended (by itself, by a signal to its group, or through tlog)
#   EXIT                the command's exit status and the wall time, with teardown=<status> when a
#                       --finally command ran; INTERRUPTED when a signal stopped the command
# Nothing is held back: a reader can follow a test that is still running, and a silent command
# still shows that it is alive. The command runs in its own process group, whose id is also written
# to <logfile>.pid, so the whole group can be stopped at once: kill -TERM -- -$(cat <logfile>.pid).
# <logfile>.start keeps the START time of the last command, which tells a watcher which command the
# log is on.
# On SIGTERM or SIGINT tlog forwards the signal to the group, writes INTERRUPTED, runs --finally,
# and exits 143 or 130. Otherwise the exit status is the command's own, or the --finally command's
# when the command passed and the --finally command failed: a passed test whose slot was not
# released is not a finished run. The command never gets a terminal to wait on: its standard input
# is /dev/null, and PYTHONUNBUFFERED=1 is exported for it.
# Needs bash; perl gives the fast timestamper, without it a slower bash loop. macOS and Linux.
set -u

usage() { sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }

(( $# )) || usage
log="$1"; shift
hb=60
finally_cmd=""
while (( $# )); do
    case "$1" in
        --heartbeat) hb="${2:?--heartbeat needs a value}"; shift 2 ;;
        --finally) finally_cmd="${2:?--finally needs a command}"; shift 2 ;;
        -h|--help) usage ;;
        --) shift; break ;;
        *) break ;;
    esac
done
(( $# )) || usage
case "$hb" in ''|*[!0-9]*) echo "tlog.sh: --heartbeat wants a whole number of seconds" >&2; exit 2 ;; esac
(( hb > 0 )) || { echo "tlog.sh: --heartbeat must be above 0" >&2; exit 2; }
mkdir -p "$(dirname "$log")" || exit 2
log="$(cd "$(dirname "$log")" && pwd -P)/$(basename "$log")"
pidfile="$log.pid"

utc() { date -u +%H:%M:%S; }
stamp_now() { date -u +%FT%TZ; }
now() { date +%s; }
start=$(now)

# The timestamper: one line out per line in, each with its time; a heartbeat after <hb> idle seconds.
stamp_perl() {
    perl -e '
        my $hb = shift; $| = 1; my $idle = 0; my $buf = ""; my $rin = "";
        vec($rin, fileno(STDIN), 1) = 1;
        sub ts { my @t = gmtime; return sprintf("%02d:%02d:%02d", $t[2], $t[1], $t[0]); }
        sub iso { my @t = gmtime; return sprintf("%04d-%02d-%02dT%02d:%02d:%02dZ", $t[5] + 1900, $t[4] + 1, $t[3], $t[2], $t[1], $t[0]); }
        while (1) {
            my $r = $rin; my $n = select($r, undef, undef, $hb);
            if ($n) {
                my $k = sysread(STDIN, $buf, 65536, length $buf);
                if (defined $k && $k == 0) { print ts(), " ", $buf if length $buf; last; }
                next unless defined $k;
                while ($buf =~ s/^(.*?\n)//) { print ts(), " ", $1; $idle = 0; }
                next;
            }
            $idle += $hb; print "=== ", iso(), " HEARTBEAT no output for ", $idle, "s\n";
        }
    ' "$hb"
}

stamp_bash() {
    local line rc idle=0
    while :; do
        IFS= read -r -t "$hb" line; rc=$?
        if (( rc > 128 )); then
            idle=$(( idle + hb ))
            printf '=== %s HEARTBEAT no output for %ss\n' "$(stamp_now)" "$idle"
            continue
        fi
        (( rc == 0 )) || break
        printf '%s %s\n' "$(utc)" "$line"
        idle=0
    done
}

start_id="$(stamp_now)"
printf '=== %s START cwd=%s\n=== cmd: %s\n' "$start_id" "$PWD" "$*" >> "$log"
printf '%s\n' "$start_id" > "$log.start"      # tells a watcher which command the log is on
export PYTHONUNBUFFERED="${PYTHONUNBUFFERED:-1}"
stamp=stamp_perl
command -v perl >/dev/null 2>&1 || stamp=stamp_bash

# Job control gives the background job a process group of its own: the command, and nothing else.
# The job ends with the command's status; the EXIT record is written here, so it is written however
# the command ends: by itself, by a signal to its group, or through tlog.
set -m
(
    "$@" 2>&1 | "$stamp"
    exit "${PIPESTATUS[0]}"
) < /dev/null >> "$log" 2>&1 &
job=$!
printf '%s\n' "$job" > "$pidfile"
printf '=== %s RUNNING pgid=%s\n' "$(stamp_now)" "$job" >> "$log"

# The --finally command runs once the command's processes are gone, whatever ended them: it is
# what releases an environment slot when a test is interrupted. Its output goes into the log.
teardown() {
    teardown_status=""
    [[ -n "$finally_cmd" ]] || return 0
    printf '=== %s TEARDOWN %s\n' "$(stamp_now)" "$finally_cmd" >> "$log"
    bash -c "$finally_cmd" < /dev/null 2>&1 | "$stamp" >> "$log"
    teardown_status=${PIPESTATUS[0]}
}

# The EXIT record. A status of 128 or more means a signal ended the command: name it.
finish() {
    local rc="$1" note=""
    rm -f "$pidfile"
    teardown
    if (( rc >= 128 )); then note=" (signal $(( rc - 128 )))"; fi
    if [[ -n "$finally_cmd" ]]; then
        note="$note teardown=$teardown_status"
        if (( rc == 0 )) && [[ "$teardown_status" != 0 ]]; then rc="$teardown_status"; fi
    fi
    printf '=== %s EXIT status=%s elapsed=%ss%s\n' "$(stamp_now)" "$rc" "$(( $(now) - start ))" "$note" >> "$log"
    exit "$rc"
}

# A signal to tlog stops the whole group: TERM, then KILL for whatever ignores it after 15 seconds.
stop() {
    trap '' TERM INT HUP
    kill -TERM -- "-$job" 2>/dev/null
    printf '=== %s INTERRUPTED by SIG%s after %ss; the last lines above are what it was doing\n' \
        "$(stamp_now)" "$1" "$(( $(now) - start ))" >> "$log"
    local deadline=$(( $(now) + 15 ))
    while pgrep -g "$job" >/dev/null 2>&1 && (( $(now) < deadline )); do sleep 0.2; done
    if pgrep -g "$job" >/dev/null 2>&1; then
        kill -KILL -- "-$job" 2>/dev/null
        printf '=== %s KILLED: the command ignored SIGTERM for 15s\n' "$(stamp_now)" >> "$log"
        sleep 1
    fi
    finish "$2"
}
trap 'stop TERM 143' TERM
trap 'stop INT 130' INT

wait "$job"
finish "$?"
