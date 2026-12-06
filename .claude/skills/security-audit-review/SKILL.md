---
name: security-audit-review
description: Runs a structured security audit of a codebase, crate, or plan step and writes it in the same review format as design-code-review (decisions block on top with trade-offs, context and sequence diagrams, then issues listed by severity with fixes and tests). Orchestrates Trail of Bits Security Skills when installed (threat modeling, taint tracking with trailmark, invariant and unsafe review for Rust, insecure defaults, static analysis), Cloudflare security-audit-skill (six-phase run with a coverage ledger, isolated hunters, fresh verifiers, machine-readable findings), and Cisco ai-deep-sast (Semgrep fast scan and evidence-gated triage). Each external skill is optional; the audit falls back to the built-in checklists when one is missing. Use when asked to do a security audit, threat model, taint analysis, or SAST of the project or part of it.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, shell, write, and edit tools; uses subagents for hunters and verifiers when available. Optional: Trail of Bits plugins, Cloudflare security-audit skill, semgrep on PATH, ai-deep-sast on PATH, Node.js for validators.
metadata:
  version: "1.0"
---

# Security audit review

Audit a target (the whole workspace, one crate, or one plan step's code) the way a security team does: map the attack surface once, hunt with isolated agents against a coverage ledger, validate every candidate with a fresh verifier, then write the result in the house review format from [design-code-review](../design-code-review/SKILL.md): a decisions block at the top, an issues block by severity below, and the same `resolve` path to turn decisions into fixes. Named `security-audit-review` so it does not shadow Cloudflare's upstream `security-audit` skill or Claude Code's built-in `security-review`.

Read [reference.md](reference.md) for the attack classes, the hunter and verifier briefs, the severity rubric, and the mapping to the external skills. Write the review from [../design-code-review/templates/review-template.md](../design-code-review/templates/review-template.md).

## External skills and tools (vendored locally)

The upstream skills, attack-class companions, validators, and SAST rule guides are vendored locally under [`vendor/`](vendor/README.md) so the audit reads them from disk with no network fetches. Read only the files needed for the active phase; never load the whole `vendor/` tree into context at once. If a plugin is also installed in the harness (via `/plugin` or `npx skills`), you may invoke it with the Skill tool; otherwise read its local copy in `vendor/` directly. Never install anything without asking.

| Source | Local copy | What it gives | How to use it |
| --- | --- | --- | --- |
| [Trail of Bits Security Skills](https://github.com/trailofbits/skills) (CC BY-SA 4.0) | [`vendor/trailofbits/`](vendor/trailofbits/) | 17 security plugins (`audit-context-building`, `entry-point-analyzer`, `spec-to-code-compliance`, `trailmark`, `sharp-edges`, `insecure-defaults`, `rust-review`, `property-based-testing`, `static-analysis`, `semgrep-rule-creator`, `semgrep-rule-variant-creator`, `variant-analysis`, `differential-review`, `fp-check`, `cvss-scoring`, `supply-chain-risk-auditor`, `vulnerability-triage-brocards`) | Read the plugin's `SKILL.md` (or `commands/audit.md` + `references/` for `insecure-defaults`) from `vendor/trailofbits/` for the active phase (table below), or invoke it via the Skill tool when installed. |
| [Cloudflare security-audit-skill](https://github.com/cloudflare/security-audit-skill) (MIT) | [`vendor/cloudflare/security-audit/`](vendor/cloudflare/security-audit/SKILL.md) | 6-phase workflow (`RECONNAISSANCE.md`, `HUNTING.md`, `ATTACK-CLASSES.md`, domain companions, `VALIDATION-AND-REPORTING.md`), `report-schema.json`, and Node validators (`validate-findings.cjs`, `validate-coverage-ledger.cjs`) | Read the relevant phase doc from `vendor/cloudflare/security-audit/` (never fetch remotely); run the bundled `.cjs` validators with `node` when available; render verified records into our house review format in Phase 5. |
| [Cisco ai-deep-sast](https://github.com/cisco-open/ai-deep-sast) (Apache-2.0) | [`vendor/cisco-ai-deep-sast/`](vendor/cisco-ai-deep-sast/) | `config/asvs/asvs_5.0.0.json`, `config/codeguard/*.md` security guides, Semgrep custom rules (`custom-secrets.yaml`, `custom-zipslip.yaml`), and CLI workflow (`aideepsast.py` / `deepscan.py`) | Run `aideepsast.py` if on PATH, or run `semgrep` with `vendor/cisco-ai-deep-sast/config/custom-*.yaml` plus auto rules; read matching `config/codeguard/*.md` guides for targeted hunting even without a CLI scanner. |

| Phase | Built-in step | Local vendored reference to read |
| --- | --- | --- |
| 1 Reconnaissance | Attack-surface map, trust boundaries, coverage ledger | [`vendor/cloudflare/security-audit/RECONNAISSANCE.md`](vendor/cloudflare/security-audit/RECONNAISSANCE.md), [`vendor/trailofbits/audit-context-building/skills/audit-context-building/SKILL.md`](vendor/trailofbits/audit-context-building/skills/audit-context-building/SKILL.md), [`vendor/trailofbits/entry-point-analyzer/skills/entry-point-analyzer/SKILL.md`](vendor/trailofbits/entry-point-analyzer/skills/entry-point-analyzer/SKILL.md), [`vendor/trailofbits/spec-to-code-compliance/skills/spec-to-code-compliance/SKILL.md`](vendor/trailofbits/spec-to-code-compliance/skills/spec-to-code-compliance/SKILL.md) |
| 1b Static pass | Semgrep fast scan and triage | `aideepsast.py` / `semgrep` with [`vendor/cisco-ai-deep-sast/config/`](vendor/cisco-ai-deep-sast/config/) + [`vendor/trailofbits/static-analysis/skills/semgrep/SKILL.md`](vendor/trailofbits/static-analysis/skills/semgrep/SKILL.md) & [`sarif-parsing/SKILL.md`](vendor/trailofbits/static-analysis/skills/sarif-parsing/SKILL.md) |
| 2 Hunting | Taint tracking, invariants, dangerous APIs, insecure defaults, Rust `unsafe` and concurrency | [`vendor/cloudflare/security-audit/HUNTING.md`](vendor/cloudflare/security-audit/HUNTING.md) + domain companions, [`vendor/trailofbits/trailmark/skills/taint-trace/SKILL.md`](vendor/trailofbits/trailmark/skills/taint-trace/SKILL.md), [`sharp-edges`](vendor/trailofbits/sharp-edges/skills/sharp-edges/SKILL.md), [`insecure-defaults`](vendor/trailofbits/insecure-defaults/commands/audit.md), [`rust-review`](vendor/trailofbits/rust-review/skills/rust-review/SKILL.md), [`property-based-testing`](vendor/trailofbits/property-based-testing/skills/property-based-testing/SKILL.md), [`supply-chain-risk-auditor`](vendor/trailofbits/supply-chain-risk-auditor/skills/supply-chain-risk-auditor/SKILL.md), [`differential-review`](vendor/trailofbits/differential-review/skills/differential-review/SKILL.md), and [`vendor/cisco-ai-deep-sast/config/codeguard/`](vendor/cisco-ai-deep-sast/config/codeguard/) |
| 3 Validation | Fresh source verifier per candidate | [`vendor/cloudflare/security-audit/VALIDATION-AND-REPORTING.md`](vendor/cloudflare/security-audit/VALIDATION-AND-REPORTING.md), [`vendor/trailofbits/fp-check/skills/fp-check/SKILL.md`](vendor/trailofbits/fp-check/skills/fp-check/SKILL.md), [`vendor/trailofbits/vulnerability-triage-brocards/skills/vulnerability-triage-brocards/SKILL.md`](vendor/trailofbits/vulnerability-triage-brocards/skills/vulnerability-triage-brocards/SKILL.md) |
| 4 Rules | Turn confirmed patterns into Semgrep rules and find siblings | [`vendor/trailofbits/semgrep-rule-creator/skills/semgrep-rule-creator/SKILL.md`](vendor/trailofbits/semgrep-rule-creator/skills/semgrep-rule-creator/SKILL.md), [`semgrep-rule-variant-creator`](vendor/trailofbits/semgrep-rule-variant-creator/skills/semgrep-rule-variant-creator/SKILL.md), [`variant-analysis`](vendor/trailofbits/variant-analysis/skills/variant-analysis/SKILL.md) |
| 5 Report & Scoring | Decisions and issues in house format + validated `findings.json` | [`../design-code-review/templates/review-template.md`](../design-code-review/templates/review-template.md), [`vendor/cloudflare/security-audit/report-schema.json`](vendor/cloudflare/security-audit/report-schema.json) + `validate-*.cjs`, [`vendor/trailofbits/cvss-scoring/skills/cvss-scoring/SKILL.md`](vendor/trailofbits/cvss-scoring/skills/cvss-scoring/SKILL.md) |

External skills keep their own licenses (see [`vendor/README.md`](vendor/README.md)). Their output is evidence; the review file is written in this repository's format only.

## Inputs and modes

| Mode | Arguments | What it does |
| --- | --- | --- |
| `audit` (default) | `[<target>]` `[--step <id or number>]` `[--profile quick\|deep]` `[--out <dir>]` `[--focus <attack-class>]` | Audit a directory, crate, or plan step and write the review. `deep` validates and verifies with separate fresh agents; `quick` uses one verifier for both. |
| `recheck` | `<review-file>` | Re-read every open security issue against the current code; add a revalidation note; mark fixed ones done. |
| `resolve` | `<review-file>` `[--decision D1=2 …]` `[--recommended]` `[--only H1,…]` | Same as design-code-review resolve: take decisions, fix, test, update. |

Without a target, audit the workspace root. When the argument is a plan step, build the code map as design-code-review does and audit that code. The audit is static: it reads code, runs scanners, and never probes a live system. Dynamic testing is out of scope and is recorded as a coverage gap.

The audit runs after a design review of the same target, never before and never at the same time: the review's rule inventory and code map are this audit's reconnaissance, and its security-lens findings arrive here as candidates to verify (Phase 0 step 4). A design review that found little runs `quick` here on the few attack classes it touched; a step that changed a trust boundary, or a whole-codebase target, runs `deep`.

## Audit workflow

### Phase 0: Setup

1. Create the run directory: `--out`, else `<repo>/security-audit/run-<N>` (git-ignored; check `.gitignore` and add it if missing). The parent agent is the only writer of the shared files there: `run-metadata.json` (target, date, profile, tools available, statuses), `architecture.md`, `coverage-ledger.json`, `findings.json`, and the review file.
2. Record which external tools exist: Trail of Bits plugins (list the skills the harness reports), `semgrep`, `aideepsast.py`, `node`. Record what is missing; do not install.
3. Each subagent gets its own `scratch/<agent-id>/` and writes nothing else. Agent ids are lowercase with hyphens.
4. **Read what the design review already found.** Search the target's document folder (and `--out`'s parent) for review files written by [design-code-review](../design-code-review/SKILL.md) (`*-review.md`, `*-issues.md`) and for earlier `*-security-audit.md` files. For the target's step: take their code map as the starting code map; turn their design-stated security rules into invariants (Phase 1 step 3); put every security-lens finding with a source and a sink into the candidate list as `escalated` candidates, to be verified and scored like any other; and record their anchors so the audit's report links them instead of repeating them. The order is fixed: the design review runs first, this audit second, never both at once.
5. Decide the depth from what the review found: a step whose lens turned up one or two issues runs `quick` on `--focus` of those attack classes; a step that changed a trust boundary, or a whole-codebase target, runs `deep`.

### Phase 1: Reconnaissance

1. Map the attack surface and write `architecture.md`: components and processes, what each reads and writes, every trust boundary (user content, operator input and environment, network peers, databases, files, build and deploy), entry points per boundary (library APIs, handlers, CLI, env, SQL from operators), assets (data that must stay intact or secret: the replication log, leases and fences, the map in Postgres, credentials), and the existing controls (validation, fencing, roles, container caps).
2. Draw the data flow as a Mermaid diagram: sources → parsers → stores → sinks, with the boundary crossings marked. This diagram goes into the review.
3. When the target is a plan step, build the rule inventory and the code map first (design-code-review steps 1–2) and list the security rules the design states (who may write what, what is validated, what is fenced). These become invariants.
4. With Trail of Bits installed, run `audit-context-building` on the target and `entry-point-analyzer` for state-changing entry points; fold their output into `architecture.md`.
5. Build `coverage-ledger.json`: one row per (trust boundary × attack class from [reference.md](reference.md)), each with status `pending`, and per row the files and functions that belong to it. Every row must end the run `covered` or `not_applicable` with a reason; an uncovered row makes the run incomplete.

### Phase 1b: Static pass

1. Run the fast scanner on the target with the project's own rules first (`.semgrep/` if present), then the default rules for the languages found (Rust, TypeScript, SQL, YAML, Dockerfile).
2. With ai-deep-sast installed: `aideepsast.py --target <target> --severity-threshold WARNING --output-dir <run>/sast/`. Otherwise, with `semgrep`: `semgrep scan --config auto --json --output <run>/sast/semgrep.json <target>`.
3. Triage every hit against the source: true positive, false positive with the reason, or needs-validation. Each true positive and each needs-validation becomes a candidate with a fingerprint (file, function, attack class, sink). Count the hits per rule in the ledger.
4. Without any scanner, mark the Semgrep rows of the ledger `covered` by the manual pass and say so in the report.

### Phase 2: Hunting

Run hunters as isolated subagents, one per ledger group of related rows (not one per file): each gets the target, `architecture.md`, its rows, the attack classes and sinks from [reference.md](reference.md), the hunter brief, and the candidate format. Hunters read code only; they do not run the application.

Per row, the hunter traces every source in its boundary to a sink and reports, for each trace: the path (functions, by name), the validation or control on the way and where it stops holding, the preconditions, the impact, and a test that would demonstrate it. Hunters also report the traces they checked that hold, so the ledger can be closed honestly.

Use the Trail of Bits skills here where they fit, one invocation per question: `trailmark` for taint paths and Mermaid data-flow diagrams; `sharp-edges` for dangerous APIs and footguns in the code's own language (for Rust: `unsafe`, `unwrap`/`expect`/`assert!` on inputs, `as` casts, blocking calls in async, held locks); `insecure-defaults` for fail-open behaviour and default credentials; `rust-review` for memory safety, concurrency and panic-based denial of service; `property-based-testing` for the invariants listed in Phase 1 (suggest the properties and where to test them); `differential-review` when the target is a change set.

### Phase 3: Candidate validation

1. Consolidate candidates by fingerprint; merge duplicates from the static pass, the hunters, and the escalated findings of the design review.
2. Give every candidate to a fresh verifier agent that did not hunt it, with the hunter brief replaced by the verifier brief in [reference.md](reference.md): confirm the path in the source, name the exact precondition, and classify it `confirmed`, `needs_validation` (source-grounded but blocked), or `rejected` (with the reason). An escalated finding is verified the same way: the design review's reading is a claim, not evidence.
3. In `deep` profile, run a second fresh verification over the confirmed set. In `quick`, the first verification stands.
4. Only `confirmed` candidates get a severity. `needs_validation` candidates are reported in their own section without one.

### Phase 4: Rules

For each confirmed pattern that a pattern matcher could catch, write a Semgrep rule (Trail of Bits `semgrep-rule-creator` when installed) under `.semgrep/<topic>.yaml`, run it over the target, and record: true positives found, and false-positive count (a rule with false positives is tuned or dropped). Then run `variant-analysis` (or the manual equivalent: search for every other call site of the sink) to find siblings of the confirmed issue.

### Phase 5: Report

Write the review file from the house template, in the same folder as the reviewed plan step or, for a whole-codebase audit, in the folder that holds the design docs, named `<topic>-security-audit.md`. Keep the decisions block first.

1. Header: target, date, profile, method (scanners run and versions, hunter and verifier counts, what was not covered), the Live/Latent legend, the progress line, the attack-surface diagram.
2. **Decisions block**: the decisions table, the fix order, then each decision with its one-sentence choice, context and data flow (the taint or sequence diagram as the code has it, and as the decision changes it), options with trade-offs, and impact. Security decisions are the ones that change a documented rule, an operator-visible behavior, an interface, a stored format, or the balance between safety and availability (least privilege, transport, where validation lives, what is fenced).
3. **Issues block**: the issues table (`#`, severity, issue, kind = attack class, when, decision, status), then one section per issue with where, the flow (source → sink with the broken control), the fix, trade-offs, the proving test, and its decision pointer. Then `Needs validation` (no severity), `Rejected` (one line each, with the reason), the coverage ledger (per row: status, who covered it), and doc updates.
4. Write `findings.json` next to the review for tooling: one record per issue with the same fields and stable ids.
5. Terminal states: the run is complete only when every ledger row is `covered` or `not_applicable`, every candidate is `confirmed`, `needs_validation`, or `rejected`, and the review and `findings.json` agree. Otherwise the report says `incomplete` and why.

### Phase 6: Close

Report counts by severity, the coverage (rows covered per attack class), the open decisions as questions, and what was not covered (dynamic testing, scanners not available). Offer to link the review from the plan step's status line.

## Resolve and recheck

Resolve and recheck follow [design-code-review](../design-code-review/SKILL.md) exactly: take decisions from arguments or by asking, record them in the file first, fix in the fix order with a test that fails without the fix, run the narrowest test command, mark issues done with an **Actual** paragraph, and add the new Semgrep rules to the project's scan. For a security fix, the proving test is the exploit input at the boundary (the oversized body, the injected identifier, the unfenced stale write) and the assertion that it is now refused or fenced.

## Rules

- Static only. No live probing, no exploitation of a running system.
- Every issue is a confirmed source path with its preconditions; a hunter's claim that a verifier did not confirm is `needs_validation`, never an issue with a severity.
- Code is referenced by function name and file; line numbers move.
- Each fix names its proving test and, where a pattern matcher can catch it, its rule.
- Secrets found on the way (keys, tokens, passwords that are not the documented defaults) are reported to the user at once, in the message, never copied into the review file.
- External skills are evidence and method; their licenses are named in the report's method line; the review file is written in this repository's format only.
- Report faithfully: what ran, what was skipped, what stays uncovered.
