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
        scores of 01-spec-alternatives.md are required too, and so are the clauses of
        01-spec-problem.md and the parts of 01-spec-parts.md: each part of the change is scored on its
        own clauses, and a combination of parts (a MIX row) is scored as a whole. Every path in the
        Candidate original specs table of 00-change.md must appear in 01-spec-sources.md. Anything
        below the marker line of an existing 01-spec-gate.md (the questions and the answers) is kept.
    spec-gate.py <workdir> scores
        print the solution scores of 01-spec-alternatives.md as they are now, for spec-brief.md, with
        the part scores and the part verdicts when the audit has parts, and every alternative whose
        Benefit is higher than the landed design. It never touches the gate: after the review, a late
        redesign is reported and cancels nothing.
    spec-gate.py <workdir> brief
        check spec-brief.json, the data of the brief page, against the scores as they are now, then copy
        templates/spec-brief.html to <workdir>/spec-brief.html and write spec-brief-data.js from the
        JSON. A page opened from disk cannot read a .json file, only a script.
    spec-gate.py <workdir> stale
        was the specification audited, and has it changed since?

The gate is computed, never asserted. The first that applies:

    stop                  a significant contradiction, or an important touched rule nobody can decide
    redesign              an alternative's Benefit is REDESIGN_DELTA or more above the change completely landed
    redesign-part         one part of the change has an alternative REDESIGN_DELTA or more above that part,
                          and no whole design reaches that; the review runs, limited on that part's loci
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

One part of the change with a clearly better alternative gives `redesign-part`; the review runs, and a
person answers each such part with this line:

    Part decision: keep P3 over P3/ALT1 — <who>, <YYYY-MM-DD>: <reason>

A change read only from the code is marked `(unconfirmed)`.

Exit codes of `compute`: 0 the review may start (pass, pass-with-proposals, limited, redesign-part), 1
it may not (stop, redesign), 2 the tables are incomplete. Exit codes of `scores` and `brief`: 0, or 2 incomplete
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
CLAUSES = ("clause", "problem", "expected after", "resource")
PART_ROWS = ("part", "mechanism", "kind", "clauses", "layer", "loci", "requires")
LANDED, HEAD, ALL = "LANDED", "HEAD", "all"
REDESIGN_DELTA = 1.0
MIN_SOLVED = 3
STRONG = 6.0
SHOWN = 3
KEEP = re.compile(r"^keep over ((?:ALT|MIX)\d+(?:, (?:ALT|MIX)\d+)*) — ([^,<]+), (\d{4}-\d\d-\d\d): ([^<\s].*)$")
PART_KEEP = re.compile(r"^keep (P\d+) over (P\d+/ALT\d+) — ([^,<]+), (\d{4}-\d\d-\d\d): ([^<\s].*)$")
WHOLE_ID = re.compile(r"^(LANDED|HEAD|ALT\d+|MIX\d+)$")
PART_ID = re.compile(r"^(P\d+)/(LANDED|HEAD|ALT\d+)$")
VARIANT = re.compile(r"^(P\d+)/(LANDED|ALT\d+)$")
CLAUSE_ID = re.compile(r"^(PB\d+\.\d+|INV\d+)$")
PART_KINDS = ("primary", "support of")
LAYERS = ("this repository", "calling framework", "pinned dependency", "configuration", "operator")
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


def candidate_paths(text):
    """Document paths from the Candidate original specs table of 00-change.md."""
    if not text or "## Candidate original specs" not in text:
        return None
    section = text.split("## Candidate original specs", 1)[1]
    rows = pick(tables(section), ("document", "names"))
    if rows is None:
        return None
    paths = []
    for row in rows:
        cell = row.get("document", "").strip()
        if not cell or word(cell) in EMPTY or cell.lower() == "none" or cell.startswith("+"):
            continue
        found = re.findall(r"`([^`]+)`", cell)
        paths.append(found[0] if found else cell.strip("`"))
    return paths


def missing_candidate_sources(change_text, sources):
    """Candidate original spec paths that have no row in 01-spec-sources.md."""
    paths = candidate_paths(change_text)
    if paths is None:
        return ["00-change.md has no Candidate original specs table"]
    listed = " ".join(row.get("source", "") for row in sources)
    return ["candidate original spec `%s` has no row in 01-spec-sources.md" % path
            for path in paths if path not in listed]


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


