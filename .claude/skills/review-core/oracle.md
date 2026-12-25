# Oracle and scratch proof

Used by every review skill when it records a finding's test, and by [implement-fixes](../implement-fixes/SKILL.md) when it promotes that test into the repository. The review keeps the **oracle**. The scratch file is the proof that the oracle failed on the reviewed code. The repository test is the promoted form of the same oracle.

## 1. Three layers

| Layer | Where | Role |
| --- | --- | --- |
| Oracle | the issue's **Test** line, and the matching row of `04-experiments.md` | input, the assertion that fails on the reviewed code, the observed failure |
| Scratch proof | `<workdir>/tests/<issue-id>/` | the test that actually ran, plus `README.md` naming the failing assertion and the command |
| Regression test | the repository, written by `implement-fixes` | the project's permanent test of the same oracle |

`.review-work/` is gitignored, so the **Test** line itself carries the oracle even when the work directory is gone. The issue links `tests/<issue-id>/` when a scratch proof ran.

The checkout is never edited for a review experiment. Scratch proofs are written under the work directory and run from the mutation worktree, or from a copy of the reviewed code. `--keep-tests` keeps the mutation worktree; scratch proofs stay in `tests/` either way. The source tree stays clean.

## 2. Evidence kind

Every issue records one kind on its **Test** line.

| Kind | Fails on the reviewed code? | Gate of the fix |
| --- | --- | --- |
| `negative` | yes | the same oracle fails before the change and passes after |
| `pin` | no; it fails under the recorded mutation | the pin test fails with the mutation and passes when the mutation is reverted |
| `measure` | numbers, not pass/fail | the measurement after the fix, with the numbers in the review |
| `blocked` | sketch only | `implement-fixes` writes the first real test; that test fails before the change |
| `none` | documentation, or `Overstated` | no test gate; the reason is written |

Write a `negative` oracle for every confirmed **Live** finding a local test can reach at the level §2b sets. A **Latent** finding gets one when its precondition can be set up. A precondition a production writer or a Build-only writer (§2a), or a live input, can produce may be set up. A test that alters a stored value proves only how the reader behaves. It does not show a writer. A Low issue whose Test is a post-fix table may stay a sketch until the fix; the review says so with kind `blocked` or `none` and the reason. A PR whose author is not a member of the repository, reviewed after the caller answered no to running that code, gets kind `blocked` with the reason *untrusted author* for every finding whose test would run the PR's code; after `--run-untrusted` or a yes, the test runs in a container ([change-source.md](change-source.md)) and its kind is the ordinary one. Blocked is not Confirmed: a Live finding whose proving test was blocked stays Live only after the full path is read, including every step after the write and the caller's failure path.

## 2a. Reachable stored value

When a finding depends on a bad stored value, Reach names the writer, the code that writes the value, and the source showing that this writer runs, or has run, against a store the reviewed code reads. Values stored before the change count.

| Result | Meaning |
| --- | --- |
| **Shown** | all three are named. The finding stays eligible. |
| **Build-only** | the only writers left are named test builds, or test builds and builds nobody can place, and no source says whether their data is kept. The finding stays an issue, limited to those builds, and a person checks it. See below. |
| **Excluded** | no writer can produce the value, or a rule of the original specification excludes every writer that can. The finding is `Overstated` and cites the code or rule. A claim made only by the change under review does not exclude a writer. A rule that says every released build writes the value does not exclude a published build whose code does not write it. |
| **Unknown** | a writer could produce the value, but no source says whether it runs. This is a question for the author, not an issue. Record it in `04-verification.md` with the missing fact, and name it in the review's summary and in the close report. |

A **production writer** is a writer that is Shown.

**How the result is reached.** The facts come from [scripts/stored-writers.py](scripts/stored-writers.py), not from memory:

1. Step 2 writes `02-stored-records.json`: each stored record whose format the change alters, its new fields, the code that reads it, and the version names that reader accepts. `stored-writers.py <workdir> builds` then lists every published build and whether it writes the new field (`02-stored-builds.md`). It exits 1 when the reviewed code itself does not show the field, because then the search is wrong.
2. Verification answers these questions in this order, for each record and finding, in `04-stored-values.json`:
   1. Which builds write the old format? None: **Excluded**.
   2. Does the reviewed code read what they stored? A build is blocked by its version name only when the reader refuses that name, and by a rule only when the rule fits what that build does. Say what the reader does with an empty version name. All blocked: **Excluded**.
   3. Is one of the builds left a production release, or does a source say its data is kept? **Shown**.
   4. Is one of them a test build? **Build-only**.
   5. Otherwise nobody can say where they ran: **Unknown**.
