# Challenge and merge

Used by every review skill after its experiments and before its decisions: [design-code-review-v2](../design-code-review-v2/SKILL.md) as Step 4d, [security-audit-review](../security-audit-review/SKILL.md) as Phase 3c. It also runs alone on a finished review.

The steps before this one ask whether the code path exists. This one asks the opposite: **is there a reason this issue does not matter?** An agent that wrote none of the findings reads each one against the code and joins the ones that are the same problem. It runs before the decisions, so that no decision is taken for an issue that is about to close.

It is a reading, not a test campaign. Most issues are settled by reading every caller and searching the tests; reading only the function in **Where** is not enough.

## 1. When it runs

| Entry | Issues it covers | Where the results go |
| --- | --- | --- |
| Step 4d / Phase 3c of a review | every issue `04-verification.md` kept open | Steps 5 and 6 read `04-challenge.json` after `04-verification.md`; where they differ, the challenge wins |
| `challenge <review-file>` on a finished review | every `Open` issue | the parent edits the review file (§5) |
| an issue or a decision closed later, by a person or by a fix | the issues that rest on it, or share its decision, rule or stored record | the same |

    python3 .claude/skills/review-core/scripts/challenge.py <workdir> init                      # from 04-verification.md
    python3 .claude/skills/review-core/scripts/challenge.py <workdir> init --review <review>    # from a finished review

`init` writes `04-challenge.json` with one empty row per issue. A row such as `L6–L18` becomes thirteen rows: no issue is judged as part of a group.

## 2. The agent

One agent, `challenge issues`, that wrote none of the findings; above about eight issues, shards `challenge issues #<n>` of at most eight issues each, run in parallel, whose rows the parent joins. Its brief holds this file, the paths of the work directory's `01-*` to `04-*` files and of the reviewed code, and any answer a person gave (a manual check, a ruling). It does not hold the parent's opinion of any issue. `keep` is as good an answer as `overstated`.

**Budget: 20 minutes of awake time for the whole phase**, enforced by the parent, not by the agent: the agent sees no clock.

- The agent writes **each row as soon as it decides it**, with `challenge.py <workdir> set <id> '<json>'`, never all rows at the end; a stopped run keeps what it decided.
- The parent watches it ([subagent-watch.md](subagent-watch.md)): a manifest row with `04-challenge.json` as the artifact and `watch-agents.py <workdir>/agents.watch --budget-seconds 1200`. Time the machine slept is not counted. On `OVER_BUDGET` the parent stops the agent and runs `challenge.py <workdir> stop`: every row still without a result becomes `keep`, unsettled, and stays `Open`.

It writes `04-challenge.json` and `04-challenge-logs/` only. A probe or mutant runs in the mutation worktree, which is reset after each one; never in the checkout.

## 3. Merge

Two issues are one when **one change or one test would settle both**. A shared rule, file or decision is not enough. A missing test for a defect that is itself an issue is that issue's regression test only when the defect's **Test** line already requires that case: it then merges into that issue when the issue stays, and closes with it (`depends`) when it closes. A coverage-map gap whose case the defect's Test line does not name stays its own Low `test` issue. The survivor is the one with the higher severity; at equal severity, the one whose fix the other needs, else the lower number. A merged row keeps `flow` (the line the survivor's **Flow** gains) and `test` (the test still needed, or `none`), and takes the survivor's result.

## 4. Read each issue

Decide from the code first and read the finding's note after: the note describes the function in **Where**, and the guard may sit outside it. First say what kind of issue it is: `defect` (the code does something wrong) or `test` (a test is missing). Then read:

