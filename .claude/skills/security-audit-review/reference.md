# Security audit reference: attack classes, briefs, rubrics

Used by [SKILL.md](SKILL.md). This is the only long security checklist: [design-code-review-v2](../design-code-review-v2/reference.md) keeps a short lens for step reviews and escalates here. The work directory, the rule register, the decision gate (criteria C1–C7), the report skeleton, and spec sync are the shared modules in [../review-core/README.md](../review-core/README.md); this file defines only the security analysis. The checklists are the fallback when a Trail of Bits or Cloudflare skill is not installed; with them installed, the same questions are put to the skill and its output is verified here.

---

## Attack classes (ledger columns)

The coverage ledger has one row per (trust boundary × attack class). "Kind" in the issues table is the attack class.

| Class | Question | Typical sinks |
| --- | --- | --- |
| `injection` | Can input change the meaning of a query, header, path, or command? | SQL/SurrealQL built with `format!`, identifiers quoted without escaping, `LIKE` patterns, HTTP headers, shell/Docker arguments, file paths |
| `validation` | Is every input checked for type, length, charset, range, and emptiness at the boundary? | Casts (`as u32`), negative and `MAX` values, unbounded strings, record ids, enum text |
| `unmarshalling` | Does parsing of bytes, text, or JSON from outside trust its input? | Custom parsers, length-prefixed decoders, `Display`-text parsers, response index loops, silent fallbacks to `0`/`None`/`Ok` |
| `classification` | Is behaviour chosen by matching text that data can influence? | Error-class lists by `contains`, guard replies by substring, log-based decisions |
| `poisoning` | Can a bad value be stored once and replayed or retried forever? | Replication logs, item and commit tables, `rids` deletion lists, schema DDL, queue entries |
| `resource-exhaustion` | Can input make the process or a node allocate, read, or loop without bound? | Unbounded `LIMIT`, response bodies into memory, batches bounded by count only, temp files, in-memory queues, retry loops without a cap |
| `state-wedge` | Can an input leave the system in a state with no exit? | Occupied sequence numbers, `failed`/`joining` states without an owner, panics on input in a long-running task, stuck leases |
| `authz` | Who may do what, and is it enforced at the sink? | Root credentials everywhere, read paths without a read-only role, missing fence checks on control-plane writes, TOCTOU between a check and a write |
| `transport` | Is data protected between components? | Plaintext WebSocket/HTTP off loopback, probes without TLS, default credentials allowed off loopback |
| `filesystem` | Are files created and read safely? | Predictable temp names, symlink following, unbounded spool, path traversal, files leaked on error |
| `secrets-logging` | Do secrets or user data reach logs, errors, or reports? | Query text in error contexts, response bodies in logs, tags and record values printed |
| `supply-chain` | Do dependencies, build scripts, or images introduce risk? | Unpinned images, `build.rs` steps, CI secrets, default passwords in Compose |

Trust boundaries (ledger rows): user content, operator input (CLI, env, SQL), peer nodes (database responses, exports), Postgres rows (the map), files on disk, network, build and deploy.

---

## Hunter brief

You are `hunter <group>`, auditing `<target>` for attack classes `<list>`. Read `<architecture.md>` first. For each ledger row assigned to you (`<rows>`):

1. List every source in the row's trust boundary (function and parameter).
2. For each source, follow the value to every sink. Name each function on the way and the exact validation or control that applies; say where it stops holding.
3. Report each trace as a candidate or as a checked-clean path.
4. Read only; do not run the application; do not modify files outside your scratch directory.

Candidate format:

```
title: <one line>
attack_class: <class>
fingerprint: <file>::<function>::<sink>
severity_proposal: Critical | High | Medium | Low
when: Live | Latent (<precondition>)
path: <fn_a> → <fn_b> → <sink>
entry: <for code a framework calls: the framework entry and its steps between the events; none otherwise>
broken_control: <what should have stopped it and why it does not>
preconditions: <state or input needed>
impact: <what an attacker or an accident achieves>
proving_test: <kind, input at the boundary, the assertion that fails today, and the observed failure or the missing harness>
fix: <numbered>
trade_offs: <of the fix>
needs_decision: yes — <question> | no
```

Checked-clean format: `fingerprint`, `control that holds`, `one line why`.

## Verifier brief

You are `verify <candidate>` — `reverify <candidate>` for the second pass of `deep`. You did not hunt this candidate. Verify it against the source: `<candidate>`.