3. A finding that was proposed as High or Critical gets a **second opinion** from a fresh agent, `disprove <record>`. Its brief holds the code paths, `02-stored-builds.md`, the rule register and this section, and asks it to show that no writer the reviewed code reads can store the value. It is not told the issue, its severity or the parent's result. When the two results differ, the decision stays open for a person.
4. `stored-writers.py <workdir> check` must exit 0 before Step 5. It derives the result from the rows and refuses a build with no row, a missing source, rule list, second opinion or manual check, and a Build-only finding rated High.

**What counts as a source.** A release, a deployment record, or a statement in the specification or advisory that names the writer. The reader accepting the row, the default version name in the source, or a scratch test is not a source. Before writing Shown, list the register rules about this record and say why none of them excludes the writer. Two builds can carry one version name and store different formats, so a matching name is not proof of the format. A build is `test` when its release notes or a specification limit it to a test. It is `production` when it is a plain release with no such limit, or a deployment record names it. A tag with a suffix, or with no release, is `unclear` until a source places it. GitHub's pre-release flag is not a source.

**A Build-only finding** is written this way:

- The title and **When** name the build: `Latent (only data stored by <build>)`. **Reach** says that no other writer is known, and links the release.
- The severity is rated for the deployments that build is known to run on, not for production.
- **Fix** starts with the manual check: the exact question, where to look, and who can answer. It then says what each answer means: no kept data closes the issue as `Overstated`; kept data makes the writer Shown, and severity and decision are written again.
- The issue has a decision. Its first option is the manual check, with no code change when no data is kept. The repairs follow it, for the case where data is kept. The verdict is `needs-human (C7)`: the fact the decision rests on is not known. It is never auto-taken.
- Findings that depend on the same build name the same check, so a person answers it once.
- The review's summary and the close report list the check and the issues that wait for it, from the table in `04-stored-values.md`.
- When a person answers, run `stored-writers.py <workdir> answer <check-id> --data kept|not-kept --by "<who>" --source "<what they looked at>"`. It names every issue to close or to rate again. Change the review, then run `check --review <review-file>`.
- When a register rule says no such build exists, record the conflict between the rule and the build.

This rule comes before the general reach rule. A test that reaches the reader, new or already in the repository, does not keep a finding eligible when its stored value is Excluded or Unknown. A missing test of the reader is a separate test-coverage finding.

A rule about one kind of stored record excludes writers of that record only. Judge each stored record on its own, even when a value is later copied from one into another.

## 2b. Experiment level

A framework that calls the code decides which call sequences production can produce. A test that calls that code without the framework can reach states production never reaches, and its failure then proves only how the code behaves on an input nobody sends. Each experiment therefore records the level at which it reaches the code, and only two levels confirm a finding.

| Level | What it does | Confirms a finding? |
| --- | --- | --- |
| `unit` | tests code no framework calls: a parser, an encoder, a compare, a pure helper | yes |
| `framework` | builds the framework that calls the code with its production settings, enters through its public entry, and runs every step of its recorded call order between the events the finding names | yes |
| `reader` | calls code a framework calls without that framework, skips one of its steps, runs outside a lock it holds, or installs a hook or option production does not set | no: it shows how the reader behaves |

