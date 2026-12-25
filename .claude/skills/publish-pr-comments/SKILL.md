---
name: publish-pr-comments
description: Publishes a finished PR review as GitHub comments, or a spec-only design comment when the code review is not ready. Prepares 08-pr-comments.json and markdown, then runs pr-comments.py to check, publish, or delete. Spec mode posts one comment with a short description of each part whose alternative has a higher Benefit. Full mode posts Open needs-human decisions first when they exist, filters Accepted and Overstated issues, pins every remaining non-coverage issue that can sit on a changed line, and puts the rest in one standalone comment. Open missing-test issues (Kind Coverage) never pin; they become one Missing tests point in that standalone comment. Each issue comment has severity, a short description, and a short proposed fix, with no review ids. An issue that waits on an Open needs-human decision says the fix path depends on the decisions comment. Use when asked to add review comments to a pull request, publish a review on a PR, comment the open issues on GitHub, write only the design comment, or delete comments this skill posted.
license: MIT OR Apache-2.0
compatibility: Needs file read, search, write, and shell tools; `gh` signed in. Runs review-core/scripts/pr-comments.py.
metadata:
  version: "1.7"
---

# Publish PR comments

Runs one module: [../review-core/pr-comments.md](../review-core/pr-comments.md). Read it first; this file only says when and how to start it.

`$ARGUMENTS` is `<review-file>` or `<workdir>`, optionally `spec` or `full`, and optionally `delete`.

Every mechanical step is [../review-core/scripts/pr-comments.py](../review-core/scripts/pr-comments.py): `status`, `render`, `check`, `publish`, `delete`, each with optional `spec` or `full`. Run it; do not imitate it. Do not post or delete comments with `gh` by hand.

## When to run

- After a finished specification audit or a finished review of a GitHub PR, and only when the user asks to add comments to that PR, to show those comments, or to delete the comments this skill posted.
- `spec` when the user asks for the design comment only, or when the code review is not finished and `spec-brief.md` exists.
- `full` when the user asks for the review comments and `review.md` exists.
- Not at the close of `spec-audit`, `design-code-review-v2` or `security-audit-review`. Those skills write the brief or the review file and stop. Nothing is posted unless the user asks.

## What it does

1. Reads the brief or the finished review, and the PR's current head.
2. Writes `<workdir>/08-pr-comments.json`. In `spec` mode, `mode` is `spec` and `spec.parts` lists every brief alternative with a higher Benefit: the part title and a short description. `pinned`, `standalone`, `tests` and `skipped` stay empty. In `full` mode, `Open` issues only; `Accepted` and `Overstated` go in `skipped`; Open missing-test issues (Kind `Coverage`) go in `tests`; other pinnable issues go in `pinned`; the rest go in `standalone`. When the review has an `Open` `needs-human` decision, also writes `decisions` for that comment. An `Open` issue that waits on such a decision uses the depends-on proposed fix and the `{decisions_url}` placeholder.
3. Runs `pr-comments.py <workdir> render spec|full`, then `check spec|full`. Fixes the JSON until `check` prints `check: ok`.
4. Runs `pr-comments.py <workdir> publish spec|full` only when the user asks to post. Spec mode posts one design comment. Full mode posts the decisions comment first when one is needed, then the pinned review comments, then the standalone text when one is needed. The standalone text includes one `Missing tests` point when `tests` is non-empty. A normal PR tries a conversation comment, then GraphQL, then a COMMENT review body. A security-advisory PR starts with that review body. Full mode then marks each posted issue in the review file: the issue stays Open, gains `comment posted`, and the Issues table links that comment.
5. On `delete`, runs `pr-comments.py <workdir> delete`. The script removes only the comments this work directory recorded, and clears those review-file marks.
6. When the user asks to see the comments and not to post them, stop after `check` and show the rendered design comment or the rendered review comments.

## Rules

- Publish only when the user asks. Showing the rendered comment is not publishing.
- Spec mode writes only the parts that could be done better: each alternative whose Benefit is higher than the landed design. One short description per part. No scores table, no review ids, no code-review issues.
- Full mode needs a finished review. If that review is missing, use spec mode when the brief exists, and say that the code review is not ready.
- Filter Accepted and Overstated.
- Post the decisions comment only for Open needs-human decisions. Leave auto-taken decisions out.
- The decisions comment heading is `Needs discussion and decision`. A shared check is one `**Check first.**` line with the review question. Do not add where to look or who can answer.
- Every non-coverage comment that can be pinned to a code line is pinned there.
- Open missing-test issues (Kind `Coverage`) never pin. They become one `Missing tests` point in the standalone comment.
- All comments that cannot be pinned go in one standalone comment.
- Follow the comment pattern in the module.
- Prepare the JSON first. Render and check with the script. Publish and delete only with the script.
- Do not request changes unless the user asks. Do not edit the checkout. Do not push.
- After a full publish, the review file keeps each posted issue Open and marks `comment posted` with a link to that comment.
- Report the posted URLs, and the counts of published, skipped, unpinned, and missing-test issues. For spec mode, report the design-comment URL, or the rendered text when nothing was posted.