def row_part(row):
    """The part a solution row belongs to: `all` for the whole change, else `P<n>`."""
    value = row.get("part", "").strip().strip("*`")
    return ALL if not value or value.lower() == ALL else value.upper()


def score(rows):
    """(errors, solutions): benefit, risk and overall of every whole-change solution that is not dropped, best first."""
    errors, solutions, seen = [], [], set()
    for row in rows:
        sid, status = row["id"], word(row["status"])
        label = "solution %s (%s)" % (sid, row["solution"])
        if not WHOLE_ID.match(sid) or sid in seen:
            errors.append("%s: ids are %s, %s, ALT1, ALT2, …, MIX1, MIX2, …, each once" % (label, LANDED, HEAD))
            continue
        seen.add(sid)
        if status.startswith("dropped"):
            if not sid.startswith(("ALT", "MIX")):
                errors.append("%s: only an alternative or a combination can be dropped" % label)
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
        if sid.startswith(("ALT", "MIX")) and parts["solved"] < MIN_SOLVED:
            errors.append("%s: solved is below %d, so it does not solve the problem: drop it" % (label, MIN_SOLVED))
        benefit = sum(parts[name] for name, _ in BENEFIT_PARTS)
        risk = sum(parts[name] for name, _ in RISK_PARTS)
        solutions.append({"id": sid, "solution": row["solution"], "uses": row.get("uses", "—"), "benefit": benefit,
                          "risk": risk, "complexity": int(complexity), "overall": (benefit + 10 - risk) / 2})
    if LANDED not in seen:
        errors.append("01-spec-alternatives.md has no %s row, the change completely landed" % LANDED)
    solutions.sort(key=lambda s: (s["id"] != LANDED, s["id"] != HEAD, -s["overall"], s["risk"], s["complexity"]))
    landed = next((s for s in solutions if s["id"] == LANDED), None)
    room = SHOWN
    for s in solutions:
        alt = s["id"].startswith(("ALT", "MIX"))
        s["delta"] = None if landed is None or not alt else s["overall"] - landed["overall"]
        s["benefit_delta"] = None if landed is None or not alt else s["benefit"] - landed["benefit"]
        s["redesign"] = s["benefit_delta"] is not None and s["benefit_delta"] >= REDESIGN_DELTA
        beats = alt and ((s["delta"] or 0) > 0 or (s["benefit_delta"] or 0) > 0)
        s["shown"] = not alt or (room > 0 and (s["redesign"] or beats or s["overall"] >= STRONG))
        room -= s["shown"] and alt
    return errors, solutions


def load_clauses(workdir, problems):
    """(errors, {clause id: row}) of the `## Expected after` table of 01-spec-problem.md."""
    text = read(workdir, "01-spec-problem.md") or ""
    rows = pick(tables(text), CLAUSES) if "## Expected after" in text else None
    if not rows:
        return ["01-spec-problem.md has no `## Expected after` table with the columns %s: split each problem's "
                "expected after into clauses" % ", ".join(CLAUSES)], {}
    errors, clauses = [], {}
    stated = {row["id"] for row in problems if word(row.get("problem", "")) != "none stated"}
    for row in rows:
        cid = row["clause"].strip()
        if not CLAUSE_ID.match(cid) or cid in clauses:
            errors.append("clause `%s`: ids are PB1.1, PB1.2, … or INV1, INV2, …, each once" % cid)
            continue
        if not is_set(row["expected after"]) or not is_set(row["resource"]):
            errors.append("clause %s: `expected after` and `resource` are both filled" % cid)
        problem = row["problem"].strip()
        if cid.startswith("PB") and problem != cid.split(".")[0]:
            errors.append("clause %s: `problem` is %s" % (cid, cid.split(".")[0]))
        if cid.startswith("PB") and problem not in stated:
            errors.append("clause %s: %s is not a stated problem of the scope" % (cid, problem))
        if cid.startswith("INV") and problem not in ("—", "-", ""):
            errors.append("clause %s: an induced invariant has `—` as its problem" % cid)
        clauses[cid] = row
    for pid in sorted(stated):
        if not any(cid.startswith(pid + ".") for cid in clauses):
            errors.append("%s has no clause in `## Expected after`" % pid)
    return errors, clauses


