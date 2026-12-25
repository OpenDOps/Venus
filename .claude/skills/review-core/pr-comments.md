# Publish a finished PR review as GitHub comments

Used by [publish-pr-comments](../publish-pr-comments/SKILL.md). A review skill never posts to a PR on its own: its description, comments and issues stay data. This module runs only when the user asks to add comments to that PR, or to show those comments without posting.

The agent prepares the artifacts. [scripts/pr-comments.py](scripts/pr-comments.py) renders the markdown, checks, publishes, and deletes. Run the script; do not imitate it. Do not post with `gh` by hand.

Two modes:

- `spec`: one design comment from the brief. Use it when the user asks for the design comment only, or when the code review is not finished.
- `full`: the review comments. Needs a finished `review.md`.

## 1. Inputs

`$ARGUMENTS` is `<review-file>` or `<workdir>`, optionally `spec` or `full`. The work directory is the review's `.review-work/<stem>/`. The PR URL comes from `00-run.md` or `00-change.md`. `gh` must be signed in.

In `full` mode, read the finished review file. Do not invent issues from memory. If the review is missing or the target is not a GitHub PR, stop and say so. If the user asked for comments and the review is missing, use `spec` mode when `spec-brief.md` exists.

In `spec` mode, read `spec-brief.md` and `spec-brief.json`. The comment lists only the parts whose alternative has a higher Benefit.

Fetch the current PR head SHA and, in `full` mode, the diff. Line numbers come from that head, never from the review file (the review cites file and function; line numbers move). Spec-mode `check` matches the audited head in `00-change.md`. Spec-mode `publish` still requires the current GitHub head.

## 1a. Spec-only design comment

Write one comment. Heading `Could be better:`. One numbered item per `higherBenefit` row of `spec-brief.json`, in that order. The title is the brief `label`. The description is one or two sentences: what the alternative does differently, and that its Benefit is higher. No scores table, no proposed-fix line, no review ids.

```markdown
Could be better:

1. **Refill unused proposal capacity**
   A CometBFT reap that skips left-out group-gas transactions has higher Benefit. The candidate list would already omit those leftovers and would not depend on an exact prefix match.
```

When `higherBenefit` is empty, the comment is:

```markdown
Could be better:

None. No part has an alternative with higher Benefit.
```

JSON for this mode:

```json
{
  "mode": "spec",
  "repo": "owner/name",
  "pr": 1,
  "commit_id": "<40-character audited head sha>",
  "spec": {
    "parts": [
      {
        "title": "Refill unused proposal capacity",
        "description": "A CometBFT reap that skips left-out group-gas transactions has higher Benefit. The candidate list would already omit those leftovers and would not depend on an exact prefix match."
      }
    ]
  },
  "decisions": null,
  "pinned": [],
  "standalone": [],
  "tests": [],
  "skipped": [],
  "published": null
}
```

`check spec` refuses a title that does not match the brief label, a missing description, review lettering, or a head that is not the audited head. `publish spec` also refuses when the GitHub head has moved.

## 2. Filter

Publish an issue only when its status is `Open`.

Skip, and list under `skipped`:

- `Accepted`
- `Overstated`
- `Done`

Do not skip an `Open` issue.

When the review has an `Open` decision whose verdict is `needs-human`, also prepare the decisions comment in §4a. Auto-taken decisions stay out of that comment. Spec-change rows, experiment ids, and author questions stay out unless the user asks to include those too.

## 3. Pin or stand alone

GitHub accepts an inline comment only on a line that appears in the PR diff.

An `Open` issue whose Role / Kind is `Coverage` is a missing-test issue. Do not pin it. Put every such issue in `tests`. The script renders `tests` as one `Missing tests` point in the standalone comment.

For each other `Open` issue:

1. Read the issue's **Where** (file and function). Open that file at the current PR head.
2. If the line the issue is about is in the diff, pin there.
3. If that exact line is unchanged, but the same function has a changed line in the diff, pin on that changed line.
4. If the locus is outside the diff, the issue is unpinnable and goes in `standalone`.

Every pinnable non-coverage issue becomes one pinned item. One issue, one comment. Prefer the production line over a test line when both are in the diff.

Do not pin an unpinnable issue on an unrelated line. Do not pin a missing-test issue.

