# Review store — design

Status: proposal. Not linked from [README.md](README.md) until it is accepted; no skill reads it yet.

The review skills keep every record of a run — findings, issues, decisions, links, oracles, statuses — as markdown in the work directory, and most of the scripts in `scripts/` parse that markdown back to check it, render it or act on it. This document proposes one structured store per run, written and read through one CLI, with full history of every change, and markdown that is generated from the store instead of written by hand.

**Scope.** This design covers the store the review and fix skills keep their records in, its two backends — a local file per run (the default) and the shared review hub (§3a) — and the commands that drive a run (§3b). The hub, one long-running service whose shared database holds shared runs and pushed copies of local runs, so they can be followed and acted on from a web page, is designed in [../../review-system/hub.md](../../review-system/hub.md). The system that runs reviews on a server — the GitHub watcher, the scheduler, Telegram, the specification changes a merged pull request still owes, and the analysis of review mistakes — is designed in [../../review-system/design.md](../../review-system/design.md). Neither is needed to run a skill: every skill still runs from a terminal with no server.

## 1. The problem

What the current runs show (two blind reruns of the same review):

| Problem | Seen in |
| --- | --- |
| **An issue label carries its severity, so re-rating makes it false.** | `fresh-4`: three of the four issues with the High prefix are rated Medium in the issues table. |
| **A label means a different issue in each run.** | The third High label is "Recovery installs config_json without Model" (Low) in `fresh-3` and "Cache bind can freeze an empty model" (High) in `fresh-4`. Blind reruns cannot be compared by id. |
| **Label families collide.** | `S1` is a spec source priority, a security-pass finding and a side effect, all in the same run. `F1` is a spec finding; `I1` an inventory row. |
| **The path from a role-pass finding to an issue is prose in one step file.** | `fresh-4`: the `from` column and "Merges without loss" in `04-verification.md` say which pass findings each issue came from. Nothing else reads it: the review keeps only a "Merged:" line in Flow, with no source, and a whole range of coverage findings is one row, "architect coverage". The pass labels are reused as the issue labels, so an issue label is the architect's local label with the architect's proposed severity. |
| **History is prose.** | Status changes live in `00-run.md` log lines ("revalidated open issues. Overstated: …"). The review shows only the current state. "When did this issue become Overstated, by whom, on what evidence" has no answer short of reading every file. |
| **Checks run after the fact, on regex-parsed markdown.** | `review_issues.py` reads the issues table by its header text and each status by the emoji in front of it. `pr-comments.py`, `spec-gate.py`, `status-colors.py`, `challenge.py`, `stored-writers.py` parse tables the same way. A format slip is found only when a checker runs, and the agent re-edits prose to satisfy it. |
| **Table formats drift.** | `spec-worktree.py` writes the `06-spec-changes.md` header with 11 columns and the separator with 12, so the table does not render on GitHub. |
| **One writer per file.** | `implement-fixes` forbids subagents to write the review because parallel edits of one markdown file collide; every status passes through the orchestrator. |
| **Reading costs context.** | To act on one issue an agent reads or greps a 55 KB `review.md` or a 58 KB `03-architect.md`. |

Several records are already JSON (`oracle.json`, `04-links.json`, `04-stored-values.json`, `04-challenge.json`, `08-pr-comments.json`, `spec-brief.json`, `09-closures.json`). The issues and decisions — the records everything else points at — are not.

## 2. Goals and non-goals

**Goals**

1. One record per entity, addressed by a stable id, read and written through a CLI that prints JSON or compact text.
2. Every change is an event: who (agent name or person), which step, when, why, on what evidence.
3. Provenance from role-pass finding → issue → decision → spec change → PR comment → fix commit, queryable in one command.
4. The rules the checkers enforce today are enforced when the record is written.
5. Issues can be matched across runs of the same change.
6. `review.md` and the other markdown views are generated, deterministically, and read as they do today.
7. Migration in phases; after each phase every skill still works.
8. Whoever drives a run — a person at a terminal, an agent, or the review system — uses the same commands: begin and end a step, pause at a step boundary, take a decision, answer a manual check, follow the events (§3b).

**Non-goals**