def load_parts(workdir, clauses):
    """(errors, [part rows]) of 01-spec-parts.md."""
    text = read(workdir, "01-spec-parts.md")
    if text is None:
        return ["missing 01-spec-parts.md: the change is split into parts before its alternatives are scored"], []
    rows = pick(tables(text), PART_ROWS)
    if not rows:
        return ["01-spec-parts.md has no part rows with the columns %s" % ", ".join(PART_ROWS)], []
    errors, parts, targeted = [], [], set()
    ids = set()
    for row in rows:
        pid, kind = row["part"].strip(), word(row["kind"])
        if not re.match(r"^P\d+$", pid) or pid in ids:
            errors.append("part `%s`: ids are P1, P2, …, each once" % pid)
            continue
        ids.add(pid)
        if not (kind == "primary" or kind.startswith("support of")):
            errors.append("part %s: kind is `primary` or `support of P<n>`, not `%s`" % (pid, row["kind"]))
        if kind.startswith("support of"):
            owner = re.findall(r"P\d+", row["kind"])
            if len(owner) != 1:
                errors.append("part %s: `support of` names one part" % pid)
            if not re.search(r"INV\d+", row["clauses"]):
                errors.append("part %s: a support part targets an induced invariant INV<n>" % pid)
        if word(row["layer"]) not in LAYERS:
            errors.append("part %s: layer is one of %s, not `%s`" % (pid, ", ".join(LAYERS), row["layer"]))
        if not is_set(row["loci"]):
            errors.append("part %s: `loci` names the changed code of the part" % pid)
        named = re.findall(r"PB\d+\.\d+|INV\d+", row["clauses"])
        if not named:
            errors.append("part %s: `clauses` names the clauses the part targets" % pid)
        for cid in named:
            if cid not in clauses:
                errors.append("part %s: cites %s, which has no clause row" % (pid, cid))
            targeted.add(cid)
        parts.append(dict(row, part=pid, clause_ids=named))
    for row in parts:
        for need in re.findall(r"P\d+", row["requires"]):
            if need not in ids:
                errors.append("part %s: requires %s, which has no part row" % (row["part"], need))
        if word(row["kind"]).startswith("support of"):
            owner = re.findall(r"P\d+", row["kind"])
            if owner and owner[0] not in ids:
                errors.append("part %s: supports %s, which has no part row" % (row["part"], owner[0]))
    for cid in sorted(clauses):
        if cid not in targeted and not re.search(r"^%s\b.*not targeted" % re.escape(cid), text, re.M):
            errors.append("clause %s is targeted by no part: add a part, or write `%s not targeted: <why>`" % (cid, cid))
    return errors, parts


def score_parts(rows, parts):
    """(errors, {part: [scored rows]}, dropped ids): every part's variants, each compared with the part's LANDED."""
    errors, by_part, dropped, seen = [], {}, set(), set()
    known = {p["part"] for p in parts}
    for row in rows:
        sid, part, status = row["id"], row_part(row), word(row["status"])
        label = "solution %s (%s)" % (sid, row["solution"])
        match = PART_ID.match(sid)
        if not match or match.group(1) != part or sid in seen:
            errors.append("%s: a part row's id is P<n>/LANDED, P<n>/HEAD or P<n>/ALT<k>, and `part` is P<n>" % label)
            continue
        seen.add(sid)
        if part not in known:
            errors.append("%s: %s has no row in 01-spec-parts.md" % (label, part))
            continue
        if status.startswith("dropped"):
            if "/ALT" not in sid or not re.match(r"^dropped \(.+\)$", status):
                errors.append("%s: only an alternative can be dropped, as `dropped (<why>)`" % label)
            dropped.add(sid)
            continue
        if status != "kept":
            errors.append("%s: status is `kept` or `dropped (<why>)`, not `%s`" % (label, row["status"]))
        if not is_set(row["evidence"]):
            errors.append("%s: scores without evidence" % label)
        values, valid = {}, True
        for name, top in PARTS:
            value = number(row[name])
            if value is None or not 0 <= value <= top or value * 2 % 1:
                errors.append("%s: %s is 0–%d in steps of 0.5, not `%s`" % (label, name, top, row[name]))
                valid = False
            values[name] = value
        complexity = number(row["complexity"])
        if complexity not in (1, 2, 3, 4, 5):
            errors.append("%s: complexity is 1–5, not `%s`" % (label, row["complexity"]))
            valid = False
        if not valid:
            continue
        if "/ALT" in sid and values["solved"] < MIN_SOLVED:
            errors.append("%s: solved is below %d on this part's clauses: drop it, or score it as a whole "
                          "alternative" % (label, MIN_SOLVED))
        benefit = sum(values[name] for name, _ in BENEFIT_PARTS)
        risk = sum(values[name] for name, _ in RISK_PARTS)
        by_part.setdefault(part, []).append({"id": sid, "solution": row["solution"], "benefit": benefit, "risk": risk,
                                             "complexity": int(complexity), "overall": (benefit + 10 - risk) / 2,
                                             "solved_zero": values["solved"] == 0})
    for p in parts:
        scored = by_part.get(p["part"], [])
        if not any(s["id"] == p["part"] + "/LANDED" for s in scored):
            errors.append("part %s has no %s/LANDED row in 01-spec-alternatives.md" % (p["part"], p["part"]))
        landed = next((s for s in scored if s["id"].endswith("/LANDED")), None)
        for s in scored:
            alt = "/ALT" in s["id"]
            s["benefit_delta"] = None if landed is None or not alt else s["benefit"] - landed["benefit"]
            s["delta"] = None if landed is None or not alt else s["overall"] - landed["overall"]
        scored.sort(key=lambda s: (not s["id"].endswith("/LANDED"), not s["id"].endswith("/HEAD"), -s["overall"]))
    return errors, by_part, dropped