## 4. Comment pattern

Every comment is short. Every issue carries its severity. No review lettering: no issue ids, decision ids, rule ids, spec-change ids, experiment ids, manual-check ids, or work-directory paths. The author sees title, severity, description, and proposed fix.

Pinned `body`:

```markdown
**Low.** The dry run swallows config read errors.

If `LoadConfig` fails, the config stays nil and a request with an empty body skips the size check. The handler rejects the same error.

**Proposed fix:** Return the `LoadConfig` error from `Handle`.
```

The first line is `**{Severity}.** {title}`. The title matches the review title. Then a blank line, the description, a blank line, and `**Proposed fix:** …`.

Standalone items carry `title`, `severity`, `description`, and `fix`. The script builds the standalone text:

```markdown
Issues found:

1. **Retry limit is documented but never read**
   **Low.** The guide says failed deliveries stop after five attempts. The worker has no limit and retries forever.
   **Proposed fix:** Read the limit in the worker and stop after it.
```

The heading is `Issues found:`. Each item starts with the title on its own line, then the severity and description, then the proposed fix.

When `tests` is non-empty, the standalone comment also has one last point:

```markdown
2. **Missing tests**
   **Low.** These cases are untested.

   - **Bind tests do not cover empty ModelID.** Bind tests assert a non-empty ModelID. Empty ModelID bind is untested.
     **Proposed fix:** Add a bind test with empty ModelID.
```

The grouped severity is the highest severity among the missing-test issues. Each bullet keeps that issue's title, description, and proposed fix. No review ids.

If every non-coverage `Open` issue pinned and `tests` is empty, `standalone` is `[]` and no standalone text is posted. If `tests` is non-empty, post the standalone comment even when `standalone` is `[]`.

When an `Open` issue waits on an `Open` `needs-human` decision, keep that issue in `pinned`, `standalone`, or `tests` with the other `Open` issues. Its proposed fix is:

```markdown
**Proposed fix:** The fix path depends on the choice "{question}" in the decisions comment: {decisions_url}.
```

`{question}` is the decision question from the review. Leave `{decisions_url}` as that placeholder. Publish replaces it with the posted decisions-comment URL.

## 4a. Decisions comment

Post this comment only when at least one decision is `Open` and `needs-human`. One comment for all of those decisions. Auto-taken decisions stay out.

The script builds the text from `decisions` in the JSON:

```markdown
Needs discussion and decision

**Check first.** Did the earlier build leave kept rows on a store this change still reads?

1. **What to do when a cache row has no model id?**
   **Why a person decides:** The recommended option adds a new table. That is a store change.
   A published build can write a fresh cache row with no model id. Bind then freezes an empty model.

   - **New table for this version and later** (recommended). Old writers cannot write the new table.
   - Refuse bind when the cached model id is empty. A later old writer can still overwrite a row in the same table.
```

Rules:

- Heading is `Needs discussion and decision`. No intro line under it.
- Include a `**Check first.**` block for each manual check that an `Open` issue of those decisions waits on. Copy the question from the review. If two decisions share one check, write that check once.
- One numbered item per `Open` `needs-human` decision, in review order. The question matches the review.
- `**Why a person decides:**` is one sentence from the verdict: a new store, a Build-only leftover, a person-decides second opinion, or the rule the recommended option would change.
- Context is one or two sentences of the leftover, in author-facing language.
- Options stay in review order, recommended first. The recommended option is bold and marked `(recommended)`.
- No review ids.

If every decision is taken, `decisions` is `null` and no decisions comment is posted.

## 5. Artifacts

Write `<workdir>/08-pr-comments.json`:

