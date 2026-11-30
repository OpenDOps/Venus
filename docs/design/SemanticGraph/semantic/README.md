# Semantic graph

**Status:** not started. Step-by-step: [plan.md](./plan.md). Board 6 of the [semantic graph](../README.md#boards). Milestone: [M6 plan](../../M6/plan.md). Rules: [connect.md — semantic](../connect.md#semantic--background-model).

This board is indexing. It does not run when someone asks a question.

A heavy model reads a sidecar block in full: a paragraph or a list. It does not read a heading title, and it does not read the heading’s concatenated body as one lump. From that block it extracts short facts. Each fact is one claim. The quote is a substring of that block. A fact whose quote is not in the block is dropped.

Facts from the blocks under one heading are joined to that heading. The heading is the group. It is not a fact, and it is not the end of an edge. A typed edge runs from one fact to another when the source block’s meaning defines, depends on, constrains, contradicts, or supersedes the other fact: `defines`, `depends_on`, `constrains`, `contradicts`, `supersedes`. `links_to` stays the edge for a real href. A cosine neighbor is not a fact and not an edge.

The other page appears as the facts already stored there, grouped under their heading. Per document is the default: one call sends this page’s blocks in full. The first pass and the rescan, when no facts are stored yet, send the spec as a cached prefix and still return facts of blocks. The same call may return the typed edge.

Search is the other process ([locate](../locate.md)). The index and the vectors of headings, blocks, and facts run together. A light model filters the blocks. From the blocks that remain, this graph supplies one hop of relations, and a heavy model answers from that text. The light model writes no fact and no edge.

The call is one JSON completion per dirty page, on a heavy model. A normal flush does not rescan the wiki. A full rescan runs when the edge types or the schema change, when one block’s facts have been rewritten until the drift limit, or on the nightly safety net.

This board starts after [extraction](../extraction/plan.md) has `links_to`. It does not wait on the vector experiment, and it does not read that index. The sequence is [how board 6 finds a target](../../M6/plan.md#how-board-6-finds-a-target). Questions are answered by [locate](../locate.md), not by this board. It does not wait on Tantivy or the graph view.
