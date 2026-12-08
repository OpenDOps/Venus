# Venus implementation plan

How to build the design in [venus-design.md](./venus-design.md) without taking all of AFFiNE: which packages to use, how they bind, and in what order. Stores: [datamodel](./datamodel/README.md). Dataflow: [architecture.md](./architecture.md). CRDT stack: [CRDT](./CRDT/README.md). Pin + git snapshotter: [LiveSnapshot](./LiveSnapshot/README.md). Words: [glossary.md](./glossary.md). Installed symbols (Actual imports, pins, Vite notes): [api-map.md](./api-map.md).

## Principle

Start with a **thin host** around BlockSuite. M1 proved the wire on OctoBase **keck**. **[M3.0](#m30--venus-hub-replace-keck-week)** replaces keck with a Venus-owned **hub** (apply + broadcast + persist) before git. Then catalog, snapshotter, lease, review. Do not start from the AFFiNE web app.

`SyncProvider` product kind is `venus` after M3.0 (`memory` for tests). Cloud does **not** switch to Hocuspocus or nbstore. Licensing: [licensing.md](../legal/licensing.md). v1 scope and the git/WYSIWYG rule: [v1-concerns.md](../drafts/pre-design/v1-concerns.md). Spec-driven plans: [venus-plan.md](../drafts/pre-design/venus-plan.md). Pitch: [pitch.md](../marketing/pitch.md).

**Hosted runtime:** persist is **Postgres in Docker**. Collab front is a **second Docker**: **`hub`**. Compose is `postgres` + `hub` + `web`. Do not put the front and Postgres in one container. On-device later: one hub process + local store, sync to hosted hub.

## Tool choices

### Editor — BlockSuite AFFiNE preset


| Package                              | Use                                             |
| ------------------------------------ | ----------------------------------------------- |
| `@blocksuite/affine`                 | Page editor, default `affine:*` schema, widgets |
| `@blocksuite/store`                  | `DocCollection` / workspace, Y.Doc, snapshots   |
| `@blocksuite/affine/shared/adapters` | `MarkdownAdapter`                               |
| Outline widget                       | In-page heading TOC                             |
| `affine:embed-linked-doc`            | Cross-page cards                                |
| `affine:embed-synced-doc`            | Transclusion                                    |


Host: Vite + React (or vanilla playground first). Mount `AffineEditorContainer` / current page-editor API on a `Store` from the collection.

Do **not** take `@affine/core` explorer, GraphQL, or copilot. Those pull the whole product. A thin **Venus product header** (undo/redo, current page) is host chrome in [M4](./M4/README.md), not that package.

### Live CRDT — Yjs in the browser

BlockSuite already owns a Y.Doc per page. Venus does not replace that with a second client CRDT.

### Sync and persistence — Venus hub + Postgres (after M3.0)


| Piece                 | Use                                                                                                                                                                                |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Venus hub** (M3.0)  | **Rust** WS front: y-octo apply + broadcast + persist, blob HTTP, export. **Own Docker** (`hub`). Wiki sticky on `workspace_id`. MIT/Apache. Not OctoBase. Not a Node product hub. |
| **Postgres**          | Hosted persist: Venus `crdt_*` + blobs + `dirty` / `workspace_lease`. **Own Docker** (`postgres:16`). Named volume.                                                                |
| **y-octo**            | MIT. **Required** hub merge (hydrate / apply / compact). Same update v1 as browser `yjs@13.6.32`.                                                                                  |
| **M1 (done)**         | OctoBase **keck** proved the wire. Legacy after M3.0. Plan: [M1](./M1/README.md)                                                                                                    |
| **On device (later)** | Native hub + SQLite + **WebView BlockSuite**. No Rust in the editor. Sync to hosted hub.                                                                                           |


Binding (M3.0+):

```text
BlockSuite Store (Y.Doc)
        │  Yjs update binary
        ▼
Venus hub      (Compose `hub`)  WS + blob HTTP
        │  DATABASE_URL
        ▼
Postgres       (Compose `postgres`)  crdt_* + blobs
```

Client: `yjs` + `y-protocols` + subprotocol `AFFiNE` (`VenusHubProvider`; M1 shipped this as `OctoBaseKeckProvider`). Do not invent a new CRDT. Do not use nbstore.

M1: keck in Docker. **M3.0 replaces that process** with the hub; same seam. Venus snapshotter reads export / replica, then pin. Dirty: SQL trigger on hub persist ([M3.0 HA](./M3.0/high-availability.md)). [CRDT — seam](./CRDT/README.md#seam).

**M1 implemented OctoBase keck** (not stock `y-websocket`). **M3.0 implements the Venus hub** (not Hocuspocus, not nbstore).

### Git — libgit2 or `simple-git`, one repo on disk

The wiki root is a real git repository. Venus is the only writer of published commits (users do not `git push` into the live tree in v1). Later: allow PRs from clones as “attach a commit” (import a patch as a review commit).

Product convert worker is **Rust**: y-octo hydrates the pin, **git2** commits. Dialect **oracle** is M2 `from-doc.js` (Node CLI from the sidecar). [M3 `step-rust-adapter`](./M3/plan.md#3-step-rust-adapter) may ship an in-process Rust `fromDoc` **only** if markdown (and sidecar ranges) are byte-identical to that oracle; both variants are timed on a large pin. Do not ship convert inside the hub. Node `simple-git` is recon-only.

### Folder tree — Venus catalog, not a third-party TOC


| Need             | Tool                                                    |
| ---------------- | ------------------------------------------------------- |
| In-page headings | BlockSuite outline widget                               |
| Wiki folders     | Venus catalog space on the hub (Y.Doc) + a thin tree UI |
| Files on disk    | git working tree                                        |


Do not use a docs-framework TOC (Docusaurus, VitePress) as the live tree. Those assume a static build. Do not use AFFiNE’s explorer.

Tree UI: **`@headless-tree/react`** as a **view** over the catalog Y.Doc ([CRDT tree](./components/frontend/crdt-tree/)). Data comes only from that CRDT. Drop = catalog reparent. Do not use AFFiNE’s explorer or a docs-framework TOC.

### Product header — Venus chrome, with the folder tree

BlockSuite’s **page** widgets are in-page only: slash menu, selection format toolbar, drag-handle, heading outline. Desktop has **no** persistent undo/redo bar. AFFiNE puts those buttons in `@affine/core`’s header. Venus does not take that shell.

When the wiki tree appears ([M4](./M4/README.md)), the host already needs a **layout chrome** (tree left, editor center, outline right). Put a **thin product header** on that same slice:


| In the header | How                                                                                                                                                    |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Undo / Redo   | `store.undo()` / `store.redo()`; **subscribe** to `store.history.canUndo$` / `canRedo$` (Preact signals). Do not poll `canUndo`. Same stack as ⌘Z / Ctrl+Z. |
| Current page  | Catalog **`name`** of the open doc (`venus-page-title`). Not `gitPath`, not affine page title. |


Do **not** build a history timeline. `store.history.undoManager` is a Yjs transaction stack, not labeled “typed hello” / “inserted list.” AFFiNE does not ship that panel either.

Do **not** copy AFFiNE explorer, copilot, or GraphQL. Header is a few host controls on the open `Store`, next to the tree.

Until M4, M0–M3 stay keyboard undo and BlockSuite widgets only.

### Markdown editor (lease holder only)

CodeMirror 6. Private buffer. Not Yjs. Parse/apply through `MarkdownAdapter` + block-id map.

### Review overlay

Custom UI on BlockSuite pages that are **review spaces**, not the published `Store`:

- **After** — commit After CRDT on the hub (how it will look). Editable; later edits are the **next** comment-commit ([datamodel](./datamodel/crdt.md#commit-before-and-after)).
- **Before** — parent/`T0` CRDT (readonly space) with a **right-rail** of comments (Google Docs / Jira).
- **Diff** — hunk overlay on those two docs.

Do not put hunks or threads in the published block schema. Hunk cards may sit in the rail or beside Diff.

### Identity (v1)

Single-workspace local users: display name + id in a config file or hub awareness. Lease `holder` is that id.

**Leftover — authorization module (separately designed).** Who may open a `workspace_id`, apply Yjs, GET export, or POST/DELETE blobs is **not** in this milestone list and **not** the hub merge buffer. Do not bolt tokens onto `handle_socket`. Do not fold OIDC / sessions / ACLs into [M3.0](#m30--venus-hub-replace-keck-week). Write a design (and plan) when that work starts. Until then, Compose `hub:28710` is a local/trusted-network write surface. Awareness display names are not authorization.

## Bindings (the actual glue)

### 1. Collection ↔ hub workspace

```text
DocCollection.id        = hub workspace_id
collection.createDoc()  = create space / room with random space_id (mint once)
doc.spaceDoc / Y.Doc    = Space CRDT
collection.blobSync     = hub blob store
```

Create spaces **once**, then sync. Never create the same `space_id` independently on two devices.

### 2. Page ↔ git path

```text
catalog.node.docId  →  hub space / docId
catalog.node.gitPath → wiki/spec/crdt/lease.md
```

On accept (comment-commit) or snapshot flush ([LiveSnapshot](./LiveSnapshot/README.md)):

1. **Pin** dirty docs (Yjs update v1 + catalog) into Venus memory. Live CRDT is not paused.
2. `MarkdownAdapter.fromDoc` **on the pin** + write block-id sidecar (frontmatter or `wiki/.venus/ids/<docId>.json`).
3. Write `wiki/<gitPath>`.
4. `git add` / `git mv` if `gitPath` changed since last commit.
5. `git commit` — **autocomment** for WYSIWYG snapshots; **required review message** for markdown accept.

Sidecar (recommended) rather than HTML comments in the body:

```json
{
  "docId": "8f3a…",
  "clock": "<state-vector-or-snapshot-id>",
  "blocks": [
    { "id": "b1", "start": 0, "end": 12 }
  ]
}
```

Ranges are rebuilt on every export. Ids are stable.

### 3. Markdown ↔ block tree

Always through BlockSuite, never a hand-rolled mdast → CRDT.

**Export (`T0` or published):**

```ts
const transformer = store.getTransformer([
  titleMiddleware(collection.meta.docMetas),
  docLinkBaseURLMiddleware(collection.id),
  embedSyncedDocMiddleware('content'),
]);
const adapter = new MarkdownAdapter(transformer, store.provider);
const { file } = await adapter.fromDoc(store);
```

**Import (proposal → hunks → ops):**

Do **not** `toDocSnapshot` the whole buffer and treat that tree as the diff. Diff **markdown vs `markdown_T0`**, attribute with the frozen sidecar, then parse **hunk slices** only. [MDGate apply](./MDGate/apply.md).

```ts
// hunks = attribute(diff(markdown_T0, proposed), sidecar_T0)
// for each hunk: adapter on hunk.new / hunk.old (scratch), not the whole file
// apply: addBlock / deleteBlock / updateBlock / move — not replace the Y.Doc
```

Never `Y.applyUpdate` a freshly parsed doc over the live doc. That drops ids and concurrent (or post-lease) identity. Diff by id, emit BlockSuite ops.

### Markdown adapter gate (build this, do not debate it)

Yjs merging a block tree is already BlockSuite’s job. Venus’s share promise is **git markdown an agent can edit**. That lives or dies in `MarkdownAdapter` plus the sidecar, not in CRDT math. This is **implementation work**, not an open product hole. The design lives in **[MDGate](./MDGate/README.md)** (`fromDoc` + [apply](./MDGate/apply.md)). This section is the accept bar the design must meet.

If we skip it:

- Round-trip changes wording or structure the user never touched → fake hunks, agents “fix” noise.
- Block ids do not survive export/parse → diffs by “paragraph 3,” lease apply corrupts the tree.
- Unknown blocks (colors, some embeds) get dropped or rewritten → git is not a faithful snapshot.
- Links without `venus:doc:…` resolution → clone looks fine, apply breaks embeds.

OctoBase AGPL is a **distribution** constraint for **M1 keck** ([licensing.md](../legal/licensing.md)), not adapter correctness. **M3.0** removes keck from the product path. Neither keck nor the hub makes markdown round-trip correct.

**Fixture suite (M2 exit, before M8):** not a demo.

1. **Stable subset.** For the round-trippable types Venus documents (paragraph, heading, list, code, links, linked-doc in the stable markdown form), `fromDoc → toDoc → fromDoc` is byte-stable modulo listed whitespace rules.
2. **Sidecar ids.** Every exported block has a stable id in the Venus map (not user-visible syntax). Parse diffs **by id**. Re-export keeps the same ids if the writer did not delete the block.
3. **Opaque blocks.** Anything the adapter cannot name is exported as opaque (HTML comment / raw block). A markdown commit that does not touch that region **must not** rewrite it. Apply is a no-op for those ids.
4. **Loss documented.** Marks/colors/embeds that never round-trip. Agents are told that subset is WYSIWYG-only.
5. **One exporter.** Flush, lease `T0`, and snapshot commits share the same export path as review `old` slices.

Until that suite is green: no alternatives/stacks; do not tell agents “edit the `.md` in git and it will apply.” v1 agent path is lease → private buffer → hunks → accept (still through the adapter). Clone-and-PR import is later.

**Order:** after BlockSuite mounts and syncs, **[MDGate](./MDGate/README.md)** (including [subset](./MDGate/subset.md) / [fixtures](./MDGate/fixtures.md)), then **adapter + sidecar + snapshot writer**, not the review DAG. Apply is [apply.md](./MDGate/apply.md) (markdown vs `T0` → hunks → ops) before M8. Review UI without a faithful exporter produces commented diffs of adapter jitter.

### 4. Linked docs

Insert `affine:embed-linked-doc` with `pageId = docId`.  
**Git** stores `[catalog name](posix-relative gitPath)` plus `<!-- venus:doc:<docId> -->`. Post-process **replaces** the M2 adapter URL `./workspace/<ws>/<pageId>` — that path is not a file in the clone. Identity is the comment (and the live `pageId`); the href is that commit’s folders.

Resolve on import: `venus:doc:` first → catalog `docId`; path second (LLM / missing comment). Recreating the card from markdown is M8 apply, not adapter `toDoc`. The M6 docs import is a fresh `toDoc` of whole files into new spaces, not apply.

### 5. Lease ↔ freeze

```text
acquire(docId, holder)
  → hub: GET …/export (or state vector); pin as T0
  → write Lease on review space
  → awareness: { docId, frozen: true, holder }
  → clients: store.readonly = true (or editor readonly extension)
```

Heartbeat on the lease. Steal requires confirm. See [lease-freeze-rationale.md](./lease-freeze-rationale.md).

Review session space: `venus:review:<docId>` (lease, threads, hunk **values**). Each commit also has **Before** and **After** hub spaces (BlockSuite Y.Docs, same block ids as `T0`). Comments are a Y.Array (sequence CRDT). Hunk bodies are Y.Map last-writer values on the session space, not on After.

### 6. Git history ↔ revert

```text
git log -- wiki/<path>
  → pick sha
  → read markdown at sha as markdown_prop
  → current pin is T0 (md + sidecar)
  → [apply.md](./MDGate/apply.md): diff files, hunks, review vs T0
  → accept applies ops + new git commit
```

Optional exact restore: save `y-octo` snapshot bytes at `.venus/snapshots/<docId>/<sha>.bin` on each published commit. Revert can load that blob into a scratch doc and still apply via id-diff, or replace if the user wants byte-identical CRDT (rare).

## Milestone plan

Spine (do in order). Parallel AB1–AB5 are not this list: [agentic-binding](./Agents/agentic-binding.md).

| # | Milestone | Status |
|---|---|---|
| M0 | [Empty host](#m0--empty-host-days) | done 2026-08-29 |
| M1 | [OctoBase loop](#m1--octobase-loop-week) | done 2026-08-30 |
| M2 | [Markdown projection](#m2--markdown-projection-week) | done 2026-08-30 |
| M3.0 | [Venus hub](#m30--venus-hub-replace-keck-week) | done 2026-09-13 |
| M3 | [Git snapshotter](#m3--git-snapshotter-week) | done 2026-09-14 |
| M4 | [Folder tree + links + product header](#m4--folder-tree--links--product-header-12-weeks) | done (close-out 2026-10-08) |
| M5 | [Semantic graph backend (SurrealDB + surrealastic)](#m5--semantic-graph-backend-surrealdb--surrealastic-6-weeks) | in progress (steps 1–13 done 2026-12-04; whole-system audit 2026-12-04–06 with decisions taken and written into scale.md; the audit's fix order runs before step 14) |
| M6 | [Semantic graph: extraction, view, vectors, model edges](#m6--semantic-graph-extraction-view-vectors-model-edges-7-weeks) | not started |
| M7 | [Lease + freeze](#m7--lease--freeze-week) | not started |
| M8 | [Comment-commit](#m8--comment-commit-markdown-only-2-weeks) | not started |
| M9 | [Threads, alternatives, stacks](#m9--threads-alternatives-stacks-2-weeks) | not started |
| M10 | [Revert + agent loop](#m10--revert--agent-loop-week) | not started |

M5 and M6 were inserted on 2026-10-07. Lease, comment-commit, threads, and revert were M5–M8 before that. Older links to `#m5--lease--freeze-week` and the other old anchors still land on the renamed sections.

### M0 — Empty host (days)

**Status:** done (2026-08-29). Step-by-step: [M0/plan.md](./M0/plan.md). Board: [M0/M0.state.yaml](./M0/M0.state.yaml).

- Vite app, one `DocCollection`, one page, BlockSuite page editor.
- No sync. Prove editor + outline widget.

### M1 — OctoBase loop (week)

**Status:** done (2026-08-30). Step-by-step: [M1/plan.md](./M1/plan.md). Board: [M1/M1.state.yaml](./M1/M1.state.yaml).

- **Postgres** in Docker (`postgres:16`). **OctoBase keck** in a **second** Docker (`octobase`, `DATABASE_URL` → Postgres). Browser talks Yjs over WebSocket (`AFFiNE` subprotocol) to keck only.
- Thin JS client `OctoBaseKeckProvider` behind `SyncProvider`. Not stock `y-websocket` in this milestone.
- Two browser tabs edit the same page.
- Blobs: one image upload (bytes in Postgres via keck HTTP).
- **Doc export:** Venus can `ExportDoc` (gRPC) the current Y.Doc (not markdown, not `T0`). GET `/export` is advertisement JSON.

**Exit:** refresh / second client sees the same page.

### M2 — Markdown projection (week)

**Status:** done (2026-08-30). Step-by-step: [M2/plan.md](./M2/plan.md). Board: [M2/M2.state.yaml](./M2/M2.state.yaml). Contract: [MDGate](./MDGate/README.md) ([subset](./MDGate/subset.md), [fixtures](./MDGate/fixtures.md), [live-pane](./MDGate/live-pane.md)). Stores: [datamodel](./datamodel/README.md) — markdown is a **RAM projection**; Postgres stays Yjs; git sidecar is M3. Hang the pane on [architecture.md](./architecture.md#markdown-projection-add-here-before-coding-m2). Fixture accept bar: [adapter gate](#markdown-adapter-gate-build-this-do-not-debate-it).

- Read-only markdown pane: `MarkdownAdapter.fromDoc` on the **synced Store** ([live-pane.md](./MDGate/live-pane.md) single-flight loop in [M2 `step-loop`](./M2/plan.md#6-step-loop): in-place RAM splice or full export). **highlight.js** paints that string as source (not CodeMirror, not a rendered preview). Not keck `GET …/export`. Git pin is still full `fromDoc` on a pin.
- Block-id sidecar in **RAM** (and test goldens). No `wiki/.venus/ids/`, no Postgres markdown.
- **Export fixture suite** (`rt-*`, `side-*`, `incr-*`, opaque, loss, `one-exporter`, `e2e-pane`). **Apply rows (`ap-*`) are M8.**
- No git, lease, CodeMirror, or editable markdown.

**Exit:** [fixtures.md](./MDGate/fixtures.md) **export** rows green; WYSIWYG and markdown stay aligned on one client; pane is replaceable (no caret); one shared exporter.

### M3.0 — Venus hub (replace keck) (week)

**Status:** done (2026-09-13). Step-by-step: [M3.0/plan.md](./M3.0/plan.md). Board: [M3.0/M3.0.state.yaml](./M3.0/M3.0.state.yaml). Crate notes: [hub](./components/backend/hub/). Live CRDT HA: [M3.0/high-availability.md](./M3.0/high-availability.md).

Replace OctoBase **keck** with a Venus-owned **Rust + y-octo merge buffer**: apply Yjs, broadcast, persist ~1s to Venus Postgres tables (`crdt_snapshot` / `crdt_update` / `blob`). Same `AFFiNE` + `y-protocols` wire so M1 e2e stay green. One live owner per `workspace_id` (**wiki sticky** / lease — not cookie, not `doc_id`). Dirty SQL trigger on persist (no `jobs` yet). No JWST Block REST, no convert/`toDoc`/git in the hub, no Node product hub, no nbstore.

**Exit:** Compose **`postgres` + `hub` + `web`** (no `octobase`). Refresh / second tab / image / export work. Lease refuses a second owner. `dirty` upserts. Product collab is not AGPL keck.

Do not start M3 `wiki/` until this milestone is **done**. Hub HPA, stateless gateways, and drain-then-claim are a **later devops track**, not this exit: [hub-fleet.md](../devops/hub-fleet.md). **Auth is a leftover** ([Identity](#identity-v1)): separately designed; hub routes stay open.

### M3 — Git snapshotter (week)

**Status:** done (2026-09-14). Step-by-step: [M3/plan.md](./M3/plan.md). Board: [M3/M3.state.yaml](./M3/M3.state.yaml). **Gate was:** [M3.0](./M3.0/README.md) **closed** and [LiveSnapshot/high-availability.md](./LiveSnapshot/high-availability.md) **Acceptance** accepted 2026-09-13 (snapshotter beside the **hub**; 2026-08-31 “OctoBase stays” is superseded).

Design: [LiveSnapshot](./LiveSnapshot/README.md) (pin copy, then convert; do not stall live CRDT). M3 **implements** the [HA snapshotter](./LiveSnapshot/high-availability.md): `dirty_wiki` → `jobs` → SKIP LOCKED consumers → MVCC cut. Load is one wiki / one page. **Rust worker** hydrates the pin with y-octo, then converts with the M2 dialect ([M3](./M3/plan.md): JS CLI oracle, Rust `fromDoc`). Do not `fromDoc` the live Store for git. Slice `toDoc` for apply is the same worker (M8), not the hub.

Must not invert HA: dirty is clocks not keystrokes; one job per wiki; cut then convert (cut released before `fromDoc`); not in the hub; not markdown in Postgres; not `fromDoc` every keystroke; not per-block commits.

Parallel track (not this exit): after the commit, [LifeIndexing](./Agents/LifeIndexing.md) (**AB1**, [agentic-binding](./Agents/agentic-binding.md)) may gist/tag/graph dirty pages at that SHA. The graph design is [SemanticGraph](./SemanticGraph/README.md). [M5](#m5--semantic-graph-backend-surrealdb--surrealastic-6-weeks) builds its store and [M6](#m6--semantic-graph-extraction-view-vectors-model-edges-7-weeks) its extractors, view, vectors, and model edges. Do not put an LLM on convert or `last_flushed`. Snapshot git message stays autocomment. Bound chat (**AB2**) starts only after AB1 (**ask-only**; the agent does not write the wiki). Chat-edit (**AB3**) starts only after **M7–M8 checkout**, not when AB2 ships. History/why pack (**AB4**) starts only after **M8** comment-commits, not when AB1 ships; do not treat snapshot autocomment as why. **AB5** (code analyzer on the **product** git, two remotes; **select** CodeGraph CLI / Aider / both) is [code-bind](./Agents/code-bind.md) — not M3, not every wiki request.

- First snapshot: sidecar **autoinits** `wiki/` (git2 init + catalog dirs) if missing; product git ignores it. No origin in M3.
- Catalog v0: one folder, one doc, fixed path.
- Dirty set: only docs whose clock moved since last git (M3: the one page).
- Idle and/or “Flush”: observer writes `jobs`; a worker **claims**, **MVCC**-pins dirty Yjs bytes, **then** `fromDoc` + sidecar, **one** git commit, **autocomment** (`snapshot: <title>`). No typed why. Convert the pin, not the live `Store`.
- Rust `fromDoc` only if [step-rust-adapter](./M3/plan.md#3-step-rust-adapter) markdown is **byte-identical** to the JS CLI; both timed on a large pin ([convert-bench](./M3/convert-bench.md)).
- UI: `git log` for that file (show autocomment vs later comment-commits).

**Exit:** clone `wiki/` elsewhere and read the page as markdown; casual WYSIWYG did not require a review comment; typing during flush still syncs between tabs.

### M4 — Folder tree + links + product header (1–2 weeks)

**Status:** done (2026-10-08). Steps 1–8 are done. [step-verify](./M4/plan.md#9-step-verify) automated close-out passed (`pnpm test:e2e:m4`, `pnpm wiki:verify` ok). Step-by-step: [M4/plan.md](./M4/plan.md). Board: [M4/M4.state.yaml](./M4/M4.state.yaml). **Gate:** [M3](./M3/README.md) **closed**.

- Catalog CRDT: folders, reorder, rename, `gitPath`.
- Tree UI; drop to reparent (live CRDT).
- **Product header** on the same chrome: Undo / Redo on the open page’s `Store`; show the current page name. Not `@affine/core`. Not a history list.
- Layout: header top; folder tree left; page editor; in-page outline stays the heading TOC (not a second wiki tree).
- Publish includes `git mv`.
- `affine:embed-linked-doc` + markdown link round-trip (`docId` + path). Flush **reverse index** `.venus/links.json` so rename/move `fromDoc`s index hits, not every page ([M4 step 7](./M4/plan.md#7-step-links)).
- **Wire A:** N sockets on one hub Room; `?doc=<sql uuid>` on `/collaboration/:workspace_id`; bare path = home. Last step: **SharedWorker** in front of those sockets when `typeof SharedWorker === 'function'` (fallback: per-tab). Not a Service Worker. Not multiplexed frames.

**Exit:** two pages, one link, move a page to another folder, git tree matches, link still resolves, Flush used `.venus/links.json` (not `fromDoc` of every page). Header undo/redo matches keyboard undo on the open page.

**After M4 (not this exit):** record the workspace’s **wiki remote + product remote@branch** (separate histories; submodules lean). Do **not** delay M7 for the analyzer. **Before AB5:** select CodeGraph CLI, Aider, or both ([code-bind — select](./Agents/code-bind.md#select-codegraph-cli-or-aider-or-both)). Design: [code-bind](./Agents/code-bind.md). AB5 / runner review: [agentic-binding — AB5](./Agents/agentic-binding.md#ab5--code-bind--aider), [product-plan](../product/product-plan.md#workspace-and-aider).

### M5 — Semantic graph backend: SurrealDB + surrealastic (6 weeks)

**Status:** in progress — steps 1–13 done (step 13, three graph copies, 2026-12-04); steps 14–15 (backup and archive, split) not started. The shipped system was audited as a whole on 2026-12-04–06 ([scale-audit.md](./SemanticGraph/search-scale/scale-audit.md), 69 open issues); decisions D1–D6, D8–D12, and D14–D16 are taken and written into [scale.md](./SemanticGraph/scale.md), D7 and D13 are open, and the audit's fix order runs before step 14. Milestone: [M5/README.md](./M5/README.md). Step-by-step: board 1 of the semantic graph, [search-scale/plan.md](./SemanticGraph/search-scale/plan.md). Board: [SS.state.yaml](./SemanticGraph/search-scale/SS.state.yaml). Design: [SemanticGraph](./SemanticGraph/README.md), [store.md](./SemanticGraph/store.md), [scale.md](./SemanticGraph/scale.md), [search-scale](./SemanticGraph/search-scale/README.md). **Gate:** [search-scale — gate](./SemanticGraph/search-scale/plan.md#gate). [M4](./M4/README.md) is closed.

The storage backend the wiki graph and word search run on. No extractor yet: fixture docs only.

- SurrealDB `v2.7.0`, stock `surreal start rocksdb:…`, Compose profile `graph`. Graph processes hold namespace `graph` (pages, headings, mentions, `RELATE` edges, model binds, no full-text index). Search processes hold namespace `search` only (BM25 projection of heading and mention text). `crates/venus-graph` is the worker; not the hub, not the pin cut.
- **Surrealastic** (`crates/surrealastic`, no Venus types): replication (Postgres lease + `fence`, contiguous `lsn`, per-copy `_repl_log` in the same transaction as the data, fan-out with ack, catch-up, snapshot, takeover, divergence, retention) and layout (commit set = the wiki graph, items on `key % shard_count`, queued apply, refill from the commit set, split by doubling).
- Venus writes once per job (`layout.write`): graph body plus one search item per doc, `key = hkey`. A lagging shard never fails or retries the job.
- Router: map cache, two random choices, hedge after p95, failover, `min_lsn`, `@@` merge across shards, hydrate from the graph, `unverified` when the graph does not answer.
- Monitor, node states, health; third search node and replacement; three graph copies acked on two; nightly export, log archive, point-in-time restore; online split.
- `graph_jobs` (not flush `jobs`) is upserted after `last_flushed`; a down cluster never fails a flush.

**Exit:** the [search-scale exit](./SemanticGraph/search-scale/plan.md#exit): losing one search copy or one graph copy loses no acked write and stops neither writes nor reads; a wiped copy comes back by snapshot plus catch-up; `@@` merges every shard and never runs on a graph node; the fixture wiki splits 2 → 4 under load; M1–M4 tests stay green.

Does not run CodeGraph or Aider on the wiki. Does not change Flush. Does not replace M7.

<a id="m6--venus-docs-in-the-wiki-indexed-23-weeks"></a>

### M6 — Semantic graph: extraction, view, vectors, model edges (7 weeks)

**Status:** not started. Milestone: [M6/README.md](./M6/README.md) (passes, tools, measured doc counts, exit). Plan: [M6/plan.md](./M6/plan.md) (board order, steps, gate). Two processes. Indexing is [board 6](./SemanticGraph/semantic/plan.md): a heavy model reads blocks and writes facts. Search is [locate](./SemanticGraph/locate.md): the index and vectors of headings, blocks, and facts run together, a light model filters the blocks, the graph adds one hop, and a heavy model reads that context. Boards 2, 3, and 6 of the [semantic graph](./SemanticGraph/README.md#boards): [extraction](./SemanticGraph/extraction/plan.md), [graph-view](./SemanticGraph/graph-view/plan.md), [semantic](./SemanticGraph/semantic/plan.md). Board 5, [vectors](./SemanticGraph/vectors/plan.md), is that sweep and does not feed indexing. Pass rules: [extract.md](./SemanticGraph/extract.md), [connect.md](./SemanticGraph/connect.md), [LifeIndexing](./Agents/LifeIndexing.md) (AB1 contract). **Gate:** [M4](./M4/README.md) closed and M5 step 7 done ([plan — gate](./M6/plan.md#gate)). The vector sweep also needs M5 step 8, which is done.

No CodeGraph and no Aider on the wiki: they analyze the product git at `productSha` for AB5 ([code-bind](./Agents/code-bind.md)). Wiki code fences get tree-sitter only.

Build the wiki graph on the M5 cluster, and prove it on the product’s own documentation.

**Upload.** Venus’s own `docs/` (design, product, marketing, devops, scenarios) becomes one wiki workspace, written by Venus, not copied into `wiki/` by hand:

- Catalog folders mirror the `docs/` directories. One catalog page per `.md`, name from its first `#` heading, `gitPath` = its relative path.
- Each file enters through `MarkdownAdapter` `toDoc` into a new space (same adapter as [MDGate](./MDGate/README.md)). Relative links between those files become `affine:embed-linked-doc` / `venus:doc:` links; links that do not resolve stay plain and are reported.
- One Flush writes `wiki/` and `.venus/ids/` through the M3 snapshotter. The import is rerunnable: an unchanged file does not make a new page or a git change.

**Index.** `graph_jobs` from that Flush runs the [semantic graph pipeline](./SemanticGraph/README.md#pipeline) on the committed SHA. One `layout.write` per doc.

| Index | Built from | Stored |
|---|---|---|
| Titles and headings | Catalog name, page title, heading tree | Graph `page` / `heading`; title and heading text on the search shards |
| Cross-document links | `venus:doc:` and markdown links ([connect — direct](./SemanticGraph/connect.md#direct--no-model)) | Graph `links_to`, page and heading level. Unresolved targets stored as unresolved, not guessed |
| Folder structure | Catalog parent chain | Graph `contains` edges folder → page; `git_path` on the page |
| Glossary, titles, headings, keywords | **`daachorse`** (double-array Aho–Corasick, leftmost-longest) over prose and inline code; glossary from `glossary.md` | Graph `mention` kinds `term`, `title`, `heading`; `page.keywords` (top 10 by count × idf). Title and heading hits are candidates, not links |
| Code snippets | **tree-sitter** on fenced code only (bash, YAML, SQL, JSON, TypeScript/TSX, Rust) ([extract](./SemanticGraph/extract.md)) | Graph symbol mentions on the heading that holds the fence |
| Email, UUID, phone, hashes, endpoints | **`regex`**, conservative patterns | Graph `mention` with a normalized `norm`; pages meet through it, not through an edge |
| People and organizations (optional) | **`tokenizers`** + a BERT-class NER model in **ONNX** via `ort`; off by default, off on the Venus docs | Graph `mention` kinds `person`, `org` |
| Full-text search | Title, heading body, keywords, mention text | Search shards, BM25 `@@` |
| Vector embeddings | Heading lines, paragraphs and lists, and facts (BGE-M3, ONNX via `ort`) | Search namespace, three HNSW indexes beside the BM25 rows. Step 1 of search, in parallel with the index. A neighbor is not an edge |
| Model edges | One JSON completion per dirty page on a heavy model, after the graph job ([connect — semantic](./SemanticGraph/connect.md#semantic--background-model)). Indexing only. The model reads each paragraph and list in full, extracts short facts, and joins them to the heading that contains the block. An edge runs from fact to fact. Search does not write these rows | Graph `fact` rows, and `defines`, `depends_on`, `constrains`, `contradicts`, `supersedes` between facts. The quote is a substring of the source block |

- Query API (`venus_graph::search`, `venus_graph::exact`): title lookup, `@@`, `exact`, and neighbors of headings, blocks, and facts, all hydrated from the graph; outbound and inbound links of a page; the folder path of a page; pages that name a code symbol. A question goes through [locate](./SemanticGraph/locate.md): the index and the vectors run together, a light model filters the blocks, and the graph under the blocks that remain is the context.
- Graph view: Sigma.js on WebGL draws pages, headings, `contains`, `same_page`, and `links_to`; ForceAtlas2 in a worker.
- Re-index of an unchanged heading churns no edge, no vector, and no model call.

**Exit:** the Venus docs are browsable in the tree and readable in a `wiki/` clone. For a fixed list of questions about this repo (for example “where is the lease fence checked”, “which pages link to `scale.md`”, “which pages mention `layout.write`”, “what is a pin”), title and full-text search put the right page in the top 5, and the small model names that file and heading. The vector experiment’s own top 5 is recorded when it has run, and a miss there does not fail the milestone. Every cross-doc link in `docs/` is an edge or a reported unresolved target. Every glossary term has a definition site and its mentions. `exact` on a UUID returns every page that holds it. The graph view draws the Venus docs graph. Every stored fact carries a quote that is an exact substring of its block, and every model edge runs from fact to fact. Killing SurrealDB or the model does not fail a Flush. Each board’s own exit is met.

Not this exit: CodeGraph or Aider on the wiki, NER on the Venus docs workspace, the optional [Tantivy](./SemanticGraph/tantivy/plan.md) board, and bound chat (AB2), which reads this index later.

<a id="m5--lease--freeze-week"></a>

### M7 — Lease + freeze (week)

**Status:** not started. Plan lives in this file until a dedicated `M7/` board exists.

- Acquire / heartbeat / release.
- Editor readonly + banner while leased.
- Holder opens CodeMirror on the `T0` export.
- No apply yet: cancel drops the buffer.

**Exit:** second user cannot type in WYSIWYG during the lease; they see who holds it.

<a id="m6--comment-commit-markdown-only-2-weeks"></a>

### M8 — Comment-commit (markdown only) (2 weeks)

**Status:** not started. Plan lives in this file until a dedicated `M8/` board exists. Design: [MDGate apply](./MDGate/apply.md) (markdown vs `T0` + sidecar → hunks; not whole-file `toDoc`).

- Diff `markdown_T0` vs buffer; attribute with frozen sidecar → hunks. Overlay on **Before** WYSIWYG (Cursor-style).
- Submit **requires** a comment + optional selection pin on **Before** (right rail).
- Review UI: **After / Before / Diff** on those hub docs; Before has pinned comments (Google Docs / Jira). After is persisted, not a scratch Store.
- Accept → BlockSuite ops by hunk `blockId` (sequence order) → git comment-commit → archive After/Before → release.
- WYSIWYG must still only produce snapshot+autocomment (no comment-commit from typing).

**Exit:** a human markdown edit becomes a git commit with a real why and a visible After/Before; WYSIWYG snapshots stay autocommented.

Parallel (**AB4**, not this exit): [history/why pack](./Agents/agentic-binding.md#ab4--history--why-pack) may start **after this** — real comment-commit whys exist. Do not start AB4 because AB1 exists. Spatial AB1 is not pain 7.

<a id="m7--threads-alternatives-stacks-2-weeks"></a>

### M9 — Threads, alternatives, stacks (2 weeks)

**Status:** not started. Plan lives in this file until a dedicated `M9/` board exists.

- Pin-only comment (no hunks) on **Before** (published or `T0`), right rail.
- Replies.
- Attach a later commit to that thread (needs lease).
- Alternative commits (same base) and `parentCommitId` stacks.
- Agent is just another holder: same API (`acquire`, `putHunks`, `comment`).

**Exit:** two competing proposals on one pin; accept one; the other is superseded.

<a id="m8--revert--agent-loop-week"></a>

### M10 — Revert + agent loop (week+)

**Status:** not started. Plan lives in this file until a dedicated `M10/` board exists.

- Revert from git sha as a review commit.
- Regenerate: comment on a hunk → holder replaces that commit’s hunks.
- Optional snapshot blobs in `.venus/snapshots/`.

**Exit:** revert a page to last Tuesday through the same review UI.

## v1 dogfood — document the product

v1 of this plan does **not** need the runner or MCP to be useful. It needs to be the place **this product is documented** — for PMs, other managers, high-level software engineers, and CTOs who will never open Cursor, and for implementers who clone git.

**Audience split (force this):** that audience lives in Venus (tree, WYSIWYG, later accept). Implementers live against **accepted wiki git** (Cursor optional). If documenting Venus requires an IDE, v1 has failed the flow.

### Minimum useful (after M4)

Ship M2 → **M3.0** → M3 → M4, then **author the product in the wiki**, not only in `docs/` as a side tree.


| Need                                                   | Milestone                         |
| ------------------------------------------------------ | --------------------------------- |
| Honest markdown on disk                                | M2 adapter gate + M3 snapshot git |
| Folders PMs can navigate (spec, design, product, aims) | M4 catalog + tree + header        |
| Casual writing without a review ceremony               | WYSIWYG → snapshot + autocomment  |
| Programmers read the same pages                        | `git clone` / pull of `wiki/`     |


**Exit for dogfood:** a manager can create and edit pages in the tree; a second browser sees them; a clone of `wiki/` is readable markdown. Venus’s own pitch, product plan, and design notes can live (or be mounted) as wiki pages. `docs/` in this git may still be the engineering notebook until that move; the **product** docs that managers own must have a wiki home.

Do not wait for M9–M10. Do not wait for Hugo. Clone + live wiki is v1 documentation.

### Meaning-accept (after M8)

When a spec page **changes intention**, v1 must use comment-commit: After / Before / Diff + required human-language why. That is the PM review cycle (CodeSpeak-shaped, on spec). Casual typos stay snapshots.

**Exit:** a manager can accept (or reject) a spec change without opening Cursor or reading a chat. Git log on that file has a real why.

### Not in v1 dogfood

Runner, two-agent DoD, MCP, Hugo, alternatives/stacks, **analyzer review**. Identity can stay display name + id ([Identity (v1)](#identity-v1)); the **authorization module** is a leftover (separately designed), not dogfood. Named people (not `user1`) so a PM can see who holds a lease. After M4 you **may** record product remote + branch; you do not run Aider or CodeGraph in dogfood.

Header in M4 should already show **current page**. As soon as M7 exists, show **who holds the lease**. That is manager chrome, not programmer chrome.

## Suggested repo layout

```text
Venus/
  docker-compose.yml        # postgres + hub + web (M1: octobase)
  deploy/hub/               # Dockerfile: Venus merge buffer
  deploy/octobase/          # M1 keck image (legacy after M3.0)
  deploy/web/               # nginx + static host
  apps/web/                 # BlockSuite host + tree + review UI
  crates/venus-hub/         # M3.0 product hub: y-octo apply + WS + persist
  crates/venus-sidecar/     # convert worker: y-octo hydrate + M2 adapter + git2
  crates/venus-graph/       # semantic graph worker → SurrealDB (M5, M6). Not the hub.
  crates/surrealastic/      # M5: replication + layout over stock SurrealDB. No Venus types.
  packages/catalog/         # not M4; catalog ops are apps/web/src/host/catalog/
  packages/review/          # lease, thread, commit, hunk types
  packages/md-bridge/       # adapter + id map + id-diff → BlockSuite ops
  wiki/                     # git working tree (or **separate remote**; product code is another remote / submodule)
  docs/design/              # product + architecture + datamodel + CRDT + MDGate + milestone plans (M0–M10)
  docs/devops/              # Compose now; Kubernetes later; hub fleet after M3.0
  docs/drafts/pre-design/   # pitch-era notes (v1-concerns, venus-plan)
```

After M3.0 the collab image is **Venus hub** (not AGPL). Do not vendor OctoBase into `apps/web`. Postgres is a **second** image. M1 keck Dockerfile may remain under `deploy/octobase/` as history.

## Risks and how M0–M1 de-risk them


| Risk                                     | Mitigation                                                                                                                                                              |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OctoBase JS provider is incomplete       | M1 shim; M3.0 hub keeps the same `y-protocols` interface                                                                                                                |
| MarkdownAdapter drops block ids / jitter | **[MDGate](./MDGate/README.md)**; **export fixtures before M2 exit**; **apply fixtures before M8** ([adapter gate](#markdown-adapter-gate-build-this-do-not-debate-it)) |
| Adapter cannot express a block           | Opaque raw block; markdown commit must not rewrite it                                                                                                                   |
| OctoBase AGPL                            | M1 keck only; M3.0 hub is Venus-owned. Keep app code separate either way                                                                                                |
| y-octo / Yjs version skew                | Pin versions to the pair AFFiNE currently ships                                                                                                                         |
| Folder move vs dirty git tree            | Only `git mv` on publish; catalog may lead git until then                                                                                                               |
| Comment anchors after accept             | Rebase optional; v1 review threads die with the session unless copied                                                                                                   |


## What “simple BlockSuite + hub deployment” means

M0 + M1 proved editor + keck. **M3.0** is the product collab front:

1. Docker Compose: **`postgres` + `hub` + `venus-web`**. Postgres and hub are **separate** containers. keck is not required.
2. One workspace, IndexedDB optional, **Postgres** (via hub) is the source for refresh. SQLite is not the product store.
3. No git, no lease (product freeze), no catalog — those stay M3+.

Everything after M3.0 git is Venus snapshotter. Do not block M3.0 on review design.

## First implementation slice (when coding starts)

1. Playground page editor. **Done** — [M0](./M0/README.md).
2. OctoBase sync of that one doc (Postgres + keck in Compose). **Done** — [M1](./M1/README.md).
3. **[MDGate](./MDGate/README.md)** design is written. **Code:** [M2/plan.md](./M2/plan.md) — read-only markdown pane + **export fixture suite**. Apply: [apply.md](./MDGate/apply.md) before M8.
4. **Venus hub** — [M3.0/plan.md](./M3.0/plan.md). Replaces keck. **Done** (2026-09-13). HA: [M3.0/high-availability.md](./M3.0/high-availability.md).
5. **Git snapshotter** — [M3/plan.md](./M3/plan.md) ([LiveSnapshot](./LiveSnapshot/README.md) — M3 is the thin of that shape). **Done** (2026-09-14). Gated on M3.0 **done** + [LiveSnapshot HA](./LiveSnapshot/high-availability.md) Acceptance.
6. **Folder tree + product header** — [M4/plan.md](./M4/plan.md). **Done** (2026-10-08). Gated on M3 closed.
7. **Semantic graph backend** — [M5](#m5--semantic-graph-backend-surrealdb--surrealastic-6-weeks), board [search-scale/plan.md](./SemanticGraph/search-scale/plan.md). Steps 1–10 done. Step 10 (recover) needs a reaudit before step 11.
8. **Semantic graph: extraction, view, vectors, model edges** — [M6](#m6--semantic-graph-extraction-view-vectors-model-edges-7-weeks), on the Venus docs. Boards [extraction](./SemanticGraph/extraction/plan.md), [graph-view](./SemanticGraph/graph-view/plan.md), [vectors](./SemanticGraph/vectors/plan.md), [semantic](./SemanticGraph/semantic/plan.md). Plan: [M6/plan.md](./M6/plan.md).
9. **Lease + freeze** — [M7](#m7--lease--freeze-week).
10. **Comment-commit** — [M8](#m8--comment-commit-markdown-only-2-weeks). Apply fixtures first: [apply.md](./MDGate/apply.md).
11. **Threads, alternatives, stacks** — [M9](#m9--threads-alternatives-stacks-2-weeks).
12. **Revert + agent loop** — [M10](#m10--revert--agent-loop-week).

Do not start M2 **exit** until [fixtures.md](./MDGate/fixtures.md) export rows are green. Do not start M8 until apply rows are green ([apply.md](./MDGate/apply.md)). Snapshot git (autocomment) first, then freeze, then markdown comment-commits.

**v1 documenting this product:** after M4, dogfood the wiki as the manager-facing spec store; after M6, the same docs are indexed; after M8, spec-intention changes use comment-commit. Details: [v1 dogfood](#v1-dogfood--document-the-product).

After the wiki spine (M10): runner, lease MCP, accept inbox, shared git hop — [product-plan](../product/product-plan.md). Bound chat (AB2) and chat-edit (AB3) are parallel: [agentic-binding](./Agents/agentic-binding.md). **Two gits + analyzer** (AB5): record remotes after M4; **select** CodeGraph CLI, Aider, or both; review product diffs after plan-step implement — [code-bind](./Agents/code-bind.md), [product-plan — Workspace and Aider](../product/product-plan.md#workspace-and-aider). Those files are not this milestone list. Flow invariants to force: [product-plan — Force these](../product/product-plan.md#force-these-or-it-is-not-the-flow).
