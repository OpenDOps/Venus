# Implement fixes — reference

Used by [SKILL.md](SKILL.md). Every recipe here is **domain-agnostic**: the examples name tools (git, docker compose, cargo, npm) only to show the shape; discover what the project actually uses and apply the same rules.

The review's artifacts live in the work directory [../review-core/rule-register.md](../review-core/rule-register.md) §0 defines (`.review-work/<review-stem>/`), written by either review skill; this skill adds `07-fixes/` there. Four helper scripts ship with the skill. [scripts/schedule.py](scripts/schedule.py) (§2) finds the schedule of the run: which fix starts when, on which worker, so that the run ends as early as the agents, the e2e slots and the machine allow. [scripts/tlog.sh](scripts/tlog.sh) and [scripts/watch.sh](scripts/watch.sh) (§10) wrap whatever test command the project uses, so that a running test can be followed and a hung one found while it hangs. [scripts/slot.sh](scripts/slot.sh) (§4, §10.5) describes, checks, releases and sweeps the e2e slots, so that an interrupted test never leaves its environment up.

## 1. Reading the review

From the review file take, per issue: id, severity, status, the **Where** line (files and functions), **Fix** (numbered steps; the ones marked "follows Dn, taken" are written for the taken option), **Test** (the oracle: kind, input, the assertion that fails on the reviewed code, the observed failure, and a link to `.review-work/<review-stem>/tests/<issue-id>/` when a scratch proof ran; the experiment is also in `04-experiments.md`), and the **Decision** pointer. An older review whose **Test** line has no kind is read as a sketch: `implement-fixes` writes the first real test, and that test still fails before the change. Per decision: id, status (`Open`, `Taken (auto)`, `Taken: <option>`, `Taken in part`), the taken option's text. From the **Fix order** section take the review's sequence: it is the reviewer's idea of risk and dependency and it breaks ties (§2.3); it is not the schedule.

Sort every issue into one bucket:

| Bucket | Test | What happens |
| --- | --- | --- |
| **Done** | status `Done`, `Accepted`, or `Overstated` (🟢) | skipped. `Overstated` stays in the review with the note that says why |
| **Started** | status `In progress` or `Testing` (🟡; an earlier run of this skill) | kept: its worktree, branch and `07-fixes/<fix-id>.md` stay; `Testing` is verified and merged when its artifact says `passed`, `In progress` gets a fresh agent (`fix <id> #<n>`) on the same worktree when the old one is gone (§2.8) |
| **Eligible** | status `Open` (🔴), and every decision its Fix follows is taken — for the whole issue, or for the step | a fix unit (§2.1) |
| **Waiting** | a decision it follows is still `Open` | listed as *waiting for Dn*, skipped, never guessed at |
| **Parked** | eligible, but it needs something outside the run: a workflow run or a machine the user provides, a measurement another fix must precede, a tool | in the plan with the reason; it starts when that arrives (§2.8) |

**Step-level eligibility.** An issue is one unit when all of it follows the same decisions. When the review's own Fix text attributes its numbered steps to different decisions ("the two scenarios D2 adds …; the second point is D9"), each step is its own unit, `<id>/<n>`, eligible when *its* decision is taken; the issue is `Done` when all its steps are. Never split where the review draws no line.

