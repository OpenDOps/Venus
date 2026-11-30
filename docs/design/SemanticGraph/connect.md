# Connect

Two steps, in order. Both write [SurrealDB](./store.md). Neither runs on the pin cut.

```text
extract one dirty page
    → direct edges (this page’s outbound links, catalog contains)
    → SurrealDB commit
    → if any heading body_hash changed: semantic job (async, same worker, later)
```

Direct edges are complete before the model runs. The model reads them. It does not invent a substitute for a `venus:doc:` link.

## Direct — no model

Precision over recall. Rebuild **outbound** for dirty pages only. Inbound is the reverse of someone else’s outbound (SurrealDB traversal `<-links_to`).

M4 already writes page-level `.venus/links.json` on Flush so href rewrite does not `fromDoc` the whole wiki ([M4 step 7](../M4/plan.md#7-step-links)). The graph **reads** that file for page-level endpoints and **re-parses** the dirty markdown for heading-level anchors. Do not replace `.venus/links.json` with SurrealDB. Flush must not wait on this write.

| Edge | From | To | Rule |
|---|---|---|---|
| `contains` | Catalog folder, or page, or heading | Page or child heading | Outline + catalog parent. Folder nodes exist so a tree query does not need the CRDT. |
| `links_to` | Heading that contains the link (else the page) | Page, or heading if the href has a `#` that matches a heading slug **and** a sidecar id in the target | Resolve like import: `venus:doc:<docId>` first, catalog `gitPath` second ([implementation plan — linked docs](../venus-implementation-plan.md#4-linked-docs)) |
| `transcludes` | Heading | Page | `affine:embed-synced-doc` when the markdown form exists |
| `same_page` | Heading | Heading | Previous / next in the file |
| `defines` (`source = glossary`) | Glossary heading | `term` | The glossary page is the definition. Not a model opinion. |
| `defines` (`source = symbol`) | Heading that owns the fence | `symbol` | tree-sitter definition sites ([extract](./extract.md#3-code-symbols--tree-sitter)) |
| `mentions` | Heading | `mention` | Every extract hit in that heading |

`links_to` fields:

| Field | Meaning |
|---|---|
| `resolved` | `true` when `docId` resolved |
| `href` | Raw target (path or comment). Kept when unresolved |
| `via` | `venus_doc` \| `path` \| `links_json` |
| `source` | `link` |

Unresolved hrefs stay in the graph (`resolved = false`, no `out`). They are how a broken link shows up. Do not attach them to the nearest page title.

Catalog-only `git mv` (body hash unchanged): update `git_path` on the page row and the `href` on edges that stored a path. Do not re-gist. Do not call the model. Convert of inbound markdown stays the M4 `links.json` set.

`links_to` is page identity (`docId`), never the path alone. After a move, edges that used `venus:doc:` stay valid without a path rewrite.

## Semantic — background model

Runs **after** extract + direct upsert for this SHA. Separate step in `venus-graph`. JSON completions on a **heavy** model. Not the small model used at search time. Not the Cursor agent harness. Not on convert. Not on `last_flushed`.

Purpose: extract short facts from the blocks of documentation that does **not** already link, and connect one fact to another when the source block **defines**, **depends on**, **constrains**, or **contradicts** the other fact. The heading is where those facts are joined. It is not what the model reads, and it is not an endpoint.

### Input (one call per dirty page)

Not one call per sentence. Not one call per page pair.

```text
compact map of stored facts, grouped under the heading that holds them:
  git_path, heading { block_id, text }
  facts[] { fact id, block_id, text }

plus, for each dirty block on this page:
  the block in full (paragraph or list)
  its sidecar blockId
  the heading id that contains it
  mention summary (term names, symbol names, endpoints — not the raw NER logits)
```

A heading line is not an input. The heading’s concatenated body is not an input. Unchanged blocks are not re-sent. Other pages contribute their facts, not their bodies. That keeps the model cost on the dirty blocks, not on pages² ([LifeIndexing — compact map](../Agents/LifeIndexing.md#compact-map-always-available)).

Facts the model may bind to, in order:

1. Facts already stored on the direct 1-hop (`links_to` out and in).
2. Glossary terms this page mentioned, and the facts of those definition blocks.
3. Stored facts whose text shares a mentioned term.
4. Facts a heavy model names from the compact map. Per document, this page’s full blocks against that map, once facts exist. On the first pass and the rescan, when no facts are stored yet, the spec is a cached prefix and the answer is still a fact id, not a heading id. An HNSW neighbor is not in this list. The small search model does not write this list.

`constrains` and `contradicts` need the source **block** (or a claim inside it) against that fact set. Comparing two heading titles is not allowed.

### Output

JSON array of facts, then edges between them. Each fact:

```text
{
  "block_id": "<sidecar blockId of the paragraph or list>",
  "start": 0,
  "text": "<the short claim>",
  "quote": "<exact substring of that block>"
}
```

Each edge:

```text
{
  "type": "defines" | "depends_on" | "constrains" | "contradicts" | "supersedes",
  "from_fact": "<fact id on this page>",
  "to_doc": "<docId>",
  "to_fact": "<fact id>",
  "confidence": 0.0
}
```

| Type | Meaning |
|---|---|
| `defines` | This fact defines a term that is **not** already a glossary `defines`. Rare. |
| `depends_on` | This fact assumes that other fact |
| `constrains` | A must-clause in this block binds that fact |
| `contradicts` | Both claims cannot be current |
| `supersedes` | This fact is meant to replace that one |

Drop a fact when the quote is not an exact substring of its block. Drop an edge when:

- `from_fact` is not a fact of a block on this dirty page
- `to_fact` is not in the compact map and not a fact this call just extracted
- `type` is anything else, including `related`, `see_also`, `similar`
- `confidence` is below the floor: `depends_on` 0.55, `defines` / `constrains` / `contradicts` 0.70, `supersedes` 0.85
- it would duplicate a direct `links_to` (the link already exists; do not also emit `depends_on` unless the quote states a real dependency beyond the link)

`supersedes` without wording like “replaces” in the quote is dropped even above 0.85. Prefer `constrains` and `contradicts`.

Persist facts with `contains` from the heading that owns the block, and edges with `source = 'model'`. On each semantic pass for a block, **delete that block’s facts and their outbound edges where `source = 'model'`**, then insert the new set. Do not delete `source = 'link'`, `glossary`, or `symbol`. Do not delete another block’s facts because they share a heading.

The facts joined to a heading are the recall for the next compact map. They are not a gist of the heading, and they are not a git message.

Tags (component / domain) may ride the same call, on the page row, as in [LifeIndexing — tags](../Agents/LifeIndexing.md#tags). They are filters, not the graph.

### When the model does not run

| Case | Action |
|---|---|
| Heading `body_hash` unchanged, and every block hash under it unchanged | Leave facts and model edges |
| One block’s text hash unchanged | Leave that block’s facts. Re-read the blocks that changed |
| Extract failed for this `docId` | Do not call the model for it |
| Model HTTP / JSON failure | Keep previous model edges. Record `semantic_error` on the page. Git stays valid. Retry the job. |
| Incremental fact rewrites on one block ≥ 8, or the dirty hunk is ≳ half the file | Re-read the current blocks from the `.md`, then replace those facts and their model edges ([LifeIndexing — drift](../Agents/LifeIndexing.md#periodic-full-reindex-drift)) |
| Edge-type enum or schema version changes | Full wiki semantic pass. Direct graph is a re-parse, not a model pass. |

A nightly timer is a safety net. The snapshotter dirty set is the pulse.

Inbound semantic edges to an unchanged fact appear by themselves when a dirty block emits them. Do not rebuild unchanged blocks’ outbound model edges. Fan-out extra pages only when a **glossary term’s definition text** changed: enqueue pages that `mentions` that term (their facts may have moved). That set comes from the graph, not from “every doc”.

## What a connection is not

| Observation | Stored as | Not stored as |
|---|---|---|
| `[Lease](lease.md)` or `venus:doc:` | `links_to` | `depends_on` |
| Glossary word hit | `mentions` + glossary `defines` | model `defines` |
| Same UUID on two pages | two `mention` rows, one normalized key | `depends_on` |
| tree-sitter function in a fence | `symbol` + `defines_symbol` | a call edge |
| NER “Ivan” | `mention` kind `person` | a page↔page bind |
| Embedding neighbor | nothing. Not a candidate for a typed edge | `related` |

## Pack (for later AB2)

This folder does not ship chat. When [AB2](../Agents/agentic-binding.md#ab2--bound-chat) expands a selection, it reads SurrealDB at `last_indexed`, in this order:

1. Containing heading + page
2. `contains`, `links_to` / `transcludes` 1-hop, inbound
3. `mentions` → glossary definition headings and same-page symbols
4. Facts joined to the heading, then model `depends_on` / `constrains` from those facts; surface `contradicts`
5. Stop at a token budget

AB4 adds `decided-in` later. Do not invent it from snapshot autocomments.

## Do not

- Ask the model to rediscover `venus:doc:` links.
- Emit `related` because two headings are near each other. An edge needs two facts.
- Put model sentences into the snapshot git message or the `.md` body.
- Block Flush on the semantic call.
- Re-run the model for every page when one page was edited.
