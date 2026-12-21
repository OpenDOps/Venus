---
name: security-audit-review
description: "Runs a structured security audit of a codebase, crate, or plan step and writes it in the shared review format (decisions block on top, each with its auto-take verdict, then issues listed by severity with fixes and tests). Shares its input step, decisions gate, report template, and optional spec sync with design-code-review-v2 through the review-core modules: the same work directory, the same rule register with authority levels, the same decision × rule and decision × decision matrices. Owns the security analysis itself: attack-surface map, isolated hunters against a coverage ledger, fresh verifiers, Semgrep rules. Orchestrates Trail of Bits Security Skills when installed, Cloudflare security-audit-skill, and Cisco ai-deep-sast (Semgrep); each is optional and falls back to the built-in checklists. Use when asked to do a security audit, threat model, taint analysis, or SAST of the project or part of it."
license: MIT OR Apache-2.0
compatibility: "Needs file read, search, shell, write, and edit tools; uses subagents for hunters and verifiers when available, each spawned under its name (`hunter <group>`, `verify <candidate>`, `reverify <candidate>`). Optional: Trail of Bits plugins, Cloudflare security-audit-skill, semgrep on PATH, ai-deep-sast on PATH, Node.js for validators."
metadata:
  version: "2.2"
---

# Security audit review

