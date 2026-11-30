# Locate

**Status:** primary method in the [M6 plan](../M6/plan.md), recorded 2026-11-30. Not a separate board. The chain below is not a published system.

A question or an action over the wiki is search, and it is not the pass that builds the graph. The index and the vectors run together and return blocks. A light model reads those blocks and keeps the ones that match the request. The graph adds one hop of relations. A heavy model reads the text of that set, with the kept blocks first.

Keyword lookup is one side of the first step. Glossary terms, titles, function and variable names, and the regex kinds are `exact` on `norm` and BM25. `exact` returns every page. The other side is a vector of the heading line, a vector of each paragraph and list, and a vector of each fact. A block written in other words is found there. The light model then checks that a keyword sits in the context the question needs. The note in [M6 — Asking a question](../M6/README.md#asking-a-question) is the short form of this page.

## The chain

```text
question or action
   │
   ├─ exact / BM25 ──────────► pages that hold the term, the symbol, or the UUID
   ├─ vectors, in parallel ──► heading lines, paragraphs and lists, facts
   │
   ▼
light model reads those blocks
   drops a neighbor that only sounds close
   drops a keyword that sits in the wrong context
   │
   ▼
graph, one hop from the blocks that remain
   contains, facts on the heading, fact edges, glossary
   links_to hubs stay out unless the question is about citations
   │
   ▼
heavy model
   the text of that set, kept blocks first
```

The light model reads the candidate blocks. It does not read the spec, and it writes nothing. The heavy model writes nothing.

The graph is built earlier, by a heavy model, in [board 6](../M6/plan.md#how-board-6-builds-the-graph). It is not rebuilt from the search. A block the filter dropped is still in the graph. It is only absent from this answer’s context.

A short prompt is the better attention when it holds every block the answer uses. A short prompt that dropped one of those blocks is a confident wrong answer. The heavy model answers from what it was given.

## What is already published

Each end of the chain has a paper. None of them is this chain.

| Piece | Where it is published | What it does |
|---|---|---|
| Small model picks what a large model reads | [LongLLMLingua](https://arxiv.org/abs/2310.06839) (Jiang et al., 2023) | A 7B model scores documents against the question, drops the rest, and reorders what remains so the hit is not left in the middle. GPT-3.5 then answers. On NaturalQuestions, accuracy rose by up to 21.4% with about four times fewer tokens. The prompts were around 10 thousand tokens. There is no graph. The small model deletes tokens by how surprising they are. It does not emit a file and a section. |
| A graph keeps the reader’s window small | [GraphReader](https://arxiv.org/abs/2406.14550) (Li et al., 2024) | The long text becomes nodes of atomic facts. An agent with a 4 thousand token window walks neighbors until it can answer. On their tests that walk beat GPT-4 with a 128k window, across inputs from 16k to 256k. One model walks and answers. The graph is summarized by a model from chunks. |
| A small model emits a pointer, a large model reads it | [GSR](https://arxiv.org/abs/2410.06121) (Huang et al., 2024) | A model of 220M parameters generates a path of relations. A large model reads that subgraph. The search space is a knowledge graph of entities, not the tokens of a spec. |
| Reading the whole text often beats a retrieved subset | [Long context vs. RAG](https://arxiv.org/abs/2501.01880) (Li et al., 2025) | Across 13,628 questions the full context was right on 56.3% and retrieval on 49.0%. About 10% were answered only by retrieval. The retrieved subset had often left the answering page out. |
| A prompt that holds only the answering passage is best | [Lost in the Middle](https://arxiv.org/abs/2307.03172) (Liu et al., 2023) | With 20 Wikipedia passages, GPT-3.5 scored 75.8% when the answering passage was first, 53.8% when it was in the middle, and 63.2% when it was last. The middle score was below the score with no documents (56.1%). Recall rose from about 70% at 5 passages to about 87% at 50, while the reader moved from about 58% to about 66%. |
| Meaning match inside a long prompt collapses | [NoLiMa](https://arxiv.org/abs/2502.05167) (Modarressi et al., 2025) | The question and the relevant sentence share almost no words. At 32k tokens, 11 of 13 models were at half or less of their short-context score. |
| Exact-string search holds further than meaning search | [RULER](https://arxiv.org/abs/2404.06654) (Hsieh et al., 2024) | Finding one exact string stays near perfect. Multi-hop tracing and aggregation fall as the length grows. Half the models that advertise at least 32k tokens fail a 32k threshold. |
| A graph of a million tokens helps broad questions | [GraphRAG](https://arxiv.org/abs/2404.16130) (Edge et al., 2024) | On corpora of about 1 million and 1.7 million tokens, community summaries beat vector search on comprehensiveness (72–83% win rate) and diversity (62–82%). Vector search won on directness. The questions have no gold answer. The graph is an entity graph with precomputed summaries, read inside an 8k window. |

Prefix caching, so the spec is not prefilled again for every question, is existing serving practice (vLLM prefix caching, Anthropic prompt caching, Gemini context caching).

## What this proposal adds

The index and the vectors return blocks. A light model reads those blocks, not the spec, and keeps the ones that match the request. The graph already stored under those headings, the facts and one hop of fact edges, is the context. A heavy model answers from that set.

That middle join is the proposal. LongLLMLingua has the two model sizes and no document graph. GraphReader has the graph and one model. GSR points into a knowledge graph of entities, not into a spec. The wiki graph Venus extracts is the piece those papers do not put between a vector sweep and a heavy reader.

## How small the searcher can be

The light model reads the candidate blocks, not the spec. A half-million-token window is the wrong place for it. On the same machine a smaller model fits a longer context, because the cache per token is smaller, and that length is what this design does not use for search. An 8B model such as Llama 3 is about 32 layers and 8 key-value heads, roughly 128 KB per token in 16-bit. A 70B model is about 80 layers with the same heads, roughly 320 KB per token. Sixty-four gigabytes of cache then holds about half a million tokens for the 8B model and about 200 thousand for the 70B model. A 1B–3B model goes further. The decode of a path and a heading id does not need a model trained to write long answers.

The length it still searches well does not grow with that cache. On NoLiMa, where the question and the section share almost no words:

| Model | Base, under 1k tokens | Effective length | At 32k tokens |
|---|---|---|---|
| GPT-4o | 99.3% | 8k | 69.7% |
| Llama 3.1 70B | 94.5% | 2k | 43.2% |
| Llama 3.1 8B | 76.7% | 1k | 14.2% |
| GPT-4o mini | 84.8% | under 1k | 13.7% |

Effective length is the longest context that still holds 85% of the base score. Half a million tokens is past every one of these. A small model asked to point into the whole spec by meaning mostly misses.

When the words do match, the drop is milder. On RULER, Llama 3.1 8B stays satisfactory out to 32 thousand tokens (95.5% at 4k, 87.4% at 32k) and Llama 3.1 70B out to 64 thousand. Both miss once the hit sits in the middle. Smaller models lean on the end of the context: they cite a page near the bottom of the spec, or another copy of a repeated heading.

A second hop widens the gap. If the words are in one section and the answer is the section it links to, the small model returns the first section that shares a word. The graph hop is what adds the linked page after that citation, which is why the large model sees both.

## Training the fact edges

The typed edges are a trained transformer, not another pass of Wikipedia. [REBEL](https://aclanthology.org/2021.findings-emnlp.204/) already learned to turn a sentence into a Wikidata triple. Retraining it on Wikipedia teaches those encyclopedia relations again. None of them are `defines`, `depends_on`, `constrains`, `contradicts`, or `supersedes`.

Reuse the REBEL checkpoint. It is the habit of reading a sentence and emitting a triple. Fine-tuning that checkpoint onto other relation sets gained about 1 to 7 F1 points over training from BART alone. The data for this graph is not more Wikipedia.

Open-source design docs are the better outside text. An architecture decision record writes `depends_on` and `supersedes` as a link plus a cue in the same sentence. A [corpus of 1,060 ADRs from 36 repositories](https://arxiv.org/abs/2611.21367) has 140 `depends_on` links and 69 supersession links typed that way, and 146 mentions that are only “see also”. The quote is the sentence that names the other record. Glossary pages in those repos can silver-label `defines` when the term is a heading and the definition is the following prose. `constrains` and `contradicts` are rarely marked. API references and README dumps are the wrong slice: they are symbol lists, which the tree-sitter and dictionary passes already take.

That ADR set is a first fine-tune for `depends_on` and `supersedes`. The labels that match this spec, including the two types an ADR does not mark, are the quote-checked facts from board 6. The completion reads a block and proposes a fact and an edge. The fact is kept only when the quote is a substring of that block. Those kept facts are the training set. The model marks the quote as a span in the block. A decoder that writes the quote can paraphrase it, and the quote check then drops the fact.

REBEL stays out of search. It does not take a question and name a heading. Keyword lookup and the small long-context model do that. The heavy model writes facts and edges while the graph is built. The hop after a heading is found is what reads them.

## Where it sits

Keyword and exact search stay the index for terms, symbols, and complete lists. Vectors of heading lines, blocks, and facts are the sweep for a block written in other words. The light model filters both. This chain is how M6 answers a question. Indexing is a different process: a heavy model reads blocks and writes the facts ([how board 6 builds the graph](../M6/plan.md#how-board-6-builds-the-graph)). The light model does not write those facts.

M6 still extracts the graph, draws it, and keeps the keyword index. This page is the query method those boards feed.
