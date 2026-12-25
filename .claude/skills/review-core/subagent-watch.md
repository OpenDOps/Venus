# Shared subagent watchdog and stall recovery

Used by every skill that spawns parallel background subagents — [design-code-review-v2](../design-code-review-v2/SKILL.md) (Step 3 role passes), [security-audit-review](../security-audit-review/SKILL.md) (Phase 2 hunters, Phase 3 verifiers), and [implement-fixes](../implement-fixes/SKILL.md) (Step 3 fix workers, beside its test watcher `watch.sh`).

## Why this exists

A subagent that loads many large files into context and then tries to write an entire 50–90 KB artifact in one turn can exceed the per-request API timeout (~180s). The harness retries the same oversized turn every ~183s without exiting, so `<task-notification>` never fires and the parent waits blindly until a human intervenes.

Two layers close this gap: **preventing oversized turns at the source** (§1) and **watching every spawned wave with `scripts/watch-agents.py` so the parent stops and continues a stalled agent automatically** (§2–§3).

---

## 1. Prevent 180s turn timeouts at the source

Every subagent brief must include these three constraints:

1. **Read-batch → write-batch cadence.** Never read every file in scope before writing the first byte of the artifact.
   - **Batch 1 (4–6 largest core files):** read in parallel, then immediately `Write` the artifact with `status: partial` and Batch 1's findings.
   - **Batches 2..k (6–8 files each):** read in parallel, then immediately `Edit` to append that batch's findings.
   - **Final turn(s):** `Edit` to append experiments / summary and the `## CHECKED` table (or coverage ledger), then flip `status: partial` → `status: complete`.
2. **Bounded write size.** Keep every single `Write` or `Edit` call to roughly **≤ 150 lines** (split large `CHECKED` tables across two `Edit` calls if needed) so no turn approaches the 180s timeout.
3. **Scoped reads on large multi-feature files.** In `02-context.md`, dedicated core files are marked *full read*; large multi-feature glue files (> 500 lines where only a narrow surface belongs to the reviewed target) list the exact relevant functions and line spans so subagents do not ingest thousands of unrelated lines.

Because every batch persists to disk under `status: partial`, an interrupted or stalled subagent loses at most its current batch — never the whole pass.

---

## 2. Manifest (`<workdir>/agents.watch`) and watcher (`scripts/watch-agents.py`)

When the parent spawns a wave of background subagents, it writes (or updates) `<workdir>/agents.watch` — one tab-separated line per spawned agent using the `agentId` and `output_file` returned by the `Agent` tool:

```text
# label<TAB>agent_id<TAB>output_jsonl<TAB>artifact_path[<TAB>state]
review architect	a99cee84	/tmp/.../a99cee84.output	<workdir>/03-architect.md	active
review security	a1c0f4dc	/tmp/.../a1c0f4dc.output	<workdir>/03-security.md	active
review performance	a799a921	/tmp/.../a799a921.output	<workdir>/03-performance.md	active
review ordering	a0b1c2d3	/tmp/.../a0b1c2d3.output	<workdir>/03-ordering.md	active
```

Immediately start **one** watcher via the `Monitor` tool:

```bash
python3 .claude/skills/review-core/scripts/watch-agents.py <workdir>/agents.watch \
  --max-retries 2 --idle-seconds 420 --poll-seconds 30
```

- `watch-agents.py` reads **only** the last 256 KiB of each agent's JSONL log (never full transcripts, never printing transcript content) plus the artifact file's `status:` header and mtime.
- It re-reads `agents.watch` on every poll: when the parent stops a wedged agent and spawns a continuation, it marks the old row `stopped` and appends the new row `active` — no watcher restart needed.
- It prints one line per event:
  - `STALL_RETRY label="..." agent=<id> retries=<k> since_progress=<s>s artifact=<state>(<bytes>B)` — emitted once per progress epoch when the JSONL tail shows `>= max_retries + 1` consecutive `api-request` records with no intervening assistant or tool progress.
  - `STALL_IDLE label="..." agent=<id> phase=<api_wait|tool_wait|starting|unknown> since_progress=<s>s artifact=<state>(<bytes>B)` — emitted once per progress epoch when neither JSONL progress nor artifact mtime moved for `idle_seconds`.
  - `COMPLETE label="..." agent=<id> artifact=<state>(<bytes>B)` — emitted once when the artifact flips to `status: complete` or the agent finishes.
  - `ALL_COMPLETE` — emitted when every active row is complete, exiting `0`.
  - `OVER_BUDGET label="..." agent=<id> active=<s>s` — with `--budget-seconds`, once an agent has been awake that long. The parent stops it; [challenge.md](challenge.md) §2 says what happens to its rows.
  - `SLEPT seconds=<n>` — the machine slept. Sleep counts neither toward `since_progress` nor toward the budget, so a wake is not a stall.
- A single agent with a time budget is watched too, not only a parallel wave.

---

## 3. Automatic recovery protocol (continue first, shard if missing)

The parent acts on every `STALL_RETRY` and `STALL_IDLE` event automatically without waiting for the user:

1. **Check `phase` on `STALL_IDLE` (relevant to `implement-fixes`):** if `phase=tool_wait`, the agent is waiting on a shell command (for example a long build or e2e suite) that `implement-fixes/scripts/watch.sh` already monitors — do **not** `TaskStop` the agent solely on `phase=tool_wait`; let `watch.sh` handle the test stall. `STALL_RETRY` always indicates a wedged LLM API turn regardless of skill.
2. **Stop the wedged agent:** call `TaskStop` on `<agent_id>`, and mark its row `stopped` in `<workdir>/agents.watch`.
3. **Inspect `<artifact_path>` to decide between continue vs. shard:**
   - **Artifact exists with `status: partial` (continue):** read the artifact to identify which batches, findings, or loci are already persisted. Spawn `<base-label> #<n>` (`review security #2`, `hunter injection #2`, `fix C2 #2`) briefed **only** with the remaining unread batches/loci and instructed to **append** to the existing artifact via `Edit` (never re-reading already-covered files, never overwriting completed findings).
   - **Artifact is `missing` (shard & retry):** the agent stalled before its first write. Halve the batch size (to 3–4 files per batch) or split the scope into two smaller parallel continuations (`<base-label> #<n>a`, `<base-label> #<n>b` writing separate temp sections or sequential `#<n>` with smaller batches), enforcing write-after-batch-1.
4. **Update tracking:** append the replacement row(s) to `<workdir>/agents.watch` and record a one-line note in `00-run.md`'s Log (`<date> stall <label> <agent_id> (<event>) -> continued as <label> #<n>`).
5. **Retry budget (`--agent-retries`, default `2`):** allow up to 2 automatic recoveries per logical role/unit. If a role still stalls after exhausting `--agent-retries`, leave its artifact `status: partial` (or mark `blocked`), record the exact cause in `00-run.md`, and surface it cleanly to the user.