def part_verdicts(parts, by_part, kept_parts):
    """One verdict per part, first match: drop, replace, consider, finish, hold."""
    verdicts = []
    for p in parts:
        scored = by_part.get(p["part"], [])
        landed = next((s for s in scored if s["id"].endswith("/LANDED")), None)
        head = next((s for s in scored if s["id"].endswith("/HEAD")), None)
        alts = sorted((s for s in scored if "/ALT" in s["id"]), key=lambda s: (-s["benefit"], -s["overall"]))
        best = alts[0] if alts else None
        verdict, answer = "hold", ""
        if landed is None:
            verdict = "incomplete"
        elif landed["solved_zero"]:
            verdict = "drop"
        elif best and best["benefit_delta"] >= REDESIGN_DELTA:
            verdict = "replace with " + best["id"]
        elif best and (best["benefit_delta"] > 0 or best["delta"] > 0):
            verdict = "consider " + best["id"]
        elif head and head["benefit"] < landed["benefit"]:
            verdict = "finish"
        if p["part"] in kept_parts and verdict.startswith(("replace", "consider")):
            answer = kept_parts[p["part"]]
            verdict = "hold (kept)"
        verdicts.append({"part": p["part"], "mechanism": p["mechanism"], "clauses": ", ".join(p["clause_ids"]),
                         "verdict": verdict, "answer": answer,
                         "landed": landed, "best": best})
    return verdicts


def check_combinations(whole_rows, by_part, dropped, verdicts):
    """Every MIX row names one variant per part; every replace or consider verdict has a MIX row that takes it."""
    errors, taken = [], set()
    ids = {s["id"] for scored in by_part.values() for s in scored} | dropped
    for row in whole_rows:
        if not row["id"].startswith("MIX"):
            continue
        uses = [u.strip() for u in row.get("uses", "").split(",") if u.strip() and u.strip() not in EMPTY]
        chosen = {}
        for use in uses:
            match = VARIANT.match(use)
            if not match:
                errors.append("%s: `uses` names P<n>/LANDED or P<n>/ALT<k>, not `%s`" % (row["id"], use))
                continue
            if use not in ids:
                errors.append("%s: uses %s, which has no kept or dropped row" % (row["id"], use))
            if use in dropped and not word(row["status"]).startswith("dropped"):
                errors.append("%s: uses %s, which is dropped" % (row["id"], use))
            chosen[match.group(1)] = use
        missing = [part for part in by_part if part not in chosen]
        if missing and not word(row["status"]).startswith("dropped"):
            errors.append("%s: `uses` names no variant for %s" % (row["id"], ", ".join(sorted(missing))))
        if not word(row["status"]).startswith("dropped"):
            taken.update(chosen.values())
    for v in verdicts:
        if v["verdict"].startswith(("replace", "consider")) and v["best"]["id"] not in taken:
            errors.append("%s is `%s`: a MIX row takes %s and is scored as a whole" % (
                v["part"], v["verdict"], v["best"]["id"]))
    return errors


