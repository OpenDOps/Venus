# M5 — Semantic graph backend: SurrealDB + surrealastic

**Status:** in progress — steps 1–13 done (step 13, three graph copies, on 2026-12-04); steps 14–15 (backup and archive, split) not started. The shipped system was audited as a whole on 2026-12-04–06: [scale-audit.md](../SemanticGraph/search-scale/scale-audit.md) (C1–C3, H1–H20, M1–M33, L1–L36). Decisions D1–D19 are taken (D7 and D13 on 2026-12-13, D17–D19 on 2026-12-21) and written into [scale.md](../SemanticGraph/scale.md). The audit's fix order is the work before step 14: first C1 (a rolled-back lsn is reissued) with H3, then C2 and C3 (takeover on empty copies, a dead writer's layout). Plan slice: [venus-implementation-plan — M5](../venus-implementation-plan.md#m5--semantic-graph-backend-surrealdb--surrealastic-6-weeks).

M5 is board 1 of the [semantic graph](../SemanticGraph/README.md#boards): the [search cluster](../SemanticGraph/search-scale/README.md). It has no plan of its own. The step-by-step is that board’s.

| | |
| --- | --- |
| **Plan** | [SemanticGraph/search-scale/plan.md](../SemanticGraph/search-scale/plan.md) (`ss-cluster`) |
| **Board** | [SS.state.yaml](../SemanticGraph/search-scale/SS.state.yaml) |
| **Gate** | [Search-scale — gate](../SemanticGraph/search-scale/plan.md#gate). Step 7 hooks after `last_flushed`. [M4](../M4/README.md) is closed. |
| **Exit** | [Search-scale — exit](../SemanticGraph/search-scale/plan.md#exit) |
| **Audit** | [scale-audit.md](../SemanticGraph/search-scale/scale-audit.md): decisions on top (taken and open), issues by severity, fix order |
| **Design** | [search-scale](../SemanticGraph/search-scale/README.md), [scale.md](../SemanticGraph/scale.md), [store.md](../SemanticGraph/store.md), [semantic graph README](../SemanticGraph/README.md) |

Fixture docs only. No extractor, no LLM, no graph UI. Does not run CodeGraph or Aider on the wiki. Does not change Flush. Does not replace [M7](../venus-implementation-plan.md#m7--lease--freeze-week).

Extraction, the graph view, vectors, and the semantic model are [M6](../M6/README.md).
