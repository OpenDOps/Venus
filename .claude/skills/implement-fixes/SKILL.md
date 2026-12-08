---
name: implement-fixes
description: Implements the fixes of a design-code-review review file for every issue whose decision is already taken (auto-takeable or taken by hand), on a schedule it computes first — it reads the lines each fix will touch, keeps only the real dependencies, and finds the earliest end for the available agents, e2e slots and machine, so the review's fix order only breaks ties and is never run as waves. Fixes start as soon as what they depend on is merged and a worker is free, each in its own git worktree and branch (--parallel agents, default 4), failing regression test first, every test run streamed to a live log that is watched for stalls, each e2e run in its own non-intersecting docker compose environment. The orchestrator alone merges, one fix at a time, alone writes the review file as the run goes (In progress, Testing, Done with an Actual paragraph, a measurement's numbers included), and alone writes every document — documentation-only issues are the last wave, after the last code fix. Use when asked to implement, apply, or land the fixes or the taken decisions of a review.
license: MIT OR Apache-2.0
compatibility: Needs git, file read/search/write/edit, and shell tools; bash 3.2 or newer with ps and awk for the scripts in scripts/ (the test logger, the watcher, the slot manager; perl optional); python3 for the scheduler (without it the same schedule is drawn by hand); docker and docker compose when e2e tests are needed, also by the slot manager; uses subagents for parallel fixes when available, otherwise runs the same plan sequentially.
metadata:
  version: "1.3"
---

# Implement fixes — a computed schedule, worktrees, parallel agents, isolated test environments

Read [reference.md](reference.md) first: how to read the review, find the real dependencies between the fixes and compute the schedule, set up worktrees, carve non-intersecting docker environments, decide when e2e is needed and when a measurement runs alone, brief an agent, log every test run as it happens and handle a stalled test, what each artifact holds, and how the review file is marked as the run goes on.

`$ARGUMENTS`: `<review-file>` `[--parallel N]` `[--only C1,H3,…]` `[--skip C2,…]` `[--tests auto|unit|e2e|all|none]` `[--stall 600]` `[--stall-retries 2]` `[--worktrees|--in-place]` `[--shared-target]` `[--merge|--no-merge]` `[--keep-worktrees]` `[--keep-env]` `[--allow-dirty]` `[--dry-run]` `[--yes]` `[--workdir <dir>]`. Defaults: `--parallel 4`, `--tests auto`, `--stall 600` (seconds a running test may print nothing before the parent looks), `--stall-retries 2` (instrumented re-runs of a stuck test before its fix is blocked), `--worktrees`, `--merge`.

## What gets implemented

Only issues whose decision is **already taken**: status `Open`, and every decision the issue's **Fix** follows has status `Taken` in the review (auto-takeable or taken by hand), for the whole issue or for the step. The fix text is the one written for the taken option. An issue whose decision is still open is never implemented and never guessed at: it is listed as *waiting for Dn* and skipped. An eligible fix that needs something outside the run (a workflow run or a machine the user provides) is *parked* with its reason and starts when it arrives.

**The order is a schedule, computed first.** The review's **Fix order** is the reviewer's sequence of waves; it is used as the tie-break between fixes that are ready at the same moment, never as the order of the run. A fix starts when the fixes it truly depends on are merged and a worker is free.

**Documentation is the last wave.** An issue whose Fix changes no executable code — documents, plan notes, decision records, READMEs, code comments and doc comments — and whose Test is none, a links check, or a check of each statement, is *documentation-only*. It is never briefed to an agent and never scheduled among the code fixes: it goes to the last wave of the run, where the orchestrator writes it itself, once every code fix is merged (step 6). Nor does a code unit edit a document: what its Fix wants written in one goes into its Results block, and the orchestrator writes it in that wave.

## Steps

### 0. Preflight