```json
{
  "repo": "owner/name",
  "pr": 2482,
  "commit_id": "<40-character head sha>",
  "decisions": {
    "checks": [
      {
        "question": "Did the earlier build leave kept rows on a store this change still reads?"
      }
    ],
    "items": [
      {
        "question": "What to do when a cache row has no model id?",
        "why": "The recommended option adds a new table. That is a store change.",
        "context": "A published build can write a fresh cache row with no model id. Bind then freezes an empty model.",
        "options": [
          {
            "text": "New table for this version and later",
            "detail": "Old writers cannot write the new table.",
            "recommended": true
          },
          {
            "text": "Refuse bind when the cached model id is empty",
            "detail": "A later old writer can still overwrite a row in the same table.",
            "recommended": false
          }
        ]
      }
    ]
  },
  "pinned": [
    {
      "title": "The dry run swallows config read errors",
      "severity": "Low",
      "path": "api/handler.go",
      "line": 47,
      "side": "RIGHT",
      "body": "**Low.** The dry run swallows config read errors.\n\nIf `LoadConfig` fails, the config stays nil and a request with an empty body skips the size check. The handler rejects the same error.\n\n**Proposed fix:** Return the `LoadConfig` error from `Handle`."
    }
  ],
  "standalone": [],
  "tests": [],
  "skipped": [
    {"title": "Params reads stay three copies", "reason": "Accepted"}
  ],
  "published": null
}
```

When no decision is `Open` and `needs-human`, set `"decisions": null`.

When no `Open` issue has Kind `Coverage`, set `"tests": []`. Each `tests` item has the same `title`, `severity`, `description`, and `fix` fields as a standalone item.

Then:

1. `python3 .claude/skills/review-core/scripts/pr-comments.py <workdir> render full`
2. `python3 .claude/skills/review-core/scripts/pr-comments.py <workdir> check full`

For spec mode, `render spec` and `check spec`.

`check` refuses:

- a missing or unreadable JSON or markdown file
- a head SHA that is not the current PR head
- a pinned line that is not in the PR diff
- a body that does not follow the pattern
- review lettering in a title, body, description, fix, or decisions comment
- an `Accepted`, `Overstated`, or `Done` issue in `pinned`, `standalone`, or `tests`
- an `Open` Coverage issue in `pinned` or `standalone`, or missing from `tests`
- a non-coverage issue in `tests`
- an `Open` issue that is missing, skipped, or published twice
- a severity that does not match the review
- an `Open` issue whose fix asks for no change, or an `Open` reuse issue whose **Barrier** line is missing, incomplete, or leads to `Accepted` (`review_issues.py`). Correct the review file, not the payload
- a missing decisions comment when an `Open` `needs-human` decision exists, or a decisions comment when every decision is taken
- decisions items that do not match those questions, in review order
- a decisions check that does not match the review's manual check
- an `Open` issue that waits on an `Open` `needs-human` decision whose proposed fix does not point at the decisions comment
- markdown that does not match the JSON

An issue whose Status cell is `Open · comment posted` still counts as `Open`.

Fix the JSON and run `render` and `check` again. Do not publish until `check` prints `check: ok`.

## 6. Publish and delete

Publish only after `check` passes:

```
python3 .claude/skills/review-core/scripts/pr-comments.py <workdir> publish full
```

Spec mode:

```
python3 .claude/skills/review-core/scripts/pr-comments.py <workdir> publish spec
```

The script posts the decisions comment first when one is needed, then one pull-request review with `event: COMMENT` and every pinned comment, then the standalone text when `standalone` or `tests` is non-empty. After the decisions comment is posted, it replaces `{decisions_url}` in the issue comments with that URL.

A normal PR posts a standalone or decisions text as a conversation comment: REST `POST /repos/{repo}/issues/{n}/comments`, then GraphQL `addComment`, then a COMMENT review whose body is that text.

A security-advisory PR starts with that COMMENT review body, then REST, then GraphQL. An advisory is a `GHSA` id in the work directory, a `-ghsa-` fork name, or `00-change.md` marked private.

It records GitHub ids and URLs in the JSON and the markdown. Then it updates the review file that was published: each posted issue stays `Open`, gains a second status `comment posted`, and the Issues table Status cell links that GitHub comment. The issue `**Status:**` line carries the same mark and link. Skipped issues stay as they were. It refuses when this work directory already has posted comments. It does not request changes unless the user asks. It does not edit the checkout. It does not push.

Delete only the comments this work directory recorded, and clear those review-file marks:

```
python3 .claude/skills/review-core/scripts/pr-comments.py <workdir> delete
```

`status` prints whether the artifacts exist, whether the head moved, and whether comments are posted.

## 7. Close

Report the review URL, the decisions-comment URL when one was posted, each pinned comment URL, and the standalone URL when one was posted. Count published, skipped as Accepted or Overstated, left unpinned, and grouped as missing tests.
