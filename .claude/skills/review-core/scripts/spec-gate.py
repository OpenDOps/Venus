#!/usr/bin/env python3
"""spec-gate.py: compute the gate of a specification audit from its tables.

    spec-gate.py <workdir> compute [--specs <file>...]
        read 01-spec-sources.md, 01-spec-problem.md, 01-spec-matrix.md (divergence, coverage, side
        effects, assessment) and 06-spec-changes.md (the spec-change ledger), check that they are
        complete, and write the result into 01-spec-gate.md: the gate, the conclusions of the changes,
        the verdicts on the problem, the audited specifications. --specs names the audited documents in
        `docs` mode, so that a later review can tell whether they changed. In `pr` and `diff` mode a
        missing problem row makes the gate incomplete; `none stated`, `partly`, `not addressed` and
        `unclear` are proposals, named in the report. When a source states the problem, the solution
        scores of 01-spec-alternatives.md are required too. Anything below the marker line of an
        existing 01-spec-gate.md (the questions and the answers) is kept.
    spec-gate.py <workdir> scores
        print the solution scores of 01-spec-alternatives.md as they are now, for spec-brief.md. It
        never touches the gate: after the review, a late redesign is reported and cancels nothing.
    spec-gate.py <workdir> brief
        check spec-brief.json, the data of the brief page, against the scores as they are now, then copy
        templates/spec-brief.html to <workdir>/spec-brief.html and write spec-brief-data.js from the
        JSON. A page opened from disk cannot read a .json file, only a script.
    spec-gate.py <workdir> stale
        was the specification audited, and has it changed since?

The gate is computed, never asserted. The first that applies:

    stop                  a significant contradiction, or an important touched rule nobody can decide
    redesign              an alternative scores REDESIGN_DELTA or more above the change completely landed
    limited               no changed code is covered by a stated rule: intent is only inferred
    pass-with-proposals   gaps, stale lines, insignificant contradictions, unread sources, open side effects
    pass                  nothing to report

In `pr` and `diff` mode every change to a rule — a divergence row that `adds`, `amends` or
`contradicts`, and every proposal — has an assessment row (problem, benefit, risk, side effects), and
its conclusion is derived from it:

    Undesirable          high risk, benefit not shown       you decide; an alternative is proposed
    Risky                high risk, benefit shown           you decide; mitigations are listed
    Conditional          low risk, a side effect still open  close the side effect first
    Desirable            low risk, benefit shown            accept
    Neutral / unproven   low risk, benefit not shown        accept, but say so

A conclusion on one change never stops the review. The design as a whole does, through `redesign`,
until a person switches it or keeps it with this line under `## Answers`:

    Design decision: keep over ALT1 — <who>, <YYYY-MM-DD>: <reason>

A change read only from the code is marked `(unconfirmed)`.

Exit codes of `compute`: 0 the review may start (pass, pass-with-proposals, limited), 1 it may not
(stop, redesign), 2 the tables are incomplete. Exit codes of `scores` and `brief`: 0, or 2 incomplete
or, for `brief`, not matching. Exit codes of `stale`: 0 audited and unchanged, 1 changed since, 2 not
audited. The table formats are in
../spec-audit.md. Needs python3 (3.7+) and nothing else.
"""

import argparse
import datetime
import fnmatch
import hashlib
import json
import os
import re
import sys

RELATIONS = {"same", "refines", "adds", "amends", "contradicts", "stale", "undecidable"}
BASES = {"stated", "inferred"}
STATUSES = {"covered", "contradicted", "uncovered", "unimplemented", "n/a"}
KINDS = {"code", "claim", "spec"}
SOURCE_STATES = {"read", "unread", "not a spec"}
BENEFITS = {"shown", "claimed", "none"}
RISKS = {"high", "low"}
EFFECT_STATUSES = {"safe", "rule added", "check in code", "ask author"}
OPEN_EFFECTS = {"check in code", "ask author"}
ASSESSED = {"adds", "amends", "contradicts"}
FOLLOWS = {"Undesirable": "you decide; an alternative is proposed",
           "Risky": "you decide; mitigations are listed",
           "Conditional": "close the side effect first",
           "Desirable": "accept",
           "Neutral / unproven": "accept, but say so"}