1. Parse the review: decisions (id, status, taken option), issues (id, status, severity, **Where** files and functions, **Fix**, **Test**, decision pointer), fix order. Load `.review-work/<review-stem>/` artifacts when present (`04-experiments.md` for reproducers, `05-decisions.md` for the taken option's note, `07-fixes/` for an earlier run of this skill: its artifacts and the statuses `In progress` and `Testing` of the review are the state the run resumes from).
2. Check the base: the current branch is the base, the branch the fixes are merged into. It must not be the repository's default branch; when it is, create `fix/<review-stem>` from it and say so. The working tree must be clean; with `--allow-dirty`, worktrees are cut from `HEAD` and the uncommitted changes are **not** in them — say so.
3. Check the tools: `git worktree` works; the project's unit test command is known (from the plan, CI config, `Makefile`, `justfile`, or a previous review's experiment commands); this skill's helper scripts run (`scripts/schedule.py --help`, `scripts/tlog.sh --help`, `scripts/watch.sh` and `scripts/slot.sh help` print their usage: python3, bash, ps, awk; perl optional); docker and docker compose are present **when** any selected fix needs e2e. Add `.worktrees/` to `.gitignore`.
4. Status markers: the review follows the shared template, whose statuses carry a color marker (🟢 finished, 🟡 in hand or waiting on a choice, 🔴 to do). When the review was written before them, run `review-core/scripts/status-colors.py <review-file>` once; a status is always read as the word after the marker.
5. Work directory: the review's `.review-work/<review-stem>/` (or `--workdir`); create `07-fixes/`, `07-fixes/logs/`, where every test run of this run is written as it happens, and `07-fixes/slots/`, where each e2e slot is described ([reference §10](reference.md#10-test-logging-and-stall-handling)).

### 1. Schedule

Build the plan before anything starts ([reference.md](reference.md) §1, §2) and write `07-fixes/00-plan.json`:

- **Units:** the eligible fixes, an issue each, a step of an issue where the review attributes its steps to different decisions, a group the review binds together; split a unit that is more than twice the median size; keep what an earlier run started; park what waits for the user.
- **Lines:** for every unit, the files and the lines its fix will change, read in the code.
- **Edges:** only the real ones — a stated prerequisite, a test that needs the other fix's code, a decision's order, hunks that overlap or touch (a chain). Same file or same function alone is **not** an edge: those fixes run in parallel worktrees and are rebased at merge. Each edge carries its reason in the plan.
- **The last wave:** documentation-only issues are units with `"docs": true`. The scheduler holds them behind every code unit and runs them one after another on the orchestrator's line, so the end time includes them. They get no worktree, no brief and no edge but that order.
- **Estimates and resources:** minutes per unit and phase (impl, unit, e2e, measure); workers (`--parallel`), slots (the most e2e phases at once), the machine alone for a measurement.
- **Run** `scripts/schedule.py 07-fixes/00-plan.json --out 07-fixes/00-plan.md`. Read the schedule: the end time against the review's order run as waves, the priority list, the idle time per worker, the chain that sets the end, the last wave. Improve the plan where a worker idles or one chain is the bottleneck: split, fold a tiny unit into the unit it waits for, or re-read the lines behind an edge.
- **Slots** are carved from the schedule, as many as the e2e phases that run at once ([reference §4](reference.md#4-environment-slots--non-intersecting-docker-environments)).
- Show the plan: the schedule, the width, the chains, the last wave, the parked units and what unparks each. With `--dry-run`, stop here.

### 2. Worktrees

A worktree is cut when its unit starts, from the base as it is then: `git worktree add .worktrees/<fix-id> -b fix/<review-stem>-<fix-id> <base>`; per-worktree build and dependency directories, seeded with a copy of the base's build directory where the file system copies without duplicating data, so parallel builds never block on one lock (reference §3). A chain does not share a directory: each of its units is cut after the previous one is merged. With `--in-place`, the units run one at a time on the base branch in the schedule's order — no worktrees, no parallelism.

### 3. Run — continuous, at most `--parallel` agents

The parent works by the priority list: whenever a worker is free, the first unit of the list whose predecessors are merged starts — its worktree is cut, its agent is briefed, the review marks it `In progress`. There are no waves: a unit does not wait for the fixes the review listed beside it. A merged, failed or unparked unit re-plans the rest ([reference §2.8](reference.md#2-the-schedule)).

One subagent per unit, briefed with the issue (Where, Affects, Flow, Fix, Test), the decision text and taken option it follows, the files and lines it may touch, the worktree path, the test commands, the environment slot when it has e2e tests, and the status protocol (reference §6). **It is spawned under its unit's name**: the Agent tool's `description` is `fix <id>` — `fix C2`, `fix M6`, `fix H3` — and nothing else, so the transcript rows, the task list and every completion notice read the same name as the artifacts, the logs and the slots; a later attempt on the same unit is `fix <id> #<n>`, a fresh verifier `verify <id>` (reference §6). The agent: writes `07-fixes/<fix-id>.md` with `status: in progress`; writes the failing regression test first and records the failure; makes the smallest change that passes it; sets `status: testing` the moment the change is written and its first test run after it starts — the parent marks the review `Testing` at its next poll; runs the unit tests of the touched modules; runs the e2e tests in its slot when the fix needs them; commits on its branch with the repository's commit conventions; ends its artifact with `passed` / `failed` / `blocked`, the diff summary, the test commands and output, the commit sha, and a **Results** block — the tests added and, for a measurement, the numbers themselves (a table with the command, the machine, the toolchain and the date). **The review file is read-only for an agent:** it reads its issue and the decision it follows there and writes nothing into it, no status and no note; the parent writes every status and every result of the review from the artifacts, so agents working in parallel never conflict in that file. The parent never holds a fix result only in conversation memory.

**Measurements** run alone, in a window the parent announces (reference §5): agents finish the test command that runs and start no other test or build until the window is over.

**Test logging.** Every test command, by an agent or by the parent, runs through `scripts/tlog.sh <07-fixes/logs>/<fix-id>-<kind>-<n>.log -- <command>`: its output is written to the log line by line **while it runs**, a heartbeat is written while it is silent, and the harness's own capture is turned off (`cargo test -- --nocapture`, `pytest -sv`, `go test -v`), so the log always shows what is running and what has finished. No test's output is parked in a buffer, in a variable, or in a file that is read only at the end, and no agent waits for a test with a bare `sleep` (reference §10.1). An e2e run holds its slot for exactly one command, and that command's teardown releases it: the command is `tlog.sh <log> --finally "slot.sh --slots <07-fixes/slots> down <fix-id>" -- sh -c 'slot.sh … up <fix-id> && slot.sh … ready <fix-id> && slot.sh … logs <fix-id> <services log> && <e2e command>'`. The slot is therefore freed when the run ends, however it ends — by the test, by an interrupt, by a signal to the logger — and the EXIT record carries `teardown=0` when the release is verified (reference §10.5).

**Watch.** One watcher for the whole run, in the background: the parent runs `scripts/watch.sh 07-fixes/logs <stall-seconds> 60` and acts on every `STALL` at once, following the stall procedure of reference §10.3: read the log and look for the cause; found — fix it and restart that test; not found — prove from the log and the process that the test is really stuck, interrupt it, and re-run it with more logging, one step more each time, up to `--stall-retries`; record every stall under `Stalls` in `07-fixes/<fix-id>.md`. On `SLOT` and `LOST`, and after any interrupt, the parent releases the slot first (`slot.sh … down <fix-id>`, safe to repeat) and only then re-runs. The parent never learns of a hang only when an agent returns.

### 4. Verify

For each returned unit, the parent re-runs the regression test and the touched modules' unit tests in the worktree, through `scripts/tlog.sh` into `07-fixes/logs/<fix-id>-verify-<n>.log` while the watcher still runs, checks the diff scope (only the briefed files plus tests; a document in the diff is sent back with the line for its Results block, because documents are written in the last wave), runs the project's formatting and lint checks, and reads the diff. A fix whose regression test did not fail before the change is sent back: the test proves nothing. A temporary trace print of the stall procedure that survived into the commit is sent back too.

### 5. Integrate

**The orchestrator merges; nobody else does, and one fix at a time.** A subagent commits on its own branch, in its own worktree, and never merges, never rebases onto the base, never checks the base out and never pushes. Merging is sequential: each verified unit waits its turn, is rebased onto the base as it is *then*, and is merged by the parent before the next one is touched. Two merges never run at once — not in two agents, not in two commands of the parent — because two writers on one base branch would rebase onto the same commit, and the second would conflict or overwrite. A conflict is therefore always met by one writer, one fix at a time ([reference §8](reference.md#8-integration)).

For each unit in turn, as soon as it is verified and the integrator is free: rebase the branch onto the base, merge (or fast-forward), re-run the unit's regression test and its touched modules' unit tests on the base (`<fix-id>-merge-<n>.log`, under the same watch: a suite that stalls gets the same procedure as an agent's test); remove the worktree and the branch unless `--keep-worktrees`; then record the unit (step 7) and re-plan (step 1's scheduler, with the units that remain). Run the e2e suite once, in a slot, after the last unit that changed an integration path. A conflict stops that unit's integration: the branch is kept, the conflict is reported, and the next unit continues. `--no-merge` keeps every passing branch for review instead. Never merge into the default branch, never force-push, never delete a branch with unmerged work. At the end of the run `scripts/slot.sh --slots 07-fixes/slots sweep` must end with every slot free.

### 6. Document — the last wave

When the last code unit is merged, the orchestrator writes every document change of the run itself, on one branch (`fix/<review-stem>-docs`), one commit per issue, in the review's order ([reference §12](reference.md#12-the-last-wave-the-documentation)):

- every documentation-only issue;
- every record a code or measurement unit's Fix named, from that unit's Results block — a measurement's numbers into the phase note or benchmark note it names;
- the doc comments and code comments that are themselves a fix.

No subagent edits a document, so documents never conflict and always describe the code as merged. For each: mark the issue `In progress`, write the change, check every link and every statement against the merged code, run the project's document checks, commit. Merge the branch once — the orchestrator is the only merger — then record its issues (step 7). Document lines that belong to decisions, not to issues, stay with `spec-sync`.

### 7. Record

**One writer of the review file: the orchestrator.** Every status, every note and every result in the review is written by the parent, from the agents' artifacts. A subagent only reads the review — its own issue and the decision it follows — and reports in `07-fixes/<fix-id>.md`; agents working in parallel therefore never conflict in that file, as they never conflict on the base (step 5). The parent marks each unit in the review as it goes, with the template's markers ([reference §11](reference.md#11-the-review-file-one-writer-statuses-results)): `🟡 In progress` when its agent starts, `🟡 Testing` when its tests run, and after the merge `🟢 Done` with an `**Actual:**` paragraph that carries what the issue asked for:

- a code fix: the functions changed, the tests added and the failure each gave before the change, the commit, the tests run after the merge, the stalls if any;
- **an issue that was an absent measurement: the tests and the measurement results themselves** — the numbers in a table, with the command that produced them, the machine, the toolchain and the date — written into the issue's section as into the record the fix names; what could not be measured, with the reason. Such an issue is `Done` only when its numbers are in the review;
- a documentation fix: the files and sections changed, the links and statements checked.

A unit that cannot finish goes back to `🔴 Open` with a note or to `🟡 Blocked`. Each edit re-reads the file, changes only that issue's cells and lines, and leaves the Decisions block and every other issue as they were. Update `00-run.md` and write `07-fixes/99-integration.md` as units merge, the last wave included. After each edit, `review-core/scripts/status-colors.py <review-file> --check` must pass: the two tables of the review read at a glance, green for finished, yellow for in hand or waiting on a choice, red for to do. Document lines that belong to decisions, not to issues, stay with the `spec-sync` skill.

### 8. Report

The schedule as planned and as it ran: the planned end against the wave baseline, the real end, the width reached. Per unit: status, branch, commit, tests run (unit / e2e / measure, slot), stalls (the signal, the cause or the evidence, the action, the logging added), conflicts. Then the last wave: each document written, by issue, with the checks it passed. Then the parked units and what unparks each, the skipped ones and the decision each waits for, the failed or blocked ones with the reason, the merged commits on the base, the worktrees left behind (if any), the slots (all free, or what is left of each and the command to tear it down), where the logs are, and the next command (`spec-sync <review-file>` to land the documents of the decisions, or what the run waits for).

## Rules

- Never implement a fix whose decision is open, and never choose an option: list it as waiting.
- The schedule comes from the code, not from the review's order: an edge needs a reason read in the lines; same file and same function alone never order two fixes.
- One unit, one branch, one commit per issue (the regression test in the same commit); the test stays in the repository.
- The failing test comes first; a test that passes before the change is not a regression test.
- The smallest diff that implements the taken option: no formatting sweeps, no unrelated refactors, no document edits — documents are written by the orchestrator in the last wave, and the lines that belong to decisions by `spec-sync`.
- Documentation is the last wave, written by the orchestrator: an issue that needs only documentation is never given to an agent and starts only when the last code fix is merged; a subagent changes code and tests only.
- Parallel agents never share a worktree, a target directory, or an environment slot; a slot's ports, names, volumes, and networks are verified non-intersecting before an e2e run.
- Every spawned agent is labelled with its unit: `fix <id>`, `fix <id> #<n>` for a later attempt, `verify <id>` for a verifier — never a generic label, and never the Agent tool's `name` parameter or its `isolation`: `name` exists only with agent teams on, and there it turns the worker into a teammate in the main checkout, while `isolation` cuts a worktree from the default branch; the worker's worktree is the one step 2 cut, and a running agent is reached by the id the spawn returned (reference §6).
- The orchestrator (the parent) is the only writer of the base branch and of the review file. A subagent commits on its own branch and never merges, rebases onto the base, or pushes. Merges are sequential — one fix at a time, each rebased onto the base as it is then — so that no two fixes are merged concurrently, no conflict is created by parallel merges, and each conflict is met by one writer.
- A subagent never writes to the review file, not even a note or a result: it reads its issue there and reports in its artifact. The parent writes every status, every note and every result, an absent measurement's numbers included, so that agents working in parallel never conflict in the review. The parent re-reads the review file before each edit and touches only the lines of that issue.
- Every test run is logged as it runs, through `scripts/tlog.sh`, with the harness's capture off; the parent watches the logs while agents work and never learns of a hang only when an agent returns.
- A stalled test is never stopped on a suspicion: first the log, then the process (no output and no CPU time), then the interrupt; a cause that is found is fixed and the test restarted; one that is not is hunted with one more logging step per re-run; every interrupt and every added step is recorded.
- Logging added to find a stall is temporary: trace prints come out before the commit. A timeout or a guard that the fix itself needs stays and is justified in the artifact.
- A slot is held by exactly one e2e command and released by that command's teardown, whatever ends it. After an interrupt, a stopped agent, a `SLOT` or `LOST` event and at the end of the run, the parent runs `slot.sh down` or `slot.sh sweep` until nothing of the project remains: no container, network or volume, and no busy port.
- A measurement runs alone: no other test or build while it measures.
- Report faithfully: what passed, what failed, what was blocked, what was left unmerged and why, and every stall with what it cost.