def load_scores(workdir, problems=None):
    """(errors, solutions, parts): the whole-change scores and, when the audit has parts, the part verdicts."""
    text = read(workdir, "01-spec-alternatives.md")
    if text is None:
        return ["missing 01-spec-alternatives.md: the change and its alternatives are scored before the gate"], [], None
    rows = pick(tables(text), SOLUTIONS)
    if not rows:
        return ["01-spec-alternatives.md has no solution rows with the columns %s" % ", ".join(SOLUTIONS)], [], None
    whole = [row for row in rows if row_part(row) == ALL]
    part_rows = [row for row in rows if row_part(row) != ALL]
    errors, solutions = score(whole)
    parts_out = None
    if problems is None:
        problem_text = read(workdir, "01-spec-problem.md") or ""
        problems = pick(tables(problem_text), PROBLEM) or []
    if read(workdir, "01-spec-parts.md") is not None or part_rows:
        clause_errors, clauses = load_clauses(workdir, problems)
        part_errors, parts = load_parts(workdir, clauses)
        score_errors, by_part, dropped = score_parts(part_rows, parts)
        gate_text = read(workdir, "01-spec-gate.md") or ""
        kept_parts = design_answers(gate_text.split(MARKER, 1)[1] if MARKER in gate_text else "")[2]
        verdicts = part_verdicts(parts, by_part, kept_parts)
        errors += clause_errors + part_errors + score_errors
        errors += check_combinations(whole, by_part, dropped, verdicts)
        parts_out = {"parts": parts, "by_part": by_part, "verdicts": verdicts, "clauses": clauses}
    elif any(word(row.get("problem", "")) != "none stated" for row in problems):
        errors.append("missing 01-spec-parts.md: the change is split into parts before its alternatives are scored")
    if not re.search(r"^## Search[ \t]*\n+(?!#)\S", text, re.M):
        errors.append("01-spec-alternatives.md has no `## Search` text: say where alternatives were looked for")
    return errors, solutions, parts_out


def score_table(solutions):
    out = ["| id | solution | overall | benefit | risk | complexity | against landed | in the brief |",
           "| --- | --- | --- | --- | --- | --- | --- | --- |"]
    for s in solutions:
        delta = "—" if s["delta"] is None else ("+" if s["delta"] > 0 else "") + show(s["delta"])
        out.append("| %s | %s | **%s** | %s | %s | %d / 5 | %s | %s |" % (
            s["id"], s["solution"], show(s["overall"]), show(s["benefit"]), show(s["risk"]), s["complexity"], delta,
            "yes" if s["shown"] else "no"))
    return out


def part_tables(parts_out):
    """The part scores and the part verdicts, as the gate file and `scores` print them."""
    out = ["## Part scores", "",
           "| id | solution | overall | benefit | risk | complexity | against the part's landed |",
           "| --- | --- | --- | --- | --- | --- | --- |"]
    for part in sorted(parts_out["by_part"], key=lambda p: int(p[1:])):
        for s in parts_out["by_part"][part]:
            delta = "—" if s["delta"] is None else ("+" if s["delta"] > 0 else "") + show(s["delta"])
            out.append("| %s | %s | **%s** | %s | %s | %d / 5 | %s |" % (
                s["id"], s["solution"], show(s["overall"]), show(s["benefit"]), show(s["risk"]), s["complexity"], delta))
    out += ["", "## Part verdicts", "", "| part | mechanism | clauses | verdict |", "| --- | --- | --- | --- |"]
    for v in parts_out["verdicts"]:
        verdict = v["verdict"] + (" — " + v["answer"] if v["answer"] else "")
        out.append("| %s | %s | %s | **%s** |" % (v["part"], v["mechanism"], v["clauses"], verdict))
    return out


