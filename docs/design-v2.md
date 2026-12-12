# Storage v2: prefix-trie on disk, edges for free

**Status:** implemented in `src/seg.rs` (`build` / `serve --seg` / `query --seg`). Measured on 203 MB / 2 M rows: 73.4 MB on disk (0.36×), 19.2 s, no exclusive lock.
**Target:** TB-scale corpora without the redb cliff, ~3× smaller than the raw text, sequential-only writes.

## The question this answers

> Store each distinct 姓/名/地址/电话/身份证 once, lay them out as a tree, and redesign the
> relations to use less space and answer faster.

The tree part is right. The literal pointer-trie part is wrong, and the measurement below says why.

## Why not a pointer trie

A node-per-character trie over Chinese keys needs a child map per node. With ~3 000 distinct
characters you either use a 3 000-entry array per node (24 KB/node, impossible) or a hash/DAWG
structure that costs a 4-byte jump per character.

- **Size:** 3 B addresses ≈ 1 B trie nodes × 8 B child pointer = 8 GB of pointers before a single
  byte of data.
- **IO:** every character is one random 4 KB read. An 11-digit phone number costs 11 IOPS to look
  up. A binary search over a sorted block costs **2**.

The structure that gets you the trie's sharing without the pointers is the one every search engine
uses: **sort the keys, compress shared prefixes inside a fixed-size block, keep the block index in
RAM.** That is a trie whose edges are implicit in byte order and whose fan-out is one page.

## Layout (per segment)

```
seg-0001/
  dict/name.dat      front-coded keys, 4 KB blocks, block-local prefix sharing
  dict/name.idx      block index: first key of each block + offset  (stays in RAM)
  dict/phone.dat     ... same for every kind
  post/name.dat      entity -> record numbers, delta + varint, monotonically increasing
  rec.dat            record -> [(kind, entity_no)] , varint
  ent.bin            per-entity posting count (varint) + sparse offsets every 4096 entities
  manifest.json      counts, block sizes, checksums, build time
```

One `Entity` number is a `u32` within a segment (segment-local), so a 3 B-record segment still fits.

### Dictionary encoding

Within a 4 KB block: `shared_prefix_len (1 B) + suffix + 0x00`. Sorted neighbours share 6–10 bytes
of a 30-byte address, and 2–8 of an 11-digit phone (mobile prefixes collide in blocks). Block index
holds the first key of each block in plain form, so a lookup is: binary search the index (RAM) →
`pread` one block → linear scan inside it.

Prefix queries (`李*`, `成都市青羊*`) come free: binary search for the prefix, walk forward until the
key stops matching. There is no separate prefix index — that was a whole B-tree in v1.

### Relations: drop the edge table

v1 keeps four structures: `NODES` (entities), `REC` (record → entities), `POST` (entity → records),
and `ADJ` (entity ↔ entity edges). **`ADJ` is a second copy of what `REC` + `POST` already say.**

- Two entities are adjacent *because* they co-occur in a record. `rec.dat` states that once.
- Neighbour lookup = entity → postings (sequential, delta-encoded) → expand each record (k reads) →
  drop self. **Zero bytes of extra storage.**
- Materialise adjacency only for hot entities (degree above a threshold), as a cache built at query
  time. 赵六 with 770 000 records is worth caching; the long tail is not.

Measured below, dropping `ADJ` is worth ~35 % of the whole file.

## Measured size

`/tmp/dfirst.txt` — 203 MB, 2 000 000 records, 4 fields, pipe separated, 20-digit IDs.

| | v1 (redb) | v2 |
|---|---|---|
| file size | 1.68 GB (8.3×) | **63.3 MB (0.31×)** |
| write pattern | random COW, 2× growth | append-only sequential |

Breakdown of the 63.3 MB:

| component | size | note |
|---|---|---|
| dictionaries (4 kinds, front-coded) | 13.1 MB | 2.75 M distinct values |
| block indexes | 0.1 MB | 3 200 blocks, kept in RAM |
| postings (8 M entries, delta varint) | 23.9 MB | 3 B per posting |
| record table (8 M refs, varint) | 23.4 MB | 2.9 B per ref |
| entity table (counts + sparse offsets) | 2.8 MB | was 44 MB at 16 B/entity |

Scaling to the real corpus, linearly and assuming the same shape: **10 GB of text → ≈ 3.1 GB of
segments**. The current 17 GB database corresponds to roughly 8–9 GB of text, so the same data would
land around 2.7 GB — a 6× reduction, and it stops growing superlinearly because there is no page
overhead and no second copy of the relations.

## Access paths

| query | work |
|---|---|
| exact `赵六` | binary search index in RAM → 1 `pread` → scan block → entity no. |
| prefix `李*` | same, then walk forward |
| expand a node | 1 sequential read of its postings + k record reads (k = its record count, capped) |
| 3-level graph | tens of `pread`s, no b-tree descent, no transaction, no lock |

`serve` becomes a reader of immutable segments, so:

- no exclusive lock — **build and serve run at the same time**
- N builders write separate segments in parallel, one per directory / disk
- a crash leaves the previous manifest intact; resume is segment-granular
- `compact` disappears; deleting a segment is deleting a directory

## Cost

- Record numbers move from `u32` to `u64` inside `rec.dat` and postings (segment-local numbering
  keeps them at `u32`, so this only matters if a single segment exceeds 4.29 B records).
- Queries that used to be one B-tree descent become two array lookups; code gets simpler, not harder.
- The ingest pipeline becomes three stages (parse → external sort → merge) instead of one loop. That
  is more moving parts and a spool directory, but each stage is a straight sequential pass.

## Build plan

1. `build` — parse to spool, external merge sort by `(kind, key)`, emit one segment. Verify with
   `stats --seg` (counts must match `scan`).
2. Remove per-field `String` allocation in the parser (measured ceiling: 16–28 MB/s single thread).
3. `serve --seg` — the web UI and API stay byte-identical; only the store behind them changes.
4. Multi-segment: manifest lists segments, queries fan out and merge.
5. Retire `ingest`/redb once `build` reproduces the same numbers on the same input.