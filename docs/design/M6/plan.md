# M6 — plan

|               |                                                                 |
| ------------- | --------------------------------------------------------------- |
| **Milestone** | [M6](./README.md). Boards 2, 3, and 6 of the [semantic graph](../SemanticGraph/README.md#boards), run on the Venus docs. Board 5 is the vector sweep for search. Questions are answered by [locate](../SemanticGraph/locate.md). |
| **Duration**  | About 7 weeks. Extraction is about 4. The view and the model overlap after extraction writes `links_to`; the model is the longest at about 3. The vector sweep is part of search and does not set the indexing duration. |
| **Board**     | Each board adds its state file when it opens. |

Extraction, the view, and the typed edges close the milestone, plus the Venus docs upload and the evaluation. Two processes use the graph, and they do not share a model. Indexing is board 6: a heavy model reads blocks and writes facts and edges. Search is [locate](../SemanticGraph/locate.md): the index and the vectors run together, a light model filters the blocks, the graph adds the related nodes, and a heavy model reads that context. Graph design: [README](../SemanticGraph/README.md), [store.md](../SemanticGraph/store.md), [extract.md](../SemanticGraph/extract.md), [connect.md](../SemanticGraph/connect.md). The cluster these boards write to is [M5](../M5/README.md).

| # | Board | Status | What it lands | Why it is needed |
| --- | --- | --- | --- | --- |
| 2 | [Extraction](../SemanticGraph/extraction/plan.md) | Not started. Starts once board 1 can take a job, which it can. Does not wait for the router, HA, backups, or shard splits. | Each committed page becomes headings, glossary mentions, code symbols, and regex mentions. `links_to` joins headings inside that page and joins pages to each other, so the wiki is one graph. One `layout.write` per page. NER stays off. | Board 1 writes fixture rows. This board is how the wiki becomes those rows, and how separate pages connect. Without the cross-links the store is a pile of pages. |
| 3 | [Graph view](../SemanticGraph/graph-view/plan.md) | Not started. After board 2 has `links_to`. | A browser view of pages, headings, in-document links, and cross-page links. Drawn with [Sigma.js](https://www.sigmajs.org/) on WebGL. Pan, zoom, and pick stay on the GPU. Layout runs in a worker. | The graph is hidden until someone can see it. A canvas 2D library stalls once the wiki is thousands of edges. WebGL is the fast path, and Sigma is the adopted engine that already draws node-link graphs that way. |
| 5 | [Vectors](../SemanticGraph/vectors/plan.md) | Not started. After board 2 writes heading text, board 6 has facts to embed, and board 1 can read a shard ([M5 step 8](../SemanticGraph/search-scale/plan.md#8-step-query)). Does not feed indexing. The meaning path of locate waits on it. Keyword search does not. | BGE-M3 vectors of heading lines, of each paragraph and list, and of each fact, HNSW on each search shard copy. | The cheap sweep for a block written in other words. A neighbor is a candidate for the light model. It is not an edge, and it is not a fact. |
| 6 | [Semantic graph](../SemanticGraph/semantic/plan.md) | Not started. After board 2 has `links_to`. Does not wait on board 5, and does not read its index. Indexing only. | A heavy model reads each paragraph and list in full and extracts short facts. Facts from the blocks under one heading are joined to that heading. The same call may write `defines`, `depends_on`, `constrains`, `contradicts`, and `supersedes` from fact to fact, each with a quote that is a substring of the source block. One call per dirty page. A full rescan runs when the schema changes, a block’s facts drift, or the nightly timer fires. | Static extract and real hrefs do not see a claim that depends on another claim without linking to its page. The facts supply that edge, and the quote is the evidence. Search does not write them. |

Board 2 fills the store from git and ties pages together. Board 3 draws that graph. Board 6 adds the edges a link cannot express. Board 5 embeds headings, blocks, and facts for search. Questions are answered by [locate](../SemanticGraph/locate.md). Board 4, [Tantivy](../SemanticGraph/tantivy/plan.md), is optional and is not part of M6.

## Gate

[M4](../M4/README.md) closed, and M5 [step 7](../SemanticGraph/search-scale/plan.md#7-step-enqueue) done (`graph_jobs` after `last_flushed`). M5 steps 8–13 are done; its [audit](../SemanticGraph/search-scale/scale-audit.md) fixes and steps 14–15 run beside this milestone. They do not change the item these boards write. The vector sweep also waits for M5 step 8. Locate’s keyword path waits for extraction. Its meaning path also waits for the vector sweep. Each board’s own gate is in its plan.

## Steps

| # | Step | Proves |
| --- | --- | --- |
| 1 | recon | The [Venus docs counts](./README.md#what-the-venus-docs-contain), re-measured; the stop list; the grammar crates and their sizes |
| 2 | upload | The 88 files become catalog pages ([upload](./README.md#upload)); a rerun is a no-op; unresolved links are reported |
| 3 | [extraction](../SemanticGraph/extraction/plan.md#steps-summary), steps 1–8 | Pages, headings, folders, `links_to`; the `daachorse` dictionary (glossary, titles, headings, keywords); tree-sitter symbols and same-page linking; regex kinds and normalization; NER behind the flag on fixture sentences |
| 4 | [graph view](../SemanticGraph/graph-view/plan.md#steps-summary), steps 1–4 | The Venus docs graph drawn in the browser. Starts after [extraction step 3](../SemanticGraph/extraction/plan.md#3-step-links) |
| 5 | [locate](../SemanticGraph/locate.md) | Index and vectors in parallel, a light model filters the blocks, the graph adds one hop, a heavy model reads that context. |
| 6 | [semantic](../SemanticGraph/semantic/plan.md#steps-summary), steps 1–5 | Model edges with a quote on the Venus docs. Starts after extraction step 3. Does not wait on vectors. |
| 7 | query | The [query API](./README.md#query-api): title, `@@`, `exact`, links, and the locate citation |
| 8 | eval | The [exit](./README.md#exit) questions |

The vector sweep ([board 5](../SemanticGraph/vectors/plan.md#steps-summary), steps 1–4) may run beside steps 4 and 6 once extraction writes heading text. Fact vectors wait until board 6 has written facts. Keyword search does not wait on the sweep. The meaning path of step 5 does. Steps 4 and 6 can run beside each other once extraction writes `links_to`.

## How a question is answered

Primary method: [locate](../SemanticGraph/locate.md). A question or an action over the wiki is search. It does not write the graph. Four steps keep the blocks the request needs, and leave the rest of the wiki out, so the heavy model reads that set and stays on it.

1. **Search, in parallel.** The index and the vectors run together.
   - Index: `exact` and BM25 on titles, glossary terms, symbols, and the regex kinds. A term, a symbol, a UUID, or a list of pages is found here.
   - Vectors: three HNSW indexes on the search shards. One for heading lines, one for each paragraph and list, one for each fact board 6 stored. A heading on the stop list has no heading vector. The paragraphs and lists under it still have block vectors. A block written in other words is found here.
2. **Filter.** The hits are blocks. A light model reads those blocks, not the spec. It drops a neighbor that only sounds close. It also checks a keyword hit: the word has to sit in the context the question is about, not in another copy of the same term. What remains is the blocks that match the request.
3. **Extend.** From those nodes the graph adds the relations already stored, one hop. `contains`, the facts joined to the heading, and the fact edges `defines`, `depends_on`, `constrains`, `contradicts`, and `supersedes`. The glossary row of a mentioned term. A `links_to` hub stays out unless the question is about citations. The added nodes are the related areas the answer has to take into account.
4. **Read.** The context is the text of every block in that set, with the blocks kept at step 2 placed first. A heavy model reads that context. It does not read the rest of the wiki.

The light model and the heavy model write no row. Indexing, which writes the facts and the edges, is [board 6](#how-board-6-builds-the-graph).

## How board 6 builds the graph

<a id="how-board-6-finds-a-target"></a>
<a id="from-the-vector-experiment-to-board-6"></a>

Indexing is a heavy model. Search is not this pass.

A heavy model reads blocks and extracts facts. A vector neighbor is not a fact, and the light model does not write one either. Search uses the vectors. This pass does not.

1. Facts already stored on a direct `links_to`, facts of a glossary definition, and stored facts that share a mentioned term. These need no new reading.
2. Otherwise a heavy model reads the blocks. Per document is the default: one call sends this page’s paragraphs and lists in full, and other pages appear as their facts, grouped under the heading that holds them. The first pass and the rescan, when no facts are stored, send the spec as a cached prefix and still return facts of blocks. The same call may return `defines`, `depends_on`, `constrains`, `contradicts`, or `supersedes` from fact to fact, with a quote and a confidence.
3. The fact is stored when the quote is an exact substring of its block, and the edge is stored when the confidence clears that type’s floor. The facts of one heading are joined to that heading. `links_to` from board 2 is left as it is.

A neighbor is not stored as a fact, and no similarity edge is written. Search reads the three indexes at step 1 and throws away what the light model rejects.

Details: [locate](../SemanticGraph/locate.md), [vectors](../SemanticGraph/vectors/plan.md), [semantic graph](../SemanticGraph/semantic/plan.md), [connect.md — semantic](../SemanticGraph/connect.md#semantic--background-model).

Theme tags are future work, not a board. A fine-tuned DistilBERT can label a heading against a fixed theme list. BERT-base is not that model, and an off-the-shelf encoder cannot invent the wiki’s theme names. The note is on [extraction](../SemanticGraph/extraction/README.md).

## Exit

[M6 — exit](./README.md#exit), with the exits of extraction, the graph view, and the semantic board met: [extraction](../SemanticGraph/extraction/plan.md#exit), [graph view](../SemanticGraph/graph-view/plan.md#exit), [semantic](../SemanticGraph/semantic/plan.md#exit). Locate is part of that exit: for the fixed question list, the four steps land on the right blocks, the graph adds the related nodes, and the heavy model answers from that context. A keyword question does not need the vector indexes. A paraphrase does.

## Harness comparison

Later. It does not close this milestone. Step 8 is the question list above. This comparison runs once a pack can be handed to an agent ([`expand_bind`](../Agents/agentic-binding.md#bind-protocol-mcp-shaped)).

Claude Code, Cursor, and the Venus harness each solve the same tasks. One model writes the solution in all three. The prompt and the tools are what change.

Score the two numbers together.

- The diff kept every constraint that bears on the edit, and it touched the symbols that implement those headings.
- Tokens spent until the task stops. Uncached input, cache reads, and output are separate lines. Tool results that come back into the prompt count. The Venus light model’s tokens count on the Venus line. A smaller bill on a diff that dropped a constraint counts as a loss.

The task file is read whole in every harness. The constraint it is scored on sits on another page: a `constrains`, `supersedes`, or glossary fact. The symbol name differs from the heading. Each run starts from the same `wikiSha` and `productSha`, on a fresh tree. In the Venus run the Venus pack is the only context builder. A run that calls that pack from inside Cursor or Claude Code is a fourth condition.

A task that adds a component or fixes a function starts on the call graph at `productSha`. `implements` then adds the facts bound to the symbols being edited.