MATRIX = ("id", "rule", "relation", "basis", "touched", "important", "declared")
COVERAGE = ("id", "item", "kind", "files", "rule", "status")
EFFECTS = ("id", "change", "affects", "what changes", "status")
ASSESS = ("change", "problem", "benefit", "risk", "side effects")
PROBLEM = ("id", "problem", "spec verdict", "code verdict")
LEDGER = ("id", "from")
SPEC_VERDICTS = {"addressed", "partly", "not addressed", "unclear", "pending", "—"}
CODE_VERDICTS = {"solved", "partly", "not solved", "pending", "not verified", "—"}
BENEFIT_PARTS = (("solved", 5), ("coverage", 3), ("completeness", 2))
RISK_PARTS = (("compatibility", 4), ("regression", 3), ("rollout", 3))
PARTS = BENEFIT_PARTS + RISK_PARTS
SOLUTIONS = ("id", "solution") + tuple(name for name, _ in PARTS) + ("complexity", "status", "evidence")
LANDED, HEAD = "LANDED", "HEAD"
REDESIGN_DELTA = 1.0
MIN_SOLVED = 3
STRONG = 6.0
SHOWN = 3
KEEP = re.compile(r"^keep over (ALT\d+(?:, ALT\d+)*) — ([^,<]+), (\d{4}-\d\d-\d\d): ([^<\s].*)$")
CHANGE_ID = re.compile(r"V\d+|SD\d+")
MUST_COVER = ("code", "interface", "config")
MARKER = "<!-- computed above by spec-gate.py; write below this line -->"
EMPTY = ("", "—", "-", "–", "no", "none")


def tables(text):
    """Every markdown table as a list of {lower-case header: cell}."""
    found, header, rows, fenced = [], None, [], False
    for line in text.splitlines() + [""]:
        if line.lstrip().startswith("```"):
            fenced = not fenced
        s = line.strip()
        if fenced or not (s.startswith("|") and s.endswith("|") and len(s) > 1):
            if header:
                found.append((header, rows))
            header, rows = None, []
            continue
        cells = [c.strip() for c in re.split(r"(?<!\\)\|", s)[1:-1]]
        if header is None:
            header = [c.lower() for c in cells]
        elif not all(re.match(r"^:?-+:?$", c) for c in cells):
            rows.append(dict(zip(header, cells + [""] * (len(header) - len(cells)))))
    return found


def pick(found, columns):
    """The rows of every table that has all of these columns, or None when there is no such table."""
    hits = [rows for header, rows in found if set(columns) <= set(header)]
    return [row for rows in hits for row in rows] if hits else None


def word(value):
    return value.strip().strip("*`").lower()


def lead(value, options):
    """The known value a cell starts with (`rule added — R12` is `rule added`), or `` when none is."""
    text = word(value)
    return next((o for o in sorted(options, key=len, reverse=True) if text == o or text.startswith(o + " ")), "")


def is_set(value):
    return word(value) not in EMPTY


def read(workdir, name):
    path = os.path.join(workdir, name)
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def change_state(workdir):
    raw = read(workdir, os.path.join("change", "state.json"))
    return json.loads(raw) if raw else None


def conclude(benefit, risk, open_effects):
    if risk == "high":
        return "Risky" if benefit == "shown" else "Undesirable"
    if open_effects:
        return "Conditional"
    if benefit == "shown":
        return "Desirable"
    return "Neutral / unproven"


def number(value):
    try:
        return float(word(value))
    except ValueError:
        return None


def show(value):
    return ("%.2f" % value).rstrip("0").rstrip(".")


