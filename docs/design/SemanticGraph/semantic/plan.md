# Semantic graph


|               |                                                                 |
| ------------- | --------------------------------------------------------------- |
| **planId**    | `m6-semantic`                                                   |
| **Milestone** | [M6](../../M6/plan.md). Board 6 of the [semantic graph](../README.md#boards). |
| **Duration**  | About 3 weeks after extraction writes links. A heavy model reads blocks and writes facts. Vector neighbors are not used. Search is a separate process. |
| **Board**     | State file added when this board opens.                        |


The model connects documentation that does not already link, when one heading defines, depends on, constrains, or contradicts another ([connect.md](../connect.md#semantic--background-model)). Git and `last_flushed` do not wait on the call.

## Where the board is

Not started. Next is [step 1](#1-step-candidates).

## Gate

| Steps | When |
| --- | --- |
| **1–5** | When `dependsOn` is done. Step 1 needs extraction `links_to`. It does not read the vector index. |


## Exit

1. A dirty page is one model call on a heavy model. The call reads each dirty paragraph and list in full and returns short facts. Targets are facts on the 1-hop, glossary definition facts, shared-term facts, and facts the heavy model names. An HNSW neighbor is not a fact. Search does not write these rows.
2. An accepted fact has a quote that is an exact substring of its block. An accepted edge runs from that fact to another fact, with a confidence at or above the floor for its type.
3. The pass replaces the dirty block’s facts and their outbound `source = model` edges, and joins the new facts to the heading that contains the block. Link, glossary, and symbol edges stay.
4. A model failure keeps the previous facts and model edges and sets `semantic_error`. The flush has already committed.
5. A full rescan runs for a schema or edge-type change, for a block whose facts were rewritten until the drift limit, and on the nightly timer. One edited page does not rescan the wiki.


## Non-goals

| Later | Why not here |
| --- | --- |
| `related` / `see_also` / `similar` | Dropped even when the model returns them. |
| Theme tags | Future DistilBERT classification. Not this call’s edges. |
| Rediscovering `venus:doc:` | Extraction already wrote `links_to`. |
| Cursor agent harness | The call uses a Venus model key. |


## Steps summary

| # | id | Proves |
| --- | --- | --- |
| [1](#1-step-candidates) | `step-candidates` | **pending.** Facts from the blocks of one dirty page. A heavy model names a target fact the links and the terms did not. |
| [2](#2-step-call) | `step-call` | **pending.** One JSON completion per dirty page. Each block is sent in full. |
| [3](#3-step-accept) | `step-accept` | **pending.** Quote is a substring of the block. Edge, type, and confidence floors. |
| [4](#4-step-write) | `step-write` | **pending.** Replace the block’s facts and `source = model` edges. Join the facts to their heading. |
| [5](#5-step-rescan) | `step-rescan` | **pending.** Full wiki pass on schema change, fact drift, and the nightly timer. |


<a id="1-step-candidates"></a>

### 1. step-candidates

| | |
| --- | --- |
| **n** | 1 |
| **id** | `step-candidates` |
| **title** | Facts from the blocks of one dirty page |
| **dependsOn** | extraction `step-links` |
| **kind** | implement |
| **status** | **pending** |

#### Work

Split the dirty page into sidecar blocks. A paragraph or a list is one block, sent in full. A heading line is not a block. A fence is not a block. An unchanged block hash is skipped.

For each dirty block, the model extracts short facts. Each fact carries a quote that is a substring of that block. The facts of the blocks under one heading are the set joined to that heading.

A fact may bind only to:

1. Facts stored on the direct 1-hop (`links_to` out and in).
2. Facts of the glossary definition for a term this page mentioned.
3. Stored facts whose text shares a mentioned term.
4. Facts the heavy model names, when 1–3 do not already name the relation.

Two ways to ask, and the same answer: a fact id.

- **Per document.** The default, once facts exist. The call sends this page’s blocks in full. Other pages appear as their facts, grouped under the heading that holds them. No other body is loaded.
- **Full context.** The first pass, and a rescan, when no facts are stored. The spec is the cached prefix [locate](../locate.md) already uses. This page’s blocks are the suffix. The model still returns facts of blocks, not heading ids.

A fact outside 1–4 is not a target. The model does not receive every other page’s body. An HNSW neighbor is not a fact. The [vector experiment](../vectors/plan.md) may record a neighbor this step did not name. That record does not enter the list.

#### Do not

- Send one call per block pair, or one call per page pair.
- Send a heading title, or the heading’s concatenated body, as the text to read.
- Load another page’s body once its facts exist.
- Treat a vector neighbor as a fact or as an edge.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Block | A dirty page with two paragraphs sends two blocks. The heading line is not one of them. |
| Fact | A claim in the paragraph is stored with a quote that is a substring of that paragraph, joined to the heading that contains it. |
| Hop | A fact on the `links_to` target is in the target list. A fact on an unlinked page is absent. |
| Glossary | A mentioned term adds the facts of its definition block. |
| Point | The heavy model names a fact that shares no term and no link, and that fact is a target. |
| Per document | With facts present, the prompt holds this page’s blocks and the other pages’ facts, and does not hold another page’s body. |
| Full context | With no facts stored, the prompt’s prefix is the spec and the suffix is this page’s blocks. |
| No vector | A nearest heading from the vector index is absent from the target list. |

- **How:** `cargo test -p venus-graph --test semantic`.


<a id="2-step-call"></a>

### 2. step-call

| | |
| --- | --- |
| **n** | 2 |
| **id** | `step-call` |
| **title** | One completion per dirty page |
| **dependsOn** | `step-candidates` |
| **kind** | implement |
| **status** | **pending** |

#### Work

One JSON completion on a heavy model. The prompt lists each dirty block in full, and the compact map of stored facts grouped under their heading. The model returns the facts and the edge array from [connect.md](../connect.md#output). It does not return a gist of the heading. It does not answer a question.

Not on convert. Not on `last_flushed`. Not the Cursor agent harness.

#### Do not

- Call once per sentence.
- Put the model text into the git message or the markdown body.

#### Test scenarios

| Name | Pass |
| --- | --- |
| One call | A page with two dirty paragraphs produces one HTTP request, and both paragraphs are in it. |
| Unchanged | A block whose text hash matches is not in the prompt. Its facts are left for step 4 to keep. |

- **How:** `cargo test -p venus-graph --test semantic`.


<a id="3-step-accept"></a>

### 3. step-accept

| | |
| --- | --- |
| **n** | 3 |
| **id** | `step-accept` |
| **title** | Keep only evidenced edges |
| **dependsOn** | `step-call` |
| **kind** | implement |
| **status** | **pending** |

#### Work

Drop a fact when the quote is not an exact substring of its block. Drop an edge when `from_fact` is not a fact of a block on this page, the target fact is not in the compact map or in this call’s facts, the type is outside the five names, or `confidence` is below the floor (`depends_on` 0.55, `defines` / `constrains` / `contradicts` 0.70, `supersedes` 0.85). Drop `supersedes` when the quote has no replace wording. Drop a `depends_on` that only restates an existing `links_to` unless the quote states a dependency beyond the link. An edge whose ends are headings is dropped.

#### Do not

- Accept `related`.
- Accept a quote that is only a gist of the body.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Quote | A fact whose quote is a substring of its block is kept. A paraphrased quote is dropped. |
| Floor | A `supersedes` at 0.84 is dropped. One at 0.85 with “replaces” in the quote is kept. |
| Ends | An edge from a fact to a fact is kept. An edge from a heading to a heading is dropped. |
| Link | A `depends_on` that names the same target as `links_to`, with a quote that only repeats the href, is dropped. |

- **How:** `cargo test -p venus-graph --test semantic`.


<a id="4-step-write"></a>

### 4. step-write

| | |
| --- | --- |
| **n** | 4 |
| **id** | `step-write` |
| **title** | Replace this block’s facts and model edges |
| **dependsOn** | `step-accept` |
| **kind** | implement |
| **status** | **pending** |

#### Work

For each dirty block, delete its facts and their outbound edges with `source = model`, then insert the accepted facts and edges. Join each fact to the heading that contains the block with `contains`. Do not delete `source = link`, `glossary`, or `symbol`. Do not delete a sibling block’s facts.

On HTTP or JSON failure, leave the previous facts and model edges and set `page.semantic_error`. The wiki job continues. Extract failure for this `docId` skips the call.

#### Do not

- Block Flush on this write.
- Rewrite another page’s facts because this page linked to it.
- Store a gist of the heading in place of the facts.

#### Test scenarios

| Name | Pass |
| --- | --- |
| Replace | A second pass deletes the previous fact and its model edge and inserts the new ones. The `links_to` edge remains. The fact is joined to its heading. |
| Failure | A broken JSON body leaves the previous fact and sets `semantic_error`. |
| Sibling | Rewriting one paragraph leaves the other paragraph’s facts in place. |

- **How:** `cargo test -p venus-graph --test semantic` with profile `graph` up.


<a id="5-step-rescan"></a>

### 5. step-rescan

| | |
| --- | --- |
| **n** | 5 |
| **id** | `step-rescan` |
| **title** | Full pass when the incremental rule says so |
| **dependsOn** | `step-write` |
| **kind** | implement |
| **status** | **pending** |

#### Work

Enqueue every page for the semantic pass when the edge-type enum or the schema version changes, when one block’s fact rewrites reach 8, or when the dirty hunk is at least half the file. A nightly timer enqueues pages that have not had a successful semantic pass. A glossary definition’s text change enqueues pages that `mentions` that term.

A single edited block still runs steps 1–4 for that page only, and only the changed blocks are re-read.

#### Do not

- Rescan every page because one page was edited.
- Re-parse direct links inside this step. That remains extraction.

#### Test scenarios

| Name | Pass |
| --- | --- |
| One page | An edit to a block on page A enqueues A and does not enqueue an untouched page B. |
| Drift | The eighth fact rewrite on a block re-reads that block. |
| Glossary | Changing a definition enqueues the pages that mention the term, and no others. |
| Schema | A schema bump enqueues every page. |

- **How:** `cargo test -p venus-graph --test semantic`.
