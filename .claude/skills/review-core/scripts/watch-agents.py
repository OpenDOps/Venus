#!/usr/bin/env python3
"""watch-agents.py: monitor background review/fix subagents for API retry loops and idle stalls.

    watch-agents.py <manifest-file> [--max-retries N] [--idle-seconds S]
                                    [--poll-seconds P] [--summary-every K] [--budget-seconds B]
                                    [--once] [--no-exit-when-done]
    watch-agents.py --agent LABEL=AGENT_ID:OUTPUT_JSONL:ARTIFACT_PATH [...]

Manifest format (tab-separated, re-read on every poll so the parent can register
continuations or mark replaced agents without restarting the watcher):

    # label<TAB>agent_id<TAB>output_jsonl<TAB>artifact_path[<TAB>state]
    review security\ta7cee367\t/tmp/.../a7cee367.output\t/path/.../03-security.md

Optional 5th column `state`: `stopped` or `done` skips that row (kept for audit trail).

Events, one per line on stdout (flushed immediately for Monitor):
    STALL_RETRY label="..." agent=<id> retries=<k> since_progress=<s>s artifact=<state>(<bytes>B)
        The subagent's JSONL tail shows >= (max_retries + 1) consecutive `api-request`
        records with no intervening assistant/tool progress (API turn-timeout loop).
        Printed once per progress epoch (re-armed if the agent makes progress again).
    STALL_IDLE label="..." agent=<id> phase=<api_wait|tool_wait|starting|unknown> since_progress=<s>s artifact=<state>(<bytes>B)
        Neither the JSONL progress timestamp nor the artifact mtime moved for >= idle_seconds.
        Printed once per progress epoch. For `implement-fixes`, `phase=tool_wait` means a
        shell/test tool is running (defer to `watch.sh` for test stalls).
    COMPLETE label="..." agent=<id> artifact=<state>(<bytes>B)
        The artifact header reports `status: complete` (or the agent ended with a final
        assistant text response and no pending tool_use). Printed once per agent.
    OVER_BUDGET label="..." agent=<id> active=<s>s artifact=<state>(<bytes>B)
        With --budget-seconds: the agent has been awake that long since the watcher first
        saw it. Printed once per agent. The parent stops it.
    SLEPT seconds=<n>
        A poll came that much later than due: the machine slept. Sleep is left out of
        since_progress and of the budget, so a wake does not look like a stall.
    RUNNING open=<n> [<label>:<phase>:<since_progress>s:retries=<k> ...]
        Periodic heartbeat every `summary_every` polls (default 5).
    ALL_COMPLETE
        Every active row in the manifest is complete (exits 0 unless --no-exit-when-done).

Reads ONLY the tail of each JSONL file (never loads full transcripts and never prints
transcript content). Needs python3 (3.6+) and nothing else. macOS and Linux.
"""

import argparse
import datetime
import json
import os
import re
import sys
import time

TAIL_BYTES = 262144  # 256 KiB tail window is plenty to inspect recent JSONL records
HEADER_BYTES = 4096
SLEEP_SLACK = 60  # a poll this late means the machine slept: time.sleep pauses with it
STATUS_RE = re.compile(r"^\s*status:\s*([^\r\n]+)", re.M | re.I)


def parse_iso_ts(raw):
    """Parse an ISO-8601 UTC timestamp like 2026-12-11T20:14:03.061Z into unix seconds."""
    if not raw or not isinstance(raw, str):
        return None
    s = raw.strip()
    if s.endswith("Z"):
        s = s[:-1] + "+00:00"
    try:
        dt = datetime.datetime.fromisoformat(s)
        return dt.timestamp()
    except ValueError:
        pass
    # Fallback for Python 3.6 where fromisoformat is absent.
    for fmt in ("%Y-%m-%dT%H:%M:%S.%f+00:00", "%Y-%m-%dT%H:%M:%S+00:00"):
        try:
            dt = datetime.datetime.strptime(s, fmt).replace(tzinfo=datetime.timezone.utc)
            return dt.timestamp()
        except ValueError:
            continue
    return None


def inspect_artifact(path):
    """Return (status, size_bytes, mtime_epoch_or_None) for an artifact file."""
    if not path or not os.path.exists(path):
        return "missing", 0, None
    try:
        st = os.stat(path)
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            head = f.read(HEADER_BYTES)
        m = STATUS_RE.search(head)
        status = re.sub(r"\s+", "_", m.group(1).strip().lower()) if m else "present"
        return status, st.st_size, st.st_mtime
    except OSError:
        return "unreadable", 0, None