def score(rows):
    """(errors, solutions): benefit, risk and overall of every solution that is not dropped, best first."""
    errors, solutions, seen = [], [], set()
    for row in rows:
        sid, status = row["id"], word(row["status"])
        label = "solution %s (%s)" % (sid, row["solution"])
        if not re.match(r"^(%s|%s|ALT\d+)$" % (LANDED, HEAD), sid) or sid in seen:
            errors.append("%s: ids are %s, %s, ALT1, ALT2, …, each once" % (label, LANDED, HEAD))
            continue
        seen.add(sid)
        if status.startswith("dropped"):
            if not sid.startswith("ALT"):
                errors.append("%s: only an alternative can be dropped" % label)
            elif not re.match(r"^dropped \(.+\)$", status):
                errors.append("%s: status is `kept` or `dropped (<why>)`" % label)
            continue
        if status != "kept":
            errors.append("%s: status is `kept` or `dropped (<why>)`, not `%s`" % (label, row["status"]))
        if not is_set(row["evidence"]):
            errors.append("%s: scores without evidence" % label)
        parts, valid = {}, True
        for name, top in PARTS:
            value = number(row[name])
            if value is None or not 0 <= value <= top or value * 2 % 1:
                errors.append("%s: %s is 0–%d in steps of 0.5, not `%s`" % (label, name, top, row[name]))
                valid = False
            parts[name] = value
        complexity = number(row["complexity"])
        if complexity not in (1, 2, 3, 4, 5):
            errors.append("%s: complexity is 1–5, not `%s`" % (label, row["complexity"]))
            valid = False
        if not valid:
            continue
        if sid.startswith("ALT") and parts["solved"] < MIN_SOLVED:
            errors.append("%s: solved is below %d, so it does not solve the problem: drop it" % (label, MIN_SOLVED))
        benefit = sum(parts[name] for name, _ in BENEFIT_PARTS)
        risk = sum(parts[name] for name, _ in RISK_PARTS)
        solutions.append({"id": sid, "solution": row["solution"], "benefit": benefit, "risk": risk,
                          "complexity": int(complexity), "overall": (benefit + 10 - risk) / 2})
    if LANDED not in seen:
        errors.append("01-spec-alternatives.md has no %s row, the change completely landed" % LANDED)
    solutions.sort(key=lambda s: (s["id"] != LANDED, s["id"] != HEAD, -s["overall"], s["risk"], s["complexity"]))
    landed = next((s["overall"] for s in solutions if s["id"] == LANDED), None)
    room = SHOWN
    for s in solutions:
        s["delta"] = None if landed is None or not s["id"].startswith("ALT") else s["overall"] - landed
        s["redesign"] = s["delta"] is not None and s["delta"] >= REDESIGN_DELTA
        s["shown"] = not s["id"].startswith("ALT") or (room > 0 and (s["redesign"] or s["overall"] >= STRONG))
        room -= s["shown"] and s["id"].startswith("ALT")
    return errors, solutions


def load_scores(workdir):
    """(errors, solutions) of 01-spec-alternatives.md."""
    text = read(workdir, "01-spec-alternatives.md")
    if text is None:
        return ["missing 01-spec-alternatives.md: the change and its alternatives are scored before the gate"], []
    rows = pick(tables(text), SOLUTIONS)
    if not rows:
        return ["01-spec-alternatives.md has no solution rows with the columns %s" % ", ".join(SOLUTIONS)], []
    errors, solutions = score(rows)
    if not re.search(r"^## Search[ \t]*\n+(?!#)\S", text, re.M):
        errors.append("01-spec-alternatives.md has no `## Search` text: say where alternatives were looked for")
    return errors, solutions