def design_answers(tail):
    """(errors, {ALT or MIX id: answer}, {part: answer}) from the `## Answers` section."""
    errors, kept, kept_parts = [], {}, {}
    answers = tail.split("## Answers", 1)[1] if "## Answers" in tail else ""
    for line in answers.splitlines():
        text = line.strip().lstrip("-* ").replace("**", "")
        if text.startswith("Part decision:"):
            match = PART_KEEP.match(text[len("Part decision:"):].strip())
            if not match or not match.group(2).startswith(match.group(1) + "/"):
                errors.append("answer `%s` is not `Part decision: keep P<n> over P<n>/ALT<k> — <who>, <YYYY-MM-DD>: <reason>`" % text)
                continue
            kept_parts[match.group(1)] = "%s, %s: %s" % match.group(3, 4, 5)
            continue
        if not text.startswith("Design decision:"):
            continue
        match = KEEP.match(text[len("Design decision:"):].strip())
        if not match:
            errors.append("answer `%s` is not `Design decision: keep over ALT<n> — <who>, <YYYY-MM-DD>: <reason>`" % text)
            continue
        for sid in match.group(1).split(", "):
            kept[sid] = "%s, %s: %s" % match.group(2, 3, 4)
    return errors, kept, kept_parts


def evaluate(sources, matrix, coverage, assessment, effects, problems, ledger_rows, state, redesigns=(), overruled=(),
             part_redesigns=()):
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
    elif part_redesigns:
        result = "redesign-part"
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
    change_text = read(workdir, "00-change.md")
    if state and change_text is not None:
        pre += missing_candidate_sources(change_text, sources or [])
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
    solutions, redesigns, overruled, parts_out, part_redesigns = [], [], [], None, []
    if state and any(word(row["problem"]) != "none stated" for row in problems):
        score_errors, solutions, parts_out = load_scores(workdir, problems)
        answer_errors, kept, kept_parts = design_answers(tail)
        pre += score_errors + answer_errors
        for s in solutions:
            line = "%s (%s): benefit %s, %s above the change completely landed (overall %s)" % (
                s["id"], s["solution"], show(s["benefit"]), show(s["benefit_delta"] or 0), show(s["overall"]))
            if s["redesign"] and s["id"] in kept:
                overruled.append("%s; the design is kept — %s" % (line, kept[s["id"]]))
            elif s["redesign"]:
                redesigns.append(line)
        if parts_out is not None and not score_errors:
            parts_out["verdicts"] = part_verdicts(parts_out["parts"], parts_out["by_part"], kept_parts)
            pre += [e for e in check_combinations(
                [row for row in (pick(tables(read(workdir, "01-spec-alternatives.md")), SOLUTIONS) or [])
                 if row_part(row) == ALL],
                parts_out["by_part"], set(), parts_out["verdicts"]) if "MIX row takes" in e]
            for v in parts_out["verdicts"]:
                if v["verdict"].startswith("replace"):
                    part_redesigns.append("%s (%s): %s has benefit %s above the part's landed design" % (
                        v["part"], v["mechanism"], v["best"]["id"], show(v["best"]["benefit_delta"])))
                elif v["answer"]:
                    overruled.append("%s: the part is kept — %s" % (v["part"], v["answer"]))
                if v["verdict"] == "drop":
                    proposals.append("part %s (%s): its landed design has no effect on its clauses" % (v["part"], v["mechanism"]))
            for cid in sorted(parts_out["clauses"]):
                if not any(cid in p["clause_ids"] for p in parts_out["parts"]):
                    proposals.append("clause %s: no part of the change targets it" % cid)
    errors, stops, proposals, notes, conclusions, verdicts, result = evaluate(
        sources or [], matrix or [], coverage or [], assessment, effects, problems, ledger_rows, state, redesigns,
        overruled, part_redesigns)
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
           "inputs:  01-spec-sources.md, 01-spec-problem.md, 01-spec-parts.md, 01-spec-matrix.md, 01-spec-alternatives.md, 06-spec-changes.md",
           "-->", "", "# Specification gate", "", "**Result:** %s" % result, ""]
    for title, lines in (("Stops the review", stops), ("Better design first", redesigns),
                         ("Better design for one part", part_redesigns),
                         ("Proposals and gaps", proposals), ("Notes", notes)):
        if lines:
            out += ["## " + title, ""] + ["- " + line for line in lines] + [""]
    if solutions:
        out += ["## Solution scores", ""] + score_table(solutions) + [""]
    if parts_out is not None:
        out += part_tables(parts_out) + [""]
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
    print("result=%s stops=%d redesigns=%d part_redesigns=%d proposals=%d notes=%d conclusions=%d problems=%d" % (
        result, len(stops), len(redesigns), len(part_redesigns), len(proposals), len(notes), len(conclusions),
        len(verdicts)))
    for kind, lines in (("stop", stops), ("redesign", redesigns), ("redesign-part", part_redesigns)):
        for line in lines:
            print("  %s: %s" % (kind, line))
    return 1 if result in ("stop", "redesign") else 0