def inspect_jsonl_tail(path):
    """Inspect only the tail of a subagent JSONL log without reading full content into memory.

    Returns a dict:
      exists: bool
      mtime: float | None
      consecutive_api_requests: int  (trailing `type == "api-request"` count; retries = max(0, count - 1))
      last_progress_ts: float | None (timestamp of newest non-`api-request` record, or file mtime)
      last_record_ts: float | None
      phase: str ("starting" | "api_wait" | "tool_wait" | "finished" | "unknown")
      progress_epoch: str            (opaque token that changes whenever real progress occurs)
    """
    info = {
        "exists": False,
        "mtime": None,
        "consecutive_api_requests": 0,
        "last_progress_ts": None,
        "last_record_ts": None,
        "phase": "starting",
        "progress_epoch": "none",
    }
    if not path:
        return info
    real = os.path.realpath(path)
    if not os.path.exists(real):
        return info
    try:
        st = os.stat(real)
        info["exists"] = True
        info["mtime"] = st.st_mtime
        if st.st_size == 0:
            info["last_progress_ts"] = st.st_mtime
            return info
        with open(real, "rb") as f:
            if st.st_size > TAIL_BYTES:
                f.seek(st.st_size - TAIL_BYTES)
                f.readline()  # discard partial leading line
            chunk = f.read().decode("utf-8", errors="replace")
    except OSError:
        return info

    records = []
    for line in chunk.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            records.append(json.loads(line))
        except ValueError:
            continue

    if not records:
        info["last_progress_ts"] = st.st_mtime
        return info

    # Count trailing consecutive api-request records.
    consec_api = 0
    last_non_api = None
    last_non_api_idx = -1
    for i in range(len(records) - 1, -1, -1):
        rec = records[i]
        rtype = rec.get("type")
        if rtype == "api-request" and last_non_api is None:
            consec_api += 1
        elif rtype != "api-request":
            last_non_api = rec
            last_non_api_idx = i
            break

    info["consecutive_api_requests"] = consec_api
    info["last_record_ts"] = parse_iso_ts(records[-1].get("timestamp")) or st.st_mtime

    if last_non_api is not None:
        ts = parse_iso_ts(last_non_api.get("timestamp"))
        # Fallback if the record is an api-request-blob without a timestamp: use the first api-request ts after it.
        if ts is None and last_non_api_idx + 1 < len(records):
            ts = parse_iso_ts(records[last_non_api_idx + 1].get("timestamp"))
        info["last_progress_ts"] = ts or st.st_mtime
        info["progress_epoch"] = "%s:%s:%s" % (
            st.st_size if consec_api == 0 else "pre-api",
            last_non_api.get("type"),
            last_non_api.get("timestamp") or last_non_api_idx,
        )
        msg = last_non_api.get("message") or {}
        role = msg.get("role") or last_non_api.get("role") or last_non_api.get("type")
        content = msg.get("content")
        has_tool_use = False
        has_text = False
        if isinstance(content, list):
            for item in content:
                if isinstance(item, dict):
                    if item.get("type") == "tool_use":
                        has_tool_use = True
                    elif item.get("type") == "text" and item.get("text"):
                        has_text = True
        if last_non_api.get("type") == "turn_ended":
            info["phase"] = "finished"
        elif consec_api > 0:
            info["phase"] = "api_wait"
        elif role == "assistant" and has_tool_use:
            info["phase"] = "tool_wait"
        elif role == "assistant" and has_text and not has_tool_use:
            info["phase"] = "finished"
        elif role == "user":
            info["phase"] = "api_wait"
        else:
            info["phase"] = "unknown"
    else:
        # All records in the tail window are api-request.
        first_ts = parse_iso_ts(records[0].get("timestamp"))
        info["last_progress_ts"] = first_ts or st.st_mtime
        info["progress_epoch"] = "all-api:%s" % (records[0].get("timestamp") or "0")
        info["phase"] = "api_wait"

    return info


def load_manifest(path):
    """Read tab-separated agent rows from manifest file."""
    rows = []
    if not os.path.exists(path):
        return rows
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            parts = line.rstrip("\r\n").split("\t")
            if len(parts) < 4:
                continue
            state = parts[4].strip().lower() if len(parts) >= 5 else "active"
            rows.append({
                "label": parts[0].strip(),
                "agent": parts[1].strip(),
                "output": parts[2].strip(),
                "artifact": parts[3].strip(),
                "state": state or "active",
            })
    return rows


def parse_inline_agents(specs):
    rows = []
    for spec in specs:
        if "=" not in spec:
            raise ValueError("invalid --agent spec (expected LABEL=ID:OUTPUT:ARTIFACT): %s" % spec)
        label, rest = spec.split("=", 1)
        parts = rest.split(":", 2)
        if len(parts) != 3:
            raise ValueError("invalid --agent spec (expected LABEL=ID:OUTPUT:ARTIFACT): %s" % spec)
        rows.append({
            "label": label.strip(),
            "agent": parts[0].strip(),
            "output": parts[1].strip(),
            "artifact": parts[2].strip(),
            "state": "active",
        })
    return rows


def awake(start, now, sleeps):
    """Seconds between start and now, less the time the machine slept."""
    total = now - start
    for begin, end in sleeps:
        total -= max(0.0, min(end, now) - max(begin, start))
    return total


