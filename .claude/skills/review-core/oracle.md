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

Write a `negative` oracle for every confirmed **Live** finding a local unit or mock test can reach. A **Latent** finding gets one when its precondition can be set up. A Low issue whose Test is a post-fix table may stay a sketch until the fix; the review says so with kind `blocked` or `none` and the reason. A PR whose author is not a member of the repository, reviewed without `--run-untrusted`, gets kind `blocked` with the reason *untrusted author* for every finding whose test would run the PR's code; with the flag the test runs in a container ([change-source.md](change-source.md)) and its kind is the ordinary one.

## 3. The Test line

The **Test** line names today's failure:

1. kind
2. the input that hits the defect
3. the assertion that fails on the reviewed code
4. the observed failure, or `blocked` with the missing harness
5. a link to `tests/<issue-id>/` when a scratch proof ran
6. the post-fix expectation, as a second sentence

A line that only describes the test that should exist after the fix is incomplete: a test written to the desired end state can pass without proving the defect was there.

Example:

```
**Test:** kind `negative`. Input: `VerifyDevshardSettlement` with `HostStats: [nil]`. Assertion: the call returns an error. Observed: panic `invalid memory address` (E1). Scratch proof: `.review-work/<stem>/tests/L3/`. After the fix: the same call returns an error and does not panic.
```

## 4. Scratch proof directory

For each issue whose kind is `negative` or `pin` and whose test ran:

```
tests/<issue-id>/
  README.md     kind, command, failing assertion, observed failure, experiment id
  <test files>
```

`04-experiments.md` still records the hypothesis, the code, the command, and the outcome. The files in `tests/<issue-id>/` are what `implement-fixes` copies. A `blocked` issue keeps the sketch in `04-experiments.md` and in the **Test** line; `tests/<issue-id>/` is omitted.

Issue ids (`L3`, `H1`) belong in the work directory and in the review. They never go into test names, comments, or assertion messages of a file that will ship with the code.

## 5. Promotion

`implement-fixes` copies `tests/<issue-id>/` into the fix worktree when the unit starts. The fix agent may rewrite the scratch proof for the project's test layout, helpers, and names. The committed test must still implement the same oracle: same input class, same failing assertion.

A test change is allowed when the review test is wrong. Before that change, the agent writes `07-fixes/<fix-id>-test.md`: what was wrong, the old assertion, the new assertion, and why the new test still fails on the unfixed code. A test change with no such note is sent back.

A `blocked` oracle is promoted by writing the first real test; that test fails before the change. A `none` issue has no test gate. A `pin` test follows the pin rule in the table above. A `measure` issue is gated by its numbers.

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