def score_table(solutions):
    out = ["| id | solution | overall | benefit | risk | complexity | against landed | in the brief |",
           "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    for s in solutions:
        delta = "—" if s["delta"] is None else ("+" if s["delta"] > 0 else "") + show(s["delta"])
        out.append("| %s | %s | **%s** | %s | %s | %d / 5 | %s | %s |" % (
            s["id"], s["solution"], show(s["overall"]), show(s["benefit"]), show(s["risk"]), s["complexity"], delta,
            "yes" if s["shown"] else "no"))
    return out


def design_answers(tail):
    """(errors, {ALT id: the recorded answer}) from the `## Answers` section."""
    errors, kept = [], {}
    answers = tail.split("## Answers", 1)[1] if "## Answers" in tail else ""
    for line in answers.splitlines():
        text = line.strip().lstrip("-* ").replace("**", "")
        if not text.startswith("Design decision:"):
            continue
        match = KEEP.match(text[len("Design decision:"):].strip())
        if not match:
            errors.append("answer `%s` is not `Design decision: keep over ALT<n> — <who>, <YYYY-MM-DD>: <reason>`" % text)
            continue
        for sid in match.group(1).split(", "):
            kept[sid] = "%s, %s: %s" % match.group(2, 3, 4)
    return errors, kept


def evaluate(sources, matrix, coverage, assessment, effects, problems, ledger_rows, state, redesigns=(), overruled=()):
    """(errors, stops, proposals, notes, conclusions, verdicts, result)."""
    errors, stops, proposals, notes, conclusions, verdicts = [], [], list(overruled), [], [], []
    basis_of = {}

    # Side effects: what a change does to a rule, a component or a user that it does not name.
    effect_of = {}
    for row in effects:
        sid, status = row["id"], lead(row["status"], EFFECT_STATUSES)
        label = "%s (%s)" % (sid, row["affects"])
        if not re.match(r"^S\d+$", sid):
            errors.append("side effect `%s`: ids are S1, S2, …" % sid)
        if not status:
            errors.append("%s: status is one of %s, not `%s`" % (label, ", ".join(sorted(EFFECT_STATUSES)), row["status"]))
            continue
        if not CHANGE_ID.findall(row["change"]):
            errors.append("%s: `change` cites no V or SD row" % label)
            continue
        effect_of[sid] = (row, status in OPEN_EFFECTS)
        if status in OPEN_EFFECTS:
            proposals.append("%s: side effect `%s` on %s — %s" % (label, status, row["affects"], row["what changes"]))

    # Assessments: problem, benefit, risk and side effects of each change, keyed by the row it assesses.
    assessed = {}
    for row in assessment:
        ids = CHANGE_ID.findall(row["change"])
        if not ids:
            errors.append("assessment `%s` cites no V or SD row" % row["change"])
            continue
        benefit, risk = lead(row["benefit"], BENEFITS), lead(row["risk"], RISKS)
        if not benefit:
            errors.append("assessment %s: benefit is `shown`, `claimed` or `none`, not `%s`" % (ids[0], row["benefit"]))
        if not risk:
            errors.append("assessment %s: risk is `high` or `low`, not `%s`" % (ids[0], row["risk"]))
        sids = re.findall(r"S\d+", row["side effects"])
        for sid in sids:
            if sid not in effect_of:
                errors.append("assessment %s: cites %s, which has no side-effects row" % (ids[0], sid))
        for cid in ids:
            assessed[cid] = (benefit, risk, sids, row["problem"])

    for row in matrix:
        rid, relation, basis = row["id"], lead(row["relation"], RELATIONS), lead(row["basis"], BASES)
        touched, important, declared = (is_set(row[k]) for k in ("touched", "important", "declared"))
        label = "%s (%s)" % (rid, row["rule"])
        if relation not in RELATIONS:
            errors.append("%s: relation `%s` is not one of %s" % (label, relation, ", ".join(sorted(RELATIONS))))
            continue
        if basis not in BASES:
            errors.append("%s: basis is `stated` or `inferred`, not `%s`" % (label, basis))
            continue
        for rule in re.findall(r"R\d+", row["rule"]):
            if basis_of.get(rule) != "stated":
                basis_of[rule] = basis
        if basis == "inferred" and relation != "adds":
            errors.append("%s: an inferred rule can only be `adds`; code that breaks a source is a coverage row `contradicted`" % label)
        elif relation == "amends" and not declared:
            errors.append("%s: `amends` needs the place that declares it; an undeclared change is `contradicts`" % label)
        elif relation == "contradicts" and declared:
            errors.append("%s: a declared change is `amends`, not `contradicts`" % label)
        elif relation == "contradicts" and (touched or important):
            stops.append("%s: undeclared contradiction on %s" % (
                label, "a rule the change implements" if touched else "an important original rule"))
        elif relation == "undecidable" and touched and important:
            stops.append("%s: an important rule the change implements cannot be decided from its text" % label)
        elif relation in ("contradicts", "undecidable", "stale"):
            proposals.append("%s: %s" % (label, relation))
        elif basis == "inferred":
            proposals.append("%s: inferred from code only, `unconfirmed`" % label)
        elif relation == "amends":
            notes.append("%s: declared amendment (%s)" % (label, row["declared"]))
        if relation in ASSESSED and state and rid not in assessed:
            errors.append("%s: a rule the change adds, amends or contradicts has no assessment row" % label)
        if rid in assessed:
            benefit, risk, sids, problem = assessed[rid]
            if important and risk == "low":
                errors.append("%s: an important rule is high risk; the assessment says low" % label)
            open_effects = [s for s in sids if s in effect_of and effect_of[s][1]]
            conclusion = conclude(benefit, risk, open_effects)
            if basis == "inferred":
                conclusion += " (unconfirmed)"
            conclusions.append([rid, row["rule"], problem, benefit, risk, sids, open_effects, conclusion])

    patterns, code_rows, stated_rows = [], 0, 0
    for row in coverage:
        cid, kind, status = row["id"], lead(row["kind"], KINDS), lead(row["status"], STATUSES)
        label = "%s (%s)" % (cid, row["item"])
        if kind not in KINDS or status not in STATUSES:
            errors.append("%s: kind `%s` / status `%s` is not known" % (label, kind, status))
            continue
        rules = re.findall(r"R\d+", row["rule"])
        for rule in rules:
            if rule not in basis_of:
                errors.append("%s: cites %s, which has no matrix row" % (label, rule))
        if status in ("covered", "contradicted") and not rules:
            errors.append("%s: `%s` names no rule" % (label, status))
        if kind == "code":
            patterns += re.findall(r"`([^`]+)`", row["files"]) or [p.strip() for p in row["files"].split(",")]
            if status != "n/a":
                code_rows += 1
                stated_rows += any(basis_of.get(r) == "stated" for r in rules)
        if status in ("uncovered", "unimplemented"):
            proposals.append("%s: %s" % (label, "no rule describes it" if status == "uncovered" else "no code implements it"))
        elif status == "contradicted":
            notes.append("%s: the code breaks %s; a candidate finding for the review" % (label, ", ".join(rules)))

    # Problem scope: is the problem the change claims to solve solved — by the specification, by the code?
    for row in problems:
        pid = row["id"]
        label = "%s (%s)" % (pid, row["problem"][:60])
        spec_v, code_v = lead(row["spec verdict"], SPEC_VERDICTS), lead(row["code verdict"], CODE_VERDICTS)
        if not spec_v or not code_v:
            errors.append("%s: spec verdict is addressed / partly / not addressed / unclear, code verdict is solved / "
                          "partly / not solved / pending (<step>) / not verified (<why>)" % label)
            continue
        if word(row["problem"]) == "none stated":
            proposals.append("%s: no source states the problem — ask the author what the change is for" % pid)
        if spec_v in ("partly", "not addressed", "unclear"):
            proposals.append("%s: the specification %s the problem" % (pid, spec_v))
        verdicts.append([pid, row["problem"], row.get("source", "—"), row["spec verdict"], row["code verdict"], row.get("evidence", "—")])

    # Spec changes (the ledger): each is assessed through the row it comes from, or by its own assessment row (SD<n>).
    for row in ledger_rows:
        sid = row["id"]
        src = CHANGE_ID.findall(row.get("from", ""))
        if sid in assessed:
            benefit, risk, sids, problem = assessed[sid]
            open_effects = [s for s in sids if s in effect_of and effect_of[s][1]]
            conclusions.append([sid, "spec change: " + row.get("file", "") + " " + row.get("section", ""), problem, benefit,
                                risk, sids, open_effects, conclude(benefit, risk, open_effects)])
        elif state and not any(w in assessed for w in src):
            errors.append("%s: a spec change has no assessment; its `from` cites %s, none of them assessed" % (
                sid, ", ".join(src) or "nothing"))

    for row in sources:
        status = lead(row["state"], SOURCE_STATES)
        if status not in SOURCE_STATES:
            errors.append("source %s: state is `read`, `unread` or `not a spec`, not `%s`" % (row["id"], row["state"]))
        elif status == "unread":
            proposals.append("source %s (%s): could not be read, so nothing was compared with it" % (row["id"], row["source"]))

    if state:
        for item in state["files"]:
            if item["class"] in MUST_COVER and not any(
                    item["path"] == p or fnmatch.fnmatch(item["path"], p) for p in patterns):
                errors.append("changed file `%s` has no coverage row" % item["path"])

    if errors:
        result = "incomplete"
    elif stops:
        result = "stop"
    elif redesigns:
        result = "redesign"
    elif state and code_rows and not stated_rows:
        result = "limited"
    elif proposals:
        result = "pass-with-proposals"
    else:
        result = "pass"
    return errors, stops, proposals, notes, conclusions, verdicts, result


def digest(path):
    try:
        with open(path, "rb") as handle:
            return hashlib.sha1(handle.read()).hexdigest()
    except OSError:
        return "missing"


def cmd_compute(workdir, args):
    state = change_state(workdir)
    texts = {name: read(workdir, name) for name in ("01-spec-sources.md", "01-spec-matrix.md", "01-spec-problem.md", "06-spec-changes.md")}
    missing = [name for name in ("01-spec-sources.md", "01-spec-matrix.md") if texts[name] is None]
    if missing:
        print("incomplete: missing %s" % ", ".join(missing))
        return 2
    sources = pick(tables(texts["01-spec-sources.md"]), ("id", "source", "state"))
    found = tables(texts["01-spec-matrix.md"])
    matrix, coverage = pick(found, MATRIX), pick(found, COVERAGE)
    assessment, effects = pick(found, ASSESS) or [], pick(found, EFFECTS) or []
    problems = (pick(tables(texts["01-spec-problem.md"]), PROBLEM) or []) if texts["01-spec-problem.md"] else []
    ledger_rows = (pick(tables(texts["06-spec-changes.md"]), LEDGER) or []) if texts["06-spec-changes.md"] else []
    pre = []
    if not sources:
        pre.append("01-spec-sources.md has no source rows")
    if matrix is None or (not matrix and not state):
        pre.append("01-spec-matrix.md has no divergence rows")
    if state and not coverage:
        pre.append("01-spec-matrix.md has no coverage rows")
    if state and not problems:
        pre.append("01-spec-problem.md has no problem row (a change needs a problem scope: an issue, the description, or `none stated`)")
    if not state and not args.specs:
        pre.append("`docs` mode needs --specs, the audited documents")
    old = read(workdir, "01-spec-gate.md") or ""
    tail = old.split(MARKER, 1)[1] if MARKER in old else "\n\n## Questions for the author\n\nNone yet.\n\n## Answers\n\nNone yet.\n"
    solutions, redesigns, overruled = [], [], []
    if state and any(word(row["problem"]) != "none stated" for row in problems):
        score_errors, solutions = load_scores(workdir)
        answer_errors, kept = design_answers(tail)
        pre += score_errors + answer_errors
        for s in solutions:
            line = "%s (%s): overall %s, %s above the change completely landed" % (
                s["id"], s["solution"], show(s["overall"]), show(s["delta"] or 0))
            if s["redesign"] and s["id"] in kept:
                overruled.append("%s; the design is kept — %s" % (line, kept[s["id"]]))
            elif s["redesign"]:
                redesigns.append(line)
    errors, stops, proposals, notes, conclusions, verdicts, result = evaluate(
        sources or [], matrix or [], coverage or [], assessment, effects, problems, ledger_rows, state, redesigns, overruled)
    errors = pre + errors
    if errors:
        print("incomplete")
        for line in errors:
            print("  " + line)
        return 2

    if state:
        root = os.path.join("change", "specs", "head")
        specs = [(p, digest(os.path.join(workdir, root, p))) for p in state["specs"]]
    else:
        specs = [(os.path.abspath(p), digest(p)) for p in args.specs]
    out = ["<!--", "step:    1h", "role:    parent", "status:  complete",
           "date:    %s" % datetime.datetime.now().strftime("%Y-%m-%d %H:%M"),
           "inputs:  01-spec-sources.md, 01-spec-problem.md, 01-spec-matrix.md, 01-spec-alternatives.md, 06-spec-changes.md",
           "-->", "", "# Specification gate", "", "**Result:** %s" % result, ""]
    for title, lines in (("Stops the review", stops), ("Better design first", redesigns),
                         ("Proposals and gaps", proposals), ("Notes", notes)):
        if lines:
            out += ["## " + title, ""] + ["- " + line for line in lines] + [""]
    if solutions:
        out += ["## Solution scores", ""] + score_table(solutions) + [""]
    if conclusions:
        out += ["## Change conclusions", "",
                "| change | rule | problem | benefit | risk | side effects | conclusion | what follows |",
                "| --- | --- | --- | --- | --- | --- | --- | --- |"]
        for rid, rule, problem, benefit, risk, sids, open_effects, conclusion in conclusions:
            effects = ", ".join(s + (" (open)" if s in open_effects else "") for s in sids) or "—"
            out.append("| %s | %s | %s | %s | %s | %s | **%s** | %s |" % (
                rid, rule, problem or "—", benefit, risk, effects, conclusion, FOLLOWS[conclusion.replace(" (unconfirmed)", "")]))
        out.append("")
    if verdicts:
        out += ["## Problem verdicts", "",
                "| problem | statement | source | spec verdict | code verdict | evidence |",
                "| --- | --- | --- | --- | --- | --- |"]
        out += ["| %s | %s | %s | %s | %s | %s |" % tuple(v) for v in verdicts] + [""]
    out += ["## Audited specifications", "", "| Specification | sha1 |", "| --- | --- |"]
    out += ["| `%s` | %s |" % row for row in specs] + ["", MARKER]
    with open(os.path.join(workdir, "01-spec-gate.md"), "w", encoding="utf-8") as handle:
        handle.write("\n".join(out) + tail)
    print("result=%s stops=%d redesigns=%d proposals=%d notes=%d conclusions=%d problems=%d" % (
        result, len(stops), len(redesigns), len(proposals), len(notes), len(conclusions), len(verdicts)))
    for kind, lines in (("stop", stops), ("redesign", redesigns)):
        for line in lines:
            print("  %s: %s" % (kind, line))
    return 1 if result in ("stop", "redesign") else 0


def cmd_scores(workdir, _args):
    errors, solutions = load_scores(workdir)
    if errors:
        print("incomplete")
        for line in errors:
            print("  " + line)
        return 2
    print("\n".join(score_table(solutions)))
    for s in solutions:
        if s["redesign"]:
            print("redesign: %s is %s above the change completely landed" % (s["id"], show(s["delta"])))
    return 0


BRIEF_KEYS = ("title", "about", "verdict", "verdictText", "gate", "estimate", "problem", "solutions", "design",
              "alternatives", "noAlternatives", "conclusion", "evidence")
VERDICTS = ("take", "hold", "not needed", "choose alternative")
DATA_PREFIX = "window.BRIEF = "


def cmd_brief(workdir, _args):
    errors, solutions = load_scores(workdir)
    raw = read(workdir, "spec-brief.json")
    brief = None
    if raw is None:
        errors.append("missing spec-brief.json: the data of the brief page (spec-audit.md §11)")
    else:
        try:
            brief = json.loads(raw)
        except ValueError as failure:
            errors.append("spec-brief.json is not valid JSON: %s" % failure)
    if brief is not None and not errors:
        errors += brief_errors(brief, solutions)
    if errors:
        print("incomplete")
        for line in errors:
            print("  " + line)
        return 2
    template = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "templates", "spec-brief.html")
    with open(template, encoding="utf-8") as handle:
        page = handle.read()
    with open(os.path.join(workdir, "spec-brief.html"), "w", encoding="utf-8") as handle:
        handle.write(page)
    data = json.dumps(brief, ensure_ascii=False, indent=1).replace("</", "<\\/")
    with open(os.path.join(workdir, "spec-brief-data.js"), "w", encoding="utf-8") as handle:
        handle.write(DATA_PREFIX + data + ";\n")
    print("brief page: %s" % os.path.join(workdir, "spec-brief.html"))
    return 0