def emit(line):
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Watch background review/fix subagents for API retry loops and idle stalls."
    )
    parser.add_argument("manifest", nargs="?", help="Tab-separated manifest file (<workdir>/agents.watch)")
    parser.add_argument("--agent", action="append", default=[], help="Inline agent spec: LABEL=ID:OUTPUT:ARTIFACT")
    parser.add_argument("--max-retries", type=int, default=2,
                        help="Emit STALL_RETRY after this many consecutive API retries (default: 2 -> 3 consecutive api-request records)")
    parser.add_argument("--min-retry-seconds", type=int, default=240,
                        help="Minimum seconds without progress before STALL_RETRY fires, filtering fast transient backoff retries (default: 240)")
    parser.add_argument("--idle-seconds", type=int, default=420,
                        help="Emit STALL_IDLE after this many seconds without progress (default: 420)")
    parser.add_argument("--poll-seconds", type=int, default=30,
                        help="Polling interval in seconds (default: 30)")
    parser.add_argument("--summary-every", type=int, default=5,
                        help="Emit RUNNING summary every N polls (default: 5)")
    parser.add_argument("--budget-seconds", type=int, default=0,
                        help="Emit OVER_BUDGET once an agent has been awake this long since first seen (default: off)")
    parser.add_argument("--once", action="store_true", help="Poll once and exit")
    parser.add_argument("--no-exit-when-done", action="store_true",
                        help="Keep polling even after all active rows complete")
    args = parser.parse_args(argv)

    if not args.manifest and not args.agent:
        parser.error("provide a manifest file or at least one --agent spec")
    if args.max_retries < 1 or args.idle_seconds < 1 or args.poll_seconds < 1 or args.summary_every < 1:
        parser.error("numeric thresholds must be >= 1")

    inline_rows = parse_inline_agents(args.agent)
    seen_retry_epoch = {}   # agent_id -> progress_epoch already alerted for STALL_RETRY
    seen_idle_epoch = {}    # agent_id -> progress_epoch already alerted for STALL_IDLE
    seen_complete = set()   # agent_id already emitted COMPLETE
    seen_budget = set()     # agent_id already emitted OVER_BUDGET
    first_seen = {}         # agent_id -> wall time the watcher first saw it
    sleeps = []             # (start, end) wall-clock gaps while the machine slept
    started_at = time.time()
    last_poll = started_at

    poll_num = 0
    while True:
        poll_num += 1
        now = time.time()
        if now - last_poll > args.poll_seconds + SLEEP_SLACK:
            sleeps.append((last_poll + args.poll_seconds, now))
            emit("SLEPT seconds=%d" % (now - last_poll - args.poll_seconds))
        last_poll = now
        rows = load_manifest(args.manifest) if args.manifest else list(inline_rows)
        active_rows = [r for r in rows if r["state"] not in ("stopped", "done")]

        open_count = 0
        summaries = []

        for row in active_rows:
            label = row["label"]
            agent = row["agent"]
            art_status, art_size, art_mtime = inspect_artifact(row["artifact"])
            j = inspect_jsonl_tail(row["output"])

            is_complete = (art_status in ("complete", "passed", "failed", "blocked")) or (j["phase"] == "finished")
            if is_complete:
                if agent not in seen_complete:
                    emit('COMPLETE label="%s" agent=%s artifact=%s(%dB)' % (label, agent, art_status, art_size))
                    seen_complete.add(agent)
                continue

            open_count += 1
            retries = max(0, j["consecutive_api_requests"] - 1)
            progress_ts = j["last_progress_ts"] or started_at
            if art_mtime is not None and art_mtime > progress_ts:
                progress_ts = art_mtime
            since_progress = max(0, int(awake(progress_ts, now, sleeps)))
            epoch = "%s:%s" % (j["progress_epoch"], int(art_mtime) if art_mtime else 0)

            active = int(awake(first_seen.setdefault(agent, now), now, sleeps))
            if args.budget_seconds and active >= args.budget_seconds and agent not in seen_budget:
                emit('OVER_BUDGET label="%s" agent=%s active=%ds artifact=%s(%dB)'
                     % (label, agent, active, art_status, art_size))
                seen_budget.add(agent)

            if retries >= args.max_retries and since_progress >= args.min_retry_seconds:
                if seen_retry_epoch.get(agent) != epoch:
                    emit(
                        'STALL_RETRY label="%s" agent=%s retries=%d since_progress=%ds artifact=%s(%dB)'
                        % (label, agent, retries, since_progress, art_status, art_size)
                    )
                    seen_retry_epoch[agent] = epoch
            elif since_progress >= args.idle_seconds:
                if seen_idle_epoch.get(agent) != epoch:
                    emit(
                        'STALL_IDLE label="%s" agent=%s phase=%s since_progress=%ds artifact=%s(%dB)'
                        % (label, agent, j["phase"], since_progress, art_status, art_size)
                    )
                    seen_idle_epoch[agent] = epoch

            summaries.append("%s:%s:%ds:retries=%d" % (label.replace(" ", "-"), j["phase"], since_progress, retries))

        if active_rows and open_count == 0:
            emit("ALL_COMPLETE")
            if not args.no_exit_when_done:
                return 0
        elif poll_num == 1 or poll_num % args.summary_every == 1:
            emit("RUNNING open=%d %s" % (open_count, " ".join(summaries) if summaries else "none"))

        if args.once:
            return 0
        time.sleep(args.poll_seconds)


if __name__ == "__main__":
    sys.exit(main())
