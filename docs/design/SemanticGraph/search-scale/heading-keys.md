# Heading keys

Hydrate matches each search hit to one graph record by that record’s id. The id’s shape belongs to the table. A heading is `heading:[docId, blockId]`. A mention adds `kind` and `start`. A page is `page:⟨docId⟩`. Hydrate does not build the pair `(doc_id, block_id)` itself, and it does not key the reply by `doc_id`.

The ids are the ones in [store.md](../store.md#schema). Search rows use the same ids, so a delete by `rids` and a hydrate read name the same record. [Tantivy](../tantivy/plan.md) keeps these ids when it replaces `SEARCH`.

## Record ids

| Node | Record id | Key parts |
| --- | --- | --- |
| Page | `page:⟨docId⟩` | `doc_id` |
| Heading | `heading:[docId, blockId]` | `doc_id`, `block_id` |
| Term | `term:[glossaryDocId, blockId]` | glossary `doc_id`, `block_id` |
| Symbol | `symbol:[docId, lang, kind, name]` | `doc_id`, `lang`, `kind`, `name` |
| Mention | `mention:[docId, blockId, kind, start]` | `doc_id`, `block_id`, `kind`, `start` |

`docId` is the catalog id. `blockId` is the sidecar block id. A heading’s key is `(doc_id, block_id)` because that is what makes one heading. Two headings of one page are two records. A mention in the same block is a different table and a longer key, so it does not share the heading’s id.

Venus owns the id. `surrealastic` stores `rids` and does not know `doc_id` or `block_id`.

## Match

`@@` returns `type::string(id) AS rid` with the score. Hydrate then:

1. Collects the `rid`s.
2. Reads those records from the graph set in one batch, within `SEARCH_HYDRATE_MS`.
3. Keeps the reply in a map keyed by `rid`.
4. Copies that table’s fields onto the hit. The score and the `rid` stay from the search row.
5. Drops a hit only when its `rid` is absent.

A missing page title stays on the hit. The heading record is still there.

When the graph copy does not answer, the hits stay as the search rows returned them and are marked `unverified`. That path does not consult the map.

## Fields copied

The field list sits next to the schema, one list per table. The match key stays `rid`.

| Table | Taken from that record | Taken from the page |
| --- | --- | --- |
| `heading` | `text`, `block_id`, `level` | `title`, `git_path` |
| `mention` | `text`, `norm`, `block_id` | `title`, `git_path` |
| `page` | `title`, `git_path` | — |

This step writes and hydrates headings. Mention and page rows use the same match when a query returns them. Adding a table means declaring its record id and its field list. The map key does not change.

## Write

A heading is written as `heading:[docId, blockId]` on the graph and on the search shard. The search item’s `rids` list those ids. The fixture’s one heading uses block id `h1`. A second heading on the same doc is a second id.

```text
heading:["docA", "h1"]
heading:["docA", "h2"]
page:⟨docA⟩
```