def brief_errors(brief, solutions):
    """What keeps spec-brief.json from matching the scores and the shape the page reads."""
    errors = ["spec-brief.json has no `%s`" % key for key in BRIEF_KEYS if key not in brief]
    if errors:
        return errors
    if not str(brief["verdict"]).startswith(VERDICTS):
        errors.append("verdict is one of %s, not `%s`" % (", ".join(VERDICTS), brief["verdict"]))
    scored = {s["id"]: s for s in solutions}
    given = {}
    if not isinstance(brief["solutions"], list) or not isinstance(brief["alternatives"], list):
        return ["`solutions` and `alternatives` are lists"]
    for row in brief["solutions"]:
        sid = row.get("id")
        given[sid] = row
        if sid not in scored:
            errors.append("solution %s is not a kept solution of 01-spec-alternatives.md" % sid)
            continue
        if not row.get("label"):
            errors.append("solution %s has no `label`, the name the page shows" % sid)
        for key in ("overall", "benefit", "risk", "complexity"):
            if number(str(row.get(key, ""))) != scored[sid][key]:
                errors.append("solution %s: %s is %s in the scores, `%s` in spec-brief.json" % (
                    sid, key, show(scored[sid][key]), row.get(key)))
    for sid, s in scored.items():
        if s["shown"] and sid not in given:
            errors.append("solution %s belongs in the brief and is missing from spec-brief.json" % sid)
        if not s["shown"] and sid in given:
            errors.append("solution %s is not shown in the brief" % sid)
    shown = [s["id"] for s in solutions if s["shown"] and s["id"].startswith("ALT")]
    listed = [a.get("id") for a in brief["alternatives"]]
    if listed != shown:
        errors.append("alternatives are %s, in this order; spec-brief.json lists %s" % (
            ", ".join(shown) or "none", ", ".join(map(str, listed)) or "none"))
    for alt in brief["alternatives"]:
        if alt.get("id") in scored and bool(alt.get("preferable")) != scored[alt["id"]]["redesign"]:
            errors.append("alternative %s: `preferable` is %s" % (alt["id"], str(scored[alt["id"]]["redesign"]).lower()))
    if not shown and not brief["noAlternatives"]:
        errors.append("no alternative is shown: `noAlternatives` says where they were looked for")
    estimated = any(row.get("estimate") for row in brief["solutions"])
    if bool(brief["estimate"]) != estimated:
        errors.append("`estimate` is %s: a solution row %s marked estimate" % (
            str(estimated).lower(), "is" if estimated else "is not"))
    return errors


def cmd_stale(workdir, _args):
    text = read(workdir, "01-spec-gate.md")
    if text is None:
        print("not audited")
        return 2
    result = re.search(r"^\*\*Result:\*\* (\S+)", text, re.M)
    date = re.search(r"^date:\s+(.+)$", text, re.M)
    state = change_state(workdir)
    changed = []
    for row in pick(tables(text), ("specification", "sha1")) or []:
        path = row["specification"].strip("`")
        full = os.path.join(state["code"], path) if state else path
        if digest(full) != row["sha1"]:
            changed.append(path)
    print("audited %s result=%s%s" % (date.group(1) if date else "?", result.group(1) if result else "?",
                                      " changed since: " + ", ".join(changed) if changed else " unchanged"))
    return 1 if changed else 0


def main(argv):
    parser = argparse.ArgumentParser(description="Compute the gate of a specification audit.")
    parser.add_argument("workdir")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("compute").add_argument("--specs", nargs="+")
    sub.add_parser("scores")
    sub.add_parser("brief")
    sub.add_parser("stale")
    args = parser.parse_args(argv)
    return {"compute": cmd_compute, "scores": cmd_scores, "brief": cmd_brief,
            "stale": cmd_stale}[args.command](args.workdir, args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