- **The level follows the map.** The function in **Where** is looked up in `02-frameworks.json` (written in Step 2, format in the design review's reference.md, "Framework boundary"). A function in a framework's `loci` is tested at level `framework`; a `unit` test of it is refused.
- **Every deviation is written down.** A setting that differs from production, a hook added, or a step left out is a deviation, written as `<option>=<value> (production <value>) for <precondition>`. A deviation is allowed only to reach a precondition the finding states sooner, and never one that contradicts the claim: a pool of one is fine for "the pool is full" and not for "while a slot remains".
- **An interleaving goes through the framework.** A race is forced by calling the framework's public entry from several goroutines or tasks, and the experiment cites the framework lock code that allows that interleaving. Calling the code's own methods out of order is `reader`.
- **The harness is checked first.** The same harness runs the normal sequence and passes before its failure counts: `control: PASS (<test>)`.
- **No harness is `Blocked`, then a reading.** When the framework cannot be built locally, the experiment is `Blocked` and the framework code decides: `precondition: shown <path>:<line>` keeps the finding `Latent`, `precondition: ruled out <path>:<line>` makes it `Overstated`.
- **A `reader` experiment is recorded, not used.** Its row says `keeps: no (<why>)`, `keeps: <framework experiment id>`, or `keeps: reading <path>:<line>` from the framework's code. A finding with only `reader` evidence is `Overstated`.

A row of `04-experiments.md` that tested a finding carries `level` and `where: <file>::<symbol>`; at level `framework` also `framework` (a name from `02-frameworks.json`), `steps`, `deviations` and `control`. A negative `oracle.json` carries `"level"`, `unit` or `framework`: a `reader` probe never becomes the gate of a fix. [scripts/experiment-check.py](scripts/experiment-check.py) `<workdir> check --code <reviewed code>` checks all of it and exits 0 before Step 4c is complete.

## 3. The Test line

The **Test** line names today's failure:

1. kind, and the level (§2b)
2. the input that hits the defect
3. the assertion that fails on the reviewed code
4. the observed failure, or `blocked` with the missing harness
5. a link to `tests/<issue-id>/` when a scratch proof ran
6. the post-fix expectation, as a second sentence

A line that only describes the test that should exist after the fix is incomplete: a test written to the desired end state can pass without proving the defect was there.

The assertion keeps every precondition the finding states. When the finding says the defect shows only in a narrower state (while capacity remains, after a timeout fires, under a non-default option), the test sets that state up and asserts it before the failing check; a test that reaches only a weaker state confirms the weaker claim, and the finding is rewritten to that claim or dropped.

Example:

```
**Test:** kind `negative`. Input: `CloseBatch` with `Items: [nil]`. Assertion: the call returns an error. Observed: panic `invalid memory address` (E1). Scratch proof: `.review-work/<stem>/tests/L3/`. After the fix: the same call returns an error and does not panic.
```

## 4. Scratch proof directory

For each issue whose kind is `negative` or `pin` and whose test ran:

```
tests/<issue-id>/
  README.md     kind, command, failing assertion, observed failure, experiment id
  oracle.json   the same, for a script to run again
  <test files>
```

`oracle.json` lets [scripts/issue-closure.py](scripts/issue-closure.py) run the proof at another commit ([closure.md](closure.md)):

```json
{
  "issue": "L3",
  "kind": "negative",
  "level": "unit",
  "files": {"close_batch_test.go": "pkg/close_batch_test.go"},
  "cwd": "pkg",
  "command": "<the project's test runner> -run '^TestCloseBatchNilItem$'",
  "expect_run": "TestCloseBatchNilItem",
  "expect_fail": "expected an error, got nil"
}
```

`files` maps each scratch file to its place in the repository. `expect_run` is a regex of the output that shows the test ran: many runners exit 0 when the name matches no test, and that is not a pass. `expect_fail` is a regex of the recorded failure, required for `negative`. `level` is the experiment's level (§2b), required for `negative`. The command carries whatever environment it needs.

`04-experiments.md` still records the hypothesis, the code, the command, and the outcome. The files in `tests/<issue-id>/` are what `implement-fixes` copies. A `blocked` issue keeps the sketch in `04-experiments.md` and in the **Test** line; `tests/<issue-id>/` is omitted.

Issue ids (`L3`, `H1`) belong in the work directory and in the review. They never go into test names, comments, or assertion messages of a file that will ship with the code.

## 5. Promotion

`implement-fixes` copies `tests/<issue-id>/` into the fix worktree when the unit starts. The fix agent may rewrite the scratch proof for the project's test layout, helpers, and names. The committed test must still implement the same oracle: same input class, same failing assertion.

A test change is allowed when the review test is wrong. Before that change, the agent writes `07-fixes/<fix-id>-test.md`: what was wrong, the old assertion, the new assertion, and why the new test still fails on the unfixed code. A test change with no such note is sent back.

A `blocked` oracle is promoted by writing the first real test; that test fails before the change. A `none` issue has no test gate. A `pin` test follows the pin rule in the table above. A `measure` issue is gated by its numbers.

When the promoted test is merged, the parent updates `oracle.json`: `files` becomes `{}`, and the command, `expect_run` and `expect_fail` name the repository's test. The scratch copy would otherwise collide with it.

## 6. Parent check

After the fix agent returns, the parent:

1. Runs the regression test on the fixed code. It must pass.
2. Restores the production files to the pre-fix base, keeps the regression test, and runs it again. A `negative` test must fail, and the failure must match the oracle. A `pin` test follows its mutation check.
3. When the committed test differs from the kept scratch proof in assertion, input, or setup, records the diff in `07-fixes/<fix-id>-test.md` if the agent has not already written it.

A test that still passes on the unfixed code is sent back.

## 7. Blind recheck

Spawn `recheck <id>` when any of these is true:

- the committed test's assertion, input, or setup differs from the review oracle
- `07-fixes/<fix-id>-test.md` exists
- the unfixed re-run failed for a different reason than the review recorded
- the issue is Critical or High

The rechecker reads the review oracle, the kept scratch proof, the committed test, the unfixed failure log, and the test-change note. It does not read the fix agent's conclusion. It writes `07-fixes/<fix-id>-recheck.md`.

| Verdict | What happens |
| --- | --- |
| `accepted` | the committed test still proves the finding |
| `test adjusted` | the review test was wrong; the new oracle still fails on the unfixed code; the note stays |
| `test weakened` | restore the oracle; the fix is rewritten |
| `fix incomplete` | the test is sound; the production change does not make the oracle pass for the right reason |

The merge waits for `accepted` or `test adjusted`. A `test weakened` or `fix incomplete` verdict returns the issue to `Open`.