def cmd_scores(workdir, _args):
    errors, solutions, parts_out = load_scores(workdir)
    if errors:
        print("incomplete")
        for line in errors:
            print("  " + line)
        return 2
    print("\n".join(score_table(solutions)))
    for s in solutions:
        if s["redesign"]:
            print("redesign: %s benefit is %s above the change completely landed" % (
                s["id"], show(s["benefit_delta"])))
    if parts_out is not None:
        print()
        print("\n".join(part_tables(parts_out)))
        for v in parts_out["verdicts"]:
            if v["verdict"].startswith("replace"):
                print("redesign-part: %s benefit is %s above the landed design of %s" % (
                    v["best"]["id"], show(v["best"]["benefit_delta"]), v["part"]))
        print()
        print("\n".join(higher_benefit_table(solutions, parts_out)))
    else:
        print()
        print("\n".join(higher_benefit_table(solutions, None)))
    return 0


def higher_benefit(solutions, parts_out):
    """Every kept alternative whose Benefit is higher than the landed design it is compared with."""
    rows = []
    landed = next((s for s in solutions if s["id"] == LANDED), None)
    whole = [s for s in solutions if s["id"].startswith(("ALT", "MIX")) and (s.get("benefit_delta") or 0) > 0]
    whole.sort(key=lambda s: (-s["benefit"], -s["overall"], s["id"]))
    for s in whole:
        rows.append({"id": s["id"], "kind": "whole", "part": "all", "solution": s["solution"],
                     "benefit": s["benefit"], "landedBenefit": None if landed is None else landed["benefit"]})
    if parts_out is not None:
        for part in sorted(parts_out["by_part"], key=lambda p: int(p[1:])):
            scored = parts_out["by_part"][part]
            part_landed = next((s for s in scored if s["id"].endswith("/LANDED")), None)
            alts = [s for s in scored if "/ALT" in s["id"] and (s.get("benefit_delta") or 0) > 0]
            alts.sort(key=lambda s: (-s["benefit"], -s["overall"], s["id"]))
            for s in alts:
                rows.append({"id": s["id"], "kind": "part", "part": part, "solution": s["solution"],
                             "benefit": s["benefit"],
                             "landedBenefit": None if part_landed is None else part_landed["benefit"]})
    return rows


def higher_benefit_table(solutions, parts_out):
    rows = higher_benefit(solutions, parts_out)
    out = ["## Higher benefit", "",
           "| id | against | solution | benefit | landed benefit |",
           "| --- | --- | --- | --- | --- |"]
    if not rows:
        out.append("| — | — | none | — | — |")
        return out
    for row in rows:
        against = LANDED if row["kind"] == "whole" else row["part"] + "/LANDED"
        out.append("| %s | %s | %s | %s | %s |" % (
            row["id"], against, row["solution"], show(row["benefit"]), show(row["landedBenefit"])))
    return out


BRIEF_KEYS = ("title", "about", "verdict", "verdictText", "gate", "estimate", "higherBenefit", "problem", "solutions",
              "design", "alternatives", "noAlternatives", "conclusion", "evidence")
VERDICTS = ("take", "hold", "not needed", "choose alternative")
PART_VERDICTS = ("hold", "finish", "consider", "replace", "drop")
DATA_PREFIX = "window.BRIEF = "


def cmd_brief(workdir, _args):
    errors, solutions, parts_out = load_scores(workdir)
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
        errors += brief_errors(brief, solutions, parts_out)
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


def beats_landed(solution):
    """True when the alternative's overall or benefit is higher than the landed change."""
    return (solution.get("delta") or 0) > 0 or (solution.get("benefit_delta") or 0) > 0


def comparison_errors(alt, sid):
    """A shown alternative that beats the landed change must say how the scores were estimated."""
    errors = []
    for key in ("benefitHow", "riskHow", "better", "worse"):
        if not str(alt.get(key) or "").strip():
            errors.append("alternative %s: `%s` says how the score compares with the landed change" % (sid, key))
    risks = alt.get("risks")
    if not isinstance(risks, list) or not any(str(item).strip() for item in risks):
        errors.append("alternative %s: `risks` lists the exact risks of this design" % sid)
    return errors