1. Open every function on the path and confirm the value flows as claimed. Quote the controlling lines by function name.
2. Name the precondition precisely, and whether it is reachable in the default configuration (Live) or needs something else (Latent, say what).
3. Name the production entry points and the tests that reach the code the proposed fix changes. A production path, or a test path, keeps the candidate eligible. Test hardening and test fixes stay eligible when a test reaches the code. When the finding depends on a stored value, Reach follows the reachable stored value rule in [../review-core/oracle.md](../review-core/oracle.md) §2a. A scratch test that changes that value does not make the finding reachable. When neither a production path nor a test reaches that code, say so and name the callers and tests you checked.
4. Decide: `confirmed` (the path exists and the control does not hold), `needs_validation` (source-grounded but you cannot confirm the precondition or the sink's behaviour), `rejected` (the control holds, or the path does not exist; give the reason). A confirmed candidate whose proposed fix neither a production path nor a test reaches is still `confirmed`, and the parent writes its status as `Overstated`.
5. For `confirmed`: propose a severity with the rubric and the proving test — the input at the boundary and the assertion that fails today. Do not invent a severity for `needs_validation`. Name the new branches, state, locks, helpers and error paths the proposed fix would add, against those already in the functions on the path. A performance win is named only with a measurement. The parent turns that proving test into the oracle and, when a local unit or mock test can reach the path, runs it in Phase 3b ([../review-core/oracle.md](../review-core/oracle.md)).

Read only; write nothing outside your scratch directory. Do not run the application.

---

## Severity rubric (security)

Same scale as the shared rubric in [design-code-review-v2](../design-code-review-v2/reference.md), read for security impact.

| Severity | Criteria |
| --- | --- |
| **Critical** | Reachable without privileges: data loss or corruption, arbitrary query or code execution, a stale or unauthorised writer destroying live data, or a secret disclosed. |
| **High** | Denial of service or a wedge on a realistic path (one request, one document, one operator mistake), a poisoned value replayed to every copy, root-level rights where a read-only role would do on a reachable path, a default credential or plaintext transport on a non-loopback deployment. |
| **Medium** | Validation or marshalling gaps on internal or future boundaries, panics on input in a long-running task, resource exhaustion needing large input, TOCTOU windows, hardening gaps the design already asks for. |
| **Low** | Information in logs, hygiene, defence in depth, documentation of an accepted risk. |

When a Trail of Bits skill scores a finding, keep its CVSS vector next to the rubric severity in `findings.json`.

---

## Decision rubric (security)

A security issue becomes a decision when the fix changes a documented rule, operator behaviour, an interface, or a stored format, or moves the balance between safety and availability: where validation lives (boundary vs. replay), least privilege (a read-only credential pair per database), transport requirements (TLS off loopback), what is fenced (control-plane writes, database drops), what is stored once vs. twice, and what a reader may learn from an error. Direct fixes (a cast check, a cap, an allowlist, a marker in a guard message) never need a decision.

Each decision shows the taint or sequence diagram as the code has it and as the chosen option changes it, names the options with their cost, and states the impact on the other issues and on availability.

---

## Mapping to Trail of Bits skills (local `vendor/trailofbits/`)

| Skill | Local entry path | Use it for | Output to fold in |
| --- | --- | --- | --- |
| `audit-context-building` | `vendor/trailofbits/audit-context-building/skills/audit-context-building/SKILL.md` | Phase 1: context an auditor needs before reading code | `architecture.md` sections |
| `entry-point-analyzer` | `vendor/trailofbits/entry-point-analyzer/skills/entry-point-analyzer/SKILL.md` | Phase 1: state-changing entry points | ledger rows under `authz` and `state-wedge` |
| `spec-to-code-compliance` | `vendor/trailofbits/spec-to-code-compliance/skills/spec-to-code-compliance/SKILL.md` | Phase 1: design invariants vs. code | invariants list and drift candidates |
| `trailmark` | `vendor/trailofbits/trailmark/skills/taint-trace/SKILL.md` (plus `diagramming-code/SKILL.md`, `trailmark/SKILL.md`) | Phase 2: taint paths, code graph, Mermaid data-flow diagrams | candidates with `path` and diagrams for the review |
| `sharp-edges` | `vendor/trailofbits/sharp-edges/skills/sharp-edges/SKILL.md` | Phase 2: dangerous APIs and footguns | candidates under `validation`, `resource-exhaustion` |
| `insecure-defaults` | `vendor/trailofbits/insecure-defaults/commands/audit.md` + `references/` | Phase 2: fail-open behaviour, defaults unsafe off loopback | candidates under `authz`, `transport` |
| `rust-review` | `vendor/trailofbits/rust-review/skills/rust-review/SKILL.md` | Phase 2: `unsafe`, memory safety, concurrency, panic-based DoS, async runtime | candidates under `state-wedge`, `resource-exhaustion` |
| `property-based-testing` | `vendor/trailofbits/property-based-testing/skills/property-based-testing/SKILL.md` | Phase 2: invariants from Phase 1 as properties (`proptest`) | Phase 3b local oracle tests for fixes |
| `supply-chain-risk-auditor` | `vendor/trailofbits/supply-chain-risk-auditor/skills/supply-chain-risk-auditor/SKILL.md` | Phase 2: dependency, build-script, image, and release risks | candidates under `supply-chain` |
| `static-analysis` | `vendor/trailofbits/static-analysis/skills/semgrep/SKILL.md` + `sarif-parsing/SKILL.md` + `codeql/SKILL.md` | Phase 1b: Semgrep, CodeQL, SARIF parsing | `sast/` artifacts and triage |
| `fp-check` & `vulnerability-triage-brocards` | `vendor/trailofbits/fp-check/skills/fp-check/SKILL.md` + `vendor/trailofbits/vulnerability-triage-brocards/skills/vulnerability-triage-brocards/SKILL.md` | Phase 3: false-positive elimination and triage discipline | verifier verdicts |
| `semgrep-rule-creator`, `semgrep-rule-variant-creator` | `vendor/trailofbits/semgrep-rule-creator/skills/semgrep-rule-creator/SKILL.md` + `vendor/trailofbits/semgrep-rule-variant-creator/skills/semgrep-rule-variant-creator/SKILL.md` | Phase 4: rules for confirmed patterns | `.semgrep/<topic>.yaml` |
| `variant-analysis` | `vendor/trailofbits/variant-analysis/skills/variant-analysis/SKILL.md` | Phase 4: siblings of a confirmed issue at other call sites | extra candidates |
| `cvss-scoring` | `vendor/trailofbits/cvss-scoring/skills/cvss-scoring/SKILL.md` | Phase 5: vectors for confirmed issues | `findings.json` |
| `differential-review` | `vendor/trailofbits/differential-review/skills/differential-review/SKILL.md` | When the target is a change set (a branch, a PR) | candidates limited to the diff and its reachable paths |

## Mapping to Cloudflare security-audit-skill (local `vendor/cloudflare/security-audit/`)

| Its phase | Local file | Here |
| --- | --- | --- |
| 1 Reconnaissance and coverage ledger | `RECONNAISSANCE.md` | Phase 1 (`architecture.md`, `coverage-ledger.json`) |
| 2 Hunting waves from the ledger | `HUNTING.md`, `ATTACK-CLASSES.md`, and domain companions (`PROTOCOLS-RPC-AND-MESSAGING.md`, `DATA-ISOLATION-AND-LIFECYCLE.md`, `RESOURCE-EXHAUSTION-AND-AVAILABILITY.md`, `WEB-PROTOCOL-AND-AUTH.md`, `CLOUD-AND-DEPLOYMENT.md`, `SUPPLY-CHAIN-AND-RELEASE.md`, etc.) | Phase 2 (isolated hunters per ledger group) |
| 3–5 Validation & independent verification | `VALIDATION-AND-REPORTING.md` | Phase 3 (fresh verifier; second verification in `deep`) |
| 4 Structured output and validators | `report-schema.json`, `validate-findings.cjs`, `validate-coverage-ledger.cjs` | Phase 5 (`findings.json`; run `node vendor/cloudflare/security-audit/validate-*.cjs` when `node` is on PATH) |
| 6 Target-neutral report | `SKILL.md` | Phase 5 (rendered into our house review format; no live-probe instructions) |

Its rules that this skill keeps whatever is installed: the parent alone writes shared files; hunters and verifiers are write-isolated; only confirmed records get a severity; prose and JSON must agree; a run is either complete or marked incomplete with the reason.

## Mapping to Cisco ai-deep-sast (local `vendor/cisco-ai-deep-sast/`)

| Its part | Local file / CLI | Here |
| --- | --- | --- |
| Custom Semgrep rules & scanner config | `vendor/cisco-ai-deep-sast/config/custom-secrets.yaml`, `custom-zipslip.yaml`, `scanner_config.yaml` | Phase 1b: pass to `semgrep --config` when `semgrep` is on PATH |
| ASVS 5.0 & CodeGuard security guides | `vendor/cisco-ai-deep-sast/config/asvs/asvs_5.0.0.json`, `vendor/cisco-ai-deep-sast/config/codeguard/*.md` | Phase 1 & 2: guided hunting checklists even without a CLI scanner |
| `aideepsast.py` / `deepscan.py` | Optional Python CLI (`vendor/cisco-ai-deep-sast/README.md`) | Phase 1b / optional Phase 2 (`--guide-rules semgrep`); record command and exit code when run |

---

## House conventions

Shared, defined in [../review-core/report.md](../review-core/report.md) §3 and [../review-core/rule-register.md](../review-core/rule-register.md) §0: review file next to the reviewed document, written from [../review-core/templates/review-template.md](../review-core/templates/review-template.md); stable anchors `#c1-…`, `#d1-…`; back-to-summary links; decisions block first (each with its verdict), issues block second; code by function name and file; statuses `Open` → `Done`, decisions `Open` → `Taken`; the work directory `.review-work/<stem>/` git-ignored and shared with the design review of the same target.

- This skill's additions: the file is named `<topic>-security-audit.md`; `Needs validation` and `Rejected` follow the issues, then the coverage ledger and doc updates.
- Every subagent is spawned under its name and uses it as its agent id — `hunter <group>`, `verify <candidate>`, `reverify <candidate>`; the names are defined once in [SKILL.md](SKILL.md), Agent names, and the rule behind them in [../review-core/README.md](../review-core/README.md), Subagent names.
- `findings.json` is the machine-readable twin of the issues block and must agree with it.
