#!/usr/bin/env python3
"""pr-comments.py: check, publish, and delete the GitHub comments of a finished PR review.

    pr-comments.py <workdir> status [spec|full]
        the prepared artifacts, whether the PR head moved, whether comments are already posted.
    pr-comments.py <workdir> render [spec|full]
        write 08-pr-comments.md from 08-pr-comments.json. The markdown is generated, never edited by hand.
    pr-comments.py <workdir> check [spec|full]
        validate the JSON. `full` checks the review and the current PR diff. `spec` checks the
        brief's higher-Benefit parts. Posts nothing.
    pr-comments.py <workdir> publish [spec|full]
        run check, then post. `full` posts the decisions comment when Open needs-human decisions
        exist, then one COMMENT review with every pinned comment, then the standalone text when
        one is needed. Open Coverage issues render as one Missing tests point in that standalone
        text. `spec` posts one design comment: the parts whose alternative has a higher Benefit.
        A normal PR tries a conversation comment, then GraphQL, then a COMMENT review whose body
        is that text. A security-advisory PR starts with that review body. Records GitHub ids and
        URLs in the JSON and the markdown. `full` then marks each posted issue in the review file:
        it stays Open, gains `comment posted`, and the Issues table links that comment. Refuses
        when comments from this work directory are already posted.
    pr-comments.py <workdir> delete
        delete only the comments this work directory recorded, and clear those review-file marks.
        Leaves other people's comments alone.

    `spec` writes the design comment only. Use it when the code review is not finished.
    `full` writes the review comments. Omit the mode to take `mode` from the JSON, or `full`
    when that field is missing.

The agent writes 08-pr-comments.json. This script renders the markdown, checks, publishes, and
deletes. It does not invent comment text from the review.

JSON shape:
    {
      "mode": "full" | "spec",
      "repo": "owner/name",
      "pr": 2482,
      "commit_id": "<40-char head sha>",
      "spec": null | {"parts": [{"title", "description"}]},
      "decisions": null | {
        "checks": [{"question"}],
        "items": [{"question", "why", "context",
                   "options": [{"text", "detail", "recommended": true|false}]}]
      },
      "pinned": [{"title", "severity", "path", "line", "side": "RIGHT", "body"}],
      "standalone": [{"title", "severity", "description", "fix"}],
      "tests": [{"title", "severity", "description", "fix"}],
      "skipped": [{"title", "reason": "Accepted"|"Overstated"|"Done"}],
      "published": null | {"review_id", "review_url", "comments": [{"id", "url", "path", "line"}],
                           "issue_comment": {"id", "url", "via"} | null,
                           "standalone_review": {"id", "url"} | null,
                           "decisions_comment": {"id", "url", "via"} | null,
                           "decisions_review": {"id", "url"} | null}
    }

Needs python3 (3.7+) and gh (signed in).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time

import review_issues

JSON_NAME = "08-pr-comments.json"
MD_NAME = "08-pr-comments.md"
SEVERITIES = review_issues.SEVERITIES
SKIP_REASONS = ("Accepted", "Overstated", "Done")
COMMENT_MARK = re.compile(r"\s*·\s*\[comment posted\]\([^)]+\)")
ISSUE_HEADING = re.compile(r"^## [A-Z]+\d+\. (.+)$")
PINNED_BODY = re.compile(
    r"^\*\*(Critical|High|Medium|Low)\.\*\* (.+)\n\n(.+)\n\n\*\*Proposed fix:\*\* (.+)$",
    re.S,
)
DECISIONS_HEAD = "| # | Question | Options | Issue | Verdict | Status |"
CHECKS_HEAD = "| Check | Question | Where to look | Who can answer | Waits for it |"
DECISION_STATUS = re.compile(r"(?:🔴|🟡|🟢)\s+(Open|Taken|Closed|Taken in part)\b")
DECISIONS_URL = "{decisions_url}"
DEPENDS_FIX = "The fix path depends on the choice \"%s\" in the decisions comment"
REVIEW_ID = re.compile(
    r"(?:"
    r"\b(?:[CHML]|RF)\d+\b|"
    r"\bD\d+\b|"
    r"\bSD\d+\b|"
    r"\bR\d+\b|"
    r"\bPB\d+\b|"
    r"\bE-[A-Za-z0-9]+\b|"
    r"\bP-[A-Za-z0-9]+\b|"
    r"\bMC\d+\b|"
    r"\.review-work/"
    r")"
)
PR_URL = re.compile(r"https?://github\.com/([\w.-]+/[\w.-]+)/pull/(\d+)")
SHA = re.compile(r"^[0-9a-f]{40}$")
HUNK = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@")


def die(message, code=1):
    sys.stderr.write("pr-comments: %s\n" % message)
    sys.exit(code)


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def write(path, text):
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def gh_result(args, input_text=None, retries=3):
    cmd = ["gh"] + list(args)
    err = ""
    out = ""
    for attempt in range(retries):
        try:
            result = subprocess.run(
                cmd,
                input=None if input_text is None else input_text.encode("utf-8"),
                capture_output=True,
            )
        except FileNotFoundError:
            die("gh is not installed", 2)
        out = result.stdout.decode("utf-8")
        err = result.stderr.decode(errors="replace").strip()
        if result.returncode == 0:
            return 0, out, err
        if "HTTP 4" in err or "FORBIDDEN" in err or "forbidden" in err.lower():
            return result.returncode, out, err
        time.sleep(2 * (attempt + 1))
    return 1, out, err


def gh(args, input_text=None, missing_ok=False):
    code, out, err = gh_result(args, input_text)
    if code == 0:
        return out
    if missing_ok and ("HTTP 4" in err or "FORBIDDEN" in err or "forbidden" in err.lower()):
        return None
    if "HTTP 4" in err:
        die("GitHub refused %s: %s" % (" ".join(args[:4]), err))
    die("GitHub did not answer for %s: %s" % (" ".join(args[:4]), err or out))


def parse_gh_json(text):
    if text is None or not text.strip():
        return None
    decoder, pos, pages = json.JSONDecoder(), 0, []
    while pos < len(text):
        while pos < len(text) and text[pos].isspace():
            pos += 1
        if pos >= len(text):
            break
        value, pos = decoder.raw_decode(text, pos)
        pages.append(value)
    return pages[0] if len(pages) == 1 else pages


def try_gh_json(args, input_obj=None):
    code, text, err = gh_result(args, None if input_obj is None else json.dumps(input_obj), retries=1)
    if code != 0:
        return None, err or text
    data = parse_gh_json(text)
    if isinstance(data, dict) and data.get("errors"):
        return None, json.dumps(data.get("errors"))
    return data, ""


def gh_json(args, input_obj=None, missing_ok=False):
    text = gh(args, None if input_obj is None else json.dumps(input_obj), missing_ok=missing_ok)
    if text is None:
        return None
    if not text.strip():
        return None
    paginate = "--paginate" in args
    decoder, pos, pages = json.JSONDecoder(), 0, []
    while pos < len(text):
        while pos < len(text) and text[pos].isspace():
            pos += 1
        if pos >= len(text):
            break
        value, pos = decoder.raw_decode(text, pos)
        pages.append(value)
    if not paginate:
        return pages[0]
    items = []
    for page in pages:
        items.extend(page)
    return items


def workdir_paths(workdir):
    workdir = os.path.abspath(workdir)
    if not os.path.isdir(workdir):
        die("work directory not found: %s" % workdir)
    return workdir, os.path.join(workdir, JSON_NAME), os.path.join(workdir, MD_NAME)


def load_json(path):
    if not os.path.isfile(path):
        die("missing %s; write the prepared comments first" % JSON_NAME)
    try:
        data = json.loads(read(path))
    except json.JSONDecodeError as exc:
        die("%s is not valid JSON: %s" % (JSON_NAME, exc))
    if not isinstance(data, dict):
        die("%s must be an object" % JSON_NAME)
    return data


def review_path(workdir):
    run = os.path.join(workdir, "00-run.md")
    if os.path.isfile(run):
        for line in read(run).splitlines():
            if line.startswith("review:"):
                path = line.split(":", 1)[1].strip()
                if path and os.path.isfile(path):
                    return path
                if path and os.path.isfile(os.path.join(workdir, path)):
                    return os.path.join(workdir, path)
    candidate = os.path.join(workdir, "review.md")
    if os.path.isfile(candidate):
        return candidate
    die("review file not found; 00-run.md must name it")


def parse_issues(review_file):
    try:
        return review_issues.parse(review_file)
    except review_issues.ReviewError as exc:
        die(str(exc))


def pr_from_workdir(workdir, data):
    repo, number = data.get("repo"), data.get("pr")
    texts = []
    for name in ("00-run.md", "00-change.md"):
        path = os.path.join(workdir, name)
        if os.path.isfile(path):
            texts.append(read(path))
    found = None
    for text in texts:
        match = PR_URL.search(text)
        if match:
            found = (match.group(1), int(match.group(2)))
            break
    if found is None:
        die("no GitHub PR URL in 00-run.md or 00-change.md")
    if repo and repo != found[0]:
        die("JSON repo %s does not match the work directory PR %s" % (repo, found[0]))
    if number and int(number) != found[1]:
        die("JSON pr %s does not match the work directory PR %s" % (number, found[1]))
    return found


def current_head(repo, number):
    data = gh_json(["api", "repos/%s/pulls/%d" % (repo, number)])
    return data["head"]["sha"]


def right_lines(repo, number):
    files = gh_json(["api", "--paginate", "repos/%s/pulls/%d/files" % (repo, number)])
    lines = {}
    for item in files:
        path = item["filename"]
        patch = item.get("patch") or ""
        commentable = set()
        new_line = None
        for raw in patch.splitlines():
            hunk = HUNK.match(raw)
            if hunk:
                new_line = int(hunk.group(1))
                continue
            if new_line is None or raw.startswith("\\"):
                continue
            if raw.startswith("-"):
                continue
            if raw.startswith("+") or raw.startswith(" "):
                commentable.add(new_line)
                new_line += 1
        lines[path] = commentable
    return lines


def leak(text, where):
    match = REVIEW_ID.search(text or "")
    if match:
        die("%s contains review lettering %r" % (where, match.group(0)))


def comment_mode(data, requested=None):
    mode = data.get("mode") or "full"
    if mode not in ("spec", "full"):
        die("mode is spec or full, not %r" % mode)
    if requested and requested != mode:
        die("JSON mode is %s, not %s" % (mode, requested))
    return mode


def audited_head(workdir):
    path = os.path.join(workdir, "00-change.md")
    if not os.path.isfile(path):
        return None
    match = re.search(r"\*\*Head:\*\* `([0-9a-f]{40})`", read(path))
    return match.group(1) if match else None


def brief_higher(workdir):
    path = os.path.join(workdir, "spec-brief.json")
    if not os.path.isfile(path):
        die("spec-brief.json is missing; write the brief first")
    try:
        brief = json.loads(read(path))
    except json.JSONDecodeError as exc:
        die("spec-brief.json is not valid JSON: %s" % exc)
    rows = brief.get("higherBenefit")
    if not isinstance(rows, list):
        die("spec-brief.json has no higherBenefit list")
    return rows


def spec_parts(data):
    payload = data.get("spec")
    if payload in (None, {}):
        return []
    if not isinstance(payload, dict):
        die("spec must be an object or null")
    parts = payload.get("parts")
    if parts is None:
        return []
    if not isinstance(parts, list):
        die("spec.parts must be a list")
    return parts


def spec_body(parts):
    lines = ["Could be better:", ""]
    if not parts:
        lines.append("None. No part has an alternative with higher Benefit.")
        return "\n".join(lines) + "\n"
    for index, item in enumerate(parts, 1):
        lines.append("%d. **%s**" % (index, (item.get("title") or "").strip()))
        lines.append("   %s" % (item.get("description") or "").strip())
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def parse_review_decisions(review_file):
    decisions = []
    in_table = False
    for line in read(review_file).splitlines():
        if line.startswith(DECISIONS_HEAD):
            in_table = True
            continue
        if not in_table:
            continue
        if not line.startswith("|"):
            break
        if line.startswith("| ---"):
            continue
        cols = review_issues.split_row(line)
        ident = re.search(r"\[(D\d+)\b", cols[0] if cols else "")
        status = DECISION_STATUS.search(cols[5]) if len(cols) >= 6 else None
        if not ident or not status or len(cols) < 6:
            die("cannot parse decision row: %s" % line)
        verdict = cols[4]
        decisions.append({
            "id": ident.group(1),
            "question": cols[1],
            "verdict": verdict,
            "status": status.group(1),
            "open_human": status.group(1) == "Open" and verdict.startswith("needs-human"),
        })
    return decisions


def parse_review_checks(review_file):
    checks = []
    in_table = False
    for line in read(review_file).splitlines():
        if line.startswith(CHECKS_HEAD):
            in_table = True
            continue
        if not in_table:
            continue
        if not line.startswith("|"):
            break
        if line.startswith("| ---"):
            continue
        cols = review_issues.split_row(line)
        if len(cols) < 5:
            die("cannot parse manual-check row: %s" % line)
        checks.append({
            "question": cols[1],
            "where": cols[2],
            "who": cols[3],
            "waits": re.findall(r"\[([A-Z]+\d+)\b", cols[4]),
        })
    return checks


def open_human_decisions(review_file):
    return [item for item in parse_review_decisions(review_file) if item["open_human"]]


def required_checks(review_file, issues):
    waiting = {issue["id"] for issue in issues if issue["status"] == "Open" and any(
        decision["id"] in (issue.get("decisions") or []) for decision in open_human_decisions(review_file)
    )}
    needed = []
    for check in parse_review_checks(review_file):
        if waiting & set(check["waits"]):
            needed.append(check)
    return needed


def decisions_payload(data):
    payload = data.get("decisions")
    if payload in (None, {}):
        return {"checks": [], "items": []}
    if not isinstance(payload, dict):
        die("decisions must be an object or null")
    checks = payload.get("checks")
    items = payload.get("items")
    if checks is None:
        checks = []
    if items is None:
        items = []
    if not isinstance(checks, list) or not isinstance(items, list):
        die("decisions.checks and decisions.items must be lists")
    return {"checks": checks, "items": items}


def option_line(option):
    text = (option.get("text") or "").strip().rstrip(".")
    detail = (option.get("detail") or "").strip()
    if option.get("recommended"):
        line = "   - **%s** (recommended)." % text
    else:
        line = "   - %s." % text
    if detail:
        line += " " + detail
    return line


def decisions_body(payload):
    items = payload.get("items") or []
    if not items:
        return ""
    lines = ["Needs discussion and decision", ""]
    for check in payload.get("checks") or []:
        lines.append("**Check first.** %s" % (check.get("question") or "").strip())
        lines.append("")
    for index, item in enumerate(items, 1):
        lines.append("%d. **%s**" % (index, (item.get("question") or "").strip()))
        lines.append("   **Why a person decides:** %s" % (item.get("why") or "").strip())
        context = (item.get("context") or "").strip()
        if context:
            lines.append("   %s" % context)
        lines.append("")
        for option in item.get("options") or []:
            lines.append(option_line(option))
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def issue_depends_on_open_human(issue, decisions_by_id):
    for ident in issue.get("decisions") or []:
        decision = decisions_by_id.get(ident)
        if decision and decision["open_human"]:
            return decision
    return None


def depends_fix_ok(fix, question, published_url):
    text = fix or ""
    if DEPENDS_FIX % question not in text:
        return False
    if published_url:
        return published_url in text
    return DECISIONS_URL in text


def tests_items(data):
    value = data.get("tests")
    if value is None:
        return []
    if not isinstance(value, list):
        die("tests must be a list")
    return value


def published_issue_items(data):
    return (data.get("pinned") or []) + (data.get("standalone") or []) + tests_items(data)


def fill_decisions_url(data, url):
    for item in data.get("pinned") or []:
        item["body"] = (item.get("body") or "").replace(DECISIONS_URL, url)
    for item in (data.get("standalone") or []) + tests_items(data):
        item["fix"] = (item.get("fix") or "").replace(DECISIONS_URL, url)


def posted_decisions_url(published):
    published = published or {}
    if published.get("decisions_comment"):
        return published["decisions_comment"].get("url")
    if published.get("decisions_review"):
        return published["decisions_review"].get("url")
    return None


def require_list(data, key):
    value = data.get(key)
    if not isinstance(value, list):
        die("%s must be a list" % key)
    return value


GHSA_REPO = re.compile(r"-ghsa-[a-z0-9]+(?:-[a-z0-9]+)+$", re.I)
GHSA_ID = re.compile(r"\bGHSA-[a-z0-9]{4}-[a-z0-9]{4}-[a-z0-9]{4}\b", re.I)
ADD_COMMENT = """
mutation($subjectId: ID!, $body: String!) {
  addComment(input: {subjectId: $subjectId, body: $body}) {
    commentEdge { node { id url databaseId } }
  }
}
"""
DELETE_COMMENT = """
mutation($id: ID!) {
  deleteIssueComment(input: {id: $id}) { clientMutationId }
}
"""


def is_advisory(workdir, repo):
    name = repo.split("/", 1)[-1]
    if GHSA_REPO.search(name) or "ghsa-" in os.path.basename(workdir).lower():
        return True
    for fname in ("00-change.md", "00-run.md"):
        path = os.path.join(workdir, fname)
        if not os.path.isfile(path):
            continue
        text = read(path)
        if "**Private:**" in text or GHSA_ID.search(text):
            return True
    return False


def post_review(repo, number, commit, body="", comments=None):
    payload = {"commit_id": commit, "event": "COMMENT", "body": body or ""}
    if comments:
        payload["comments"] = comments
    return try_gh_json(
        ["api", "--method", "POST", "repos/%s/pulls/%d/reviews" % (repo, number), "--input", "-"],
        payload,
    )


def post_rest_comment(repo, number, body):
    posted, err = try_gh_json(
        ["api", "--method", "POST", "repos/%s/issues/%d/comments" % (repo, number), "--input", "-"],
        {"body": body},
    )
    if posted and posted.get("id") and posted.get("html_url"):
        return {"kind": "comment", "id": posted["id"], "url": posted["html_url"], "via": "rest"}, ""
    return None, err or "REST conversation comment failed"


def post_graphql_comment(repo, number, body):
    pr, err = try_gh_json(["api", "repos/%s/pulls/%d" % (repo, number)])
    if not pr or not pr.get("node_id"):
        return None, err or "missing pull request node id"
    data, err = try_gh_json(
        ["api", "graphql", "--input", "-"],
        {"query": ADD_COMMENT, "variables": {"subjectId": pr["node_id"], "body": body}},
    )
    node = (((data or {}).get("data") or {}).get("addComment") or {}).get("commentEdge") or {}
    node = node.get("node") or {}
    if node.get("url"):
        return {
            "kind": "comment",
            "id": node.get("databaseId") or node.get("id"),
            "url": node["url"],
            "via": "graphql",
            "node_id": node.get("id"),
        }, ""
    return None, err or "GraphQL conversation comment failed"


def post_standalone_review(repo, number, commit, body):
    posted, err = post_review(repo, number, commit, body=body)
    if posted and posted.get("id") and posted.get("html_url"):
        return {"kind": "review", "id": posted["id"], "url": posted["html_url"], "via": "review"}, ""
    return None, err or "pull request review body failed"


def publish_standalone(workdir, repo, number, commit, body):
    if is_advisory(workdir, repo):
        attempts = (
            lambda: post_standalone_review(repo, number, commit, body),
            lambda: post_rest_comment(repo, number, body),
            lambda: post_graphql_comment(repo, number, body),
        )
    else:
        attempts = (
            lambda: post_rest_comment(repo, number, body),
            lambda: post_graphql_comment(repo, number, body),
            lambda: post_standalone_review(repo, number, commit, body),
        )
    errors = []
    for attempt in attempts:
        posted, err = attempt()
        if posted:
            return posted
        if err:
            errors.append(err)
    die("could not post the standalone comment:\n- " + "\n- ".join(errors or ["no GitHub path accepted it"]))


def posted_urls(data):
    published = data.get("published") or {}
    urls = {}
    posted_comments = published.get("comments") or []
    for item, posted in zip(data.get("pinned") or [], posted_comments):
        url = posted.get("url")
        if url:
            urls[item["title"]] = url
    standalone_url = None
    if published.get("issue_comment"):
        standalone_url = published["issue_comment"].get("url")
    elif published.get("standalone_review"):
        standalone_url = published["standalone_review"].get("url")
    elif (data.get("standalone") or tests_items(data)) and not (published.get("comments") or []) and published.get("review_url"):
        if published.get("review_url") != posted_decisions_url(published):
            standalone_url = published["review_url"]
    if standalone_url:
        for item in (data.get("standalone") or []) + tests_items(data):
            urls[item["title"]] = standalone_url
    return urls


def strip_comment_mark(text):
    return COMMENT_MARK.sub("", text or "").rstrip()


def mark_status_cell(cell, url):
    return "%s · [comment posted](%s)" % (strip_comment_mark(cell), url)


def mark_status_line(line, url, posted):
    head, sep, rest = line.partition("**Status:**")
    if not sep:
        return line
    rest = rest.strip()
    back = ""
    marker = "[Back to summary]"
    if marker in rest:
        index = rest.index(marker)
        back = " " + rest[index:]
        rest = rest[:index].rstrip()
    rest = strip_comment_mark(rest).rstrip(" .")
    if posted:
        rest = "%s · [comment posted](%s)." % (rest, url)
    else:
        rest = rest + "."
    return head + "**Status:** " + rest + back


def update_review_marks(workdir, data, posted):
    path = review_path(workdir)
    text = read(path)
    ended = text.endswith("\n")
    lines = text.splitlines()
    titles = [item["title"] for item in published_issue_items(data)]
    urls = posted_urls(data) if posted else {}
    if posted:
        missing = [title for title in titles if title not in urls]
        if missing:
            die("posted comments have no URL for: %s" % "; ".join(missing))
    wanted = set(titles)
    in_table = False
    current_title = None
    for index, line in enumerate(lines):
        heading = ISSUE_HEADING.match(line)
        if heading:
            current_title = heading.group(1)
        if line.startswith("| # | Severity | Issue |"):
            in_table = True
            continue
        if in_table:
            if not line.startswith("|"):
                in_table = False
            elif not line.startswith("| ---"):
                cols = [cell.strip() for cell in line.strip().strip("|").split("|")]
                if len(cols) >= 7 and cols[2] in wanted:
                    cols[6] = mark_status_cell(cols[6], urls[cols[2]]) if posted else strip_comment_mark(cols[6])
                    lines[index] = "| " + " | ".join(cols) + " |"
                continue
        if current_title in wanted and "**Status:**" in line:
            lines[index] = mark_status_line(line, urls.get(current_title), posted)
    write(path, "\n".join(lines) + ("\n" if ended else ""))
    return path


def highest_severity(items):
    ranked = [item.get("severity") for item in items if item.get("severity") in SEVERITIES]
    if not ranked:
        return "Low"
    return max(ranked, key=SEVERITIES.index)


def standalone_body(items, tests=None):
    tests = tests or []
    if not items and not tests:
        return ""
    lines = ["Issues found:", ""]
    index = 1
    for item in items:
        lines.append("%d. **%s**" % (index, item["title"]))
        lines.append("   **%s.** %s" % (item["severity"], item["description"]))
        lines.append("   **Proposed fix:** %s" % item["fix"])
        lines.append("")
        index += 1
    if tests:
        lines.append("%d. **Missing tests**" % index)
        lines.append("   **%s.** These cases are untested." % highest_severity(tests))
        lines.append("")
        for item in tests:
            lines.append("   - **%s.** %s" % (item["title"], item["description"]))
            lines.append("     **Proposed fix:** %s" % item["fix"])
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def render_md(data):
    published = data.get("published") or {}
    mode = data.get("mode") or "full"
    if mode == "spec":
        return render_spec_md(data)
    decisions = decisions_payload(data)
    rows = [
        "<!--",
        "step:    later",
        "role:    parent",
        "status:  %s" % ("complete" if published else "prepared"),
        "inputs:  %s, review issues table" % JSON_NAME,
        "-->",
        "",
        "# PR comments",
        "",
        "- **PR:** https://github.com/%s/pull/%s" % (data["repo"], data["pr"]),
        "- **Head:** `%s`" % data["commit_id"],
        "- **Mode:** full",
        "- **Decisions:** %d" % len(decisions["items"]),
        "- **Pinned:** %d" % len(data["pinned"]),
        "- **Standalone:** %d" % len(data["standalone"]),
        "- **Missing tests:** %d" % len(tests_items(data)),
        "- **Skipped:** %d" % len(data["skipped"]),
        "",
        "## Decisions",
        "",
    ]
    body = decisions_body(decisions)
    if body:
        rows += [body, ""]
    else:
        rows += ["None.", ""]
    rows += [
        "## Pinned",
        "",
    ]
    if data["pinned"]:
        rows += ["| Title | Severity | Path | Line |", "| --- | --- | --- | --- |"]
        for item in data["pinned"]:
            rows.append("| %s | %s | `%s` | %s |" % (item["title"], item["severity"], item["path"], item["line"]))
        rows.append("")
        for item in data["pinned"]:
            rows += ["### %s" % item["title"], "", item["body"], ""]
    else:
        rows += ["None.", ""]
    rows += ["## Standalone", ""]
    tests = tests_items(data)
    if data["standalone"] or tests:
        rows.append(standalone_body(data["standalone"], tests))
    else:
        rows += ["None.", ""]
    rows += ["## Skipped", ""]
    if data["skipped"]:
        rows += ["| Title | Reason |", "| --- | --- |"]
        for item in data["skipped"]:
            rows.append("| %s | %s |" % (item["title"], item["reason"]))
        rows.append("")
    else:
        rows += ["None.", ""]
    rows += ["## Published", ""]
    if published:
        rows.append("- Review: %s" % published.get("review_url", ""))
        for item in published.get("comments") or []:
            rows.append("- `%s:%s` %s" % (item.get("path"), item.get("line"), item.get("url")))
        decisions_comment = published.get("decisions_comment")
        if decisions_comment:
            rows.append("- Decisions: %s" % decisions_comment.get("url"))
        decisions_review = published.get("decisions_review")
        if decisions_review:
            rows.append("- Decisions review: %s" % decisions_review.get("url"))
        issue = published.get("issue_comment")
        if issue:
            rows.append("- Standalone: %s" % issue.get("url"))
        standalone_review = published.get("standalone_review")
        if standalone_review and standalone_review.get("url") != published.get("review_url"):
            rows.append("- Standalone review: %s" % standalone_review.get("url"))
        rows.append("")
    else:
        rows += ["Not posted.", ""]
    return "\n".join(rows)


def render_spec_md(data):
    published = data.get("published") or {}
    parts = spec_parts(data)
    rows = [
        "<!--",
        "step:    later",
        "role:    parent",
        "status:  %s" % ("complete" if published else "prepared"),
        "inputs:  %s, spec-brief.json" % JSON_NAME,
        "-->",
        "",
        "# PR comments",
        "",
        "- **PR:** https://github.com/%s/pull/%s" % (data["repo"], data["pr"]),
        "- **Head:** `%s`" % data["commit_id"],
        "- **Mode:** spec",
        "- **Parts with higher Benefit:** %d" % len(parts),
        "",
        "## Design comment",
        "",
        spec_body(parts),
        "## Published",
        "",
    ]
    if published:
        issue = published.get("issue_comment")
        if issue:
            rows.append("- Design comment: %s" % issue.get("url"))
        standalone_review = published.get("standalone_review")
        if standalone_review:
            rows.append("- Design review: %s" % standalone_review.get("url"))
        if not issue and not standalone_review and published.get("review_url"):
            rows.append("- Design comment: %s" % published.get("review_url"))
        rows.append("")
    else:
        rows += ["Not posted.", ""]
    return "\n".join(rows)


def check_spec(workdir, data):
    errors = []

    def fail(message):
        errors.append(message)

    repo, number = pr_from_workdir(workdir, data)
    data["repo"], data["pr"] = repo, number
    data["mode"] = "spec"
    commit = data.get("commit_id") or ""
    if not SHA.match(commit):
        fail("commit_id must be the 40-character audited head SHA")
    pinned = audited_head(workdir)
    if pinned and commit and commit != pinned:
        fail("JSON head %s does not match the audited head %s" % (commit, pinned))
    if data.get("pinned") or data.get("standalone") or tests_items(data) or data.get("skipped"):
        fail("spec mode posts one design comment and leaves pinned, standalone, tests, and skipped empty")
    if decisions_payload(data)["items"] or decisions_payload(data)["checks"]:
        fail("spec mode does not post a decisions comment")
    parts = spec_parts(data)
    data["spec"] = {"parts": parts}
    wanted = brief_higher(workdir)
    if len(parts) != len(wanted):
        fail("spec.parts must list every brief alternative with a higher Benefit, in that order")
    for index, item in enumerate(parts):
        if not isinstance(item, dict):
            fail("each spec part must be an object")
            continue
        title = (item.get("title") or "").strip()
        description = (item.get("description") or "").strip()
        if not title or not description:
            fail("each spec part needs a title and a short description")
        leak(title, "spec part title")
        leak(description, "spec part description")
        if index < len(wanted):
            label = (wanted[index].get("label") or "").strip()
            if title != label:
                fail("spec part %d title must match the brief label %r" % (index + 1, label))
    leak(spec_body(parts), "design comment")
    if errors:
        die("check failed:\n- " + "\n- ".join(errors))
    return data


def check(workdir, data, requested=None):
    if comment_mode(data, requested) == "spec":
        return check_spec(workdir, data)
    errors = []

    def fail(message):
        errors.append(message)

    repo, number = pr_from_workdir(workdir, data)
    data["repo"], data["pr"] = repo, number
    data["mode"] = "full"
    commit = data.get("commit_id") or ""
    if not SHA.match(commit):
        fail("commit_id must be the 40-character PR head SHA")
    head = current_head(repo, number)
    if commit and commit != head:
        fail("PR head moved: JSON has %s, GitHub has %s" % (commit, head))

    review_file = review_path(workdir)
    issues = parse_issues(review_file)
    for problem in review_issues.problems(issues, open_only=True):
        fail(problem)
    by_title = {}
    for issue in issues:
        if issue["title"] in by_title:
            fail("review has two issues titled %r" % issue["title"])
        by_title[issue["title"]] = issue

    decisions = decisions_payload(data)
    data["decisions"] = decisions if (decisions["items"] or decisions["checks"]) else data.get("decisions")
    open_human = open_human_decisions(review_file)
    decisions_by_id = {item["id"]: item for item in parse_review_decisions(review_file)}
    wanted_questions = [item["question"] for item in open_human]
    got_questions = [(item.get("question") or "").strip() for item in decisions["items"] if isinstance(item, dict)]
    if wanted_questions and not decisions["items"]:
        fail("Open needs-human decisions need a decisions comment")
    if not wanted_questions and decisions["items"]:
        fail("decisions comment must stay empty when every decision is taken")
    if got_questions != wanted_questions:
        fail("decisions items must match the Open needs-human questions, in review order")
    needed_checks = required_checks(review_file, issues)
    got_checks = decisions["checks"]
    if len(got_checks) != len(needed_checks):
        fail("decisions.checks must match the manual checks those Open decisions wait on")
    for index, check_item in enumerate(got_checks):
        if not isinstance(check_item, dict):
            fail("each decisions check must be an object")
            continue
        question = (check_item.get("question") or "").strip()
        if not question:
            fail("each decisions check needs a question")
        leak(question, "decisions check question")
        if index < len(needed_checks) and question != needed_checks[index]["question"]:
            fail("decisions check %d must use the review question" % (index + 1))
    published_url = posted_decisions_url(data.get("published"))
    for item in decisions["items"]:
        if not isinstance(item, dict):
            fail("each decisions item must be an object")
            continue
        question = (item.get("question") or "").strip()
        why = (item.get("why") or "").strip()
        context = (item.get("context") or "").strip()
        options = item.get("options")
        if not question or not why or not context:
            fail("decisions item %r needs a question, why, and context" % question)
        if not isinstance(options, list) or len(options) < 2:
            fail("decisions item %r needs the recommended option and at least one alternative" % question)
            continue
        recommended = 0
        for option_index, option in enumerate(options):
            if not isinstance(option, dict):
                fail("each decisions option must be an object")
                continue
            text = (option.get("text") or "").strip()
            detail = (option.get("detail") or "").strip()
            if not text:
                fail("decisions item %r has an option with no text" % question)
            leak(text, "decisions item %r option" % question)
            leak(detail, "decisions item %r option detail" % question)
            if option.get("recommended"):
                recommended += 1
                if option_index != 0:
                    fail("decisions item %r must list the recommended option first" % question)
        if recommended != 1:
            fail("decisions item %r needs exactly one recommended option" % question)
        leak(question, "decisions item question")
        leak(why, "decisions item %r why" % question)
        leak(context, "decisions item %r context" % question)
    leak(decisions_body(decisions), "decisions comment")

    pinned = require_list(data, "pinned")
    standalone = require_list(data, "standalone")
    tests = tests_items(data)
    data["tests"] = tests
    skipped = require_list(data, "skipped")
    seen = []

    commentable = right_lines(repo, number)

    for item in pinned:
        if not isinstance(item, dict):
            fail("each pinned item must be an object")
            continue
        title = (item.get("title") or "").strip()
        severity = item.get("severity")
        path = item.get("path") or ""
        line = item.get("line")
        side = item.get("side") or "RIGHT"
        body = item.get("body") or ""
        seen.append(title)
        issue = by_title.get(title)
        if issue is None:
            fail("pinned title is not in the review: %r" % title)
        elif issue["status"] != "Open":
            fail("pinned issue %r is %s, not Open" % (title, issue["status"]))
        elif issue.get("coverage"):
            fail("pinned issue %r is a missing-test issue and must go in tests" % title)
        elif issue["severity"] != severity:
            fail("pinned issue %r severity %s does not match the review %s" % (title, severity, issue["severity"]))
        if severity not in SEVERITIES:
            fail("pinned issue %r has unknown severity %r" % (title, severity))
        if side != "RIGHT":
            fail("pinned issue %r must use side RIGHT" % title)
        if not isinstance(line, int) or line < 1:
            fail("pinned issue %r needs a positive integer line" % title)
        elif path not in commentable:
            fail("pinned issue %r path %s is not in the PR diff" % (title, path))
        elif line not in commentable[path]:
            fail("pinned issue %r line %s is not a commentable line of %s" % (title, line, path))
        match = PINNED_BODY.match(body.strip())
        if not match:
            fail("pinned issue %r body must be severity, title, description, proposed fix" % title)
        else:
            if match.group(1) != severity:
                fail("pinned issue %r body severity does not match" % title)
            if match.group(2).strip() != title:
                fail("pinned issue %r body title does not match" % title)
            if not match.group(3).strip() or not match.group(4).strip():
                fail("pinned issue %r needs a description and a proposed fix" % title)
            elif issue is not None:
                waiting = issue_depends_on_open_human(issue, decisions_by_id)
                if waiting and not depends_fix_ok(match.group(4), waiting["question"], published_url):
                    fail("pinned issue %r must say the fix path depends on the decisions comment" % title)
                if not waiting and DECISIONS_URL in (match.group(4) or ""):
                    fail("pinned issue %r does not wait on an Open needs-human decision" % title)
        leak(body, "pinned issue %r" % title)

    for item in standalone:
        if not isinstance(item, dict):
            fail("each standalone item must be an object")
            continue
        title = (item.get("title") or "").strip()
        severity = item.get("severity")
        description = (item.get("description") or "").strip()
        fix = (item.get("fix") or "").strip()
        seen.append(title)
        issue = by_title.get(title)
        if issue is None:
            fail("standalone title is not in the review: %r" % title)
        elif issue["status"] != "Open":
            fail("standalone issue %r is %s, not Open" % (title, issue["status"]))
        elif issue.get("coverage"):
            fail("standalone issue %r is a missing-test issue and must go in tests" % title)
        elif issue["severity"] != severity:
            fail("standalone issue %r severity %s does not match the review %s" % (title, severity, issue["severity"]))
        if severity not in SEVERITIES:
            fail("standalone issue %r has unknown severity %r" % (title, severity))
        if not description or not fix:
            fail("standalone issue %r needs a description and a proposed fix" % title)
        elif issue is not None:
            waiting = issue_depends_on_open_human(issue, decisions_by_id)
            if waiting and not depends_fix_ok(fix, waiting["question"], published_url):
                fail("standalone issue %r must say the fix path depends on the decisions comment" % title)
            if not waiting and DECISIONS_URL in fix:
                fail("standalone issue %r does not wait on an Open needs-human decision" % title)
        leak(title, "standalone title %r" % title)
        leak(description, "standalone issue %r description" % title)
        leak(fix, "standalone issue %r fix" % title)

    for item in tests:
        if not isinstance(item, dict):
            fail("each tests item must be an object")
            continue
        title = (item.get("title") or "").strip()
        severity = item.get("severity")
        description = (item.get("description") or "").strip()
        fix = (item.get("fix") or "").strip()
        seen.append(title)
        issue = by_title.get(title)
        if issue is None:
            fail("tests title is not in the review: %r" % title)
        elif issue["status"] != "Open":
            fail("tests issue %r is %s, not Open" % (title, issue["status"]))
        elif not issue.get("coverage"):
            fail("tests issue %r is not a missing-test issue" % title)
        elif issue["severity"] != severity:
            fail("tests issue %r severity %s does not match the review %s" % (title, severity, issue["severity"]))
        if severity not in SEVERITIES:
            fail("tests issue %r has unknown severity %r" % (title, severity))
        if not description or not fix:
            fail("tests issue %r needs a description and a proposed fix" % title)
        elif issue is not None:
            waiting = issue_depends_on_open_human(issue, decisions_by_id)
            if waiting and not depends_fix_ok(fix, waiting["question"], published_url):
                fail("tests issue %r must say the fix path depends on the decisions comment" % title)
            if not waiting and DECISIONS_URL in fix:
                fail("tests issue %r does not wait on an Open needs-human decision" % title)
        leak(title, "tests title %r" % title)
        leak(description, "tests issue %r description" % title)
        leak(fix, "tests issue %r fix" % title)
    if tests:
        leak(standalone_body([], tests), "missing tests comment")

    skipped_titles = []
    for item in skipped:
        if not isinstance(item, dict):
            fail("each skipped item must be an object")
            continue
        title = (item.get("title") or "").strip()
        reason = item.get("reason")
        skipped_titles.append(title)
        issue = by_title.get(title)
        if issue is None:
            fail("skipped title is not in the review: %r" % title)
        elif issue["status"] == "Open":
            fail("Open issue %r cannot be skipped" % title)
        elif reason != issue["status"]:
            fail("skipped issue %r reason %r does not match status %s" % (title, reason, issue["status"]))
        if reason not in SKIP_REASONS:
            fail("skipped issue %r reason must be Accepted, Overstated, or Done" % title)

    published_titles = [title for title in seen if title]
    if len(published_titles) != len(set(published_titles)):
        fail("a title is published more than once")
    if set(published_titles) & set(skipped_titles):
        fail("a title is both published and skipped")

    open_titles = {issue["title"] for issue in issues if issue["status"] == "Open"}
    other_titles = {issue["title"] for issue in issues if issue["status"] != "Open"}
    if set(published_titles) != open_titles:
        missing = sorted(open_titles - set(published_titles))
        extra = sorted(set(published_titles) - open_titles)
        if missing:
            fail("Open issues missing from the payload: %s" % "; ".join(missing))
        if extra:
            fail("payload publishes titles that are not Open: %s" % "; ".join(extra))
    if set(skipped_titles) != other_titles:
        missing = sorted(other_titles - set(skipped_titles))
        extra = sorted(set(skipped_titles) - other_titles)
        if missing:
            fail("non-Open issues missing from skipped: %s" % "; ".join(missing))
        if extra:
            fail("skipped titles that are not non-Open issues: %s" % "; ".join(extra))

    if errors:
        die("check failed:\n- " + "\n- ".join(errors))
    return data


def save(workdir, data):
    json_path = os.path.join(workdir, JSON_NAME)
    md_path = os.path.join(workdir, MD_NAME)
    write(json_path, json.dumps(data, indent=2, ensure_ascii=False) + "\n")
    write(md_path, render_md(data))


def cmd_status(workdir, requested=None):
    json_path = os.path.join(workdir, JSON_NAME)
    md_path = os.path.join(workdir, MD_NAME)
    print("json: %s" % ("present" if os.path.isfile(json_path) else "missing"))
    print("markdown: %s" % ("present" if os.path.isfile(md_path) else "missing"))
    if not os.path.isfile(json_path):
        return
    data = load_json(json_path)
    print("mode: %s" % comment_mode(data, requested))
    repo, number = pr_from_workdir(workdir, data)
    head = current_head(repo, number)
    print("pr: https://github.com/%s/pull/%s" % (repo, number))
    print("json head: %s" % data.get("commit_id"))
    print("github head: %s" % head)
    print("moved: %s" % ("yes" if data.get("commit_id") != head else "no"))
    published = data.get("published")
    print("published: %s" % ("yes" if published else "no"))
    if published:
        print("review: %s" % published.get("review_url"))
        decisions_url = posted_decisions_url(published)
        if decisions_url:
            print("decisions: %s" % decisions_url)
        issue = published.get("issue_comment")
        if issue:
            print("standalone: %s" % issue.get("url"))
        standalone_review = published.get("standalone_review")
        if standalone_review:
            print("standalone review: %s" % standalone_review.get("url"))


def cmd_render(workdir, requested=None):
    data = load_json(os.path.join(workdir, JSON_NAME))
    repo, number = pr_from_workdir(workdir, data)
    data["repo"], data["pr"] = repo, number
    data["mode"] = comment_mode(data, requested)
    write(os.path.join(workdir, MD_NAME), render_md(data))
    print(os.path.join(workdir, MD_NAME))


def cmd_check(workdir, requested=None):
    data = load_json(os.path.join(workdir, JSON_NAME))
    check(workdir, data, requested)
    md_path = os.path.join(workdir, MD_NAME)
    rendered = render_md(data)
    if not os.path.isfile(md_path):
        die("missing %s; run render first" % MD_NAME)
    if read(md_path) != rendered:
        die("%s does not match %s; run render" % (MD_NAME, JSON_NAME))
    print("check: ok")


def publish_spec(workdir, data):
    repo, number, commit = data["repo"], data["pr"], data["commit_id"]
    head = current_head(repo, number)
    if commit != head:
        die("PR head moved: JSON has %s, GitHub has %s" % (commit, head))
    posted = publish_standalone(workdir, repo, number, commit, spec_body(spec_parts(data)))
    issue_comment = None
    standalone_review = None
    review = None
    if posted["kind"] == "review":
        standalone_review = {"id": posted["id"], "url": posted["url"]}
        review = {"id": posted["id"], "html_url": posted["url"]}
    else:
        issue_comment = {key: posted[key] for key in posted if key != "kind"}
    data["published"] = {
        "review_id": None if review is None else review["id"],
        "review_url": None if review is None else review["html_url"],
        "comments": [],
        "issue_comment": issue_comment,
        "standalone_review": standalone_review,
        "decisions_comment": None,
        "decisions_review": None,
    }
    save(workdir, data)
    if issue_comment:
        print(issue_comment["url"])
    if standalone_review:
        print(standalone_review["url"])


def cmd_publish(workdir, requested=None):
    json_path = os.path.join(workdir, JSON_NAME)
    data = load_json(json_path)
    if data.get("published"):
        die("comments from this work directory are already posted; run delete first")
    check(workdir, data, requested)
    if comment_mode(data, requested) == "spec":
        publish_spec(workdir, data)
        return
    repo, number, commit = data["repo"], data["pr"], data["commit_id"]
    payload = {
        "commit_id": commit,
        "event": "COMMENT",
        "body": "",
        "comments": [
            {
                "path": item["path"],
                "line": item["line"],
                "side": "RIGHT",
                "body": item["body"].strip(),
            }
            for item in data["pinned"]
        ],
    }
    decisions = decisions_payload(data)
    if not payload["comments"] and not data["standalone"] and not tests_items(data) and not decisions["items"]:
        die("nothing to publish")
    decisions_comment = None
    decisions_review = None
    if decisions["items"]:
        posted = publish_standalone(workdir, repo, number, commit, decisions_body(decisions))
        if posted["kind"] == "review":
            decisions_review = {"id": posted["id"], "url": posted["url"]}
        else:
            decisions_comment = {key: posted[key] for key in posted if key != "kind"}
        fill_decisions_url(data, posted["url"])
        payload["comments"] = [
            {
                "path": item["path"],
                "line": item["line"],
                "side": "RIGHT",
                "body": item["body"].strip(),
            }
            for item in data["pinned"]
        ]
    review = None
    comments = []
    if payload["comments"]:
        review = gh_json(
            ["api", "--method", "POST", "repos/%s/pulls/%d/reviews" % (repo, number), "--input", "-"],
            payload,
        )
        listed = gh_json(["api", "--paginate", "repos/%s/pulls/%d/comments" % (repo, number)])
        listed = [item for item in listed if item.get("pull_request_review_id") == review["id"]]
        by_key = {}
        by_body = {}
        for item in listed:
            line = item.get("line") or item.get("original_line")
            body = (item.get("body") or "").strip()
            by_body[(item.get("path"), body)] = item
            if line:
                by_key[(item.get("path"), line, body)] = item
        for pinned in data["pinned"]:
            body = pinned["body"].strip()
            found = by_key.get((pinned["path"], pinned["line"], body)) or by_body.get((pinned["path"], body))
            if not found:
                die("posted review %s but could not match comment %s:%s" % (review["id"], pinned["path"], pinned["line"]))
            comments.append({
                "id": found["id"],
                "url": found["html_url"],
                "path": found["path"],
                "line": pinned["line"],
            })
    issue_comment = None
    standalone_review = None
    if data["standalone"] or tests_items(data):
        posted = publish_standalone(
            workdir, repo, number, commit, standalone_body(data["standalone"], tests_items(data))
        )
        if posted["kind"] == "review":
            standalone_review = {"id": posted["id"], "url": posted["url"]}
            if review is None:
                review = {"id": posted["id"], "html_url": posted["url"]}
        else:
            issue_comment = {key: posted[key] for key in posted if key != "kind"}
    if review is None and decisions_review:
        review = {"id": decisions_review["id"], "html_url": decisions_review["url"]}
    data["published"] = {
        "review_id": None if review is None else review["id"],
        "review_url": None if review is None else review["html_url"],
        "comments": comments,
        "issue_comment": issue_comment,
        "standalone_review": standalone_review,
        "decisions_comment": decisions_comment,
        "decisions_review": decisions_review,
    }
    save(workdir, data)
    update_review_marks(workdir, data, True)
    if decisions_comment:
        print(decisions_comment["url"])
    if decisions_review:
        print(decisions_review["url"])
    if review and (not decisions_review or review["id"] != decisions_review["id"]):
        print(review["html_url"])
    for item in comments:
        print(item["url"])
    if issue_comment:
        print(issue_comment["url"])
    if standalone_review and (review is None or standalone_review["id"] != review["id"]):
        print(standalone_review["url"])


def cmd_delete(workdir):
    data = load_json(os.path.join(workdir, JSON_NAME))
    published = data.get("published")
    if not published:
        die("nothing recorded to delete")
    repo, number = pr_from_workdir(workdir, data)
    for item in published.get("comments") or []:
        gh(["api", "--method", "DELETE", "repos/%s/pulls/comments/%s" % (repo, item["id"])], missing_ok=True)
    def delete_issue_comment(issue):
        if not issue:
            return
        deleted = False
        if issue.get("id") is not None:
            deleted = gh(
                ["api", "--method", "DELETE", "repos/%s/issues/comments/%s" % (repo, issue["id"])],
                missing_ok=True,
            ) is not None
        node_id = issue.get("node_id")
        if not deleted and node_id:
            try_gh_json(
                ["api", "graphql", "--input", "-"],
                {"query": DELETE_COMMENT, "variables": {"id": node_id}},
            )

    def withdraw_review(review_item):
        if not review_item:
            return
        cleared, _ = try_gh_json(
            ["api", "--method", "PUT", "repos/%s/pulls/%d/reviews/%s" % (repo, number, review_item["id"]), "--input", "-"],
            {"body": ""},
        )
        if cleared is None:
            try_gh_json(
                ["api", "--method", "PUT", "repos/%s/pulls/%d/reviews/%s" % (repo, number, review_item["id"]), "--input", "-"],
                {"body": "Withdrawn."},
            )

    delete_issue_comment(published.get("issue_comment"))
    delete_issue_comment(published.get("decisions_comment"))
    withdraw_review(published.get("standalone_review"))
    decisions_review = published.get("decisions_review")
    if decisions_review and (
        not published.get("standalone_review")
        or decisions_review.get("id") != published["standalone_review"].get("id")
    ):
        withdraw_review(decisions_review)
    if comment_mode(data) != "spec":
        update_review_marks(workdir, data, False)
    data["published"] = None
    save(workdir, data)
    print("deleted recorded comments")


def main(argv):
    if len(argv) not in (3, 4) or argv[2] not in ("status", "render", "check", "publish", "delete"):
        die("usage: pr-comments.py <workdir> status|render|check|publish|delete [spec|full]", 2)
    requested = argv[3] if len(argv) == 4 else None
    if requested and requested not in ("spec", "full"):
        die("mode is spec or full, not %r" % requested, 2)
    workdir, _, _ = workdir_paths(argv[1])
    command = argv[2]
    if command == "status":
        cmd_status(workdir, requested)
    elif command == "render":
        cmd_render(workdir, requested)
    elif command == "check":
        cmd_check(workdir, requested)
    elif command == "publish":
        cmd_publish(workdir, requested)
    else:
        cmd_delete(workdir)


if __name__ == "__main__":
    main(sys.argv)