- **every caller** of the function in **Where**, found by a search for its name, up to the entry point; and what runs before it there: the startup order, the handler or decorator chain. A check a caller makes first is a guard of this issue.
- **what runs after it**, when the finding says a later delivery, retry, or second call writes the same state again: every decorator or handler that runs after the write, and the caller's failure path. A later check that fails the call, plus a cache or store that discards writes on error, is a guard. A retry that cannot finish the call with success does not leave the second write in place.
- **the framework that calls it**, when **Where** is reached through an interface a framework or runtime calls (an HTTP server, a scheduler, a callback, a queue consumer): the search by name stops at that interface, so read the framework's call into it in the module cache or vendored source, starting from its row in `02-frameworks.json` and checking that row against the source, and what the framework holds and runs around that call: the locks, the order of its steps, the checks before it, and whether the call returns before the next one starts.
- **one level down**: every function the caller calls before the one in **Where**, read to its end, not its first lines. A check inside such a callee is a guard too: `buildServer` calls `CreateSession`, and `CreateSession` refuses a stored version that differs.
- for a `test` issue, **the whole test suite**, searched for the symbol or value the missing test would pin, not only the nearest test. An integration or end-to-end test that fails counts. Read each test you rely on in full: a whole-struct comparison (`require.Equal(want, got)`) asserts every field, also the one the test's name does not mention.

Look for one of these:

| Reason | It means | `at` points to |
| --- | --- | --- |
| `guarded` | another check stops it on every path in **Where** | the guard |
| `covered` | an existing test already fails when this goes wrong, also when the finding itself names that test | that test function |
| `cannot-happen` | the language, a library or the function's inputs rule it out; a test would only feed an input no writer or caller produces | the declaration or code that shows it |
| `unreached` | neither production code nor a test reaches the code the fix changes | the only caller, or the function |
| `cost` | the win is small and the complexity at least doubles | the function, with both counts in `why` |
| `excluded` | no writer can store the value ([oracle.md](oracle.md) §2a), or a person ruled the value out | the code, or `04-stored-values.md::<value>` |
| `depends` | the issue it rests on is closed; for a `test` issue, the defect it would catch | — (`depends_on` names it) |

None found: `keep`. A kept row lists in `read` the callers, callees and tests it read (`file::symbol`, at least two), and the framework file that makes the call when a framework calls **Where** (an absolute path into the module cache or vendored tree), and a kept `test` row names in `defect` the issue it is the regression test of, or `none`. A kept `defect` row lists in `before` every call made before the function in **Where**, each as `{"call", "looked_for", "at"}`: the check looked for and the `file::symbol` read to its end that lacks it; `[]` when nothing runs before it. The same row lists in `after` every call made after that function on the same entry, and the caller's failure path, in the same shape; `[]` when nothing runs after it and a failed call keeps its writes. A challenge can also find that an issue is worse than written, or wrongly rated; write it in `why` and set `severity`.

**A `covered` close is proved by a run, not by reading.** When the reading finds a test that should catch the defect, put the defect in and run that test: the close needs the run in which it fails. Reading decides only that no such test exists. Any other run happens only when the reading does not decide the issue. At most one run per issue. Then:

- one package, the named tests with the project's own runner and an exact filter, inside `timeout 300`; first the same test without the change, which must pass, so a failure is the change's. The runner and the filter come from the reviewed project's own files (`AGENTS.md`, `CONTRIBUTING.md`, the Makefile, or the module file), never from a default of one language;
- never a mutant that can wait forever: no edit to a loop bound, retry, wait, lock, deadline or stop signal;
- a run that hits its limit decides nothing: reset, and decide from the reading.

When the phase runs as several shards, each shard has its own copy of the mutation worktree, so two shards never run a change in the same files.

**Rules for closing.** A wrong `keep` costs a person a minute; a wrong close loses a real defect. So a doubt is `keep`, and an argued close needs a second key.