- **No required server.** Every command works on a local file, offline; that is the default. The shared backend (§3a) is optional and runs the same library, so a command means the same in both.
- **No orchestration.** Watching repositories, scheduling runs, the web page, Telegram, specification debt after a merge, and the analysis of review mistakes belong to the review system. The skills do not call it.
- Prose analysis stays markdown: batch notes, CHECKED grids, the Domain Context Profile, the spec audit's narrative. The store references those files by path.
- Git worktrees, scratch tests, logs and the spec worktree's commits stay on disk as they are.
- No two-way sync. A run is writable in one place at a time, a file or the hub; a pushed copy is read-only, and moving a run is explicit (§3a).

## 3. Shape

- **Library:** `review-core/store/` — Python 3.9+, standard library only (`sqlite3`, `json`, `argparse`). Schema, validation, the event reducer, renderers, importers.
- **CLI:** `review-core/scripts/review_store.py`, called `rs` below. Every skill calls it as `python3 .claude/skills/review-core/scripts/review_store.py …`.
- **Store:** local backend `<workdir>/review.db`, SQLite in WAL mode (`.review-work/` is already gitignored); or the shared backend, one run in the hub (§3a). `rs export` writes the whole run as JSON for inspection or archiving.
- **Addressing the store:** `--store <path|url>` or `REVIEW_STORE`: an absolute path, or the run's hub URL (`https://<hub>/runs/<run_uid>`) with `REVIEW_STORE_TOKEN`. Whoever starts the run sets them once, so a subagent in `change-wt/`, `mutation-wt/` or an `implement-fixes` worktree writes to the same run. A skill does not know which backend it writes to.
- **Who is writing:** `--actor` / `REVIEW_ACTOR` (the agent's name from README "Subagent names": `review architect`, `challenge issues`, `fix 7`, `parent`, `person:<name>`) and `--step` / `REVIEW_STEP` (`3`, `4ab`, `4c`, `4d`, `5`, `6`, `fixes`, `pr-comments`). The brief of every subagent sets both. An event without an actor is refused.
- **Concurrency:** each CLI call is one `BEGIN IMMEDIATE` transaction with a 10 s busy timeout. Parallel role passes, hunters and fix agents can write at once; SQLite serialises the writes. The hub does the same per run, with one transaction per command.
- **Long text:** prose fields (Flow, Fix, decision context, Mermaid) are passed as a JSON file or on stdin (`--file <path>` / `--file -`), never as shell arguments, so quoting never mangles them. Batch forms take a JSON array.

## 3a. Backends: local file and shared hub

The store has two backends behind the same library and CLI. This section is the store's side; the hub's database, API and pages are in [../../review-system/hub.md](../../review-system/hub.md).

| | Local file (default) | Shared backend (hub) |
| --- | --- | --- |
| `REVIEW_STORE` | an absolute path | the run's hub URL, with `REVIEW_STORE_TOKEN` |
| A command | one SQLite transaction on the file | one HTTPS request; the hub runs the same library function in one transaction and returns the same output and exit code |
| Followed and acted on from the web | after push (read-only), or after adopt | live |
| Needs the network | no | every command |
| Fits | sandboxed and blind runs, offline work | server runs, runs controlled from the web or Telegram, agents of one run on several hosts |

- **Same rules in both.** Validation, the reducer and the renderers are the library's in both backends, so a write refused in one is refused in the other. The CLI talks to the hub with the standard library's HTTP client; it has no database driver.
- **One writable copy.** A run is writable in one place at a time:
  - `rs init --store <url>` creates a shared run;
  - `rs hub push [--follow] [--files]` sends a local run to the hub as a read-only copy, and repeating it sends only what is new;
  - `rs hub adopt` makes a local run shared and marks the file as moved, so the CLI refuses to write the file and prints the URL;
  - `rs hub checkout <run_uid> <dir>` takes a shared run to a file, read-only on the hub until it is adopted back.
- **Order.** Every event carries a hash over the previous event's hash and itself (§4.1). The hub accepts a push only if it continues what it has, so a different file cannot push the same run.
- **Hub down, shared run.** The CLI retries for about 10 s, then exits 5 and the step stops. It never falls back to a local file. The skill resumes from its ledger once the hub is back. A run that must not stop on an outage uses the local backend.
- **Sandboxes.** An agent in shared mode must reach the hub. Where the sandbox does not allow it, or for a blind rerun that should stay isolated, use the local backend and push from outside the sandbox.
- **What a push shares.** A share level on `run`:
  - `full`: events and work-directory files;
  - `records`: events only;
  - `status`: state, step, counts and waiting items only.

  A run flagged private (an unpublished advisory, a private fork) starts local, at `status`.
- **Files.** Work-directory files stay on the host. In shared mode `rs step end` uploads the ones that changed; a push carries them at share level `full`.
- **Records that span runs** — matches between runs, corrections, specification debt after a merge, notes — are the hub's, not the run's (hub §6). They point at run records by `run_uid`, kind and id.
- **Runs that do not write the store yet** are tracked by `rs hub push --files`, from their work-directory files and ledger (hub §4).

## 3b. Run control

The commands every controller uses: a person at a terminal, an agent, the review system.

| Command | What it does |
| --- | --- |
| `rs run state` | `running`, `paused`, `stopping`, `stopped`, `finished` or `failed`, with the step, the actor who set it, and the reason |
| `rs run pause` / `resume` / `stop` | sets the state; actor and reason required |
| `rs step begin <step>` | called by the skill before each step of `00-run.md`; refused (exit 4) while the run is paused or stopping, so the skill stops at a step boundary and the ledger says where |
| `rs step end <step> --status complete\|partial` | called by the skill after the step's gate passed |
| `rs decision take <id> --option <n>` | a person's take (`--actor person:<name>`), the same event `resolve` writes |
| `rs check answer <id> --data kept\|not-kept --source …` | a person's answer to a manual check, with the issues it closes or re-rates |
| `rs events [--since <seq>] [--follow] [--kind …]` | the event feed, for the web page, a notifier and a terminal |
| `rs waiting` | what waits for a person: `needs-human` decisions, open manual checks, a specification gate that stopped, a stalled agent, a finished review not yet published |

Pause never cuts a step in the middle. A long step — the role passes, the hunters, the fixes — checks `rs run state` between batches and stops after the batch it is in. A subagent of a paused run finishes its batch, writes it, and returns. `resume <workdir>` continues from the first step that has no `step end`.

On a shared run, a person's action from the hub pages or the review system — pause, resume, stop, a decision, a manual check answer, an override — is one of these same commands, run by the hub with the person as actor. It is validated like any other write. A local run cannot be acted on from the hub until it is adopted.

## 4. Data model

### 4.1 Events are the record; tables are the current state

```sql
CREATE TABLE meta     (key TEXT PRIMARY KEY, value TEXT);      -- schema_version, run_uid, run fields,
                                                               -- hub url, run token, pushed seq, moved_to
CREATE TABLE events   (
  seq      INTEGER PRIMARY KEY,
  at       TEXT NOT NULL,          -- ISO 8601 with offset
  actor    TEXT NOT NULL,          -- 'parent', 'review architect', 'fix 7', 'person:alex'
  step     TEXT,                   -- '3', '4d', '5', 'fixes', 'pr-comments'
  kind     TEXT NOT NULL,          -- entity kind
  id       TEXT NOT NULL,          -- entity id
  type     TEXT NOT NULL,          -- 'created', 'set', 'status', 'severity', 'merged', 'ref', ...
  data     TEXT NOT NULL,          -- JSON: the change (old and new values for 'set')
  reason   TEXT,
  evidence TEXT,                   -- JSON list of evidence refs (§4.5)
  hash     TEXT NOT NULL           -- sha256(previous event's hash || canonical JSON of this event)
);
CREATE TABLE entities (kind TEXT, id TEXT, data TEXT NOT NULL, status TEXT, severity TEXT,
                       label TEXT, updated_seq INTEGER, PRIMARY KEY (kind, id));
CREATE TABLE edges    (src_kind TEXT, src_id TEXT, rel TEXT, dst_kind TEXT, dst_id TEXT,
                       data TEXT, seq INTEGER);           -- relations, for trace and queries
CREATE TABLE counters (kind TEXT PRIMARY KEY, next INTEGER NOT NULL);
```

Every write appends its event and updates `entities` and `edges` in the same transaction, through one reducer. `rs rebuild` replays the events into fresh tables and compares, so the current state can always be re-derived. `status` and `severity` are columns only so that `list` can filter without reading JSON.

### 4.2 Entities

Phase 1 needs the first seven; the rest come with their phase (§9).

| Kind | Id | What it holds | Replaces |
| --- | --- | --- | --- |
| `run` | — (one per run) | `run_uid`, parent run, target, base and head sha, skill, flags, problem scope, **skills hash** (§7), **state** (§3b), private flag, share level (§3a) | header and ledger of `00-run.md` |
| `rule` | `R<n>` | level, source anchor, statement, kind, source priority, basis, loci `[{site, tag, delegates_to}]` | `01-rules.md` |
| `finding` | `F<n>` | a role-pass candidate in the shared finding format; `role`, `pass` (agent name), `local_label` (what the agent called it); status `candidate` → `kept` / `rejected` / `merged` | issue sections of `03-*.md` |
| `issue` | `<n>`, label `<severity letter><n>` (§5) | the review issue: every field of the template's issue section, `sources` (finding ids), `oracle`, `barrier`, `reach`, `fix_cost`, `fingerprint` | issues block of `review.md`, rows of `04-verification.md` |
| `decision` | `D<n>`; `R-D<n>` from a refindings run | question, options with their notes (relations per rule and per other decision), verdict (`result`, `failed`, `why`, `evidence`, `amendments`), status, taken option, taken by | `05-decisions.md`, Decisions block |
| `experiment` | `E<n>` | issue ids, hypothesis, command, outcome, observed, kind (`edge`, `pin`, `ordering`), mutation | `04-experiments.md` |
| `link` | edge only | `closes`, `partly closes`, `independent`, `conflicts`, with `why` | `04-links.json` |
| `challenge` | `<issue>/<round>` | the five answers, result, reason, evidence, `needs_person` | `04-challenge.json` |
| `stored_record`, `manual_check` | `W<n>`, `MC<n>` | writers, per-build results, the person's answer | `04-stored-values.json` |
| `spec_change` | `SD<n>` | from, file, section, relation, basis, auto-approvable, status, commit, depends, decided; what happened to it after a merge is the hub's (§3a) | `06-spec-changes.md` (git stays in `spec-worktree.py`) |
| `fix_unit`, `refinding` | `fix <n>`, `RF<n>` | branch, worktree, attempts, verifier and recheck verdicts, commit | `07-fixes/`, refindings file |

Spec-audit tables (sources, inventory, divergence, side effects, alternatives, gate) stay in markdown until phase 3; they have their own scripts and no cross-step consumers beyond the brief.

### 4.3 The issue record

```json
{
  "id": 7,
  "label": "L7",
  "title": "Snapshot codec copies a field on write and read independently",
  "severity": "Low",
  "severity_proposal": "Medium",
  "role": "Architect",
  "kind": "Reuse",
  "when": {"live": false, "precondition": "next edit to either copy"},
  "status": "Open",
  "where": [
    {"file": "pkg/codec.go", "symbol": "Encode", "part": "writer", "tag": "independent"},
    {"file": "pkg/codec.go", "symbol": "Decode", "part": "reader", "tag": "independent"}
  ],
  "rules": {"breaks": ["R4"], "touches": ["R4", "R6"]},
  "reach": "…", "fix_cost": "…", "affects": "…",
  "flow": ["…", "…"],
  "fix": ["…", "…"],
  "trade_offs": "…",
  "barrier": {"differ": false, "apart": "none", "source": null, "caught": "no", "tests": []},
  "oracle": {
    "kind": "pin",
    "input": "…", "assertion": "…", "observed": "…", "after": "…",
    "experiment": "E4",
    "dir": "tests/issue-7/",
    "run": {"cwd": "pkg", "command": "<the project's test runner> -run '^TestRoundTrip$'",
            "files": {"roundtrip_test.go": "pkg/roundtrip_test.go"},
            "expect_run": "--- (PASS|FAIL): TestRoundTrip", "expect_fail": null}
  },
  "decisions": ["D9"],
  "sources": ["F12", "F31"],
  "refs": [{"type": "pr-comment", "url": "https://github.com/…#discussion_r…", "state": "posted"}],
  "fingerprint": ["pkg/codec.go::Decode", "pkg/codec.go::Encode", "design.md#framing"]
}
```

Fields that are prose (`reach`, `affects`, `flow`, `fix`, `trade_offs`) are markdown strings, rendered verbatim. Fields that a check or another step reads (`where`, `rules`, `when`, `barrier`, `oracle`, `decisions`) are structured, so nothing has to parse them out of a sentence.

### 4.4 Relations (`edges`)

`issue --from--> finding`, `issue --decided_by--> decision`, `issue --breaks|touches--> rule`, `issue --closes|partly_closes|independent|conflicts--> issue`, `issue --merged_into--> issue`, `issue --proved_by--> experiment`, `decision --edits--> spec_change`, `decision --conflicts|pre_empts--> decision`, `fix_unit --fixes--> issue`, `issue --ref--> external` (PR comment, commit, branch). `rs trace <id>` walks them in both directions; on a shared or pushed run it also lists the hub's records that point at the entity (matches, corrections, notes).

### 4.5 Evidence refs

Every status, severity and verdict event carries at least one, of the types the modules already require:

| Type | Fields | Required by |
| --- | --- | --- |
| `source` | `at` (`file::symbol`), `says` | challenge `guarded`, `cannot-happen`; barrier source |
| `run` | `command`, `ran`, `failed`, `log`, `commit` | challenge `covered`; closure runs; oracle runs |
| `experiment` | `id` | C7; oracle |
| `rule` | `id` | C1–C4; `excluded` |
| `stored` | `record`, `result` | oracle §2a |
| `person` | `who`, `looked_at`, `answer` | manual checks; human takes |
| `commit` | `sha`, `branch` | `Done`, `closed by` |
| `comment` | `url` | PR comments |

## 5. Ids

**Issues:** the identity is a number, assigned once, never reused. The label is the current severity's letter plus that number: issue 3 is `H3` while it is High and `M3` once it is re-rated Medium. Every command accepts `3`, `H3` or `M3`; a stale letter resolves and says so (`issue 3 is now Medium: M3`). The label therefore never lies, the number never changes, and the familiar look stays.

Numbers are assigned when the parent promotes findings to issues in Step 4ab, as a batch, in order of proposed severity and then pass order — so a fresh review still reads `C1, H2, H3, M4, …`. Issues added later take the next number. The cost: numbers in one band stop being contiguous after a re-rating, and a range such as "L5–L18" is written as a list or a filter.

Scratch proofs live in `tests/issue-<n>/`; the store records the path, so no script derives it from a label.

**Other kinds** keep their prefixes (`R`, `D`, `E`, `SD`, `W`, `MC`, `RF`, `R-D`). Role-pass findings get `F<n>` from the store; what the agent called the finding is kept as `local_label`. The spec audit's spec findings move from `F` to `SF` in phase 3, and the security pass's local `S<n>` labels stop being ids at all. The store refuses an id outside its kind's prefix.

The rule in `no-review-ids-in-code` is unchanged: none of these ids goes into code, tests, logs or shipped documents.

## 6. Validation when writing

A write that breaks an invariant is refused with one line per problem, and nothing is stored. These are today's post-hoc checks, moved to the write:

| Invariant | Today in |
| --- | --- |
| An `Open` issue's first Fix step asks for a change | `review_issues.py` |
| A reuse issue has a complete `barrier`, and its status is the one the barrier table gives | `review_issues.py` |
| Status is one of the shared statuses; transitions follow report.md §3 (`Done` needs a commit and an Actual; `Overstated` needs a reason; `Done (merged into n)` needs a kept target) | `status-colors.py`, report.md |
| The oracle is complete for its kind (`negative`: input, assertion, observed, `expect_run`, `expect_fail`) | `issue-closure.py check`, oracle.md §3–4 |
| A High or Critical issue is not closed by the challenge without `person:` | `challenge.py check` |
| A Build-only stored value is not rated High | `stored-writers.py check` |
| Every referenced rule, decision, experiment and issue exists | `merge-review.py` anchors |
| A decision has option notes for every option before it has a verdict | decision-gate.md §5 |

Completeness across a step (every open issue challenged, every related pair linked, every proposed experiment has an outcome) stays a gate the parent runs: `rs check <step>`, exit 0 or one line per gap — what `grid-check.py`, `challenge.py check`, `issue-closure.py check` do now.

There is no `--force`. A person can override with an `override` event (`--actor person:<name>`, a reason required), which every view shows.

## 7. Traceability

- `rs history <id>` — the issue's events in order: created from which findings, by which pass; each field change with old and new value; each severity and status change with reason, actor, step and evidence; comments posted and deleted; fix started, merged, rechecked.
- `rs trace <id>` — the relation graph around it: findings → issue → decisions → spec changes; links to other issues; PR comments; fix unit, branch and commit.
- **Every finding has an outcome:** it is `candidate` until the parent promotes it, merges it into an issue or rejects it with a reason. `rs check 4ab` fails while one is still `candidate`. This replaces the `from` column of `04-verification.md` with an edge each later step can query.
- **Cross-run matching.** `rs compare <workdir-a> <workdir-b>` matches issues by `fingerprint` — the sorted `file::symbol` set of `where` plus the source anchors (not the ids) of the rules it breaks — with Jaccard similarity, and prints matched, partly matched, and unmatched issues on each side with their severity and status. Matches a person confirms are recorded in the hub when both runs are on it, otherwise in both stores (`match` events), so later comparisons start from them.
- **Skills version per run.** `run.skills_hash` is the content hash of `.claude/skills/` at `init`, with the list of changed files against the previous run's hash. A difference between two blind runs can then be put next to the skill change that came between them.
- **Corrections** — a later statement that the review got something wrong or missed it, classed as a skill rule, a specification gap, an agent misread, or not a mistake — are hub records (hub §6), because most arrive after the run ended and are compared across skills versions. `rs hub corrections [--class …] [--skills-hash …]` reads them; the run's file is not changed.

## 8. Views

`rs render <view>` writes markdown or JSON from the store. Same store, same bytes.

| View | Output | Replaces |
| --- | --- | --- |
| `review` | `review.md` from the template, status markers derived, anchors computed | hand assembly in chunks, `merge-review.py`, `status-colors.py` |
| `oracles` | `tests/issue-<n>/oracle.json` | hand-written `oracle.json` |
| `links` | `04-links.json` | hand-written JSON |
| `challenge` | `04-challenge.json` | `challenge.py init` |
| `pr-comments` | `08-pr-comments.json` | hand-written JSON |
| `decisions` | `05-decisions.md` with the matrices | hand-written matrices |
| `spec-changes` | `06-spec-changes.md` | `spec-worktree.py` ledger writing |

The JSON views keep the shapes the existing scripts read, so each script can keep working unchanged until it is switched to the store.

**Hand edits.** A generated file starts with a line saying it is generated and which command changes it. `render` records the hash of what it wrote and refuses to overwrite a file that changed since, printing the diff; the edit is then made through the CLI (`rs decision take D3 --option 1 --actor person:<name>`), or `rs import-edits review.md` applies the changed status, severity and decision cells it can read (phase 2). A hand edit is never silently lost.

Prose a person or agent writes for the review (method, decision context, cross-role chains) is a field of the entity it belongs to, or a markdown fragment file the template includes by path.

## 9. Migration

Each phase ends with every skill working.

**Phase 0 — store beside the markdown.** Schema, library, CLI, `history`, `trace`, `compare`, `export`, `rebuild`. Importers: `import review <review.md>` (reuses `review_issues.parse`, plus the Decisions table and `04-links.json`, `oracle.json`, `08-pr-comments.json`), `import pass <03-*.md>` (the shared finding format's bullet fields). No skill changes. *Exit:* `fresh-3` and `fresh-4` import; `render review` of the import matches the original modulo whitespace; `compare` lists their matches.

**Phase 1 — design review writes the store.** Role passes write findings with `rs finding add`; `03-*.md` keeps notes, grids and proposed experiments only. The parent promotes, links, records experiments and oracles, takes decisions through the CLI; Step 6 is `rs render review`. Compat views feed `issue-closure.py`, `challenge.py`, `pr-comments.py` unchanged. `review_issues.py`, `status-colors.py`, `merge-review.py` are retired for new runs. *Exit:* a full design review of a PR runs on the store; every step gate passes; the rendered review reads as today's.

**Phase 2 — later steps write the store.** `implement-fixes` writes statuses and Actual paragraphs through the CLI; the orchestrator stays the only merger of git branches, but no longer the only writer of statuses. `pr-comments.py`, `challenge.py`, `issue-closure.py` read and write the store directly; `import-edits`.

**Phase 3 — the rest.** `security-audit-review` hunters and verifiers; stored values and manual checks; the spec-change ledger (`spec-worktree.py` keeps the git work and writes rows through the library); the decision gate computes C1, C3 and C4 from the option notes in the store, leaving C2, C5, C6 and C7 as recorded judgments with evidence; the spec-audit tables.

**Shared backend — beside the phases.**

- With phase 0: `run_uid` and the event hash chain are in the schema from the start, the library's commands are callable through one dispatcher (which the hub reuses), and `rs hub push --files` tracks markdown runs.
- With phase 1:
  - the shared backend (`REVIEW_STORE` as a hub URL), `rs hub push|adopt|checkout`;
  - the run control commands of §3b, `rs events` and `rs waiting`;
  - the skill adds `rs step begin` and `end` around each step, and a state check between batches.

  *Exit:* a design review on the shared backend shows live on the hub, is paused from the browser between steps, is resumed, and has its decisions taken there; the same review on a local file behaves the same and can be pushed.

The plan and estimates for the store, the hub and the review system are in [../../review-system/plan.md](../../review-system/plan.md).

**Phase 4 — optional MCP wrapper** exposing the same commands as tools, for hosts where a tool call is cheaper than a shell call.

**Skill documents.** Where a module describes a markdown layout (review-template issue fields, decision-gate's artifact example, closure.md's `04-links.json` rows, oracle.md's `oracle.json`, challenge.md's row), it is replaced by the entity's fields and the CLI call. One reference, `review-core/store.md`, holds the schema and the commands; the modules link it.

## 10. Risks

| Risk | Mitigation |
| --- | --- |
| An agent writes markdown out of habit and skips the CLI | Briefs carry the exact commands; `rs check <step>` gates every step, as the checkers do now |
| Many small calls per finding cost turns | Batch forms with a JSON array; one call per pass for findings |
| The schema is too strict for a skill's own fields | An `extra` object per entity, validated by the skill that owns it; schema version and migrations in the library |
| SQLite is not readable in an editor | `rs show`, `rs export`; the rendered views |
| A half-migrated run mixes sources of truth | `run.store_phase` says which records live in the store; a script refuses to read a markdown record the store owns |
| Sandboxed subagents cannot write | The store is inside the workspace; WAL files sit beside it; all paths absolute |
| The hub is down mid-run | A shared run stops at the step and resumes from the ledger; a local run is not affected and pushes later |
| A sandboxed agent cannot reach the hub | The run uses the local backend and is pushed from outside the sandbox |
| A copy of a run's file is pushed as the same run | The hash chain refuses it |
| An agent keeps writing a file after the run was adopted | The CLI refuses, with the run's URL |
| Private runs on a shared hub | Local backend and share level `status` by default, run tokens scoped to one run, repository access on the hub (hub §12) |

## 11. Open questions

1. **Issue ids.** Number with a live severity letter (§5, recommended), neutral ids with severity shown beside them, or today's labels frozen at first render.
2. **Who writes findings.** Role-pass agents call `rs finding add` directly (recommended: parallel, recorded per actor) or write a findings JSON the parent imports.
3. **Default output.** Compact text for `show`/`list` with `--json` on request (recommended), or JSON by default.
4. **Cross-run index.** The hub holds matches for runs on it (recommended), with each run's store as the fallback for runs that never reach the hub; or a shared `.review-work/index.db`.