Audit a target (the whole workspace, one crate, or one plan step's code) the way a security team does: map the attack surface once, hunt with isolated agents against a coverage ledger, validate every candidate with a fresh verifier, then write the result in the shared review format. Named `security-audit-review` so it does not shadow Cloudflare's upstream `security-audit` skill or Claude Code's built-in `security-review`.

This skill owns the **analysis** (Phases 1–4 below). Everything around it is borrowed from the shared modules in [../review-core/README.md](../review-core/README.md), so a design review and a security audit of the same target start from the same rules, end in the same decisions step, and write the same report:

| Step | Module | Here |
| --- | --- | --- |
| 0–1 work directory, scope, **rule register** | [../review-core/rule-register.md](../review-core/rule-register.md) | Phase 0 |
| 2–4 the analysis | this skill, [reference.md](reference.md) | Phases 1–4 |
| subagent watchdog & stall recovery | [../review-core/subagent-watch.md](../review-core/subagent-watch.md), [../review-core/scripts/watch-agents.py](../review-core/scripts/watch-agents.py) | Phases 2–3 |
| 5 decisions + **auto-take gate** | [../review-core/decision-gate.md](../review-core/decision-gate.md) | Phase 5a–5b |
| 6 report | [../review-core/report.md](../review-core/report.md), [../review-core/templates/review-template.md](../review-core/templates/review-template.md) | Phase 5c |
| 7 spec sync (optional, `--autofix-specs`) | [../review-core/spec-sync.md](../review-core/spec-sync.md) | Phase 5d |
| fixes | [implement-fixes](../implement-fixes/SKILL.md) | `resolve` |

Read [reference.md](reference.md) for the attack classes, the hunter and verifier briefs, the severity rubric, and the mapping to the external skills.

## External skills and tools (vendored locally)

The upstream skills, attack-class companions, validators, and SAST rule guides are vendored locally under [`vendor/`](vendor/README.md) so the audit reads them from disk with no network fetches. Read only the files needed for the active phase; never load the whole `vendor/` tree into context at once. If a plugin is also installed in the harness (via `/plugin` or `npx skills`), you may invoke it with the Skill tool; otherwise read its local copy in `vendor/` directly. Never install anything without asking.

| Source | Local copy | What it gives | How to use it |
| --- | --- | --- | --- |
| [Trail of Bits Security Skills](https://github.com/trailofbits/skills) (CC BY-SA 4.0) | [`vendor/trailofbits/`](vendor/trailofbits/) | 17 security plugins (`audit-context-building`, `entry-point-analyzer`, `spec-to-code-compliance`, `trailmark`, `sharp-edges`, `insecure-defaults`, `rust-review`, `property-based-testing`, `static-analysis`, `semgrep-rule-creator`, `semgrep-rule-variant-creator`, `variant-analysis`, `differential-review`, `fp-check`, `cvss-scoring`, `supply-chain-risk-auditor`, `vulnerability-triage-brocards`) | Read the plugin's `SKILL.md` (or `commands/audit.md` + `references/` for `insecure-defaults`) from `vendor/trailofbits/` for the active phase (table below), or invoke it via the Skill tool when installed. |
| [Cloudflare security-audit-skill](https://github.com/cloudflare/security-audit-skill) (MIT) | [`vendor/cloudflare/security-audit/`](vendor/cloudflare/security-audit/SKILL.md) | 6-phase workflow (`RECONNAISSANCE.md`, `HUNTING.md`, `ATTACK-CLASSES.md`, domain companions, `VALIDATION-AND-REPORTING.md`), `report-schema.json`, and Node validators (`validate-findings.cjs`, `validate-coverage-ledger.cjs`) | Read the relevant phase doc from `vendor/cloudflare/security-audit/` (never fetch remotely); run the bundled `.cjs` validators with `node` when available; render verified records into the shared review format in Phase 5. |
| [Cisco ai-deep-sast](https://github.com/cisco-open/ai-deep-sast) (Apache-2.0) | [`vendor/cisco-ai-deep-sast/`](vendor/cisco-ai-deep-sast/) | `config/asvs/asvs_5.0.0.json`, `config/codeguard/*.md` security guides, Semgrep custom rules (`custom-secrets.yaml`, `custom-zipslip.yaml`), and CLI workflow (`aideepsast.py` / `deepscan.py`) | Run `aideepsast.py` if on PATH, or run `semgrep` with `vendor/cisco-ai-deep-sast/config/custom-*.yaml` plus auto rules; read matching `config/codeguard/*.md` guides for targeted hunting even without a CLI scanner. |

| Phase | Built-in step | Local vendored reference to read |
| --- | --- | --- |
| 1 Reconnaissance | Attack-surface map, trust boundaries, coverage ledger | [`vendor/cloudflare/security-audit/RECONNAISSANCE.md`](vendor/cloudflare/security-audit/RECONNAISSANCE.md), [`vendor/trailofbits/audit-context-building/skills/audit-context-building/SKILL.md`](vendor/trailofbits/audit-context-building/skills/audit-context-building/SKILL.md), [`vendor/trailofbits/entry-point-analyzer/skills/entry-point-analyzer/SKILL.md`](vendor/trailofbits/entry-point-analyzer/skills/entry-point-analyzer/SKILL.md), [`vendor/trailofbits/spec-to-code-compliance/skills/spec-to-code-compliance/SKILL.md`](vendor/trailofbits/spec-to-code-compliance/skills/spec-to-code-compliance/SKILL.md) |
| 1b Static pass | Semgrep fast scan and triage | `aideepsast.py` / `semgrep` with [`vendor/cisco-ai-deep-sast/config/`](vendor/cisco-ai-deep-sast/config/) + [`vendor/trailofbits/static-analysis/skills/semgrep/SKILL.md`](vendor/trailofbits/static-analysis/skills/semgrep/SKILL.md) & `sarif-parsing/SKILL.md` |
| 2 Hunting | Taint tracking, invariants, dangerous APIs, insecure defaults, Rust `unsafe` and concurrency | [`vendor/cloudflare/security-audit/HUNTING.md`](vendor/cloudflare/security-audit/HUNTING.md) + domain companions, [`vendor/trailofbits/trailmark/skills/taint-trace/SKILL.md`](vendor/trailofbits/trailmark/skills/taint-trace/SKILL.md), [`sharp-edges`](vendor/trailofbits/sharp-edges/skills/sharp-edges/SKILL.md), [`insecure-defaults`](vendor/trailofbits/insecure-defaults/commands/audit.md), [`rust-review`](vendor/trailofbits/rust-review/skills/rust-review/SKILL.md), [`property-based-testing`](vendor/trailofbits/property-based-testing/skills/property-based-testing/SKILL.md), [`supply-chain-risk-auditor`](vendor/trailofbits/supply-chain-risk-auditor/skills/supply-chain-risk-auditor/SKILL.md), [`differential-review`](vendor/trailofbits/differential-review/skills/differential-review/SKILL.md), and [`vendor/cisco-ai-deep-sast/config/codeguard/`](vendor/cisco-ai-deep-sast/config/codeguard/) |
| 3 Validation | Fresh source verifier per candidate | [`vendor/cloudflare/security-audit/VALIDATION-AND-REPORTING.md`](vendor/cloudflare/security-audit/VALIDATION-AND-REPORTING.md), [`vendor/trailofbits/fp-check/skills/fp-check/SKILL.md`](vendor/trailofbits/fp-check/skills/fp-check/SKILL.md), [`vendor/trailofbits/vulnerability-triage-brocards/skills/vulnerability-triage-brocards/SKILL.md`](vendor/trailofbits/vulnerability-triage-brocards/skills/vulnerability-triage-brocards/SKILL.md) |
| 4 Rules | Turn confirmed patterns into Semgrep rules and find siblings | [`vendor/trailofbits/semgrep-rule-creator/skills/semgrep-rule-creator/SKILL.md`](vendor/trailofbits/semgrep-rule-creator/skills/semgrep-rule-creator/SKILL.md), [`semgrep-rule-variant-creator`](vendor/trailofbits/semgrep-rule-variant-creator/skills/semgrep-rule-variant-creator/SKILL.md), [`variant-analysis`](vendor/trailofbits/variant-analysis/skills/variant-analysis/SKILL.md) |
| 5 Decisions, report, scoring | Shared gate and report + validated `findings.json` | [`../review-core/decision-gate.md`](../review-core/decision-gate.md), [`../review-core/report.md`](../review-core/report.md), [`../review-core/templates/review-template.md`](../review-core/templates/review-template.md), [`vendor/cloudflare/security-audit/report-schema.json`](vendor/cloudflare/security-audit/report-schema.json) + `validate-*.cjs`, [`vendor/trailofbits/cvss-scoring/skills/cvss-scoring/SKILL.md`](vendor/trailofbits/cvss-scoring/skills/cvss-scoring/SKILL.md) |

External skills keep their own licenses (see [`vendor/README.md`](vendor/README.md)). Their output is evidence; the review file is written in the shared format only.

## Inputs and modes

| Mode | Arguments | What it does |
| --- | --- | --- |
| `audit` (default) | `[<target>]` `[--step <id or number>]` `[--profile quick\|deep]` `[--out <file>]` `[--workdir <dir>]` `[--focus <attack-class>]` `[--blind]` `[--known <file>]` `[--autofix-specs]` | Run the shared input step, Phases 1–4, the shared decisions step and report, and — only with `--autofix-specs` — the shared spec sync for the auto-takeable decisions. `deep` validates and verifies with separate fresh agents; `quick` uses one verifier for both. `--blind` ignores sibling review files (the candidates of Phase 0 step 4 are then not collected); `--known` re-verifies earlier finding titles as a checklist during Phase 3. |
| `sync` | `<review-file>` `[--only D3,D5]` `[--dry-run]` `[--yes]` | Run Step 7 alone: align the documents to the decisions already marked `Taken` in the review file (the standalone `spec-sync` skill does the same). |
| `recheck` | `<review-file>` | Re-read every open security issue against the current code; add a revalidation note; mark fixed ones done. Keep the rule register current and re-run the gate for any decision whose matrices changed. |
| `resolve` | `<review-file>` `[--decision D1=2 …]` `[--recommended]` `[--only H1,…]` `[--parallel N]` `[--no-merge]` | Take the open decisions (`auto-takeable` with the recommended option unless overridden; `needs-human` by asking), record them, hand the implementation to `implement-fixes`, and align the documents through spec sync. |

Without a target, audit the workspace root. When the argument is a plan step, run the shared input step for it and audit that code. The audit is static: it reads code, runs scanners, and never probes a live system. Dynamic testing is out of scope and is recorded as a coverage gap.

The audit runs after a design review of the same target, never before and never at the same time: the review's rule register and code map are this audit's reconnaissance, and its security-lens findings arrive here as candidates to verify. A design review that found little runs `quick` here on the few attack classes it touched; a step that changed a trust boundary, or a whole-codebase target, runs `deep`.

## Agent names

Every subagent is spawned under a name that says what it is, as the Agent tool's `description` — never its `name` parameter, never `isolation` ([../review-core/README.md](../review-core/README.md), Subagent names). The name is also the agent id of its scratch directory (`scratch/<agent-id>/`, the name with spaces turned into hyphens: `hunter-injection`), so the ledger, the pass files and the agent list read the same word.

| Agent | Name | When |
| --- | --- | --- |
| a hunter; stall continuation | `hunter <group>`, `hunter <group> #<n>` | Phase 2, one per ledger group of related rows. `<group>` is the slug the parent gives the group when it carves up the ledger, written as that group's heading in `03-security-hunters.md` **before** the spawn: lowercase with hyphens, usually the attack class (`hunter injection`, `hunter resource-exhaustion`), the trust boundary in front when the class is hunted on two boundaries (`hunter peer-nodes-unmarshalling`). Stall continuations append `#<n>` ([../review-core/subagent-watch.md](../review-core/subagent-watch.md)). |
| a verifier; stall continuation | `verify <candidate>`, `verify <candidate> #<n>` | Phase 3, one per candidate, always fresh — never the hunter that found it. `<candidate>` is the issue id when the candidate has one (an escalated design finding: `verify H3`); otherwise the function of its fingerprint (`verify apply_body`), `-2` when two candidates share it. |
| the second verification | `reverify <candidate>` | Phase 3 in `deep`, over the confirmed set; a third agent, neither the hunter nor the first verifier. |
| the static pass (1b), the decision gate (5b), the report (5c), the spec sync (5d) | **no agent** | They run on the parent, the only writer of the shared files; an auto-take verdict is never a subagent's. A step that is ever moved into a subagent is named in review-core first: `gate`, `report`, `sync`. |

A Trail of Bits or Cloudflare skill invoked with the Skill tool runs in the parent and keeps its own name; it is not one of these agents.

## Audit workflow

### Phase 0: Setup — the shared input step

Per [../review-core/rule-register.md](../review-core/rule-register.md):

1. **Work directory.** `--workdir <dir>`, else `<target-document-dir>/.review-work/<target-stem>/` — the **same** directory a design review of this target used. Create it when absent; add `.review-work/` to `.gitignore`. The parent is the only writer of the shared files: `00-run.md` (the ledger, from [../review-core/templates/run-ledger.md](../review-core/templates/run-ledger.md)), `01-scope.md`, `01-rules.md`, `04-verification.md`, `05-decisions.md`, the review file, and this skill's `architecture.md`, `coverage-ledger.json`, `findings.json`. Every file carries the header from [../review-core/templates/artifact-header.md](../review-core/templates/artifact-header.md). Each subagent is spawned under its name (Agent names, above) and writes only its own `scratch/<agent-id>/` and its pass file; the agent id is that name with spaces turned into hyphens.
2. **Tools.** Record which external tools exist: Trail of Bits plugins (list the skills the harness reports), `semgrep`, `aideepsast.py`, `node`. Record what is missing; do not install.
3. **Scope, roadmap, documents, rule register.** Run the shared Step 1 ([../review-core/rule-register.md](../review-core/rule-register.md) §1): shipped vs. deferred scope, the documents by authority level, and `01-rules.md` — reusing a register the design review already wrote when one exists (extend it, never renumber it). For the audit, the rules that state who may write what, what is validated, and what is fenced are the invariants the hunters check; mark them in the ledger as rows.
4. **Read what the design review already found** (unless `--blind`). Search the target's document folder for review files written by design-code-review-v2 (`*-review.md`, `*-issues.md`, `*-audit*.md`) and earlier `*-security-audit.md` files. Take their code map as the starting code map; turn their design-stated security rules into invariants; put every security-lens finding with a source and a sink into the candidate list as `escalated` candidates, verified and scored like any other; record their anchors so the report links them instead of repeating them.
5. **Depth.** A step whose lens turned up one or two issues runs `quick` on `--focus` of those attack classes; a step that changed a trust boundary, or a whole-codebase target, runs `deep`.

### Phase 1: Reconnaissance → `architecture.md`, `02-context.md`, `coverage-ledger.json`

1. Map the attack surface and write `architecture.md`: components and processes, what each reads and writes, every trust boundary (user content, operator input and environment, network peers, databases, files, build and deploy), entry points per boundary (library APIs, handlers, CLI, env, SQL from operators), assets (data that must stay intact or secret), and the existing controls (validation, fencing, roles, container caps).
2. Draw the data flow as a Mermaid diagram: sources → parsers → stores → sinks, with the boundary crossings marked. This diagram goes into the review's header.
3. Fill `02-context.md` when no design review produced one: the code map (file → responsibility, largest first; dedicated core files as *full read* and explicit relevant function/line spans for large multi-feature glue files > 500 lines) with the register's `code locus` column filled, and the locus inventory of every parse of a peer, network, or file reply and every state-changing entry point. A register rule with no locus is a finding.
4. **Test-coverage summary per trust boundary:** summarize test coverage per trust boundary into `02-context.md` and `coverage-ledger.json` (which test functions exercise each boundary, what input shapes are covered, and what degenerate classes are untested), and **flag any test-only bypass helpers reachable from production builds** (e.g., dial/SSRF overrides, protocol pins, or global test mutators compiled into non-test packages).
5. With Trail of Bits installed, run `audit-context-building` on the target and `entry-point-analyzer` for state-changing entry points; fold their output into `architecture.md`.
6. Build `coverage-ledger.json`: one row per (trust boundary × attack class from [reference.md](reference.md)), each with status `pending`, the files and functions that belong to it, the test-coverage summary for that boundary, and the register ids of the rules it protects. Every row must end the run `covered` or `not_applicable` with a reason; an uncovered row makes the run incomplete.

### Phase 1b: Static pass → `03-security-static.md`

1. Run the fast scanner on the target with the project's own rules first (`.semgrep/` if present), then the default rules for the languages found.
2. With ai-deep-sast installed: `aideepsast.py --target <target> --severity-threshold WARNING --output-dir <workdir>/sast/`. Otherwise, with `semgrep`: `semgrep scan --config auto --json --output <workdir>/sast/semgrep.json <target>`.
3. Triage every hit against the source: true positive, false positive with the reason, or needs-validation. Each true positive and each needs-validation becomes a candidate with a fingerprint (file, function, attack class, sink) and the register rules it breaks. Count the hits per rule in the ledger.
4. Without any scanner, mark the Semgrep rows of the ledger `covered` by the manual pass and say so in the report.

### Phase 2: Hunting → `03-security-hunters.md`

Run hunters as isolated subagents, one per ledger group of related rows (not one per file), each spawned as `hunter <group>` (Agent names): each gets the target, `architecture.md`, `01-rules.md` (ids and levels), `02-context.md` (with scoped spans on large multi-feature glue files and the per-boundary test-coverage summary), its rows, the attack classes and sinks from [reference.md](reference.md), the hunter brief, and the **shared finding format** (`title`, `severity_proposal`, `when`, `where`, `rules`, `affects`, `flow`, `fix`, `trade_offs`, `needs_decision`, `proving_test`). **Hunters read production code only** — never bulk-read test suites (use `02-context.md` / `coverage-ledger.json` for what isn't test-covered); they do not run the application.

Per [../review-core/subagent-watch.md](../review-core/subagent-watch.md): brief each hunter to write incrementally (`status: partial` after Batch 1, `Edit`-append per batch ≤ 150 lines, `status: complete` last), register all spawned hunters in `<workdir>/agents.watch`, run `Monitor` on `review-core/scripts/watch-agents.py`, and automatically `TaskStop` + continue (`hunter <group> #<n>`) or shard any stalled hunter.

Per row, the hunter traces every source in its boundary to a sink and reports, for each trace: the path (functions, by name), the validation or control on the way and where it stops holding, the register rules it breaks, the preconditions, the impact, and a test that would demonstrate it. Hunters also report the traces they checked that hold, so the ledger can be closed honestly.

Use the Trail of Bits skills here where they fit, one invocation per question: `trailmark` for taint paths and Mermaid data-flow diagrams; `sharp-edges` for dangerous APIs and footguns in the code's own language (for Rust: `unsafe`, `unwrap`/`expect`/`assert!` on inputs, `as` casts, blocking calls in async, held locks); `insecure-defaults` for fail-open behaviour and default credentials; `rust-review` for memory safety, concurrency and panic-based denial of service; `property-based-testing` for the invariants (the register's security rules); `differential-review` when the target is a change set.

### Phase 3: Candidate validation → `04-verification.md`

1. Consolidate candidates by fingerprint; merge duplicates from the static pass, the hunters, and the escalated findings of the design review — without loss: a merged child keeps its own line in the parent's flow and its own test.
2. Give every candidate to a fresh verifier agent that did not hunt it, spawned as `verify <candidate>` (Agent names), with the hunter brief replaced by the verifier brief in [reference.md](reference.md): confirm the path in the source, name the exact precondition, and classify it `confirmed`, `needs_validation` (source-grounded but blocked), or `rejected` (with the reason). An escalated finding is verified the same way, under its issue id: the design review's reading is a claim, not evidence. **Verifiers may inspect a specific test function only to check if an existing test already covers or contradicts an exploit path** — never bulk-read test files. Track parallel verifiers in `<workdir>/agents.watch` under `watch-agents.py` ([../review-core/subagent-watch.md](../review-core/subagent-watch.md)).
3. In `deep` profile, run a second fresh verification over the confirmed set, as `reverify <candidate>`. In `quick`, the first verification stands.
4. Only `confirmed` candidates get a severity, in the shared finding format with their rule ids; `needs_validation` candidates are reported in their own section without one. Run the `--known` table when one was given ([../review-core/rule-register.md](../review-core/rule-register.md) §3).

### Phase 4: Rules → `04-rules.md`

For each confirmed pattern that a pattern matcher could catch, write a Semgrep rule (Trail of Bits `semgrep-rule-creator` when installed) under `.semgrep/<topic>.yaml`, run it over the target, and record: true positives found, and false-positive count (a rule with false positives is tuned or dropped). Then run `variant-analysis` (or the manual equivalent: search for every other call site of the sink) to find siblings of the confirmed issue. Rules are proposed, not committed, in `audit` mode.

### Phase 5: Decisions, report, optional spec sync — the shared downstream steps

**5a. Decisions.** From `04-verification.md`: a security issue becomes a decision when the fix changes a documented rule, operator behaviour, an interface, or a stored format, or moves the balance between safety and availability — where validation lives, least privilege, transport requirements, what is fenced, what is stored ([reference.md](reference.md), decision rubric). Apply the shared "Why does this exist?" check before recommending the removal or relaxation of any control.

**5b. Gate** — always, no flag — per [../review-core/decision-gate.md](../review-core/decision-gate.md): option notes per option (the register rules each touches and how), the Decision × rule matrix, the Decision × decision matrix, and the verdict per decision (`auto-takeable` iff C1–C7, else `needs-human (Cn)` with the rule or decision that blocks it). Persist `05-decisions.md`.

**5c. Report** per [../review-core/report.md](../review-core/report.md), from [../review-core/templates/review-template.md](../review-core/templates/review-template.md), named `<topic>-security-audit.md` next to the reviewed document or in the folder that holds the design docs. The shared order — header (with the attack-surface diagram, scanners run and versions, hunter and verifier counts, what was not covered), context, **Decisions block with verdicts**, **Issues block** (kind = attack class) — then this skill's extensions between the issues and the coverage material: *Needs validation* (no severity), *Rejected* (one line each, with the reason), the coverage ledger (per row: status, who covered it, the rules it protects), then doc updates. **Write the review in chunks, then merge** ([../review-core/report.md](../review-core/report.md) §1a): `review-part1.md` (header with the attack-surface diagram, context, decisions), `review-part2.md` (issues by attack class; `2a`/`2b` when long), `review-part3.md` (Needs validation, Rejected, coverage ledger, doc updates), each ≤ ~250 lines, then `python3 .claude/skills/review-core/scripts/merge-review.py <workdir> --out <review-file>` — never one oversized `Write`. Write `findings.json` next to the review for tooling: one record per issue with the same fields and stable ids (CVSS vectors beside the severity when a Trail of Bits skill scored the finding); it must agree with the issues block. Terminal states: the run is complete only when every ledger row is `covered` or `not_applicable`, every candidate is `confirmed`, `needs_validation`, or `rejected`, and the review and `findings.json` agree; otherwise the report says `incomplete` and why.

**5d. Spec sync** — only with `--autofix-specs` — per [../review-core/spec-sync.md](../review-core/spec-sync.md): the auto-takeable decisions land in the design, subplans, plan, and READMEs as additions (and the lower-level amendments their verdicts listed); `06-spec-sync.md` records it.

**Close** per [../review-core/report.md](../review-core/report.md) §2, plus the coverage (rows covered per attack class), the scanners that ran or were missing, and dynamic testing as a standing gap. Offer to link the review from the plan step's status line.

## Resolve and recheck

- **Resolve:** take the open decisions — `auto-takeable` with the recommended option unless `--decision` overrides, `needs-human` by asking or `--decision` — record them in the review first, then run `implement-fixes` (one worktree and branch per fix, parallel agents, an isolated docker environment per e2e run) and spec sync for the documents. For a security fix the proving test is the exploit input at the boundary (the oversized body, the injected identifier, the unfenced stale write) and the assertion that it is now refused or fenced; the Phase 4 rules are added to the project's scan with the fix. Commit only as `implement-fixes` reports it and the user asked for the merge.
- **Recheck:** re-read every open issue against the current code; add a revalidation note, adjust severities, or mark done. Keep the register current and re-run the gate for changed matrices.

## Rules

- Static only. No live probing, no exploitation of a running system.
- Every issue is a confirmed source path with its preconditions and its register rule ids; a hunter's claim that a verifier did not confirm is `needs_validation`, never an issue with a severity.
- The shared modules are the only definitions of the work directory, the register, the gate, and the report; this skill keeps no copy of them.
- Code is referenced by function name and file; line numbers move.
- Every subagent is spawned under its name — `hunter <group>`, `verify <candidate>`, `reverify <candidate>`, and `#<n>` for stall continuations — never a generic label, never the Agent tool's `name` parameter or `isolation` (Agent names), and every parallel wave is watched through `review-core/scripts/watch-agents.py` ([../review-core/subagent-watch.md](../review-core/subagent-watch.md)); the static pass, the decision gate, the report and the spec sync have no agent: they run on the parent.
- Each fix names its proving test and, where a pattern matcher can catch it, its rule.
- Secrets found on the way (keys, tokens, passwords that are not the documented defaults) are reported to the user at once, in the message, never copied into the review file.
- External skills are evidence and method; their licenses are named in the report's method line; the review file is written in the shared format only.
- Report faithfully: what ran, what was skipped, what stays uncovered.