A status is the word after its color marker (the template's legend): `🔴 Open` reads as `Open`. When the review was written before the markers, run `../review-core/scripts/status-colors.py <review-file>` once before sorting; it changes markers and nothing else.

**Blocked** (🟡) is a status of the review file, not a bucket: the parent writes it for an eligible fix that cannot finish in this run (§9, §11).

**Documentation-only.** An issue whose Fix changes no executable code — documents, plan notes, decision records, READMEs, code comments and doc comments — and whose Test is none, a links check, or a check of each statement, is eligible like any other, but it is never a unit for an agent: it belongs to the **last wave**, which the parent writes itself once every code unit is merged (§12). It is still a line of the plan, so that the schedule's end includes it.

Collect the project's commands once, from the plan's test commands, CI config, `Makefile` / `justfile` / scripts, or the experiment commands in `04-experiments.md`: unit test command, e2e or integration command and what it needs (a compose project, env vars, ports), the command of a timing or scale report, formatting and lint commands.

## 2. The schedule

The plan is computed before anything starts, from the code the fixes touch. The review's fix order groups fixes into waves that wait for each other; most reviews hold one or two fixes per wave although the fixes land in different files. Here a fix starts as soon as the fixes it truly depends on are merged and a worker is free.

### 2.1 Fix units

A **unit** is what one agent implements on one branch: an issue, a step of an issue (§1), or a group the review itself binds together ("F10 with L3 and L2"): one agent, one commit per issue. A unit that is much larger than the others (more than twice the median estimate) is split by its Fix's numbered steps, each step with its own test. A unit that would only wait for another because its lines sit next to theirs may be **folded** into that other's brief as an extra commit (§2.3). A documentation-only issue (§1) is a unit of the plan file only, with `"docs": true`: the scheduler holds it behind every code unit, and no agent is ever briefed for it (§12).

### 2.2 The lines each unit touches

For every unit, open the files of its **Where** line at the places its Fix names and write down the lines it will change: the function, the struct, the match arm, the test file, the document section. The parent does this itself, before the plan: it is the one reading that decides the edges, and an edge built on a function name alone is how a plan turns sequential. Record per unit: files, the regions (function or struct and its line span), the test files it adds or changes, and what its Fix wants written in a document, if anything: that goes into the unit's Results block, and the parent writes it in the last wave (§12). A unit edits no document itself.

### 2.3 Edges: what makes one fix wait for another

An edge `a -> b` means that `b` starts once `a` is merged. Look for these signals, in this order, and write the reason in the plan:

| Signal | Edge? | Why |
| --- | --- | --- |
| The fix text names the other issue as a prerequisite ("after H1", "once D3 lands") | yes | stated by the review |
| The proving test needs the other fix's code (a pinned value needs the committed toolchain; a test calls a function the other fix adds) | yes | the test cannot be written before |
| A taken decision orders them ("the values come after the cross-platform run") | yes | decision order |
| The two hunks overlap, sit within a few lines of each other, or one changes what the other's hunk sits in (a struct both extend, the same `use` block, the same `match`) | yes: a **chain** | the merge would conflict, or succeed and reorder the code |
| Both rewrite the same section of one document | not in the schedule | documentation is the last wave, one writer: the parent (§12) |
| Same file, different regions | **no** | each branch is rebased at merge (§8); a conflict stops that one merge, it does not cost the run its parallelism |
| Same function, lines that do not touch | **no** | the same |
| Same decision, same test binary | no | they can share a worktree's test file only through a chain when the lines touch; otherwise separate branches |

A chain is implemented one unit after another, each on a fresh branch cut from the base once the previous one is merged. A tiny unit (about a quarter of an hour) that chains only because of its lines is folded into the unit it would wait for: the same agent makes it a second commit, with its own test; both issues keep their own status and **Actual**.

The review's fix order is the **tie-break**: of two units that are ready at the same moment, the one the review lists first starts first.

### 2.4 Estimates

Per unit, minutes: `impl` (the change plus its regression test), `unit` (the unit tests of the touched modules), `e2e` (the e2e suite, when the unit needs it, §5), `measure` (a timing, when the unit is one). Take them from the size of the regions (§2.2), the test kind and the logs of earlier runs (`04-experiments.md`, a previous run's `07-fixes/logs/`). An estimate orders the work and nothing more: the run is re-planned with real times as they arrive (§2.8). A document-only unit has `impl` and a short `unit` (its links and statements are checked); a measurement has `measure` only.

### 2.5 Resources

- **Workers:** `--parallel` agents (default 4). Each holds one worktree from the moment its unit starts until the unit's tests end.
- **Slots:** isolated e2e environments (§4). A unit holds one while its e2e phase runs. The run carves as many as the schedule runs e2e phases at once — never fewer than one when a unit needs e2e, and no more than the ports and the daemon's memory allow.
- **The integrator:** the parent, one merge at a time (`integrator_minutes`: a rebase, a merge and the merged unit's tests, 4 by default).
- **The machine, alone:** a `measure` phase is disturbed by other builds and tests. While one is pending nothing new starts, the phases that run finish, it runs, and the schedule resumes. The scheduler puts such phases at the start of the run, or after the last change they measure.
- **The orchestrator, as writer:** the documentation units (§12) take no worker. They run one at a time on the parent's own line, after every code unit is merged, and they share one merge.

### 2.6 The plan file and the scheduler

Write `07-fixes/00-plan.json` and run the scheduler:

```
<skill-dir>/scripts/schedule.py .review-work/<stem>/07-fixes/00-plan.json --out .review-work/<stem>/07-fixes/00-plan.md
```

```json
{
  "review": "<review-stem>, the fixes of this run",
  "workers": 4,
  "slots": 2,
  "integrator_minutes": 4,
  "order": ["C1", "H3", "H2", "T1", "M4"],
  "groups": [["C1", "H3"], ["H2", "T1"], ["M4"]],
  "fixes": [
    {"id": "C1", "title": "…", "impl": 40, "unit": 8},
    {"id": "H3", "title": "…", "impl": 20, "unit": 5, "chain": "writer"},
    {"id": "H2", "title": "…", "impl": 30, "unit": 6, "e2e": 15},
    {"id": "T1", "title": "H2's timing, before the change", "measure": 10},
    {"id": "M4", "title": "…", "impl": 25, "unit": 4, "parked": "a workflow run the user starts (K7)"}
  ],
  "edges": [
    ["T1", "H2", "the timing comes before the change it measures"],
    ["C1", "H3", "both edit writer.rs::write, lines 120 to 140"]
  ]
}
```

Strict JSON, no comments. The fields:

| Field | Holds |
| --- | --- |
| `review` | the title of the schedule |
| `workers`, `slots`, `integrator_minutes` | the resources (§2.5); `slots` must cover the e2e phases that run at once |
| `order` | the review's fix order: the tie-break between units ready at the same moment |
| `groups` | the review's fix order as it grouped it, for the comparison line; optional |
| `fixes` | one unit each: `id`, `title`, the minutes of `impl`, `unit`, `e2e` and `measure`; `chain`, a label whose members are chained in plan order even without an edge; `docs`, true for a documentation-only issue: held behind every code unit and run on the orchestrator's line, in plan order; `parked`, the reason it waits, in place of estimates |
| `edges` | `[from, to, reason]`: `to` starts once `from` is merged; the reason is what was read in the lines (§2.3) |

`order` and `groups` come from the review's Fix order. Parked units are listed, not scheduled; an edge to or from one is dropped with a note. Needs python3; without it, the parent draws the same schedule by hand: ready units in critical-path order, one per free worker, chains one after another.

The output, `00-plan.md`, holds: the end time and whether it is the best a list schedule can give ("optimal among list schedules" when every priority list was tried, "best found" otherwise); the **priority list** the parent follows; one row per unit (worker, start, agent done, merged, what it waited for); the timeline per worker with its idle time; the edges with their reasons; the last wave, the documentation in its order on the orchestrator's line; the parked units; and the comparison with the review's order run as one wave after another.

**Read it before starting, and improve the plan, not the schedule:**

- A worker idle for long, or one chain setting the end: split the large unit (§2.1), fold the tiny one, or re-read the lines behind the edge (§2.3): an edge whose reason is only "same file" or "same function" is removed.
- Several measure phases in the middle: they stop the machine one after another. Move the "after" measurements behind the last change they measure, so they run at the end, back to back.
- A parked unit that others wait for: say at the start of the run what unparks it, so the user can provide it while the run goes on.
- More workers than the plan can use (every unit chained): say so; a wider `--parallel` would change nothing.

With `--dry-run`, stop here. Show the user the end time against the wave baseline, the width, the chains and what was parked.

### 2.7 Carving the slots

From the schedule take the most e2e phases that run at once: that many slots, carved as §4 says, before the first e2e unit starts. The scheduler refuses a plan where an e2e unit has no slot (`nothing can start … an e2e phase needs a slot`).

### 2.8 Re-planning, resuming, parking

- **After every event.** Each merge, failure or block changes what is left. Remove the merged units from `00-plan.json`, give a failed unit its reason (§9), keep the parked ones, run the scheduler again, and replace the schedule section of `00-plan.md`; under `Re-plans` keep one line per run of the scheduler (time, the event, the new end). The parent briefs the next agent by the new priority list. The real times replace the estimates of units already merged.
- **A parked unit** starts in the same way: when what it waited for arrives (the user's workflow run, the tool), drop `parked`, re-plan, and it takes the next free worker by its rank.
- **Resuming.** `07-fixes/` of an earlier run is the state: a unit whose artifact says `passed` and whose branch exists is verified and merged; `In progress` with no agent gets a fresh one (`fix <id> #<n>`, §6) on its worktree, with the artifact and the logs of the attempt in its brief; `failed` or no artifact is implemented again in a fresh worktree. The logs of earlier attempts stay, and the next attempt numbers its logs after them. A plan written as waves is superseded by the schedule: what the old plan had not started is scheduled here.
- **The sweep.** When a run is resumed, and at its end, `scripts/slot.sh … sweep` runs (§10.5).

## 3. Worktrees

A worktree is cut when its unit starts, never before, from the base branch as it is then:

```
git worktree add .worktrees/<fix-id> -b fix/<review-stem>-<fix-id> <base>
```

- `.worktrees/` is git-ignored. Branch names carry the review and the fix so `git branch --list 'fix/<review-stem>-*'` shows the run. A unit re-planned after a failure gets a fresh worktree and a branch with a suffix (`-2`).
- **Build outputs must not be shared by default.** Parallel builds in one target directory block on its lock (cargo: "Blocking waiting for file lock on build directory"; gradle, dotnet, and others behave the same). Give each worktree its own build directory — `CARGO_TARGET_DIR=.worktrees/_target/<fix-id>`, the equivalent for the project's build tool. A fresh directory rebuilds every dependency, so **seed it with a copy of the base's build directory** when the file system can copy without duplicating data: `cp -Rc` on macOS (APFS clonefile), `cp --reflink=auto` on Linux (btrfs, XFS with reflink), a plain copy elsewhere when the dependencies are worth more than the copy costs. Say what it costs in disk. `--shared-target` is an opt-in for small projects that accept serialized builds.
- **Dependencies:** install per worktree when the project's package manager has a local cache that makes it cheap (`npm ci`, `cargo fetch` already cached); a shared read-only `node_modules` symlink works only when the project never writes into it during tests.
- **Environment files** (`.env`, local settings) are copied, not symlinked, so a slot's values never leak into another worktree.
- **A chain** does not share a directory: the next unit's worktree is cut from the base after the previous unit is merged, so it contains the previous change and nothing unmerged.
- **Teardown:** `git worktree remove .worktrees/<fix-id>` and `git branch -d fix/…` after a successful merge; keep both with `--keep-worktrees`, on a conflict, or with `--no-merge`.
- **Submodules in a worktree.** `git worktree add` leaves them empty. Fill one from the main checkout without the network: `git -C .worktrees/<fix-id> submodule init`, then `git -C .worktrees/<fix-id> -c protocol.file.allow=always -c submodule.<name>.url=<main checkout>/<path> submodule update`. For removal, `git worktree remove` refuses a worktree that holds an initialized submodule, and `git submodule deinit` run in a worktree unregisters the submodule for the main checkout as well, because the registration lives in the shared `.git/config`. Remove the worktree's directory and run `git worktree prune` instead; if a deinit slipped through, `git submodule init` in the main checkout restores the registration.
- **With `--in-place`** the units run one at a time on the base branch, in the priority order of the schedule: no worktrees, no parallelism.

## 4. Environment slots — non-intersecting docker environments

A **slot** is one isolated copy of the project's whole e2e environment: every service of the compose file(s) — say A, B, C and D — started under a compose project of its own, with volumes, networks and container names of its own, and with host ports of its own, one for every port any service publishes. Slots never touch each other, so any number of them run at the same time, one per parallel agent, and no agent ever waits for another agent's environment. A worker holds one for exactly one e2e command (item 9).

**Example.** `compose.e2e.yml` starts four services, each publishing one port through a placeholder (`${A_PORT:-8081}`, `${B_PORT:-8082}`, …). With `--parallel 4` a run needs four slots and sixteen host ports that no two slots share. From base port 41000, slot 0 gets 41000–41003, slot 1 gets 41004–41007, slot 2 gets 41008–41011 and slot 3 gets 41012–41015, each port checked free on the host before it is given; when something else listens on 41009, slot 2 takes 41016–41019 instead. The tests of each agent reach their own A, B, C and D through the slot's env file, so four agents run their e2e suites at the same time.

Each slot is described once and driven through [scripts/slot.sh](scripts/slot.sh): `--slots <07-fixes/slots> new <fix-id> --dir <worktree> --files "<compose files>" --port-vars "<VAR> …" --base <port> [--index <k>] [--stride <n>]` carves its ports, writes its env file and its spec `<fix-id>.slot`; `up`, `ready`, `logs`, `status`, `down` and `sweep` act on it; `pool --base <port> --count <n>` shows which ports of a range are free.

1. **Discover** how the project runs its e2e environment: the compose file(s) (`docker-compose*.yml`, `compose*.yml`), the services, every published port (`ports:` mappings, counted over all services: a slot needs one free host port for each), named volumes and networks, and how the tests find the environment (env vars such as a compose project name or base ports, a config file, hardcoded loopback ports in the test harness). Hardcoded ports in the harness are a finding for the review, not something to patch here; report them and fall back to one slot at a time for those tests.
2. **Name** the slot after the fix: project `fix-<fix-id>` in lower case (`docker compose -p`), branches and container names derive from it; compose scopes volumes and networks by project, so distinct projects cannot collide there.
3. **Ports.** Let P be the number of published ports over all services of the compose file(s). A slot needs P free host ports; a run needs P × (the most e2e phases at once, §2.7) host ports that no two slots share. Carve them from a pool: pick a base port above everything the project or the machine already uses (for example 41000) and a stride, P by default or the smallest step that clears the widest published range; slot *k* takes the contiguous block base + k × stride … base + k × stride + P − 1. **Check before you give:** every port of a block must be free on the host, nothing listening on it, and a port already given to another slot of the run is never given again; a block with a taken port is skipped for the next free one. `scripts/slot.sh … new <fix-id> … --port-vars "<VAR> …" --base <port>` does all of it: the port variables are the compose file's `${VAR:-default}` placeholders, one per published port in the file's order; the script checks the block by a connection attempt and by the host's list of listeners, moves on when a port is taken, writes the slot's env file (`<VAR>=<port>` per line, which `up` hands to compose as `--env-file`) and records the block in the spec. `scripts/slot.sh pool --base <port> --count <n>` shows the free ports of a range before the plan fixes the base. When the compose file hardcodes its ports, write a per-slot override file that remaps `ports:` to the slot's block and describe the slot with `--ports <lo-hi> --env <file>`.
4. **Build once, start many:** build the images once on the base project (`docker compose build`, or the project's image build), then start each slot with `--no-build`, so parallel workers do not compile the same image four times.
5. **Verify before running** (fail fast on any overlap):

   ```
   docker ps -a --format '{{.Names}}' | grep -F 'fix-<id>'      # names unique
   docker network ls --format '{{.Name}}' | grep -F 'fix-<id>'  # networks scoped
   docker volume ls --format '{{.Name}}'  | grep -F 'fix-<id>'
   <list listening TCP ports on the host> | grep -E '<slot port range>'   # nothing else listens
   ```

   `scripts/slot.sh … status <fix-id>` gives the same answer from the project's label on containers, networks and volumes and from a connection attempt on each port of the range: `free`, `up <n> containers`, or what is left over.

6. **Budget:** `docker info` gives the daemon's memory; a slot's need is the sum of its services' memory caps (or their usual resident size). Slots = min(the most e2e phases at once, floor(daemon memory / slot need), floor(free ports of the pool / P)). Tell the user when this lowers the width.
7. **Teardown** belongs to the e2e command itself (item 9): `scripts/slot.sh … down <fix-id>` runs `docker compose -p fix-<id> down -v --remove-orphans` and verifies that nothing of the project remains, exiting 1 with what is left; it is safe to repeat. Delete the slot's env and override files when the fix is over; `--keep-env` keeps the environment running for inspection and says which project name to tear down.
8. **Readiness:** wait for health, not for a fixed sleep: `scripts/slot.sh … ready <fix-id> [<seconds>]` until every service runs and is healthy, or the test harness's own wait.
9. **A lease lasts one command.** A worker does not keep a slot up between test runs. Each e2e run is one command that brings the slot up, waits for readiness, runs the tests and releases the slot in its teardown, which `tlog.sh --finally` runs however the command ends (§10.5). An interrupted run therefore never leaves its slot up; a run that ended without a confirmed release is reported by the watcher, and `scripts/slot.sh … sweep` is the parent's check that every slot is free.

Without docker, or when the project's e2e needs hardware or a remote service, the fix is `blocked (e2e needs …)` with its unit tests reported; never report an e2e test as passed that did not run.

## 5. When e2e is needed, and when a measurement runs

`--tests auto` (default): a fix runs e2e when any of these holds — its **Test** says live, e2e, compose, docker, integration, or names a harness under `tests/` that starts processes; the proving experiment in `04-experiments.md` was `Blocked` for needing live infrastructure; the fix touches an integration path (network I/O, serialization on the wire, a protocol or replica state machine, a container or compose file, a migration). Otherwise unit tests only. `unit`, `e2e`, `all`, `none` override the choice; `none` is refused for a fix whose regression test is itself e2e — there is then nothing to prove the fix.

Every fix runs the unit tests of the modules it touched; after each merge the parent runs the merged unit's regression test and the unit tests of its touched modules on the base (§8). Every e2e run happens in a slot and holds it for one command (§4, item 9).

**A measurement** is a unit or a phase of one: a timing, a scale report, a before-and-after comparison. It is a `measure` estimate in the plan and it runs **alone**. The parent runs it, not an agent, in a window it announces: at the start of the run, or after the last change it measures. In the window, agents finish the test command that runs and start no other test or build until the parent says the window is over; they may keep editing. The parent waits for the `ENDED` of every open test log, runs the measurement through `scripts/tlog.sh` as `<fix-id>-measure-<n>.log`, and lifts the hold. The numbers go into the unit's artifact, in its Results block (§6); the parent copies them into the issue's **Actual** paragraph in the review (§11) and, where the review says so, into the record the fix names, in the last wave (§12). An issue that was an absent measurement is `Done` only when its numbers are in its section. A measurement that needs a machine the run does not have (another platform, a workflow run by the user) is **parked** (§1).

## 6. The agent brief

**The label is the unit's name.** Spawn each agent with the Agent tool's `description` set to `fix <id>` — `fix C2`, `fix M6`, `fix H3` — and nothing else in it: the title, the severity and the worker are in the brief. That label is the agent's name wherever the run is watched: the transcript row (`general-purpose(fix C2)`: the type is only the prefix, the label is what tells the rows apart), the task list, and every notice the parent gets back (`Agent "fix C2" completed`, `failed`), which it matches against the watcher's `STALL C2-unit-3` and the artifact `07-fixes/C2.md`. The type alone is no name: four workers spawned as `general-purpose(…)` with a label that says nothing are four rows nobody can tell apart. A later attempt on the same unit — a resume, an agent stopped after a stall — is `fix <id> #<n>`, the `n` of its artifact's attempt; a fresh verifier is `verify <id>`; a blind oracle recheck is `recheck <id>`. Never the Agent tool's `name` parameter, and never `isolation` on the call: `name` exists only with agent teams enabled, and there a named spawn becomes a teammate that runs in the main session's working directory — the checkout no worker writes to — unless the call also passes `isolation`, whose worktree the harness cuts from the default branch instead of the base that step 2 of SKILL.md cuts from. The worktree is the parent's; a running agent is reached by the id the spawn returned, not by a label.

Each implementation agent gets, and nothing more:

```
Fix <id>: <title>   (severity, unit, worker <n>)
Follows decision(s) <Dn> — taken option: <one sentence>; the option's note: <what it touches>
Where: <files, functions and the lines>      May touch: <files> + <test files>
Fix: <the numbered steps from the review, for the taken option>
Oracle: <kind, input, failing assertion, observed failure from the review Test line>. Scratch proof: <.review-work/<stem>/tests/<id>/ or none>. Promote that proof into <test file> as the project's regression test of the same oracle; it must fail before the change. A kind `blocked` oracle has no scratch proof: write the first real test, and it must fail before the change. A kind `pin` test passes before and after: its proof is that it fails with the mutation recorded in 04-experiments.md applied in your worktree and passes once you revert that mutation — record both runs. If the review test is wrong, write `.review-work/<stem>/07-fixes/<id>-test.md` before changing the assertion: what was wrong, the old assertion, the new assertion, and why the new test still fails on the unfixed code.
Commands: unit tests <cmd>; format <cmd>; lint <cmd>; e2e, in slot <n> (project fix-<id>, ports <range>), as one command that brings the slot up, runs the tests and releases it:
    <skill-dir>/scripts/tlog.sh <logs>/<id>-e2e-<n>.log --finally "<skill-dir>/scripts/slot.sh --slots <slots-dir> down <id>" -- sh -c '<skill-dir>/scripts/slot.sh --slots <slots-dir> up <id> && <skill-dir>/scripts/slot.sh --slots <slots-dir> ready <id> && <skill-dir>/scripts/slot.sh --slots <slots-dir> logs <id> <logs>/<id>-e2e-<n>-services.log> && <e2e command>'
  Never keep a slot up between runs and never tear one down by hand while a run holds it: the run's teardown does it, whatever ends the run.
  Do not run a test or a build while the parent has announced a measurement window; editing goes on.
Worktree: <path>; branch <name>. Commit on that branch with the repository's conventions and the attribution lines the environment requires. Never merge, never rebase onto the base branch, never check it out and never push: the parent merges every fix, one at a time. When your test needs a change another unit adds, say so in your artifact instead of merging it: the parent sequences it.
Test logging (mandatory): run every test command through <skill-dir>/scripts/tlog.sh .review-work/<stem>/07-fixes/logs/<id>-<kind>-<n>.log -- <command>, with the harness's capture off (<cargo: -- --nocapture>; <pytest: -sv>; <go: -v>). The log is written while the test runs. Never buffer a test's output, never read it only at the end, never wait with a bare sleep; a command that may exceed your tool's timeout runs in the background and you wait for its completion. If the parent interrupts one of your commands, its log ends with INTERRUPTED and .review-work/<stem>/07-fixes/logs/<id>/stall-<n>/NEXT says what to do next. Do not delete logs.
Status (mandatory): write .review-work/<stem>/07-fixes/<id>.md when you start (status: in progress), set it to `testing` the moment the change is written and your first test run after it starts, and to its end value (passed | failed | blocked) with: what changed (functions), test commands and their output, commit sha, anything you could not do.
Results (mandatory): in the same artifact, a `Results` block the parent copies into the review: the tests added (file, name, the failure each gave before the change, the output after it); for a measurement, the numbers in a table with their units, the command that produced them, the machine and the toolchain, the date; what you could not do or measure, and why.
Findings (mandatory): as soon as you see anything outside your issue — a behaviour the review does not describe, an edge or a false premise of the taken decision, a test or harness weakness — write it to `.review-work/<stem>/07-fixes/<id>-finding-<n>.md` and keep working. What you saw, the evidence (log names, commits), which issue or decision it touches, a proposed direction. Never a decision, never a wider change. Do not wait until the fix is finished to write the finding. If your fix cannot pass its test without departing from the taken option, stop and report `blocked (decision Dn)`.
The review file is read-only for you: read your issue and its decision in it when this brief is not enough, and write nothing into it — no status, no note, no result. The parent writes the review. You change code and tests only: no document, no plan note, no README; what your Fix wants written in a document goes into your Results block, and the parent writes it in the last wave. Do not edit files outside the list; do not run e2e outside your slot.
Never put the review issue, decision, or refinding id in comments, names, log or error strings, or assertion messages. Describe the behaviour. Those ids stay in the review file and in your artifacts.
```

The parent sends no hypothesis about *how* to implement beyond the review's fix text; the agent reads the code. A fresh agent (`verify <id>`) verifies (§4 of SKILL.md) rather than the one that wrote the fix when agents are plentiful. The logging, status, results and read-only lines of the brief are not optional: the first lets the parent see a test hang while the agent still waits on it (§10), the next two let the review file say what is true, with the numbers an absent measurement asked for (§11), and the last is what lets several agents work at once — one writer, the parent, keeps the review free of conflicting edits, as one merger keeps the base free of them (§8).

## 7. Artifacts

- `07-fixes/00-plan.json` — the input of the scheduler (§2.6): units, estimates, edges with their reasons, the review's order and groups, the resources.
- `07-fixes/00-plan.md` — the schedule (§2.6): header (`step: 7 fixes`, `date`, `inputs`, the base commit), the project's commands, the buckets (eligible, waiting, parked, started, documentation-only), the schedule as the scheduler wrote it, the last wave, the slot list, and `Re-plans`, one line per later run of the scheduler.
- `07-fixes/<fix-id>.md` — the parent writes the re-estimate (§14) before the agent is briefed; the agent then writes `status` (`in progress`, `testing`, `passed`, `failed`, `blocked`), worktree, branch, commit, diff summary by function, unit and e2e commands with output tails, open questions, and a `Results` block — the tests added (file, name, the failure seen before the change), the numbers of a measurement (table, command, machine, toolchain, date), what was not done or measured and why — which is the part the parent copies into the review (§11); a `Stalls` section, written by the parent, when the fix's tests stalled (§10.4).
- `07-fixes/<fix-id>-finding-<n>.md` — written by the agent as soon as it sees a finding: Where, Seen, Evidence, Kind, Affects, Severity proposed, Direction. The parent appends it to the refindings file as soon as the file exists, without waiting for the unit to finish.
- `07-fixes/<fix-id>-test.md` — written by the fix agent before a test change, or by the parent when the committed test differs from the scratch proof: what was wrong, the old assertion, the new assertion, why the new test still fails on the unfixed code, and the diff.
- `07-fixes/<fix-id>-recheck.md` — written by `recheck <id>`: the verdict (`accepted`, `test adjusted`, `test weakened`, `fix incomplete`) and the evidence it read.
- `07-fixes/logs/` — every test run, written as it happens through `scripts/tlog.sh`: `<fix-id>-<kind>-<n>.log` per command (kinds: `regression`, `unit`, `e2e`, `measure`, `verify`, `unfixed`, `merge`; `e2e` runs add `<…>-services.log` for the slot's services), per stall a folder `<fix-id>/stall-<n>/` with the evidence and `NEXT`.
- `09-closures.json`, `09-closures.md`, `09-closure-logs/`, in the work directory — which other issues each merge closed, reopened or left open (§16); written by `issue-closure.py`.
- `07-fixes/slots/` — one `<fix-id>.slot` per e2e slot (project, directory, compose files, env file, port range) and its env file; `slot.sh sweep` reads them.
- `07-fixes/99-integration.md` — per unit: merged commit on the base or the reason it was not merged (conflict files, failing test), the test results after the merge, the stalls, worktrees and slots removed or kept; the last wave with its checks; written as units merge, not at the end.
- `<review-stem>-refindings<n>.md`, beside the review — the findings and the refound decisions of one run (§13): the Decisions block (`R-Dn`, blocking or not, Open or Taken), the findings (`RFn`), a hold's intersection analysis; written by the parent only, one finding at a time, as soon as the finding artifact exists. An `Overstated` issue is not written here.
- `00-run.md` in the review's work directory gains a `7 Fixes` row for the run.

## 8. Integration

**One writer of the base: the orchestrator.** The parent — the agent that runs this skill — is the only one that merges. A subagent commits on its own branch, in its own worktree, and nothing else: it never runs `git merge`, never rebases onto the base, never checks the base out, never pushes. **Merging is sequential:** one unit at a time, each rebased onto the base as it is at that moment, merged, tested, recorded, and only then the next. The parent never runs two integrations at once, not even as two commands in the background. The reason: two writers on one base branch both rebase onto the same commit, and the second one either conflicts with the first or lands on a stale parent; and two agents merging "their own" fix each is exactly how a clean set of branches turns into conflicting merges. With one writer, a conflict can only come from the code, never from the order of the merges, and it is met by one writer, one fix at a time.

Verified units wait in a queue, in the priority order of the schedule; the parent takes the head of the queue whenever the integrator is free. The next unit starts on a freed worker without waiting for a merge.

1. `git rebase <base>` the unit's branch (in its worktree) onto the base as it is now, with the units merged since the worktree was cut. A conflict is rare by construction (§2.3); resolve it the same way as below.
2. Merge onto the base (`--no-ff` keeps the unit visible as one commit range; fast-forward when the project prefers linear history), then on the base run the unit's regression test and the unit tests of its touched modules, through `scripts/tlog.sh` as `<fix-id>-merge-<n>.log`, under the watch. Run the e2e suite once, in a slot, after the last unit that changed an integration path has merged (`run-e2e.log`).
3. On a conflict: stop that unit's integration, keep its worktree and branch, record the conflicting files, and go on with the next unit; report the kept branches with the command to resume (`git rebase <base> fix/<stem>-<id>` in `.worktrees/<id>`).
4. On a failing test after a merge that passed in its worktree: the failure is an interaction between two units — revert the merge commit on the base (`git revert -m 1`), keep the branch, record the failing tests, and report; do not patch forward without the user.

Then the unit is recorded (§11) and the run re-planned (§2.8).

## 9. Failure handling

- An agent reports `failed` (the fix does not pass its test) or `blocked` (needs a decision, a tool, or infrastructure): the worktree and branch are kept, the issue goes back to `Open` in the review with a one-line note, or to `Blocked (<what is missing>)` when it waits for something outside the run; the report says why; its slot is released (`slot.sh … down <fix-id>`) before anything else; the run is re-planned without it.
- A fix that turns out to need a different option than the taken one is `blocked (decision Dn)`: never switch options inside the skill.
- A fix whose diff grew beyond the briefed files is sent back once with the list of extra files; if it still needs them, the parent decides whether they belong to the fix and records the reason.
- A test that hangs is not waited for and not reported from memory: it goes through §10.3 and ends as `passed` (a transient wait), as `passed` with a `flaky` note and a timeout, or as `blocked (test hangs: <evidence>)` after `--stall-retries` instrumented re-runs.
- An agent that stops without an end value leaves `In progress` in the review: a fresh agent (`fix <id> #<n>`) starts on the same worktree with the artifact and the logs in its brief.
- An agent's `blocked (decision Dn)` — the fix cannot pass its test without departing from the taken option — is a finding: filed in the refindings file, and a hold when the decision must change (§13.3).
- A unit `Paused (R-Dn)` is held by a blocking finding (§13.3) and resumed per §13.4 — never re-briefed against the old decision.

## 10. Test logging and stall handling

A test that hangs must not come to light when an agent returns after its timeout. Two scripts in this skill's `scripts/` directory give the parent a live view of every test and a way to act on it. Both are domain-agnostic: they wrap whatever command the project uses.

### 10.1 What every test run writes

`tlog.sh <logfile> [--heartbeat <seconds>] [--finally "<shell command>"] -- <command> [argument...]` runs the command in a process group of its own and writes, as it happens:

| Line in the log | Meaning |
| --- | --- |
| `=== <time> START cwd=<dir>` and `=== cmd: <command>` | what runs and where |
| `=== <time> RUNNING pgid=<n>` | the process group; `kill -TERM -- -<n>` stops the whole command, and tlog writes `INTERRUPTED` |
| `<time> <line>` | one line of the command's output, the moment it arrives |
| `=== <time> HEARTBEAT no output for <n>s` | the command is alive and silent (checked every 60 s by default) |
| `=== <time> TEARDOWN <command>` and its output | the `--finally` command, run once the command's processes are gone, however they ended: it releases an e2e slot (§10.5) |
| `=== <time> EXIT status=<n> elapsed=<n>s (signal <n>) teardown=<n>` | how it ended; the exit status is the command's own, or the `--finally` command's when the command passed and the `--finally` command failed |

`<logfile>.pid` holds the group id while the command runs; `<logfile>.start` holds the START time of the log's last command, which is how the watcher tells one command from the next in the same log. Needs bash 3.2 or newer and ps; perl makes the timestamper cheap, without it a slower bash loop is used.

**The log is only as good as what the command prints.** The harness's capture must be off, so that each test is named when it starts and its own prints appear as they happen: `cargo test -- --nocapture` (and `--test-threads=1` while diagnosing a stall), `pytest -sv`, `go test -v`, the verbose reporter of a JavaScript runner. Keep the tool's own progress lines (`cargo`: `Compiling …`, `Running …/deps/<binary>`, `running N tests`, `test <name> ... `). A log that stays empty for minutes while a suite runs is a logging defect to fix in the command, not a sign of a hang. Output is never held back: no capture into a variable, no file read only at the end, no redirection that a tool buffers (python without `-u`, a node runner without its line-buffered reporter); `tlog.sh` exports `PYTHONUNBUFFERED=1` and gives the command `/dev/null` as input, so nothing waits on a prompt.

**What goes through it:** the regression test before and after the change (`<fix-id>-regression-<n>.log`), every unit run (`<fix-id>-unit-<n>.log`), every e2e run (`<fix-id>-e2e-<n>.log`, plus `<fix-id>-e2e-<n>-services.log` from `docker compose -p fix-<id> logs -f --tail=0`, started in the background for the run), every measurement (`<fix-id>-measure-<n>.log`), the parent's verification runs (`<fix-id>-verify-<n>.log`), the unfixed re-run (`<fix-id>-unfixed-<n>.log`), the tests after each merge (`<fix-id>-merge-<n>.log`) and the run's e2e suite (`run-e2e.log`). Builds and long setups go through it too: their heartbeat is what tells "still compiling" from "dead".

### 10.2 The watch

`watch.sh <logs-dir> <stall-seconds> <poll-seconds> [summary-every-n-polls]` reads those logs and prints one line per event:

| Event | Meaning |
| --- | --- |
| `STALL <name> silent=<s>s cpu=<n>s pgid=<g> cmd=<command>` | a running command has printed nothing for `<stall-seconds>`; once per command. `cpu=0s`: idle, so hung or waiting for something. `cpu=` above zero: busy, so slow or looping |
| `ENDED <name> kind=EXIT status=<n> elapsed=<s>s teardown=<n>` | a command ended (`kind=INTERRUPTED` when the parent stopped it; `teardown=` when a `--finally` command ran) |
| `SLOT <name> unverified` | an e2e run (a log named `*-e2e-*`) ended without `teardown=0`: its slot may still be up. The parent runs `slot.sh … down <fix-id>` |
| `LOST <name> pgid=<g>` | no process of a running command is left and its log has no EXIT record: the logger was killed. Treat the command as interrupted: release its slot, then follow §10.3 |
| `RUNNING <n> open: <name>:<silent>s …` | a summary every n polls |

The parent starts one watcher for the whole run, in the background (stall `--stall`, default 600 s; poll every 60 s), and stops it when the run is over. With a tool that streams a background command's output as events, the watcher is that command; without one, the parent runs the watcher for one poll between other work and after every message from an agent, and before it waits. `STALL` is a prompt to look, not a verdict: a build or a long test can be silent and busy.

### 10.3 The stall procedure

For every `STALL <fix>`:

1. **Read before touching anything.** The last 80 lines of the log and its records: which command, how long, what it printed last, and where it stands — a build (`Compiling …`, a lock message), the harness start (`running N tests`), one test (`test <name> ... ` with no `ok` or `FAILED` after it), an environment wait (a readiness loop, `docker compose … ps`), or a prompt.
2. **Look for the cause**, cheapest first:
   - *It waits on something that is not the test.* A lock (`Blocking waiting for file lock on build directory`: a build shares the target directory), a port in use (`address already in use`: a slot's ports collide), an unhealthy container (`docker compose -p fix-<id> ps`), a full disk (`df`), a prompt.
   - *The test itself.* The last test that started and never ended; a test known to be slow (the plan's estimate, the logs of earlier runs); a wait with no timeout; a deadlock (an idle CPU while the group is alive).
   - *The environment.* The slot's service log; the machine's load. `cpu=0s` on two polls in a row means nobody in the group works.
3. **Cause found: fix it and restart the test.** Free the lock, the port or the disk; restart the slot; correct the command (capture off, one thread, the right binary); give the test's wait a timeout. Then run that fix's test command again through `tlog.sh` — the agent does it when it can be reached, otherwise the parent runs it in the worktree and reports the result — and keep watching. A cause in the fix's own code is the agent's work: send it the evidence.
4. **Cause not found: prove that it is stuck** before stopping it. (a) The log: no output for the stall time, heartbeats present. (b) The process: `ps -o pid,stat,etime,time,rss,command -g <pgid>` twice, 30 s apart — CPU time unchanged and state `S` or `U` means it waits. (c) What it waits for: `lsof -p <pid>` (sockets, pipes, files) and a stack of the hung process, taken twice — `sample <pid> 5` on macOS, `eu-stack -p <pid>` or `gdb -batch -ex bt -p <pid>` on Linux, `jstack <pid>` for a JVM, `py-spy dump --pid <pid>` for Python, `kill -QUIT` for Go. Save all of it in `07-fixes/logs/<fix-id>/stall-<n>/` (`tail.txt`, `ps-1.txt`, `ps-2.txt`, `stack-1.txt`, `stack-2.txt`, `lsof.txt`, the slot's `ps`).
5. **Interrupt.** Stop the command, not the agent: `kill -TERM -- -$(cat <log>.pid)`; tlog writes `INTERRUPTED` and `EXIT`, the agent's command returns with 143, and the agent goes on. Stop the agent itself only when it cannot react: its command ran detached and it is only waiting, or it ignores the log; then a fresh agent (`fix <id> #<n>`) starts on the same worktree with the stall record in its brief. The run's `--finally` releases its slot before `EXIT` is written; the parent confirms it with `slot.sh … down <fix-id>`, which is safe to repeat — always after a stopped agent, whose last run may have no teardown left — and never re-runs into a slot that is not free. Before the re-run, write `07-fixes/logs/<fix-id>/stall-<n>/NEXT`: what was found and what to do.
6. **Add the logging that finds the cause, then re-run**, one step more each time, the smallest first:
   1. the suspect alone: its test with an exact filter (`--exact <name>` for cargo, `-k <name>` for pytest and go), single-threaded, capture off;
   2. the library's own logging turned up (`RUST_LOG=debug`, `--log-cli-level=DEBUG`, `DEBUG=*`), backtraces on;
   3. trace prints in the test and in the code under test, at every wait and every step, each with a marker comment (`// TRACE-stall-2`) so they are found and removed before the commit;
   4. a timeout around the suspect — the harness's own (`#[timeout]`, `pytest-timeout`, `-timeout 5m`) or `timeout <n>m` inside the tlog command — so the run ends with a failure that says where it was, instead of a hang;
   5. the sampler attached to the re-run at the moment it goes silent (the stack of step 4, every 30 s).

   Each re-run goes through `tlog.sh` as the next number of its kind; the watcher keeps running.
7. **Outcome.** The test passes on the re-run: a transient wait or a race. Record `flaky: <evidence>` in the artifact, keep the timeout of step 6.4, and let the fix continue. It hangs again with the same evidence after `--stall-retries` (default 2) instrumented re-runs: stop. The fix is `blocked (test hangs: <the best evidence>)`, its slot is released, and the stall folders stay for the user. The cause is in the fix's code and the agent can fix it: send it the evidence and the re-run instruction; the fix is verified afterwards like any other.

### 10.4 What a stall leaves behind

- `07-fixes/logs/<fix-id>/stall-<n>/`: the evidence — the log's tail, `ps` twice, the two stacks, `lsof`, the slot's state — and `NEXT`.
- A `Stalls` section in `07-fixes/<fix-id>.md`, written by the parent: for each stall the time, the signal (`silent … cpu …`), the cause or "not found", the action (restarted; interrupted; instrumented with …), the outcome (passed; flaky; blocked), and confirmation that the temporary logging is gone from the commit.
- The run's list of stalls in `07-fixes/99-integration.md` and in the report, with what each cost.

### 10.5 Slots: held for one command, released however it ends

An e2e slot is held for exactly one e2e command. The command is the recipe of §6: `tlog.sh <fix-id>-e2e-<n>.log --finally "slot.sh … down <fix-id>" -- sh -c 'slot.sh … up && slot.sh … ready && slot.sh … logs … && <e2e command>'`. The `--finally` command runs once the test's processes are gone, whatever ended them — the test itself, the parent's `kill -TERM -- -<pgid>`, a signal to the logger — brings the compose project down with its volumes and orphans, and verifies that nothing of it remains: no container, network or volume with the project's label, nothing listening on the port range. The log then carries `teardown=0`, and a passed test whose teardown failed exits non-zero: a passed test in a slot that was not released is not a finished run.

What frees a slot, in order:

1. **The run's own teardown**, in every case the logger survives. This is the only path an agent has to think about: it never tears a slot down by hand, and never keeps one up between runs.
2. **The watcher's events.** `SLOT <name> unverified`: a run ended without `teardown=0`; `LOST <name>`: the logger was killed, so no teardown ran. In both the parent runs `slot.sh … down <fix-id>`, which is safe to repeat.
3. **A stopped agent.** When the parent stops an agent (§10.3, step 5), it runs `slot.sh … down` for the fix before a fresh agent (`fix <id> #<n>`) starts on the worktree.
4. **The sweep.** At the end of the run, after a measurement window, and when an interrupted run is resumed, the parent runs `slot.sh … sweep`: every slot that is up or left over is brought down, and what cannot be is reported with what is left and the command to finish it. `--keep-env` is the only reason to skip it for a slot.

A slot is never reused while it is not free. A hung e2e test often leaves its environment in a bad state — a half-written migration, a locked row, a stuck container — so the re-run after a stall always starts from a fresh `up`, which costs seconds with built images.

## 11. The review file: one writer, statuses, results

**One writer: the orchestrator.** The review file is the user's control surface: it says what is true while the run goes on, unit by unit, and it holds what each issue asked for once the fix has landed. Every status, every note and every result in it is written by the parent. A subagent only reads it — its own issue and the decision it follows — and reports in its artifact (§6, §7). Several agents work at once: one writer is what keeps their results from colliding in this file, as one merger keeps them from colliding on the base (§8). A decision is never touched.

Every status is written as the shared template defines it, with its color marker in front (the legend under the progress line of the review): 🟢 finished, 🟡 in hand or waiting, 🔴 to do. A reader matches the word after the marker.

| Moment | Issues table, **Status** cell | The issue's `**Status:**` line |
| --- | --- | --- |
| the agent is briefed, the worktree is cut | `🟡 In progress` | `**Status:** 🟡 In progress (since YYYY-MM-DD, implement-fixes, branch `fix/<stem>-<id>`).` |
| the artifact says `testing`, or the first test log after the change has its `START` record | `🟡 Testing` | `**Status:** 🟡 Testing (since YYYY-MM-DD: the change is written, the tests run).` |
| merged into the base | `🟢 Done` | `**Status:** 🟢 Done (YYYY-MM-DD, commit `<sha>` on `<base>`).` then an `**Actual (YYYY-MM-DD, commit `<sha>`).**` paragraph |
| another fix removed its cause (§16) | `🟢 Done (closed by <id>)` | `**Status:** 🟢 Done (closed by <id>, YYYY-MM-DD, commit `<sha>`).` then an `**Actual**` paragraph: what removed the cause, and which test covers it now |
| failed, or blocked from inside the run | back to `🔴 Open` | `**Status:** 🔴 Open. <one line: what failed, where the logs are>` |
| waits for something outside the run, a parked unit included | `🟡 Blocked` | `**Status:** 🟡 Blocked (<what is missing, who provides it>).` |
| held by a blocking refound decision (§13.3) | `🟡 Paused (R-Dn: <refindings file>)` | `**Status:** 🟡 Paused (R-Dn: <refindings file>).` |
| re-estimate finds the win small and the complexity at least doubled, neither a production path nor a test reaches the code the fix changes, or the only reaching test changed a stored value and the stored value is neither Shown nor Build-only (§14). A Build-only issue is not marked here: it waits for its open decision | `🟢 Overstated` | `**Status:** 🟢 Overstated (YYYY-MM-DD: <the reason, with the callers and tests checked, or the two counts>).` |

The `**Actual:**` paragraph is written by the parent from the unit's artifact, and it carries what the issue asked for:

| The issue is … | The paragraph holds |
| --- | --- |
| a code fix | the functions changed; the tests added (file, name, and the failure each gave on the unfixed code); the commit; the tests run after the merge (unit / e2e / measure); the recheck verdict when one ran; the stalls, if any |
| **an absent measurement** — something was never timed, counted or compared | **the tests and the results themselves**: the test or report file added to the repository, the command that produced the numbers, the machine and the toolchain, the date, and the numbers in a table with their units — the same numbers as in the record the fix names (a phase note, a benchmark note); and what could not be measured, with the reason |
| a documentation fix | the files and sections changed, and the links and statements checked |
| a fix of which a part waits | what is done, and what waits for what |

An issue that was an absent measurement is `Done` only when its numbers are in its section: a measurement without its numbers in the review is not finished. The **Fix order** item of the issue gets a dated marker at its end, with the same color: `🟡 **In progress** since YYYY-MM-DD`, `🟡 **Testing** since YYYY-MM-DD`, `🟢 **Done on YYYY-MM-DD** (commit `<sha>`; <one line on what was not done, if anything>)`, or `🟢 **Overstated on YYYY-MM-DD** (<the reason>)`. When the count of open issues changes, the progress line of the review changes with it. An `Overstated` issue is finished: it leaves the Open count and is not implemented. The decisions keep their own markers: a decision this run needs that is still `🟡 Open` is never implemented.

After the edits of a unit, `../review-core/scripts/status-colors.py <review-file> --check` must pass; without `--check` the script sets the markers a writer left out, and nothing else.

How each edit is made, because other sessions may be taking decisions in the same file while the run goes on:

1. Re-read the file right before the edit; find the row and the lines by the issue's id, never by line number.
2. Change only that issue's cells and lines: its row in the Issues table (the Status cell; the table keeps its column count), its `**Status:**` line, its `**Actual:**` paragraph, its item of the Fix order. Never rewrite a table, a section or the file; never touch the Decisions block.
3. Check after the edit that the lines of other issues and all decisions read as before.
4. No document changes in a unit's branch. Every document change of the run — a documentation-only issue, the record a measurement or a code fix names, a doc comment that is a fix — is written by the parent in the last wave (§12); document lines that belong to decisions stay with `spec-sync`. When a fix names as its record a file that belongs to the review (the experiments table, the coverage map), the parent writes that part as well: an agent writes nothing under the review's work directory but its own artifact and its logs.

`00-run.md` gets a `7 Fixes` row for the run: the plan (the end time against the wave baseline), and per unit its end value with the commit.

## 12. The last wave: the documentation

**Informative issues — those that need only documentation — come last and are solved by the orchestrator.** They describe the code as it ends up, so they are written when nothing else will change it, and by the one agent that holds the whole run's results, so that documents never conflict and never describe a fix that moved.

**What counts as documentation-only:** the issue's Fix changes no executable code — documents, plan notes, decision records, READMEs, code comments and doc comments — and its Test is none, a links check, or a check of each statement against the code. An issue with both code and a document is a code unit; its document part waits for the last wave like any other.

**When:** after the last code unit is merged. In the plan these units carry `"docs": true`; the scheduler holds them behind every code unit, runs them one after another in the review's order on the orchestrator's line, and merges them once (§2.6). They are never in a brief, never in a worktree of their own, and never in the priority list.

**Who:** the parent. No subagent edits a document at all: not a documentation issue, not the record a measurement or a code fix names, not a doc comment. The numbers and the facts a unit produced are in its Results block (§6); the parent writes them.

**How:**

1. Take the units of the last wave in the order the schedule gives. For each, open the issue's Fix and its Where, and the Results blocks of the units whose records it carries.
2. Mark the issue `In progress` in the review (by the orchestrator, the last wave). Write on one branch, `fix/<review-stem>-docs`, cut from the base after the last code merge: one commit per issue, with the repository's conventions. Write what the issue asked for and nothing more; every statement is checked against the merged code, every link followed.
3. Run the project's document checks (a link checker, a lint of the plan, a policy test that reads a document), through `scripts/tlog.sh` as `<fix-id>-unit-<n>.log`.
4. Merge the branch once — the parent is the only merger (§8) — then record each issue `Done` with its **Actual** paragraph (§11): the files and sections changed, and the links and statements checked. The other statuses of §11 apply as they are: `Blocked (<what is missing>)` for a document that cannot be written yet, `Open` with a note for one that failed its checks.
5. In the report, the last wave is listed by issue with its checks.

Document lines that belong to a decision, not to an issue, are not written here: they go to the **spec worktree** through `spec-sync`, each as one `SD` row of `06-spec-changes.md`, status `Open` until a person or `--auto-approve-specs` approves it and [spec-apply](../spec-apply/SKILL.md) applies it. Autotake of a decision runs that skill at once; a decision a person takes later runs it then, and that take approves the rows its option notes list. **No fix waits for the approval of a spec-change row**: the ledger is the documents' business, landed after the run; a unit is held only by a `D` decision it follows, or by an `SD` its Decision pointer names (§13.4a).

## 13. Findings and refound decisions

A run finds what the review did not: behaviour no issue describes, an edge or a false premise of a taken decision, a test or harness weakness, a document debt. A finding never widens a fix — the fix stays the smallest diff that implements the taken option — and the parent of the run never takes, changes or reopens a decision. Findings are filed, the decisions they call for are written down with the evidence, a rereview beside the run autotakes every auto-takeable one and spec-syncs those takes, and only the work a blocking needs-human decision touches waits for a person.

### 13.1 The file

`<review-stem>-refindings<n>.md`, beside the review; `<n>` is one more than the highest index that exists, starting at 1. **One file per run:** a run appends every finding of that run to the same file, including findings that arrive while other fixes are still running. A resumed run (after a pause, a gateway limit, a weekend) is the same run and appends. The next index is used when a new run starts after the user has taken the decisions. The design folder's README links the latest. The parent alone writes it; an agent writes each finding to `07-fixes/<fix-id>-finding-<n>.md` as soon as it sees it, and never writes this file. The parent appends the finding as soon as that artifact exists, one finding at a time, and does not wait for the other fixes to finish. An `Overstated` issue is not a finding and is not written here.

Its shape follows the review's: a title; a scope paragraph (what the file is, the run, the base commit, where the evidence is); a **Decisions block** on top — `### R-Dn. <question>` with `**Status:** 🔴 Open` or `🟢 Taken: <option> (<date>)`, `**Relation:** New | Amends Dn | Reopens Dn`, `**Blocking:** yes | no`, the options with the recommended first and their trade-offs, the evidence (the RF ids, the logs), **Affects** (the units that intersect it, each with its reason; the merged units that followed the old decision, with their commits) and **Does not affect** (the units checked and found unrelated, with the reason); then the findings — `### RFn. <title>` with Where, Seen, Evidence, Kind, Affects, Severity (proposed), Direction (not a decision), Status; a closing *How to take them further*. Decisions are numbered `R-D` so they never collide with the review's `D`; explicit anchors (`<a id="rf1">`, `<a id="r-d1">`) as the plan files use them.

### 13.2 The kinds, and what each does

| Kind | What it is | Action |
| --- | --- | --- |
| Observation | outside every issue; a test, harness or machine weakness, a flake | recorded; if it keeps the base red, a harness or follow-up unit now (§13.5), as QG and QR were; otherwise a candidate for the next review |
| New behaviour | a defect or a gap the review did not describe | recorded with a proposed Fix and Test; a follow-up unit once its decision is taken, or at once when the fix has one shape and needs no option (§13.5) |
| Decision edge | the taken option's text misses a case, its rule still stands | the unit continues with the deviation recorded in its artifact and its Actual paragraph; the entry proposes an amendment (`Amends Dn`, `Blocking: no`) |
| Decision to take, change or reopen | the taken option cannot be implemented as written, its premise is false, or its result is harmful | `Blocking: yes` — the hold (§13.3) |
| Document debt | a line a design document, plan or README owes | recorded; the last wave and `spec-sync` write it |

### 13.3 The hold

1. **Trigger.** The parent writes the `R-Dn` with `Blocking: yes` — from a finding artifact, from a `blocked (decision Dn)` report, or from its own base check. The finding is appended as soon as the artifact exists.
2. **Analyse the intersections.** For every unit not `Done` and not `Overstated` — in flight, Open, held, parked — the parent reads whether it intersects the finding and its decision: (a) its Fix follows Dn (the issue's Decision pointer); (b) its lines (§2.2) touch a function, a struct, a statement or a region the finding's Where names — read in the code, as an edge is; (c) its regression test or its Fix relies on the behaviour the finding showed wrong or missing; (d) it is a follow-up born from the finding. A unit with any of these is **intersecting**: it stays `Paused`, held from the plan with `held: "R-Dn"`. A unit with none is **unrelated**: it keeps running, or it is scheduled normally. The analysis goes into the decision's entry (*Affects* / *Does not affect*, a reason per unit) and into the plan's *Re-plans*.
3. **Pause the intersecting units only.** An intersecting in-flight agent finishes the test command that runs (its teardown releases the slot) and is then stopped (`TaskStop`); the parent secures that worktree as a WIP commit (`WIP <id> (secured at the hold)`), releases its slot, and sets the unit `🟡 Paused (R-Dn)` in the review. An unrelated in-flight agent is not stopped. An unrelated Open unit can still start. Scheduling of unrelated units does not stop.
4. **Continue.** The run goes on at its width with the unrelated units; the hold's cost — the paused attempts and their lost context — is recorded under the entry.
5. **Tell the user at once:** the finding, the decision, what is paused and what kept running.

### 13.4 After the decision

`R-Dn` is taken into the review's Decisions block: by a person, or by a rereview that ran the decision gate and found the recommended option auto-takeable. Autotake of that decision always runs `spec-sync` for it. The parent copies `Taken: <option> (<date>)` into the entry. Then the parent re-plans: each paused unit's Fix is read against the taken option — where the review's Fix text still follows the old decision, the unit goes `🔴 Open` with the note *Fix text to be rewritten for R-Dn* until the Fix is rewritten for the taken option; then it resumes as `fix <id> #<n>` on its worktree. The merged units the entry lists are the user's call — revert (a unit of its own, scheduled like any other), amend or keep; the run never reverts on its own. The restart after a decision is a new run: the next file index.

### 13.4a Rereview beside the run

When the current refindings file has an Open decision, or the review holds issues for a follow-up review, this skill starts a rereview beside the run. The rereview does not pause the run. The rereview always autotakes:

1. Re-reads each held finding against the current code and the specs.
2. Runs the decision gate (C1–C7) on every decision those findings call for.
3. Takes every auto-takeable decision with its recommended option, and writes it into the review's Decisions block.
4. Runs `spec-sync` for every decision it just took: its edits go into the spec worktree as `SD` rows of `06-spec-changes.md` (`Open`; a person's take approves the rows its option notes list), and the Doc updates lines are marked proposed, not landed.
5. Moves every issue that needs no remaining needs-human decision into the review report this skill is running, with a Fix the run can brief, and places it on a related wave of the review's fix order.
6. Leaves every needs-human decision, and every issue that follows it, in the rereview file.

The parent of this skill still never takes a decision. Once the review shows a moved issue as `Open` with its decision taken, or with none needed, that issue is eligible and is scheduled like any other, without waiting for the rest of the rereview. Spec sync of an autotaken decision edits the design documents; it does not wait for the last wave, and the last wave still writes the documentation-only issues.

### 13.5 Follow-up units born from findings

A finding that must be fixed inside the run (a red base, a harness race) or whose decision is taken becomes a unit of the plan: an id of its own — a harness unit (`QG`, `QR`), a follow-up on a merged unit (`M2F`, `M21F`, `L20F`), a new-behaviour fix under its `RF` id — and a brief the parent writes from the entry: Where, Seen, Evidence, the taken decision or why none is needed, the test to write (red before where a fault hook or an inverted assertion can show it; a pin otherwise). It has no row in the review (it is recorded in the plan, the integration log and the entry), it counts toward the width, and it is labelled `fix <id>`.

### 13.6 What the review shows

A held unit's row and Status line read `🟡 Paused (R-Dn: <refindings file>)`; its Fix-order item gets `🟡 **Paused** since <date> (R-Dn)`; after the decision, `🔴 Open` with *Fix text to be rewritten for R-Dn* where that is so. An overstated unit's row and Status line read `🟢 Overstated` with the reason; its Fix-order item gets `🟢 **Overstated on <date>** (<the reason>)`. Decisions are never touched.

## 14. Re-estimate before a fix

The parent re-estimates every eligible code fix on the base as it is then, before the worktree is cut, and writes the result into `07-fixes/<fix-id>.md`. A documentation-only issue is re-estimated for reach only: the document a reader or a check uses is the path.

1. **Reach.** Name the production callers and the tests that reach the code the fix changes. The fix is eligible when a production path reaches that code, or when a test reaches it. Test hardening and test fixes stay eligible when a test reaches the code. When the finding depends on a stored value, a scratch test that changes that value does not keep the fix eligible. The issue follows the reachable stored value rule in [../review-core/oracle.md](../review-core/oracle.md) §2a. When neither a production path nor a test reaches it, mark the issue `🟢 Overstated`, write the callers and tests that were checked, and do not implement the fix. This case is not a refinding.
2. **The fix itself.** Re-read the taken decision and the **Fix**. If the fix does not match the code, or a smaller fix exists that the taken option does not allow, mark the issue `🟡 Paused` and append the finding to the current refindings file. The parent does not choose a new option.
3. **Complexity and win.** Count the new branches, new state, new locks, new helpers and new error paths the fix would add, against those already in the functions named in **Where**. The complexity has doubled when the fix adds at least as much of that as those functions already contain. A correctness or security defect that a production caller or a test can hit is a large win. A performance issue is a large win only when a measurement shows it; the measurement runs before the fix is accepted. A log line, a counter with no reader, or a check for a state neither production nor a test reaches is a small win. A small win together with doubled complexity is `🟢 Overstated`, with both counts in the note. This case is not a refinding.

An issue marked `Overstated` stays in the review with that note. It is not scheduled, and a later run does not pick it up.

## 15. Oracle gate, unfixed re-run, and recheck

The review oracle is the gate of the fix ([../review-core/oracle.md](../review-core/oracle.md)). The scratch proof is a starting point. The committed test is the project's permanent test of the same oracle.

### 15.1 Promotion

When the unit starts, the parent copies `tests/<issue-id>/` into the fix worktree when that directory exists. The fix agent may rewrite the scratch proof for the project's test layout, helpers, and names. The committed test keeps the same input class and the same failing assertion. Issue ids never go into the shipped test.

A kind `blocked` oracle is promoted by writing the first real test. A kind `none` issue has no test gate. A kind `measure` issue is gated by its numbers. A kind `pin` test follows the pin rule in the brief.

### 15.2 Unfixed re-run

After the fix agent returns and the regression test has passed on the fixed code, the parent:

1. Notes the fix commit and the production files the commit changed.
2. Restores those production files to the unit's pre-fix base (`git checkout <pre-fix> -- <production files>`), and leaves the regression test in place.
3. Runs the regression test through `scripts/tlog.sh` as `<fix-id>-unfixed-<n>.log`. A `negative` test must fail, and the failure must match the oracle. A `pin` test is checked with its mutation.
4. Restores the production files from the fix commit (`git checkout HEAD -- <production files>`).

A test that still passes on the unfixed code is sent back. A failure for a different reason than the review recorded is a recheck trigger.

With `--in-place`, the same restore runs on the base checkout, and the production files are put back before the next unit starts.

### 15.3 Recheck

Spawn `recheck <id>` when any of these is true: the committed test's assertion, input, or setup differs from the review oracle; `07-fixes/<fix-id>-test.md` exists; the unfixed re-run failed for a different reason than the review recorded; the issue is Critical or High.

The rechecker reads the review oracle, the kept scratch proof, the committed test, the unfixed failure log, and the test-change note. It does not read the fix agent's conclusion. It writes `07-fixes/<fix-id>-recheck.md`.

| Verdict | What happens |
| --- | --- |
| `accepted` | the committed test still proves the finding |
| `test adjusted` | the review test was wrong; the new oracle still fails on the unfixed code; the note stays |
| `test weakened` | restore the oracle; the fix is rewritten |
| `fix incomplete` | the test is sound; the production change does not make the oracle pass for the right reason |

The merge waits for `accepted` or `test adjusted`. A `test weakened` or `fix incomplete` verdict returns the issue to `Open`.

## 16. Issues a fix closed or broke

The rule and the script are in [../review-core/closure.md](../review-core/closure.md). In a run:

1. Before the first unit starts, `issue-closure.py <workdir> check` exits 0. A review written before `oracle.json` existed gets one beside each scratch proof first, from its `README.md`.
2. When a unit is merged, its `oracle.json` points to the promoted test ([../review-core/oracle.md](../review-core/oracle.md) §5). Then `run --before <base before the merge> --after <base after it> --fix <id>`. These are test and build commands: none runs inside a measurement window. Results at a commit are kept, so the next merge reuses this one's `after`.
3. The parent reads each pending row and runs `resolve`. `closed`: the issue is recorded (§11), and its unit is removed from the plan if it has not started. When its agent is running, the agent finishes; a diff that is now only the test is merged as the regression test, and one that still changes production code means the issue was not closed.
4. `regression`: an interaction between two units, handled as §8 item 4.
5. At the end, `status` exits 0 and `clean` removes the worktree. With `--no-merge` there is no merged base to test: the report says that closures were not checked.