- **Proved** closes: `depends` on a closed issue; `excluded` by a person's ruling (`ruling` quotes it); `covered` with a run in which the named test fails. **Argued** closes: `guarded`, `cannot-happen`, `unreached`, `cost`, and `covered` by reading.
- A **Critical or High** issue goes **to a person** (`needs_person: true`; the issue stays `Open` with the challenge's reason beside it).
- A close below High goes to `defend issues` (§4, Second key). The defender reads with extra care, and its brief says so, when the issue is Medium, cites a rule the change states (`stated` in `01-rules.md`, through the issue's `rules` or `stated_rule`), or is Latent and closed as `guarded`. Only when the defender reopens it does the issue come to a person, as a disagreement between the two agents.
- **A guard the finding already names is not new evidence.** It cannot close the issue, not even through a person: it is why the issue is Latent.
- **That rule is for guards, not tests.** A guard hides a defect that is still in the code; a test that already fails when the defect comes in leaves no defect to hide. So when the finding names a test that pins the code (for two copies, "Pin `TestRoundTrip`. Barrier none."), the issue is `covered` by that test, with `at` pointing at it.
- A guard counts only in the same program as **Where**, ahead of it on **every** entry point. A check in another binary (a gateway for a host), on the chain, in a client or inside a library the code calls does not, since a caller can skip it.
- A framework that calls the code is not such a library. When **Where** can be reached only through that framework in the configuration the change runs in, the framework's locks, its order of steps and the checks it runs before every call into **Where** are guards (`guarded`), or make the case `cannot-happen`; `at` names the framework file, by absolute path, and function.
- One reason closes, on its own. "Guarded here, and correct there" is a dispute with the finding: `keep`, with the dispute in `why`.
- A guard that a caller applies counts only when every caller applies it.
- Two copies of a rule that a test already keeps equal are `covered`. An encoder and its decoder are one rule's two directions, not two copies.
- When the reading covers only some paths of **Where**, the issue stays, narrowed to the rest.

**Second key.** Every row that would close without a person goes to a second agent, except `depends` and a close on a person's `ruling` (the ruling is the person's key), `defend issues`, that wrote neither the finding nor the challenge. It gets only those rows, the findings and the code, and looks for one input, caller or entry point on which the issue still happens. When a framework calls **Where**, that input or entry point is one the framework's call order allows; a `reader` experiment ([oracle.md](oracle.md) §2b) is not one. It writes `defense: {"result": "upheld" | "reopen", "why"}` on each with `challenge.py set`. A `reopen` makes the row `keep`. Same budget and watcher as §2, 10 minutes.

### The row

```json
{"id": "L4", "kind": "test", "severity": "Low", "result": "overstated", "reason": "covered",
 "at": "pkg/codec_test.go::TestRoundTrip",
 "why": "The round-trip test compares every field, so dropping Model on either side fails it."}
{"id": "M2", "kind": "defect", "severity": "Medium", "result": "keep",
 "read": ["cmd/host/main.go::buildServer", "cmd/host/main.go::main", "storage/store.go::OpenStore", "storage/store_test.go::TestCreateSession"],
 "before": [{"call": "store.OpenStore", "looked_for": "a stored-version compare", "at": "storage/store.go::OpenStore"}],
 "after": [],
 "why": "OpenStore opens the file and reads no session row; no caller checks the stored version before recoverHostState, and no test feeds it another version."}
```

`kind` is on every row; `init` copies `when`, `rules` and `note` from `04-verification.md`. `depends_on`, `defect`, `read`, `before`, `after`, `needs_person`, `ruling`, `defense`, `stated_rule` (the rule id, when the issue breaks a rule the change states), `into` / `flow` / `test` (a merge) and `run` appear when they apply. A run is `{"command", "log", "failed": [...]}`.

## 5. The parent

1. Watch the agent with the budget (§2); on `OVER_BUDGET` stop it and run `challenge.py <workdir> stop`.
2. Run `challenge.py <workdir> check --code <reviewed code>`. It names the rows that need a person and the rows that need the second key; set the first `needs_person`, then run `defend issues` on the second (§4), and set every `reopen` row back to `keep`. Repeat until it exits 0. A row the defender reopened goes to the decisions as a question that shows both agents' reasons.
3. **Read the `at` of every `overstated` and `merge` row** in the code. When it does not hold, set the row back to `keep` with the reason. **Re-read every kept row whose `why` says a caller "does not" check or a test "never" asserts**: open the `at` of each `before` and `after` entry and the tests in `read`, and when the claim is false, challenge that row again.
4. Run `challenge.py <workdir> render`, which writes `04-challenge.md`.
5. In a review, Step 5 starts from the kept issues only; a Critical or High issue the challenge would close goes to the decisions as a question ("the challenge says overstated, because …"). A decision left with no kept issue is not written.
6. On a finished review, edit the review file: `🟢 Overstated (<reason>)`; `🟢 Done (merged into <id>)` with the child's flow line and test added to the survivor; the new severities. A decision whose every issue closed gets `Closed`, unless a person took it: then the close report names it.
7. After the review is written, run the check again with `--review <review-file>`.

The review's method line says how many issues were challenged, merged, overstated, left for a person, and left unsettled when the budget ran out.