def brief_errors(brief, solutions, parts_out=None):
    """What keeps spec-brief.json from matching the scores and the shape the page reads."""
    errors = ["spec-brief.json has no `%s`" % key for key in BRIEF_KEYS if key not in brief]
    if errors:
        return errors
    if parts_out is not None:
        errors += part_brief_errors(brief, parts_out)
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
        sid = alt.get("id")
        if sid in scored and bool(alt.get("preferable")) != scored[sid]["redesign"]:
            errors.append("alternative %s: `preferable` is %s" % (sid, str(scored[sid]["redesign"]).lower()))
        if sid in scored and beats_landed(scored[sid]):
            errors += comparison_errors(alt, sid)
    if not shown and not brief["noAlternatives"]:
        errors.append("no alternative is shown: `noAlternatives` says where they were looked for")
    estimated = any(row.get("estimate") for row in brief["solutions"])
    if bool(brief["estimate"]) != estimated:
        errors.append("`estimate` is %s: a solution row %s marked estimate" % (
            str(estimated).lower(), "is" if estimated else "is not"))
    errors += higher_benefit_errors(brief, solutions, parts_out)
    return errors


def higher_benefit_errors(brief, solutions, parts_out):
    """The brief lists every alternative whose Benefit is higher than the landed design."""
    want = higher_benefit(solutions, parts_out)
    got = brief.get("higherBenefit")
    if not isinstance(got, list):
        return ["spec-brief.json has no `higherBenefit` list: every alternative with a higher Benefit"]
    errors = []
    want_ids = [row["id"] for row in want]
    got_ids = [row.get("id") for row in got]
    if got_ids != want_ids:
        errors.append("higherBenefit is %s; spec-brief.json lists %s" % (
            ", ".join(want_ids) or "none", ", ".join(map(str, got_ids)) or "none"))
        return errors
    for row, expected in zip(got, want):
        if not str(row.get("label") or "").strip() or not str(row.get("text") or "").strip():
            errors.append("higherBenefit %s: `label` and `text` name the alternative in plain words" % expected["id"])
        if number(str(row.get("benefit", ""))) != expected["benefit"]:
            errors.append("higherBenefit %s: benefit is %s in the scores, `%s` in spec-brief.json" % (
                expected["id"], show(expected["benefit"]), row.get("benefit")))
        if number(str(row.get("landedBenefit", ""))) != expected["landedBenefit"]:
            errors.append("higherBenefit %s: landedBenefit is %s in the scores, `%s` in spec-brief.json" % (
                expected["id"], show(expected["landedBenefit"]), row.get("landedBenefit")))
    return errors


def part_brief_errors(brief, parts_out):
    """The brief's `parts` list matches the part verdicts the script computed."""
    errors = []
    given = brief.get("parts")
    if not isinstance(given, list):
        return ["spec-brief.json has no `parts` list: one row per part, with the verdict the scores give"]
    verdict_of = {v["part"]: v for v in parts_out["verdicts"]}
    listed = [row.get("id") for row in given]
    if sorted(listed) != sorted(verdict_of):
        errors.append("parts are %s; spec-brief.json lists %s" % (
            ", ".join(sorted(verdict_of)) or "none", ", ".join(map(str, listed)) or "none"))
    for row in given:
        pid = row.get("id")
        if pid not in verdict_of:
            continue
        if not row.get("label") or not str(row.get("text") or "").strip():
            errors.append("part %s: `label` and `text` say what the part does and why it gets its verdict" % pid)
        want = verdict_of[pid]["verdict"].split(" ")[0]
        got = str(row.get("verdict") or "").split(" ")[0]
        if got not in PART_VERDICTS or got != want:
            errors.append("part %s: verdict is `%s` in the scores, `%s` in spec-brief.json" % (
                pid, verdict_of[pid]["verdict"], row.get("verdict")))
        landed, best = verdict_of[pid]["landed"], verdict_of[pid]["best"]
        for key, source in (("landed", landed), ("best", best)):
            cell = row.get(key)
            if source is None:
                continue
            if not isinstance(cell, dict):
                errors.append("part %s: `%s` carries the scores of %s" % (pid, key, source["id"]))
                continue
            for field in ("overall", "benefit", "risk", "complexity"):
                if number(str(cell.get(field, ""))) != source[field]:
                    errors.append("part %s %s: %s is %s in the scores, `%s` in spec-brief.json" % (
                        pid, key, field, show(source[field]), cell.get(field)))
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
