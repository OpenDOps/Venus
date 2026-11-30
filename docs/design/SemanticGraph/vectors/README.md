# Vector search

**Status:** not started. Step-by-step: [plan.md](./plan.md). Board 5 of the [semantic graph](../README.md#boards). Milestone: [M6 plan](../../M6/plan.md). It is the vector sweep for [locate](../locate.md). It does not feed indexing, and it writes no edge.

Search embeds three texts. A heading line. Each paragraph and list, including the ones under a stop-list heading such as `Work` or `Do not`. Each fact board 6 stored, pointing back at its block. The model is BGE-M3, in ONNX, in the graph process. The indexes are HNSW on the search shard that already holds that row. The same id places the vector.

A neighbor is a search hit. It is not a `related` edge and not a fact. The light model in [locate](../locate.md) reads the blocks the hits name and drops the ones that only sound close. [Board 6](../../M6/plan.md#how-board-6-builds-the-graph) is indexing, a heavy model over paragraphs and lists. It does not read these indexes.

## What gets a vector

Three indexes. A hit from any of them is a block for the light model.

1. A heading line, except a heading on the [stop list](../../M6/README.md#2-dictionary--daachorse) (`Status`, `Do not`, `Test scenarios`, and the rest of that list). Those titles repeat, and a vector of the title is noise.
2. Each paragraph and each list, including the ones under a stop-list heading. A fence, a blank block, and a link-only block are skipped. This is where a meaning under `Work` is found.
3. Each fact board 6 stored. The vector points at the fact, and the fact points at its block. Fact vectors are written after the facts exist, and again when a fact’s text changes.

An unchanged text hash skips the call. A sentence is not a vector. BERT-base is not the encoder. Its `[CLS]` vector was not trained so that cosine distance means “same meaning.”

This board starts once [extraction](../extraction/plan.md) writes real heading text and [search-scale step 8](../search-scale/plan.md#8-step-query) can merge a shard read. Fact vectors wait on [board 6](../../M6/plan.md#how-board-6-builds-the-graph). It does not wait on Tantivy or the graph view. It does not feed indexing. Search reads it at step 1 of [locate](../locate.md). It writes no edge.
