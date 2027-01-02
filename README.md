# HBDSSE

**Hacker Big Data Social-Engineering Search Engine**

**English** · [简体中文](README.zh-CN.md)

> Project name: HBDSSE. The binary and CLI are still called `pii-graph` so existing
> scripts keep working.

A Rust engine that turns tens of terabytes of messy `txt` / `csv` / `sql` dumps of
people's basic information (name, family members, national ID, phone, home & work
address, postcode, case handler) into **one deduplicated entity graph**, then answers
"who is connected to whom" over HTTP with an interactive 3-layer force-directed view.

Two storage engines ship in one binary: **v1** (redb B-tree, resumable ingest, good to a few
hundred million entities) and **v2** (immutable sorted segment, 0.36× the raw text, 10 MB/s
single-threaded, built for the tens-of-terabytes case). Same parsers, same API, same UI —
pick per database with `--seg`.

> One row of input ≠ one node. Every distinct name / phone / ID / address is stored
> **exactly once**, and each source record is stored once as a link set. Import the same
> data ten times and the database does not grow.

---

## Contents

- [Why not a vector database](#why-not-a-vector-database)
- [Demo](#demo)
- [Features](#features)
- [Architecture](#architecture)
- [How each file's format is decided](#how-each-files-format-is-decided)
- [Data model & deduplication](#data-model--deduplication)
- [Measured performance](#measured-performance)
- [Storage v2 — the segmented store](#storage-v2--the-segmented-store-implemented)
- [Build](#build)
- [Run](#run)
- [Usage](#usage)
- [Limitations](#limitations)
- [Repository layout](#repository-layout)

---

## Why not a vector database

**We do not use one — and that is a deliberate decision, not an omission.**

| | Vector DB (HNSW / IVF) | This project (content-addressed KV graph) |
|---|---|---|
| Match semantics | approximate nearest neighbour, top-k | **exact**: same normalised value ⇒ same ID ⇒ same node |
| "Is this the same ID card?" | a distance threshold you have to tune | equality on a hash, collision resolved by re-reading the value |
| Storage for 10 GB of text | ~10⁸ entities × 1024-d fp32 ≈ **400 GB** of vectors alone, ×1.3–2 for the index | **≈ 3.6 GB** with the v2 segment (0.36× the text); 20–30 GB with the v1 B-tree |
| Cost of one more duplicate row | new vector + index entry | one lookup in a fingerprint table, then discarded |
| Query "all phones connected to this name" | still needs a graph layer on top | one posting-list join |

PII work is an **identity-resolution + joins** problem, not a similarity problem. A
1024-dimension embedding of `510104199003078214` carries no information the string does
not already have, costs 4 KB, and *cannot* guarantee an exact hit. So the storage engine
here is a pure-Rust embedded B-tree KV (`redb`) with:

- **content-addressed IDs** — `id = fnv1a64(kind, salt, normalised_value)`, so dedup is
  free and deterministic across machines and re-imports;
- **posting lists** — entity → sorted record IDs, which is exactly the adjacency a graph
  traversal needs;
- **an append-only record table** — record ID → the 7 entity IDs in that row.

If you later want fuzzy search (typos, pinyin, homophones), add an *auxiliary* index
(minhash / simhash / embedding) beside the graph. It should never be the source of truth.

## Demo

![Animated demo: type a phone number, hover an ID card for its region and age, expand two layers, right-click for auto layout](docs/demo.gif)

The clip is recorded against a throwaway database built from **invented records only**: names are
`示例甲` / `示例乙`, IDs are fabricated `5101…` numbers that happen to pass the checksum, addresses are
`示例市示例区…`. No real dump is involved, and `scripts/privacy-check.sh` scans the tree for personal
data before every commit — which is why the only screenshot in the repository is this synthetic one.

What the clip shows: type a phone number → first ring appears → hover an ID card for province /
birthday / age → click to pull the second and third layer → right-click → auto layout → fit.

What you get on screen, in words:

1. **Root query** (`/?q=赵六`) — the name node in the centre, one ring of neighbours around it
   (phones, IDs, addresses, postcodes). The header carries segment-wide totals (records, nodes,
   edges, counts per kind); each node is labelled `value · record count` — an **address is shown in full**, wrapped at roughly 11 CJK characters per
   line and capped at three lines, with the record count on the last line; digit runs such as `401`
   or `11-401` are never split — with a `+N` badge for the
   children still collapsed. Each kind gets its own hand-drawn vector icon on a tinted disc — a
   person for a name, a card for an ID number, a mobile for a phone, a house for an address, an
   envelope for a postcode, a briefcase for a case handler — so a wall of nodes stays readable at a
   glance. The icons are drawn from path data (canvas `Path2D` and inline `<svg>` share one source),
   so they look identical on every OS and stay sharp at any zoom, unlike emoji.
2. **Second layer** (`/?q=赵六&expand=phone,address`) — expanding a phone and an address pulls in the
   *other* people who share them, and the right-hand panel lists those peers with their record
   counts. One click = one more ring, hard stop at three.

## Features

- **Multi-format streaming parsers** — **Excel / ODS** (`xls` `xlsx` `xlsm` `xlsb` `ods`) via
  pure-Rust `calamine` (no Office needed, every sheet, header detection or column sniffing),
  labelled text (`姓名：赵六 身份证：…`), delimited
  CSV/TSV/pipe with header detection or column sniffing, MySQL/PostgreSQL dumps
  (`CREATE TABLE` column order, multi-row `INSERT`, backtick/escape handling), and a regex
  fallback with named capture groups. Encoding auto-detection (UTF-8 / GBK).
- **Normalisation + validation** — full-width → half-width, `+86`/spaces/dashes stripped
  from phones, 15-digit legacy IDs upgraded, MOD 11-2 checksum verified, addresses
  de-noised, family-member names merged into the same name space.
- **Address values are kept whole.** A door number is `12-3号3栋2单元501号`, not four
  fragments: addresses are split only on real list separators (`,` `，` `、` `;` `；` `|`),
  **never on spaces**, and every digit and `-` inside them survives into the entity key.
  A cell whose keyword count (省/市/区/街/号/栋/单元/室…) reaches 2 is always routed to the
  address space, so a mis-voted column can never mangle a street into a person's name.
- **Idempotent ingestion** — entity IDs are content hashes; records are de-duplicated by an
  8-byte fingerprint of their sorted entity set. Importing the same file twice stores
  nothing new (measured below).
- **Crash-safe checkpoints** — each file's byte offset is committed in the *same* redb
  transaction as its data, so `kill -9` never loses or over-counts rows; the next run
  resumes mid-file.
- **Per-device parallelism** — files are grouped by `st_dev`; each physical disk gets its
  own worker pool (`--per-disk`), so an SSD and a spinning disk do not fight each other.
- **3-layer graph API + zero-dependency UI** — one HTML file, hand-written canvas
  force-directed layout, per-kind colours, collision-free labels, `+N` badges, live stats, and a
  **2D ⇄ 3D toggle** that blows the same graph up into a rotatable, wheel-zoomable sphere.
- **Long-press to call on a phone** — on a touch screen, **hold a phone node** and the dialler
  opens with that number (landlines too, `400`/`800` service numbers excluded); same gesture in
  2D and inside the 3D sphere, and the desktop mouse is untouched.
- **Scan or OCR a number on a phone** — the search box grows a scan icon on narrow / touch
  screens. It decodes QR codes and barcodes **and** OCRs an 11-digit mobile printed on a card,
  receipt or screen, fills the box and searches at once; `Camera / Album` works when there is no
  live camera, and the icon is hidden on desktop.
- **Incoming-call cards (loopback + one account)** — when the UI is opened over `127.0.0.1` and
  signed in as the designated account, recent incoming callers appear as name / age / address
  cards directly under the search box, newest first; numbers live only in memory and cards can
  be dismissed by hand (see the dedicated section below).
- **Operational tooling** — `stats`, `size-scan` (real bytes per table), `compact`
  (reclaim B-tree holes), `bench-kv` (raw engine throughput), and `tools --date` to rewrite the
  modification / creation timestamps of multiple files at once (preview with `--dry-run`).

## Architecture

```
   txt / csv / sql dump (tens of TB, GBK or UTF-8, arbitrary dirt)
                 │
        ┌────────┴────────┐   N workers per physical disk (grouped by st_dev)
        │  labeled parser  │   locate the label, then read the value
        │  delimited parser│   CSV/TSV/pipe, header or content sniffing
        │  sql parser      │   streaming statement split, CREATE TABLE → column order
        │  regex parser    │   user-supplied named capture groups
        └────────┬────────┘
                 │  normalise + validate
                 ▼
        single writer · in-batch interning · keys sorted before landing
                 │  data + checkpoint committed in one transaction
                 ▼
   ┌────────────────────────────────────────────────────┐
   │ redb (pure Rust · single file · ACID · prefix scan) │
   │  nodes  8B id      → kind, hits, value              │
   │  rec    record id  → entity IDs of that row         │
   │  post   [id|chunk] → record ID list (chunked)       │
   │  fp     8B print   → record dedup                   │
   │  vidx   "k\1value" → id  (prefix search)            │
   └────────────────────────────────────────────────────┘
                 │
                 ▼
        axum API + single-page canvas force-directed graph
```

## How each file's format is decided

Every file is decided **on its own** — the walk does not carry one decision across files, because
in a real corpus the split convention changes from file to file (`a.txt` pipe, `b.csv` comma,
`c.tsv` tab + an extra `备注` column, `d.txt` `姓名：… 电话：…` labels).

1. **File level (labeled vs delimited).** Up to 2000 head lines are trial-parsed by both parsers,
   plus 3 samples of 300 lines taken at ~35% / 70% / 95% of the file for anything over 4 MB.
   Whichever parser produces more valid rows wins. Those mid/tail samples are used for the vote
   only — they are not imported twice.
2. **Delimiter.** Not "the character that appears most on the first line" any more. Every candidate
   (tab, comma, pipe, semicolon, `\x01`, full-width comma) is split over the buffered sample, and
   the one that yields the most rows with ≥2 entities wins. A file that starts with a prose line
   (`本文件为2023年社区登记数据，请勿外传`) no longer poisons the whole file into single-column mode.
3. **Columns.** The first 8–40 rows are buffered and each column is voted: id-card-shaped cells →
   `idcard`, phone-shaped → `phone`, address keywords → `address`, 6-digit → `postal`, and so on.
   A single unusual row (empty address, a note in the first line) can no longer shift every column.
   Column order does not matter: `电话,姓名,身份证` is recognised as well as `姓名,身份证,电话`.
   Two shapes are deliberately loose, because being strict drops a *whole column* rather than one row:
   id cards are accepted at 14–22 alphanumerics (real exports carry prefixes, or hold 19/20-digit
   junk), and names accept `张0` / `赵六2` style sequence suffixes. Headerless files whose IDs are
   20 digits used to import with `name` and `idcard` silently empty — that is fixed.
   Phones are matched on the digit stream, so `139 8001 6559`, `139-8001-6559`, `(139)8001-6559`
   and `+86 13900001655` all land on the same `13900001655` node, and a cell holding two numbers
   (`13900001655/028-86660000`) is split into two phone entities instead of being glued into a
   fake 22-digit "ID card" — that glue is what used to break phone lookups.
4. **Header rows.** A row is treated as a header only if it has ≥3 recognisable column names *and*
   no id/phone-shaped cell, and it is then **skipped**. Earlier builds could turn the literal text
   `姓名` into a person node.
5. **End of file.** Buffered rows are flushed when the file ends, so a 2-line file imports 2 rows
   instead of 0.

A row that yields fewer than 2 entities is dropped — that is the one place where data can still go
missing silently. If `scan` shows rows like that, pin them with a regex:

```bash
pii-graph ingest --db ./data/db3 --reset \
  --input /path/to/weird.txt --format regex \
  --pattern '(?P<name>[^,]+),(?P<phone>1\d{10})'
```

Files that produce **0 rows** are listed at the end of every ingest run, with their size, so you
never have to guess whether a file was read:

```
⚠️ 有 1 个文件读到 0 条记录（格式没认出来 / 空文件）：
     /path/to/junk.txt  (0.00 MB)
```

### Concurrency model

| Stage | Threads | Default | Knob |
|---|---|---|---|
| Read + parse | one per physical disk × N | **2 per disk** | `--per-disk N` (SSD 4–8, HDD 2) |
| Write / dedupe | exactly 1 | 1 | not configurable — redb is single-writer |

Files are grouped by `st_dev`, so two directories on the same SSD are **one** group: `sg1` + `sg2`
give 2 reader threads, not 4. `--workers N` sets the total directly and now overrides `--per-disk`
(previously it was silently clamped to `per_disk`).

Reader → writer is a **bounded** `sync_channel` of `per_dev × disks × 2 + 4` messages (8 slots with
2 readers). Each message is up to 4096 rows. When the writer falls behind, `send` blocks and the
readers stall — backpressure instead of an unbounded memory queue.

The writer commits a redb transaction when the interning table reaches `--batch` keys (default
200 000) or every 10 s, and also before every checkpoint (every `--ckpt-secs`, default 5 s), so a
checkpoint can never land ahead of the data it describes.

**Dedupe lives entirely inside the writer's transaction**, which is why readers need no locks:
`nodes` is probed by `eid(kind, salt, normalised_value)` with collision re-check, and `fp` holds
`rec_fingerprint(sorted entity ids)` — identical record ⇒ already present ⇒ dropped, `dup += 1`.
The same check covers duplicates inside one batch, across batches, across files and across threads.

Measured on 8 cores / one APFS SSD, 500 k rows: 2 threads 16 455 rows/s, 8 threads 16 057 rows/s —
no gain, because the single writer is the ceiling. Raising `--per-disk` past 4 only helps when the
corpus sits on several physical disks.

## Data model & deduplication

Six entity kinds: `name / phone / idcard / address / postal / agent`. Family-member names
join the `name` space, so the same person appearing as subject in one row and as a relative
in another collapses into one node.

Per record we write **1 record row + 7 posting appends** — *not* the 21 pairwise edges
(×2 directions = 42 writes) of the naive model, which explodes to 10× the input size.

| Table | Contents | Cost per record |
|---|---|---|
| `nodes` | one row per distinct normalised value + hit count | only newly seen entities |
| `rec` | record ID → its 7 entity IDs (sorted) | 1 row, ~56 B |
| `post` | entity ID → chunked list of record IDs (4,096 per chunk) | 7 appends |
| `fp` | `rec_fingerprint(sorted entity IDs)` → ∅ | 1 lookup + 1 insert |

Three levels of "store only once":

1. **Entity level** — identical `姓名 / 电话 / 地址 / 身份证` always hash to the same ID.
   A phone number shared by 5,000 people is one node with 5,000 links.
2. **Record level** — two rows with the same entity set (regardless of column order) get the
   same fingerprint; the second is dropped before it is written.
3. **File level** — a finished file is skipped on re-run via its byte-offset checkpoint.

Measured idempotency (two byte-identical 100,000-row files in one import):

```
完成：读到 200000 条，入库 100000 条（重复数据自动丢弃 100000 条），2 个文件，…
{ "records": 100000, "nodes": 241460, "edges": 917986 }
```

## Measured performance

Machine: Mac, 8 cores, internal SSD (APFS). Dataset: household-structured synthetic data
whose duplication ratio resembles population data (one row per person; a household shares
address / landline / postcode; IDs and mobiles are mostly unique).

| Input | Records | Time | Throughput | Net data | DB file |
|---|---|---|---|---|---|
| 92 MB | 400 k | 20 s | 20 k rows/s · 4.5 MB/s | ≈ 150 MB | 0.5 GB |
| 690 MB | 3 M | 425–580 s | 5–7 k rows/s · 1.2–1.6 MB/s | 1.10 GB | 6.4 GB → 4.5 GB after `compact` |

Throughput decays as the tree grows (4.5 MB/s cold → 1.2 MB/s at 3 M records) because each
landing touches more pages. Net data works out to ≈ **367 B per record**
(nodes 135 + rec 77 + post 57 + postm 24 + vidx 74).

**Extrapolation to 10 GB** (≈ 230 B/row ⇒ ≈ 43 M records):

| | Estimate |
|---|---|
| Read + parse + ingest | **≈ 2–4 h** on one machine with 4 threads (two disks × 4 threads: 1.4–1.8× faster) |
| Net data (deduplicated entities + records + postings) | **≈ 15 GB** |
| Actual disk usage | **≈ 20–30 GB** (B-tree page overhead + holes; `compact` brings it near the low end) |

To get below 1× of the input size, three things are not implemented yet (ordered by
payoff): skip `vidx` for numeric kinds (≈ 20 %), fold chunk metadata into the chunk header
(≈ 7 %), zstd-dictionary the value strings (≈ 25–35 %).

### v3 on a real library (124.65 M records, 44.3 GB of input, 43 files)

Graph query latency, warm cache, one ID card with 4 source records:

| Depth | Nodes returned | Time |
|---|---|---|
| 1 | 13 | **0.64 s** |
| 2 | 172 | **1.37 s** |
| 3 | 1 951 | **13.6 s** |

Depth 3 used to take 158 s: the expansion asked for an exact degree of *every* neighbour, which
meant one extra co-occurrence scan per neighbour (tens of thousands per query). Neighbour degrees
are now approximated from the record count — the field exists only to tell the UI whether a node
is worth opening — and the expanded node still reports its exact neighbour count.

Parsing a 338 MB / 3.2 M-row set takes 32–33 s end to end (≈10 MB/s, 8 threads), and a resumed run
that replays 9 of 24 tasks takes 26 s.

### v2 segment vs v1 B-tree, same file

203 MB / 2 000 000 rows (name, 20-digit ID, mobile, address), 8-core Mac, internal SSD:

| | v1 redb | v2 segment |
|---|---|---|
| On disk | ≈ 1.68 GB (8.3×) | **73.4 MB (0.36×)** |
| Wall time | ≈ 24 min (1.3 MB/s, decaying) | **8.2 s (23 MB/s, 8 threads)**; 18.2 s single-thread |
| Records stored | 1 917 064 (bug, see below) | **2 000 000** (all of them) |
| Entities | — | 200 000 names, 2 000 000 phones, 99 990 IDs, 450 000 addresses, 0 postcodes |
| Edges | 11 502 384 rows | 0 stored (12 000 000 implied by the record table) |

Same machine, the same 2 M rows took v1 25 minutes and 1.7 GB; v2 takes 8 seconds and 73 MB.
That is the whole argument for v2 in two lines.

Phase split of those 8.2 s (`build` prints it every run): parse 3.0 s · parallel sort + spill
2.3 s · merge into segment files 3.0 s. Parsing runs on all cores; the merge is a single ordered
pass, so it sets the floor — about 65 MB/s of text per phase-pair on one NVMe.

## Build

Requires a recent stable Rust toolchain (edition 2021, `cargo` 1.75+).

```bash
git clone <this repo> pii-graph && cd pii-graph
cargo build --release          # binary at ./target/release/pii-graph
cargo test --release           # 44 unit tests
```

No C dependencies, no external services, one static binary.

## Run

```bash
# 1) Real data — resumable, per-disk parallel, one command
./run-real.sh ./data/real-db

# 2) Generate a dirty sample (full-width chars, missing fields, +86, 15-digit IDs,
#    same name different people, SQL dump) and import it
./target/release/pii-graph gen-demo --out ./data/sample --rows 4000
./target/release/pii-graph ingest --db ./data/sample-db --input ./data/sample --format auto

# 3) Large synthetic benchmark (household structure, one big txt)
./target/release/pii-graph gen-demo --flat --rows 3000000 --out ./data/real
./target/release/pii-graph ingest --db ./data/big-db --input ./data/real --per-disk 4

# 4) Inspect
./target/release/pii-graph stats     --db ./data/big-db
./target/release/pii-graph size-scan --db ./data/big-db
./target/release/pii-graph compact   --db ./data/big-db

# 5) Serve (redb takes an exclusive lock: stop ingest before serving)
./target/release/pii-graph serve --db ./data/big-db --web ./web --port 8811
open "http://127.0.0.1:8811/?q=赵六"
```

### Live progress while building

`build` prints one status line **every second**, so a multi-hour import on a network volume is never a black box:

```
  开始：791 个文件 · 935.4 GB · 16 线程
  解析线程 16，任务 26662 段
  ↓ 拷贝 [1/4] SI_10003.AC01.txt · 4.1 GB（网络卷 → 本地临时目录）
  ⏱ 6s · 拷贝 完成 1/4 · 4.1 GB / 8.1 GB · 平均 355 MB/s · 解析 40/522 段 (7.7%) · 1.2 GB / 8.1 GB · 平均 96 MB/s · 1,240,000 条 · 完成 3/791 文件 · 剩余约 12m
  ✓ 拷贝 [1/4] SI_10003.AC01.txt · 4.1 GB · 用时 12s
  ✓ 文件 3/791 ETPS.GJJ_ONE_PERSON.txt · 1.7 GB
  ✓ 解析完成：1,500,000 条记录 · 143.1 MB · 用时 9s · 平均 15.1 MB/s
  合并写段：9 个 run · 请稍候…
  ⏱ 10s · 合并写段 · 9 段已解析 · 1,500,000 条记录 · 正在写字典/postings…
```

What each part means:

- **拷贝** — network-volume staging (`AHEAD = 4` files in flight). Shows how many files are done, bytes copied, and cumulative copy speed. Local input skips this part entirely.
- **解析** — parse workers. Shows finished segments, percent of input bytes consumed, cumulative parse speed, records emitted, finished files, and ETA (shown only after 5 s and never as "0s").
- **合并写段** — after parsing, runs are merged into the segment; the ticker switches wording and stops repeating "100%".
- Sizes auto-scale (`KB / MB / GB / TB`), numbers use thousands separators, speeds are **cumulative averages** — a network read often completes a whole 16 MB block at once, so the instantaneous rate would swing between 0 and peak and look broken.
- One line per second also means the log is greppable: `build ... | tee build.log` and later `grep '⏱' build.log | tail -1` shows where it stopped.

### v2 segment (recommended above a few GB)

```bash
# build one immutable segment from files or whole directories
# (--precheck on by default: files that yield no people are skipped and never copied)
./target/release/pii-graph build --db ./data/seg \
  --input /path/to/sg1 --input /path/to/sg2 --chunk 4000000 --precheck on

# query it
./target/release/pii-graph query --db ./data/seg --seg --q 赵六
./target/release/pii-graph stats --db ./data/seg --seg

# serve it — and keep serving while the next build runs (see "Import while serving")
./target/release/pii-graph serve --db ./data/seg --seg --web ./web --port 8811
open "http://127.0.0.1:8811/?q=赵六"
```

`build` flags: `--input` (repeatable), `--format auto|labeled|delimited|sql|regex`,
`--pattern`, `--chunk` (rows held in memory before spilling a sorted run, default 4 000 000),
`--threads` (parse workers, **default 8**, `0` = auto = min(cores, 8)).

### Import while serving (v2 only)

Yes — and this is the main reason v2 exists. v1 (redb) takes an exclusive lock, so `ingest` and
`serve` can never share a database. v2 segments are immutable and **generation-scoped**:

```
db/                     -- the --db directory is now just a pointer + generations
├── CURRENT             -- one line: gen-1797064999649   (replaced atomically via rename)
├── gen-1797064993639/  -- previous generation (kept for rollback)
│   └── manifest.json, dict-*.dat, post-*.dat, cnt-*.bin, refs.dat, refs.idx
└── gen-1797064999649/  -- the one CURRENT points at
```

- `build` writes a **brand-new `gen-*` directory**; nothing already being read is touched.
  Only when the last file is flushed does it rewrite `CURRENT` (temp file + `rename`, atomic).
- `serve --seg` snapshots `CURRENT` at startup, and a watcher re-opens the new generation within
  **2 s** of the swap. Queries keep answering from the old generation the whole time — no partial
  reads, no downtime, no restart. Turn it off with `--no-reload`.
- The previous generation is kept (rollback: point `CURRENT` back at it), anything older is deleted.
- Measured: a 300-record segment being served while a 2 000 000-record build ran on the same `--db`
  — 24 consecutive `/api/stats` polls all returned the old 300, then the count jumped to 2 000 000
  with no error, no restart.
- v1 is unchanged: `ingest` still needs `serve` stopped, because redb holds an exclusive lock.

### Inputs on a network volume

A share under `/Volumes/…` (SMB/AFP/NFS, or a slow external disk) makes parsing crawl: the parser
reads in small chunks, and every one of them pays a network round trip. `build` therefore **copies
such files to a local temp dir and parses them from local disk** — but as a pipeline, not a batch:

```bash
./target/release/pii-graph build --input /Volumes/share/sg1                 # auto: per-file decision
./target/release/pii-graph build --input /Volumes/share/sg1 --stage off     # read in place
./target/release/pii-graph build --input /fast-ssd/sg1 --stage on           # force staging
./target/release/pii-graph build --input /Volumes/share/sg1 --stage-dir /Volumes/big/tmp
```

- The decision is **per file**, not per directory: a 12 GB `.sql` on the share is staged, a 40 GB
  one can be read in place, in the same run.
- Only **one file is copied at a time, up to 4 files ahead** of the workers. As soon as file *n*
  finishes copying, parsing of *n* starts while the copier moves on to *n+1* — copy I/O and parse
  CPU overlap instead of summing up. Local temp usage is bounded by the 4 files in flight, not by
  the size of the corpus.
- A staged copy is deleted the moment the last parsing task for that file finishes, so disk usage
  drops during a long run instead of growing to the whole input size.
- `auto` skips staging for a **single file over 500 GB** (it would double your disk usage for
  nothing) and prints a line saying it reads that file in place. Force it with `--stage on`.
- Copies run 8 MB per read and print a running MB/s, so you can see the link speed.
- The staging dir is removed when the build ends — including on error (RAII guard). If a run is
  `kill -9`'d, its copies stay behind; the next `build` reclaims any `pii-graph-stage-*` directory
  whose files have not been touched for 12 hours (a live copy updates mtime every second, so
  concurrent runs are never touched).
- Staging happens before a file is parsed, so segment output is **byte-identical** to reading the
  files in place — you can switch `--stage` back and forth between runs on the same corpus.
- For inputs already on a local SSD, `auto` stages nothing: the copy would only add I/O.

### One row must be one person

A phone number must lead to exactly the names on its own row. The old code decided each cell's
type **on its own**, so any 2–4 character Chinese value became a "name" — a `工作单位` column
holding `青羊分局` / `金牛分局` produced a second, fake person on every row, and querying that
row's phone returned two names.

Column type is now decided **per column, by majority vote over a 200-row sample**:

- A header the parser recognises wins (xls/xlsx header row, `CREATE TABLE` columns, CSV header).
- Columns the header does not explain are voted on: ≥50 % of values must look like an ID card /
  phone / address / postal code; **≥80 % must look like a person name**.
- The name test rejects organisation and status values (`分局 派出所 公司 银行 医院 学校 中心
  街道 社区 已 未 注销 死亡 迁 备注 …`) and long text, while still accepting 2–9 CJK characters,
  ethnic-minority names (`阿卜杜拉买买提`) and export suffixes (`张0`, `赵六2`).
- A column that cannot be typed is **dropped** rather than guessed. The only exception: if a row
  ends up with no name at all, one name-looking cell from an untyped column is used.
- Text/CSV files and SQL dumps **without** `CREATE TABLE` use the same vote, so all three input
  formats type columns the same way.

To see it for one file, row by row (each line should contain exactly one name):

```bash
./target/release/pii-graph scan --input /path/to/sample.xls --show 20
```

```
   L1     name=张伟  idcard=510104199001011234  phone=13900001234  address=四川省成都市青羊区示例路1号1栋1单元101室
   L2     name=李娜  idcard=510104199202022345  phone=13900005678  address=四川省成都市金牛区第2号2栋2单元202室
```

**A database built by an older version keeps the wrong mapping — rebuild it** (`build --db ...`
writes a new generation; the old one stays around for rollback until the next build).

### Columns lie: fields are recognised by shape, not by position

Column voting fixes a *consistently* wrong header. Real exports are worse than that: the header
shifts by one column on page 400, a cell holds two values, the ID column carries a mobile, the
address column carries a postcode. Any parser that only trusts column order corrupts those rows —
and a corrupted row is exactly how one person's phone ends up attached to someone else's name.

Every cell is therefore typed **twice**: once by its column, once by its own shape
(`src/parse/detect.rs`). The shape verdict wins when it is strong (confidence ≥ 80):

| Shape | Confidence | Notes |
|---|---|---|
| 18-digit ID with a valid checksum | 100 | birth date is re-validated; an impossible date is kept but flagged |
| 18-digit ID with a bad checksum | 80 | kept and flagged — bad IDs exist in real corpora |
| 11-digit mobile (`1[3-9]…`) | 95 | |
| Landline with area code (`028-86661234`) | 88 | |
| Address (≥2 of 省/市/区/街/号/栋/单元/室, or keyword + house number) | 82–90 | digits are never stripped |
| 15-digit legacy ID with a real birth date | 70 | |
| `YYYYMMDDHHMMSS` / `YYYYMMDDHHMM` | **dropped** | `20030901000000` is a timestamp, not a person |
| 2 CJK characters | 62 | only used as a fallback, never overrides a column |
| 3–4 CJK characters | 50 | a company name looks like this too, so it cannot be strong evidence |

Two rules keep this from making things worse:

- **A cell that is one value gets reclassified; a cell that is a list does not.** `示例路12号,张三`
  is still split as a list, so the name is not swallowed by the address branch.
- **Address is tested before postcode.** The postcode branch would otherwise read
  `…11栋1单元401室` as postal code `111401`.

#### One row, several people

When a row yields **two or more distinct ID cards**, it is split into that many records, aligning
the k-th name with the k-th ID, phone, address (each kind keeps its own cursor, so a phone is never
copied onto two people). Family-member names stay with the first record instead of joining the
alignment. A sibling problem — one name, four IDs — keeps the name with the first ID only; the
remaining IDs are dropped rather than glued to a person they do not belong to.

`--format` is unchanged (`auto` still sniffs labeled / delimited / SQL / workbook), the recognition
layer sits inside `field_to_entities` so **all** input formats get it.

#### Parser version

`PARSE_VERSION` (`src/parse/mod.rs`) is part of the resume fingerprint. Bump it whenever the
value → entity rules change: old checkpoints and old paragraph caches are then discarded instead of
being replayed into a database that would be half old-rules, half new-rules.

### Precheck: skip files that hold no people

A tens-of-TB share is mostly *not* the data you want: logs, HTML reports, archive lists, empty
tables, `CREATE TABLE`-only scripts. `build` therefore looks at the **first 500 KB of every file
before doing anything else**, and skips files it cannot get a single usable record out of:

```
  预检跳过 b.log（72.0 B）：前 72.0 B 内认不出姓名/电话/身份证/地址，或没有一条能提取出 2 个以上字段的记录
  预检：跳过 2 / 5 个文件（129.0 B 不读、不拷贝），保留 3 个
```

- A "usable record" means the same parser used for ingestion extracted **2+ fields** (name, phone,
  ID card, address, postal code, operator). Rows with one field are dropped by ingestion anyway,
  so nothing real is lost.
- The check runs **before** the staging decision, so a skipped file is never copied to local disk —
  that is the whole point on a network volume.
- If the head yields nothing, `build` keeps reading **only when there is a reason**:
  - `.sql`: while the file still looks like a dump (`INSERT INTO` / `CREATE TABLE` / `LOCK TABLES`
    / starts with `--`) it reads on, up to **32 MB**, because MySQL dumps put hundreds of KB of
    comments and DDL before the first `INSERT`;
  - plain text: reads on to **4 MB** only if the head mentions 姓名/身份证/电话/地址, i.e. it looks
    like an export with a long preamble.
  Junk files never trigger this, so their cost stays at 500 KB.
- Spreadsheets (`.xls/.xlsx/.xlsm/.xlsb`) are binary containers — they are handed to the workbook
  parser unchecked instead of being judged by a text precheck.
- Turn it off with `--precheck off` if a run should touch every file regardless.

`--db` defaults to `db` on every subcommand, so the short form works out of the box:

```bash
./target/release/pii-graph build --input /path/to/sg1      # writes ./db
./target/release/pii-graph serve --seg                     # serves ./db on :8787
```

**Parallel parsing is deterministic.** A file's format and column mapping are decided **once**, on
its first 200 lines, and every worker range reuses that decision (`DelimParser::from_layout`). Text
files are cut into 16 MB ranges aligned to line boundaries, each range numbers its own records, and
the main thread re-bases them in range order. `--threads 8` and `--threads 1` produce
**byte-identical** segment files (verified with `cmp`), so you can use all cores without thinking
about it. SQL dumps and spreadsheets are not byte-splittable and stay whole-file.
Pointing `build` at an existing segment directory **rewrites it**; there is no per-file resume
in v2 yet (v1 `ingest` has it).

`ingest` flags: `--input` (repeatable), `--format auto|labeled|delimited|sql|regex`,
`--pattern`, `--workers 0` (0 = auto), `--per-disk 2`, `--ckpt-secs 5`, `--batch 200000`,
`--limit N`, `--resume`, `--reset`.

Disk tuning: NVMe/SSD `--per-disk 4~8`; spinning disk `--per-disk 2`. The flag applies per
physical device, not globally.

## Usage

### Batch-edit file timestamps (`tools`)

Sample files that get copied around end up with meaningless timestamps. This normalizes both the
**mtime** and the **birth time** (on macOS the birth time is written with `setattrlist(ATTR_CMN_CRTIME)`,
so no Xcode `SetFile` needed):

```bash
pii-graph tools --date "1970-01-10 00:13:33" --input a.txt b.txt c.dmp
pii-graph tools --date "2020-01-01" --input data/*.txt --dry-run   # preview only
```

| Flag | Meaning |
|---|---|
| `--date` | Target time in local timezone: `YYYY-MM-DD` or `YYYY-MM-DD HH:MM[:SS]` (`T` separator accepted) |
| `--input` | One or more files (globs are expanded by the shell) |
| `--dry-run` | Print `before → after` without touching anything |

Times are interpreted in the local timezone and verified by re-reading `stat` afterwards; impossible
dates such as `1970-02-30` are rejected instead of being silently rolled over by `mktime`. If the birth
time cannot be written (old filesystem, file not owned by you), only the mtime is changed and the output
says so.

### Legacy Oracle export files (`.dmp`, exp 9i/10g)

`imp` needs a running Oracle instance and `impdp` refuses a 9i dump. These old dumps are
**semi-plain-text**, so they can be read directly — no database, no driver, no `imp`:

```bash
# 1) extract: one TSV per table, with the Chinese column names this system already understands
pii-graph dmp --input /path/to/scgi.dmp --out ./data/dmp-out --resume

# 2) ingest: the normal build pipeline (segments, resume, hot reload) does the rest
pii-graph build --db ./data/db4 --input ./data/dmp-out --threads 8
```

| Flag | Meaning |
|---|---|
| `--input` | the dump itself |
| `--out` | where the TSVs go, default `./data/dmp-out` |
| `--tables A,B` | only these tables (case-insensitive); omitted = all |
| `--min-ents` | minimum entities per row to keep it, default 2 |
| `--scan` | inventory only (rows / hits per table), write nothing |
| `--show N` | print the first N decoded rows of every table, to check column alignment |
| `--resume` | continue after an interruption, from the last fully extracted table |

Layout of the file (measured on `EXPORT:V09.02.00`, GBK): every record starts with `\n` and is

```
\nCREATE TABLE "AA01" ("YAB003" CHAR(4), ...)          ← plain DDL: names and types
\nINSERT INTO "AA01" ("YAB003", ...) VALUES (:1, ...)  ← bind template: column order and count
<column description block>                             ← first two bytes are the column count (u16)
<row block>
```

Three details of the row encoding matter, and all three were found the hard way:

* a value is `u16 little-endian length` + raw bytes;
* **`0xFFFE` means NULL**, not "zero length" (reading it as zero-length shifts every following
  byte by two and the whole block drifts);
* **`0x0000` ends a row**, **`0xFFFF` ends the block**, and the block is followed by the `\n` of
  the next record.

The column description block varies in length with the column count and types, so it is not worth
fully reverse-engineering: the parser pins it down via "it starts with `u16 == column count`", then
self-synchronises the row start within the following 1 KB by requiring that rows walk cleanly,
cross-checked against the declared column types (`DATE` is 0 or 7 bytes — an almost unambiguous
signal).

Value decoding: `VARCHAR2/CHAR` is GBK (ASCII takes a fast path); `DATE` is
`century+100, year+100, month, day, hour+1, minute+1, second+1`; `NUMBER` is
`exponent+65` (top bit = sign) followed by base-100 digits with a `+1` bias.

**The column names are codes like `AAC003`, so the names alone cannot be mapped to fields.** Every
table is profiled over 300 rows first: a column whose values are >60 % 18/15-digit ID numbers is an
ID column; a name column must additionally have well-spread values (this is what stops
`民族=汉族` / `学历=本科` two-character columns from being read as person names). `--show` lets you
verify the inference.

Known limits:

* 15-digit legacy IDs are stored as-is (the key stays 15 digits) — they are **not** expanded to 18,
  so old and new data remain two separate nodes in the graph;
* the character set comes from the source database; GBK is assumed here, with a UTF-8 fallback;
* it is a single sequential pass, so throughput is the disk: a 38 GB network volume (~10 MB/s)
  takes about an hour, a local disk much less. After an interruption `--resume` redoes at most one
  table.

### Web UI

| Action | Effect |
|---|---|
| type a name / phone / ID / address → Enter | **exact match only**: a node is a hit when its normalized value equals the query, so searching `李刚` never drags in `李刚甲` / `李刚乙`. Prefix (and, failing that, substring) results are returned *only* when nothing matches exactly, are labelled `prefix` / `contains` on the wire, and the UI says so. **First screen is two levels only** (center + one ring); the server forces `depth=1` on every search |
| only remember a few characters in the middle of an address (`示例花园`) | only when exact and prefix both miss does it fall back to a **substring scan** (v2 segment, capped at 250 ms / 4×limit); the hit is the address node itself, never a digit fragment matched into another kind |
| type a keyword with pasted spaces | leading/trailing whitespace is trimmed on both sides — plain spaces, full-width `　` and the zero-width characters that come along with a copy from a spreadsheet — and the box is rewritten so you can see what was actually searched. A query that is nothing but spaces does nothing instead of blanking the canvas |
| click a node | expand one more level (hard stop at 3) |
| `+N` badge | how many children are still collapsed |
| hover a node | it lights up together with its **1-hop neighbours**: each neighbour gets a coloured halo, the edges to it thicken, everything else fades — the fastest way to see "what else is bound to this phone" without clicking |
| **long-press a phone node** (touch screen) | opens the dialler with that number, in 2D and in the 3D sphere alike; `400`/`800` service numbers are not dialled (see the next section) |
| drag a node | only the grabbed node is pinned under the cursor; its 1-hop neighbours are **pulled by the springs**, so the cluster stretches and settles instead of sliding as one rigid sheet. On release the edges snap back over a few frames |
| `Alt + click` a node | removes that node and its edges **from the current view** — a reading aid, not a delete: nothing in the database changes and it comes back on the next search or reload |
| **right-click** (empty canvas or a node) | a context menu: `自动布局` (auto-layout), `适配视图` (fit view), and on a node also `复制文本` / `展开下一层` / `从视图移除`. `Esc` or a click elsewhere closes it |
| **auto-layout** (context menu) | re-solves the whole picture in four steps: ① a **sectored, banded** tree seed — each parent's children get a share of the parent's angular sector proportional to their subtree leaf count, then fill concentric bands (at least 76px of arc per sibling; when a band is full the next one opens up just one band-gap further), so every parent→child edge has a hard upper bound and heavy branches simply own wider sectors; ② a light force pass that only tidies locally, with target edge lengths derived from the two endpoints' degrees and capped at 200px — never from the current positions, which is what used to make the picture drift wider on every query; ③ **density evening**: local density is measured as the distance to the 3rd nearest neighbour, and anything denser than the graph-wide median is pushed away from its neighbours (push-only, so branches are never re-compacted); ④ edge/node avoidance, a time-boxed crossing pass and repeated overlap settling, then a global tighten whenever spacing still holds. Several restarts, best score wins. The menu reports the median edge length, the p90/p50 stretch and the crossings it could not remove |
| query a **phone or ID number**, at **any depth** | every edge that leaves a *deterministic* node (phone / ID card) towards a *unique* node (another ID card, mobile number, house-number address) gets an **arrowhead plus a flowing dashed line** — purple = ID card, red = phone, cyan = address. Level 1 is drawn, and so is level 2, 3, N: drill phone → ID → another phone → another ID and each hop keeps its own arrow, so the deterministic chain is readable end to end. The far end of the arrow is always the deeper node. Names and postcodes stay plain lines, and a name query never animates |
| drag empty space / wheel / double-click | pan / zoom / focus |
| top **`🌐 3D`** button (or press `3`) | turns the same picture into a **three-dimensional sphere**: the seed stays at the centre, its 1-hop neighbours are spread on the inner shell and deeper hops move outward, all drawn in perspective. Drag rotates the ball (yaw left/right, pitch clamped to ±77°), the wheel zooms (35 %–400 %), `适配` / double-click resets the angle. Clicking, `Ctrl+click`, `Alt+click`, 1-hop hover highlighting and the flowing drill-down arrows all behave exactly as in 2D |
| **tap `Ctrl` twice** | clear everything: canvas, hit list, search box and the `?q=` in the address bar. A tap means down→up under 350 ms with no other key or mouse button in between, and the two taps must be under 450 ms apart — so holding `Ctrl`, `Ctrl+C` and `Ctrl+click` (copy) never clear by accident |
| expand a level | new children are seated on **concentric rings around their parent**: a ring takes as many nodes as fit at an 82 px arc, the next ring opens further out when it is full, and the parent→child link therefore stretches with the child count instead of stacking 40 children on one circle. The force simulation (whose spring rest length is each child's ring radius) and a crossing-reduction pass then settle the fan |
| `Ctrl/⌘ + click` a node (or a neighbour row in the detail panel) | copy that node's full text to the clipboard — handy for pasting an ID into another tool |
| node icon | one shape per kind: person = name, card = ID number, mobile = phone, house = address, envelope = postcode, briefcase = case handler; the glyph is near-white with the kind colour on its key detail, so the tinted disc does the colour coding. Icon size and the `+N` badge carry the hit count |
| ID badge `♂` / `♀` | gender decoded from the ID number (17th digit odd = male, even = female; 15-digit numbers use the last digit), shown as a blue/pink badge on the top-left of the icon and repeated in the hover tip and detail panel |
| top `🏷 类型` popover | six chips (same icons) switch kinds on/off; only the first four are on by default |
| `± 位数` | keep only 18-character ID numbers and 11-digit phones (drops row serials and placeholders) |
| `ⓘ` (top right, or press `i`) | the database scale — records / nodes / edges and the per-kind counts — is hidden by default and only shows on hover or click, so the header stays clean |
| `[` / `]` | toggle the left (hits + legend) / right (detail) panel; both start hidden so the canvas gets the whole window, the choice is remembered in `localStorage` |
| `?q=赵六&expand=phone,address` | shareable link that auto-expands the first child of each kind |
| `?q=赵六&panels=left,right` (or `panels=1`) | open the link with the side panels already visible |

Search first decides **what the input is**, then picks the spaces to look in: all digits → postal /
phone / ID card (by length); two or more address keywords (省/市/区/街/号/栋/单元/室…) → address only;
any other CJK text → name + agent + address prefix. A full address can therefore never be reduced to
`111401` and answered as a postal code.

#### Node shape checks, and where an ID card is from

Every node is checked against the shape it claims to have before it is drawn, so one badly parsed column
cannot fill the canvas with fake people:

| Kind | Must look like | Otherwise |
|---|---|---|
| name | Chinese characters only, no digits; Latin names spelled in letters | codes such as `C1010251006363`, `110101`, and organisation names (`…公司`, `…大厦`) are rejected at import time; a name with a trailing duplicate serial (`张2599`) is still stored separately — dropping the digits would merge many different people into one — but it is **never drawn** |
| ID card | 18 digits, real province code, real birthday, age 0–100 | `510104209901011234` (born 2099) and placeholder ids are dropped |
| phone | mobile `1[3-9]` + 9 digits; landline = real area code (`010`/`02x`/`0[3-9]xx`) + 7–8 digits not starting with `0` | `0100002961` (a unit code) is not a phone |
| postcode | 6 digits starting 1–8, not all the same | `000000`, `999999` are noise |
| address | 4+ characters | — |

Hovering an ID node shows **where the holder is from** (decoded from the first six digits, province /
city / district), the birth date, the age and whether the checksum digit matches; the right-hand panel
shows the same rows. Toggling `± 位数` turns these checks off if you want to see the raw junk as well.

#### Longer links when a node has many children

A node with a wide fan-out (an address shared by 60 people, a name reused by dozens of records) used to
have every child dropped at the same 110 px spring length, so the whole fan collapsed into a blob. Now the
parent→child distance is a function of how many children there are: each ring takes
`max(6, ⌊2πr / 82⌋)` nodes, and once a ring is full the next one opens 82 px further out. The link length
is therefore *derived*, not fixed, and the spring inside the simulation uses exactly that radius as its rest
length (`node.homeR`), so the force pass can no longer pull the fan back into a pile.

The alternative — one ring whose radius grows linearly with the child count — was tried and rejected: 40
children need `82·40/2π ≈ 522 px`, and at 70 children the ring is wider than any window, so «适配视图»
has to zoom to 35 % and the nodes end up 18 px apart on screen anyway. Concentric rings keep the same
arc spacing while staying 2–3× more compact, which keeps the auto-fit near 100 %.

#### Click again to fold a node

The first click on a node fetches its children (one more ring, hard stop at three). Clicking it **again**
hides the children that hang off nothing but this node — the ones that were only bloating the canvas —
and leaves the shared ones in place. The node keeps a `+N` badge, so one more click brings them back.

#### What is drawn by default

Out of the box only four kinds appear: **name, ID card (18 digits), phone (mobile only), address**.
Postcode and case handler stay off, and the `± 位数` button additionally drops ID numbers that
are not 18 characters — in real libraries those are mostly row serials and placeholder numbers such as
`51010000000000`, not identities.

The ID rule is **hard** and independent of `± 位数`: an 18-character number whose birth segment is all
zeros (`51010400000000012X`, `000000000000000000`), whose month/day is 0, or that would put someone in
the future or past 100 is never painted — neither as a neighbour nor as the seed you searched for.
It is a placeholder, not a person. `± 位数` only tightens things further (checksum), so turning it off
does not bring those back.

Phones are stricter than "11 digits": only numbers that match a real mobile prefix (`1[3-9]` + 9 digits)
are drawn. Landlines, 400/800 service numbers and unit codes that happen to normalise to 11 digits are
kept in the graph data but never painted — digit count alone cannot tell them apart, the prefix can. A
node left with no visible neighbour after that filtering is hidden too, so you never get a lone address
dot whose only phone was a switchboard. The detail panel's phone list follows the same rule. Both choices are stored per
browser (`localStorage: pii.kinds`, `pii.strict`), and toggling a kind re-runs the query with `kinds=…`
so the server never spends neighbour slots on kinds you cannot see. The node you searched for is always
drawn, even when its own kind is switched off.

**"It has linked nodes, but none of them can be drawn" is stated explicitly.** When the shape rules
filter away every neighbour of a node, the canvas keeps a single lonely dot while the detail panel
still says "linked nodes: 2" — which looks like lost data. That case now comes with a reason list and
an override:

```
"示例市示例区示例路3号3栋2单元502号" has 2 linked node(s), none matches the shape rules
  name 张22 (contains digits) · phone 02886661232 (not a mobile number)
  [ Show these 2 anyway ]
```

One click reveals that node's off-shape neighbours with a **dashed amber ring**, so you can tell they
are not compliant data; the override resets on the next query. The detail panel also carries a
"Hidden on canvas · N" section listing each filtered neighbour with its reason, so the rules never act
silently. The `nodes / edges` counter in the corner only counts what is actually painted.

The `+N` badge on a ring node is the number of children still collapsed, so you can tell at a glance
whether a branch is worth opening. Each click on a node adds exactly one more ring; the hard stop is
three rings total.

#### Long-press a phone node to call it

Reading a graph on a phone and wanting to call the number you just found are the same moment. So **hold
down on a phone node** for about 0.55 s and the system dialler opens with that number already stripped to
digits (no spaces, dashes or `+86`).

| Detail | Behaviour |
|---|---|
| Trigger | pressed and **held for 550 ms** without moving more than **12 px**; any movement is a pan/zoom, not a call |
| What can be dialled | phone nodes only, and only in a dialable shape: an 11-digit mobile number starting `1[3-9]`, or a landline whose area code is `010` / `02x` / `0[3-9]xx` followed by 7–8 digits that neither start with `0` nor repeat one digit (e.g. `02886661232`). `400`/`800` service numbers and truncated leftovers are never dialled |
| 2D / 3D | the same hit test (`pick` / `pick3`) backs both views, so long-press works inside the sphere too |
| Android | the system fires a `contextmenu` first; that is taken as "call this", not as a request for the right-click menu |
| iOS | goes through the 550 ms timer; when both paths fire, a 1.2 s dedupe keeps it to **one** call |
| After dialling | the synthetic `mouseup` / `click` the browser sends afterwards is swallowed for 900 ms, so the node is not selected or expanded by accident |
| Prefer a button | the detail panel shows `拨打 📞 13900001234` on a phone node; when the value is not dialable it says `不是可拨打的号码` in red instead |
| Hover tip | on a touch device the tooltip gains a `长按拨打` line so you can tell a node is callable |
| Desktop | only `touch*` events are bound, so mouse dragging, the right-click menu and copy are unchanged |
| Canvas | the long-press magnifier and text selection are disabled (`-webkit-touch-callout` / `user-select`), so iOS does not pop a selection handle first |

#### Scan a phone number on a phone

On a phone the search box grows a scan icon on its right edge. On a desktop (wide viewport + mouse) the
icon is not displayed at all, so the original input area does not move by a single pixel. The sheet has
two tabs: **Code** for QR/barcodes and **Text** (OCR) for numbers printed on paper or shown on a screen.

| Detail | Behaviour |
|---|---|
| When it appears | viewport ≤ 860px, or a coarse pointer (`pointer: coarse`); the input reserves 38px on the right so the text never slides under the icon |
| Trigger | tap the icon → a viewfinder opens and the rear camera starts (`facingMode: environment`) |
| Two modes | **Code** decodes QR/barcodes; **Text** runs on-device OCR over the live frame (throttled, serial) for printed digits. `Camera / Album` tries the active channel first and only falls back to the other when that image yielded nothing, so a failed QR scan does not download the OCR engine |
| Codes understood | QR, Code 128 / 39 / 93, EAN-13 / 8, ITF, Codabar, PDF417, Data Matrix, Aztec. The native `BarcodeDetector` is used when present (faster, more symbologies); otherwise it falls back to `jsQR` (QR only) |
| Picking the number | the first 11-digit mobile found in the decoded/OCR text. `tel:+8613800001234`, `TEL;CELL:13800001234`, `138 0000 1234`, `138-0000-1234`, full-width digits and a 13-digit `86`-prefixed form all work; it **never slides an 11-digit window out of a longer digit run**, so an 18-digit ID glued to a number cannot produce a fake one |
| OCR misreads | in Text mode, only when the raw text yields no number, common confusions are normalized (`O/Q→0`, `I/l/|/!→1`, `S→5`, `B→8`, `Z→2`, `g→9`, and `.`/`_` between digits removed) and the same exact-11-digit rule is applied; ordinary words are therefore not forced into fake numbers |
| After a hit | the number is put in the search box and the query starts immediately; the toast shows it masked as `138****1234` |
| No camera | an insecure page, a denied permission or a WebView without `getUserMedia` each get their own explanation, and `拍照 / 相册` lets you decode a photo instead |
| No code found | "nothing decoded" and "decoded but no 11-digit mobile inside" are different messages; the viewfinder stays open so you can keep scanning |
| Battery | the capture loop runs at ~6 fps and downscales to 480px before decoding; closing the sheet or backgrounding the tab stops the camera instantly, and it resumes when you come back |
| Privacy | a decoded number stays in memory for the fill and the query only — never written to `localStorage`, never logged; every example here is synthetic |
| Offline | `jsQR` (130 KB, Apache-2.0) ships under `web/vendor/` and loads on the first Code scan. Text mode uses Tesseract.js 5.1.1 plus an int-quantized English model — about 7 MB actually fetched per device (worker, one SIMD/non-SIMD WASM core, `eng.traineddata.gz`), all committed under `web/vendor/tesseract` and `web/vendor/tessdata` with their Apache-2.0 licenses; it loads only when the Text tab is opened or a photo has no decodable code, and the WASM worker is terminated when the sheet closes. No CDN or third-party OCR service is involved |

#### Three-dimensional sphere view

The **`🌐 3D`** button (shortcut `3`) swaps the 2D picture for a sphere **in place**: the node you searched
for always sits at the centre, its 1-hop neighbours are spread on the inner shell (0.72 of the unit radius),
deeper hops move outward up to the surface (1.0), and the nodes are still tied by their edges as springs —
plus a randomised repulsion over the surface, then re-normalised back onto the sphere. It is a real sphere,
not a 2D drawing pasted inside a circle.

| Action | Effect |
|---|---|
| drag | rotate: yaw left/right, pitch up/down (clamped to ±77°, it never flips over) |
| wheel | zoom 35 %–400 %; the HUD reads `三维球 · 112%` |
| `适配` / double-click | reset the view (yaw 0.55, pitch −0.30, zoom 1) |
| click / `Ctrl+click` / `Alt+click` / hover | identical to 2D: expand one more level, copy the text, drop the node from the view, light up the 1-hop neighbours |
| phone / ID drill-down edges | the arrowheads and the flowing dashed line are kept, still pointing away from the root |

Two details that keep a ball readable: labels are drawn only for the near side, the seed, the selected and
the hovered node, with collision culling — the far side of the sphere would otherwise turn into a smear of
text — and the `+N` badge follows the same rule. Depth fades distant nodes (alpha 0.45 → 1.0), so it is
obvious what sits in front. Switching back to 2D keeps the 2D coordinates; the sphere is re-solved only when
the graph itself changes (search, expand, delete), never on a mode toggle. Everything lives in the single
`web/index.html`: no 3D library, no network access.

#### Incoming-call linkage: the last 10 callers' name / age / address, right under the search box

When an iPhone and a Mac relay calls, macOS records them in `CallHistory.storedata`. `serve` watches that
database by default: it takes the **last 10 distinct numbers** (repeat calls from the same person collapse to
the newest one), looks each of them up in the graph and renders one card per person under the search box:

```
Time:    2026-12-29 16:50:49
Name:    Example Name  28 yrs
Phone:   13800001234  ⧉        <- click the icon to copy
Address: 1 Example Road, Some City (illustrative)
```

A new incoming call immediately puts its card **first** (with a pulsing "On call" badge) and searches that
number automatically; clicking any card searches it. `⌃` collapses the panel (remembered in localStorage),
`×` hides it for the session.

| Rule | Detail |
|---|---|
| Loopback only | The TCP peer must be loopback **and** no forwarding header may claim an external origin (`cf-connecting-ip` / `true-client-ip` / `x-real-ip` / `x-forwarded-for`); `Host` must be `127.0.0.1` / `localhost` / `[::1]`. Requests through a domain name or a cloudflared tunnel only ever get `{"on":false,"why":"remote"}` |
| One account | `xxyxx` by default, change with `--callin-user`; anything else gets `{"on":false,"why":"user"}` |
| Window | `--callin-window` seconds (60 by default); only calls that fresh are marked "On call" and auto-searched — older ones are still listed, just with their timestamp |
| Incoming only | `ZORIGINATED = 0`, falling back to `ZCALLTYPE = 1` on older schemas |
| Nothing persisted (server) | Numbers live in process memory only (2 s call cache, 5 s client poll; the number→person aggregation is cached 5 min, at most 1024 entries), never written to disk, audit log or stdout; logs carry a `138****0000` mask |
| Mobile numbers only | A number counts as a mobile only if it is 11 digits, starts with `1` and the second digit is 3-9. Landlines (`028…`), service numbers and junk are never queried or listed — in a 4.2 B-record graph they resolve to nobody and only burn IO |
| Only cards that resolve | A card with neither a name nor an address is dropped on the server (the number is unknown, or links to a bare phone node), so the panel no longer shows "number not in graph" placeholders. The limit applies to *useful* cards, so you still get up to 10 |
| Manual delete | Each card carries a `✕`: once deleted it stays gone across refreshes (kept in the browser's `localStorage` under `pii.calls.hidden`, keyed by number → time of the deleted call, expiring after 30 days). A **new call from the same number** shows up again and clears that record |
| Browser-side cache | Only on loopback (`127.0.0.1` / `localhost` / `[::1]`) with the matching account, the current cards are kept in the browser's `localStorage` (key `pii.calls.cache`, fingerprint `loopback|<account>`, expires after 12 h). A hard refresh paints them immediately (tagged "cached") and re-fetches for real ~1.2 s later. Switching account, closing the panel with "×", logging out, or coming in through the domain drops that cache at once |
| Where age comes from | The birth date of the ID-card neighbour one hop away (18-digit only; legacy 15-digit codes are never padded). No linked ID card → name and address only |

```bash
pii-graph serve --db ./data/db4 --seg --web ./web --port 8811 \
  --callin-user xxyxx --callin-window 60        # defaults, may be omitted
pii-graph serve ... --no-callin                 # disable
pii-graph serve ... --callin-db /path/CallHistory.storedata
```

**Grant permission first.** `~/Library/Application Support/CallHistoryDB/` is TCC-protected; without it `open`
fails with `Operation not permitted`. Add the program that runs `pii-graph` (the terminal you launch it from, or
the `pii-graph` binary itself when started by Finder/launchd) to System Settings → Privacy & Security →
Full Disk Access, then restart `serve`. Startup prints the verdict:

```
来电联动：开启（帐号 xxyxx · 窗口 60 秒 · 仅 127.0.0.1 直连）· ~/Library/.../CallHistory.storedata · 可读
```

Reads go through `/usr/bin/sqlite3 -readonly -json` — a child process that inherits the parent's TCC grant, so
the binary needs no linked sqlite and can read concurrently with the system's writer. To check by hand:

```bash
sqlite3 -readonly -json ~/Library/Application\ Support/CallHistoryDB/CallHistory.storedata \
  "SELECT ZADDRESS, ZDATE, ZDURATION, ZCALLTYPE FROM ZCALLRECORD ORDER BY ZDATE DESC LIMIT 3;"
```

`ZDATE` is Core Data time (seconds since 2001-01-01); add `978307200` and format as unixepoch.

### HTTP API

| Endpoint | Purpose |
|---|---|
| `GET /api/search?q=赵六&limit=20&kind=name` | exact match, falling back to prefix / substring only when exact misses; every node carries `match: exact\|prefix\|contains` |
| `GET /api/graph?q=赵六&depth=3&fanout=40` | subgraph from a keyword (depth ≤ 3) |
| `GET /api/graph?seed=<hex id>&depth=1&fanout=40` | subgraph from a node (click-to-expand) |
| `GET /api/node/{hex}` | node detail + grouped neighbours |
| `GET /api/neighbors/{hex}?kind=phone&limit=50&offset=0` | paged neighbours |
| `GET /api/calls?limit=10` | the last 10 incoming numbers plus each caller's name / age / address from the graph (**only** for loopback + the `--callin-user` account; otherwise `on:false` with no numbers at all) |
| `GET /api/stats` | totals per kind, record count, link count |
| `GET /api/health` | liveness |

### Debug a single missing person

`grep` finds a name in the dump, the web UI does not. `why` prints the raw line, what each
parser makes of it, which one `auto` would pick, and whether the name exists in the DB:

```bash
./target/release/pii-graph why --input /path/to/sg1 --text 王小明 --db ./data/db3
```

```
-- /path/to/sg1/PART.A01.txt:188423 --
   原文：姓名：王小明 身份证：510107199001011234 电话：13900002222 地址：…
   标签式 → 4 个实体：name=王小明  idcard=510107199001011234  phone=13900002222  address=…
   分隔符 → 不成立
   auto 走的是：标签式
   ✅ 会入库
```

If it says `❌ 被丢弃`, the row genuinely never reached the store. If it says `✅ 会入库` but
the name is not in the DB, the file was processed by an older build (or skipped via a
checkpoint) — rebuild with `--reset`.

### Diagnose "0 records"

`ingest` can read a directory, exit cleanly, and still store nothing. `scan` shows why,
without writing to any database:

```bash
./target/release/pii-graph scan --input /path/to/dir --limit 20000
```

Per file it prints: size, extension, encoding (UTF-8 / GB18030), the first few raw lines
with Tab and `|` made visible, how many candidate delimiters the first line contains, which
shape it picked (labelled / delimited / SQL), three parsed rows with their entities, and how
many of the sampled lines produced ≥ 2 entities. If nothing parses, the last line of the
report says so and prints the dropped sample.

Three failure modes and what they look like:

| Symptom | Cause | Fix |
|---|---|---|
| `❌ 遍历输入失败：Permission denied` | macOS TCC blocks the directory for this app | grant Full Disk Access to the terminal / Doubao, then restart it |
| `0 个文件` | extension not in the whitelist, or wrong path | `scan` lists the extensions it accepts |
| files found, `0 条` | rows parsed to < 2 entities — wrong delimiter, wrong column order, or a fixed-width layout | `scan` prints the raw lines; then `--format delimited` or `--format regex --pattern` |

`--reset` no longer deletes anything until the input has been collected successfully, so a
typo or a permission error leaves the existing database untouched.

### Stop the server

```bash
./target/release/pii-graph stop --db ./data/db3      # graceful TERM, then KILL after 3 s
pkill -9 -f "pii-graph serve"                        # or force it
```

`serve` writes its PID to `<db>.pid`, so `stop` never has to guess. It sends SIGTERM
first; if the process does not exit within 3 s it escalates to SIGKILL (redb's file lock
is released by the kernel, so nothing goes stale).

**Why plain `pkill -f "pii-graph serve"` can silently do nothing.** When the server is
launched from a non-interactive parent — `nohup`, a supervisor script, a background job
wrapper, an IDE task — the child can inherit `SIG_IGN` for SIGTERM/SIGINT. Signal
dispositions are inherited across `exec`, so the process starts out *ignoring* SIGTERM,
and `pkill` (which sends SIGTERM) has no effect at all, with no error message. Current
builds install their own SIGTERM/SIGINT handlers, which overrides the inherited ignore;
for older binaries, or any case where the signal is filtered by a sandbox, `kill -9` is
the only guaranteed option.

### Coverage: was this file ever imported?

"X does not show up in the graph" is usually a coverage question, not a parser question. This prints what the current generation was built from, whether those files are still where they were, and how much of any given directory is still missing:

```bash
./target/release/pii-graph coverage --db ./data/db4 --against /path/to/sg --top 8
```

```
库：./data/db4（gen-1797138048662）
记录 144573868 · 输入 41.3 GB · 文件 43 个
源文件：仍在 0 个 · 已不在/不可读 43 个

对照目录：/Volumes/share/sg
  磁盘上 70 个文件 · 34.2 GB · 已入库 0 个 · **未入库 70 个 · 34.2 GB**
  按后缀：txt(70) 34.2 GB
  最大的未入库文件：
        6.6 GB  /Volumes/share/sg/CDJY.CC03.txt
```

Files are matched by **name + size**, so a copy that moved from one disk to another still counts as imported. Note that every `build` produces a new generation from exactly the `--input` set given; it does not merge the previous batch. To cover everything, pass all roots in one command.

### Wipe data

```bash
./target/release/pii-graph stop --db ./data/big-db   # a running server holds an exclusive lock
rm -rf ./data/big-db              # hard delete: the whole database
# or, keep the DB directory and rebuild from scratch on the next import:
./target/release/pii-graph ingest --db ./data/big-db --input ./data/real --reset
```

`--reset` deletes the database directory before importing, so nodes, records,
postings and checkpoints all start empty.

### Resume, skip, and when to use `--reset`

Checkpoints live **inside the database** (`META`, key `ckpt:<absolute path>`), so they travel with
the data and are committed in the same transaction — a crash can never leave a checkpoint ahead of
the rows it describes.

Running the same command again **without** `--reset` resumes by default (no `--resume` flag needed):

| Situation | What happens |
|---|---|
| File fully processed last time | **skipped whole**, counted in `跳过已完成 N 个` |
| Killed mid-file | reopens at the last checkpoint byte offset, `断点：N 个文件从中间继续` |
| File changed (size or mtime differs) | checkpoint ignored, **re-read from byte 0** |
| `--reset` | deletes the DB directory → data **and** checkpoints gone, full re-import |

Verified by `kill -9` at 192 k of 500 k rows: the rerun read only the remaining 233 760 rows and the
final `stats` still reported exactly 500 000 records — no gap, no duplicate.

Two consequences worth knowing:

- A skipped file is skipped **even if the parser has improved since**. If you upgraded and want the
  new parsing to apply, you must `--reset` (or delete the DB). The CLI says so explicitly.
  `build` (v2/v3) does not have this problem: `PARSE_VERSION` is part of its cache fingerprint, so a
  parser upgrade invalidates the cache instead of silently replaying old rules (see below).
- Re-reading without a checkpoint is safe but wasteful: identical records are dropped by the
  fingerprint table (`重复数据自动丢弃 N 条`), so the result is correct, it just costs the I/O again.

#### v2 `build` resume (paragraph cache)

`build` splits large files into 16 MB tasks, parses them in parallel, and writes each finished
task's result into `<db>/<gen>/jobs/`. A new run reuses that directory when the fingerprint
matches, so a killed build **continues instead of restarting**:

```
断点续跑：复用上一代目录 gen-1797086970488（已完成的解析分段直接回放）
  解析线程 8，任务 24 段（其中 9 段上次已完成，直接回放 · 断点缓存 0.24 GB）
```

- Fingerprint = `PARSE_VERSION` + format/pattern + the file list with size and mtime. Change any of
  them and the cache is discarded (stale generations are deleted at startup).
- The cache holds only a **prefix**: once `--job-cache-gb` (default 16) is exceeded, new tasks stop
  being cached, so resume always continues from the first uncached task. Expect ≈1.9× the input
  bytes for the cached part; 44 GB of input therefore caches roughly the first 8 GB.
- On success the cache is deleted; the generation is sealed and `CURRENT` switches atomically.
- `--job-cache false` turns it off entirely (nothing on disk, no resume).

#### Memory ceiling for the parse → merge queue

Parsed tasks are handed to the merge thread in task order. Before this bound existed the queue was
unbounded: one slow task made every later task pile up behind it, sixteen workers kept parsing
ahead, and after two hours a 32 GB machine had 28 GB of live parsed entities plus a nearly full
swap file. The allocator then failed inside `vm_map_enter` and aborted with the misleading
`malloc: *** error for object ...: pointer being freed was not allocated` — a crash with no bug in
the query/join code and no corrupted database.

The whole build now runs on one **split budget** (`--mem-gb`, default `0` = auto = physical RAM / 8,
clamped to 1–8 GB): queue 55%, sort buffer 25%, refs batches 15%, the remaining 5% for dictionaries
and stacks.

Why split it: the first version only capped the merge queue, and the queue could read `138 MB` while
the process was already at tens of GB — three other consumers were unaccounted for: the sort buffer
(`chunk`, which holds entities long after their queue accounting was released; now byte-capped at
25%), refs batches (12 bytes each, previously a fixed 48 M rows = 576 MB, now derived from budget),
and `cnt`/`ck` plus dictionary blocks, which grow with the entity count (GBs at a billion entities).

On top of that there is a **backstop**: the progress thread samples real RSS every tick and, once it
exceeds 80% of physical RAM, every parsed segment is spilled to disk regardless of the budget. On
macOS, once RSS approaches physical memory, malloc fails in `vm_map_enter` and reports the wildly
misleading `pointer being freed was not allocated` — that is exhaustion, not a double free.

RSS alone is a late alarm, though. What actually runs out first is **headroom** — free physical
pages plus free swap. The build now samples both every second (`sysctl -n vm.page_free_count
hw.pagesize vm.swapusage` on macOS, `MemAvailable` + `/proc/swaps` on Linux):

- at start, the budget is clamped to `headroom − 1.2 GB` (never below 512 MB), so a machine that is
  already busy does not get a budget it cannot honour;
- while running, a headroom under 1.2 GB spills every parsed segment to disk even if the budget says
  otherwise, and under 700 MB the merge loop pauses 150 ms and returns free pages to malloc;
- the progress thread prints one warning (at most every 30 s) with the real numbers instead of
  dying: `⚠️ 内存余量只剩 2.2 GB（空闲 1.3 GB + swap 888.0 MB）`.

That turns "abort after 48 minutes, everything lost" into "runs slower for a while".

#### When it aborts anyway: the build supervisor

`build` runs the real work in a child process (`PII_GRAPH_BUILD_CHILD=1`) and watches it. If the
child dies from `SIGABRT` / `SIGBUS` / `SIGSEGV` — the allocator abort above is the usual cause —
it re-runs the exact same command line up to 6 times with a 3→30 s backoff, and every restart
resumes from the on-disk state: ingested files are skipped by path hash, job caches and the parse
checkpoint are reused. Only the unfinished file is re-parsed. `Ctrl-C` and `kill` are not restarted;
ordinary errors (bad arguments, disk full, source changed between runs) keep their exit code and are
not retried either.

```
PII_GRAPH_NO_SUPERVISE=1        turn the supervisor off (one process, no child)
PII_GRAPH_BUILD_RETRIES=20      allow more attempts
```

The progress line now shows the real numbers:

```
  · mem 9.8 GB/32.0 GB (queue 2.1 GB · chunk 380.0 MB · refs 512.0 MB · budget 4.0 GB)
```

Old note (kept for context): the backlog is capped by `--mem-gb` (default `0` = auto = physical RAM / 8, clamped
to 1–8 GB). When the cap is reached the finished task is written to its resume file
(`<db>/<gen>/jobs/`, same format as the resume cache) and only a 16-byte "spilled" marker travels in
memory; the merge thread reads it back when that task's turn comes. Nothing blocks, so the ordered
merge can never deadlock against a full queue, and the progress line reports the backlog:

```
· 待合并 14 段 3.4 GB（落盘 9）
```

`--mem-gb 0.5` on a small laptop, `--mem-gb 8` on a big one. Threads above twice the core count are
now called out at startup, because extra threads do not parse faster, they only multiply the number
of tasks held in memory at once.

The merge side had two more cliffs of the same kind, both now disk-backed:

- the record table used to be one `Vec::with_capacity(recno * 6)` — a 280 M-record database reserved
  10 GB up front, a 2.8 G-record one tried to reserve 200 GB and aborted on the spot. It is now
  filled in sorted batches (`spool/ref-*.bin`, 12 bytes per entry) and written out as a k-way merge;
- the per-record source table (`orig.dat`) used to be buffered in RAM until the very end (8 bytes ×
  records = 22 GB at 2.8 G records). It is now written as records are produced.

Small databases are unchanged: below one batch of records, everything still happens in memory.

#### No source table (default), strict validation (default), parallel copying

All three exist to get a smaller database, a cleaner graph and a faster network volume. The defaults
are the recommended values.

- **`orig.dat` is off by default.** It stores "this record came from file N, line L" — 8 bytes per
  record, measured at **16.0%** of the database (1156.6 MB for a 44.3 GB input). End users look at
  people and relationships, not at source lines, so it is off unless you pass `--orig` for `audit`.
- **`--strict on` (default) drops illegal values during parsing**, instead of hiding them in the UI:
  - ID cards: 18 digits must pass the GB 11643 check digit, have a real birthday and a real province
    code; 15-digit legacy numbers are expanded and checked the same way; 14–22 digit "dirty" numbers
    (truncated, concatenated or float-rounded during export) are never stored;
  - phones: **structural check only** — 11 digits, leading 1, second digit `3–9`. The prefix table
    is deliberately *not* used by default: prefixes keep being allocated (China Broadnet only got 192
    in 2022 and was granted 1610 in 2026-01; `154`/`164`/`194` are reserved and can be activated at
    any time), so an ageing table used as a hard filter would silently drop real people on new
    prefixes. Add `--phone-segments on` (default `off`) to also drop reserved prefixes.

  Whatever got dropped is reported once at the end of the build:

  ```
  strict validation dropped: 12345 ID cards (bad check digit/birthday/province) · 678 phones (malformed)
  ```

  Fields are dropped, not rows: a legal name or address on the same line is kept.
  Use `--strict off` to keep the raw material, dirty numbers included.
- **`--copy-threads 4` (default) copies in parallel.** A single stream off an SMB volume measured
  **10 MB/s**, i.e. 22 hours just to copy 813 GB; several streams saturate the link.
  `--copy-threads 1` restores the old behaviour.

Existing generations are not rewritten in place (segments are immutable; deleting entities from one
means rewriting the whole generation), so cleaning up what is already stored happens on the next full
`build` with strict validation on — then delete the old `gen-*` directory.

#### Scan cache: a rerun does not walk the tree again

Replaying finished tasks still needs to know *which* files to parse and how to cut them up. Doing
that from scratch means recursively walking the input tree, reading the first 500 KB of every file
to pre-check it, and stat-ing everything — minutes to tens of minutes on a network volume, and it
was the reason a resumed build looked stuck at "computing sizes".

The scan result (file list, sizes, mtimes, task plan) is now saved to `<db>/plan-<key>.json`
immediately after the first scan. The next run prints

```
  跳过扫描与预检：沿用上次的清单（1181 个文件 · 44.3 GB · 1181 段 · 断点缓存 gen-…）
```

and goes straight to the parser — no directory walk, no pre-check, no size pass. The cache is
keyed by `PARSE_VERSION` + format + pattern + the input paths in order, so it never crosses
different inputs; it is deleted after a successful build, and `try_resume` additionally requires
that the cached generation still exists and still has no `manifest.json`.

One guard comes with it: on resume the cached file list is stat-ed once (stat only, no content read
— seconds for a thousand files, versus the minutes a full walk plus pre-check costs) and every size
must still match; the same comparison is repeated right before a task is actually parsed. A
mismatch stops the build with A mismatch aborts before anything is written (`源文件在两次构建之间变了，断点不敢用 … 加 --rescan 重新扫描目录后再建`) — replaying a byte
range cut against an old size would silently shift rows into somebody else's record.

`--rescan` throws the scan cache away and walks the tree from scratch (use it after the input
changed, or if you want the pre-check re-run).

### Thread count aligns itself with the unfinished part

The split plan was computed for one particular `--threads`, and the cache key carries the
"single-thread / multi-thread" bit. So for the **same `--db` and the same `--input`, as long as an
unsealed temporary part exists, the thread count is aligned back to the previous run** - bumping
`--threads 8` to `--threads 16` cannot throw away hours of already-parsed segments:

```
  temporary part gen-1797387443437 was built with --threads 4, aligning to 4 (the split layout is fixed; changing it means a full re-parse)
```

The single-thread <-> multi-thread polarity is handled as well (that flips the cache key, so both keys
are probed):

```
  found unsealed part gen-1797387443437 (last run: --threads 4): keeping its split and thread count, skipping the rescan
```

To really re-split with a new thread count, use `--rescan` (drops the scan cache and walks the tree
again) or `--reset`.

Scanning and pre-checking report progress while they run, so a slow volume is visible instead of
silent:

```
  ✓ 扫描完成：1181 个候选文件 · 用时 1m12s
  取大小：1000/1181 · 用时 8s
  预检：1000/1181 · 保留 998 · 跳过 2 · 用时 3m04s
```

Verified with `kill -9` twice on a 338 MB / 3.2 M-row set (24 tasks): 8 tasks cached after the
first kill, 11 after the second, and the finished run reported exactly `3 200 008` records with the
same entity counts and edge count as a clean build.

#### v2 `build --reset`

v1 `ingest` checkpoints per file and `--reset` wipes the redb database. v2 `build` is different: it
rebuilds the whole corpus into a new immutable generation and swaps `CURRENT` atomically.

So `build --reset` does exactly one thing: **after the new generation is written and live, delete
every other generation (and any leftover flat-layout files)**, leaving one generation on disk — the
relations you just rebuilt. The old data is never removed before the new data exists, so an
interrupted run cannot leave you with an empty database.

```bash
./target/release/pii-graph build --db ./data/db4 \
  --input /path/to/sg1 \
  --input /path/to/sg2 \
  --threads 16 --reset
```

Anything that exists only in the input is added by the same run; anything that no longer parses the
same way disappears, because the whole graph is derived from the inputs again.

### Audit one value: does this record really belong to one person?

```bash
./target/release/pii-graph audit --db ./data/db4 --q 510104199001011231 --records 10
```

It prints every record containing that value with **all of its entities on one line**, plus a
verdict:

- a record with two names or two ID cards → parser/column problem (look at that file's header)
- every record has exactly one person, but records disagree with each other → the source data
  really does hand that number to different people; no dedup rule can decide which one is true

Build with `--orig` and every record is tagged with its origin (8 bytes per record), so you can jump
straight to the source line — that is what turns "the association is wrong" into an answerable
question. (The table is not written by default; see the section above.)

Sample output:

```
[idcard] 510104199001011231   出现记录数=2  邻居=[1, 1, 0, 1, 0, 0]
  R818 ← /data/sg1/PART.A01.txt:20031
       name=张三 | phone=13800000001 | idcard=510104199001011231 | address=四川省成都市青羊区示例路1号
  R991 ← /data/sg2/JY14GD02100_02.sql:8812  (SQL: statement number)
       name=李四 | phone=13800000002 | idcard=510104199001011231 | address=成都市武侯区人民南路4段
  结论：每条记录都只有一个人，但它们确实是 2 条独立来源的记录……
```

`build` also prints a corpus-wide warning when rows carry more than one person:

```
⚠️  含 ≥2 个姓名的记录 41207 条，含 ≥2 个身份证的记录 1903 条
```

Zero is the healthy value for a per-person table. A large count usually means those files really do
hold two people per row (household 户主+配偶, or 经办人 columns), not that parsing broke.

### Verify a database: catch wrong associations without touching the sources

```bash
./target/release/pii-graph verify --db ./data/db4 --sample 500
```

It walks every posting list and every record group on disk and checks three invariants:

- posting record numbers are strictly ascending and `< records`
- the record table holds exactly `records` groups, and none of its record numbers is out of range
- a random sample of associations: **every record a value points at really contains that value**

Healthy output:

```
  ✅ phone 段：806000 个实体，记录号全部递增且 < 806000
  ✅ 记录表：806000 组，最大记录号 805999
  ✅ 抽样核对：800 条关联全部对得上
```

Any `❌` line means that segment is corrupt — rebuild it; do not trust query results from it.

### Format v3 (why v1/v2 databases are refused)

v1 and v2 wrote posting lists as **absolute record numbers** but read them back as **deltas**, and
computed each entity's byte offset from its hit count instead of its real encoded length. The first
hit of every value looked right; from the second hit on, the reader landed on somebody else's
record. That is exactly the "I search my own ID and get strangers" symptom.

v3 fixes the encoding and adds a real byte-offset table per segment:

- posting lists are delta-encoded, and `ck-<kind>.bin` stores true offsets every 1024 entities
- the record table stores each group's real record number, so `refs.idx` (offset, record) is a
  direct index — gaps in record numbering can no longer shift anything
- `SegDb::open` rejects v1/v2 with an explicit rebuild command instead of returning wrong people

Upgrading means one rebuild:

```bash
./target/release/pii-graph stop --db ./data/db4
./target/release/pii-graph build --db ./data/db4 --input <the same inputs> --threads 16 --reset
./target/release/pii-graph verify --db ./data/db4
./target/release/pii-graph serve --db ./data/db4 --web ./web --port 8811
```

### Multi-part assembly: one build, one part, union at query time

`<db>/` holds several `gen-<ms>/` directories at once. Each is a **read-only part** sealed by one build,
and `<db>/PARTS` is the manifest: one `part<TAB>directory` per line. The only validity test is still
**does the directory contain `manifest.json`** - it is written as the very last step, so a directory
without it is a half-finished build and `serve` refuses it (`not a segment directory`).

Why not merge into one generation: an entity ID *is* its ordinal inside the dictionary. Inserting one key
shifts every later ordinal, which invalidates the postings and every edge. Merging therefore means a full
rebuild - 935 GB of input needs about 1.4 TB of intermediates. Multi-part assembly keeps ids stable *within*
a part and encodes the part number into the id, so new data only needs a new part and old parts are never
rewritten:

```
id = kind(8bit) | part(8bit) | index-within-part(48bit)
```

Query rules:

- union across parts, deduplicated by `(kind, value)`: one phone number present in parts 1 and 3 is still a
  single node (the representative id comes from the lowest part number), with `hits` summed;
- degree counts **distinct neighbours**, so a person appearing in two parts does not double the count;
- when the part manifest changes, `serve` hot-swaps within 2 seconds - no restart, no need to stop `build`;
- an old database without `PARTS` treats the `CURRENT` generation as part 0 and behaves exactly as before.

```bash
./target/release/pii-graph parts --db ./data/db4                       # size and record count per part
./target/release/pii-graph parts --db ./data/db4 --drop gen-1797...    # dry run: just show the list
./target/release/pii-graph parts --db ./data/db4 --drop gen-1797... --yes  # really delete
```

### Sealing in batches: `--part-bytes`

One `build` seals exactly one part, and only at the very end: every file parsed, sorted, merged into
dictionary/postings/refs. For an 800 GB corpus that means no queryable data for many hours, and the
intermediates are sized for the whole corpus, which is what blows the disk. So `build` splits the input
by `--part-bytes` (default 200 GB): each batch runs the full pipeline on its own and seals its own part,
so data becomes queryable batch by batch and the disk peak depends on one batch only.

```
batching: 5 batches · about 813.2 GB · at most 200.0 GB each (each seals its own part, queryable as soon as it finishes)
  disk peak, upper bound: about 238.3 GB (= half of one batch + sealed parts, about 17% of the input)
  403.0 GB free, that fits

===== batch 1/5 · 2589 files · 199.6 GB =====
part written: ./data/db4 (current generation gen-1797...)
```

### Re-running, and proving nothing was skipped

The same `build` command can be run over and over without re-importing anything: each part records the files
it consumed in `manifest.json` (`files`, plus per-file byte counts in `file_bytes`), and the next `build`
subtracts them before batching. So a second run over the same corpus is a top-up of whatever is new:

```
skipped 11405 files already imported (use --reset to re-import)
nothing to import: the input is already in this database (use --reset to re-import)
```

To see the difference up front, `files` compares the source tree against the recorded list (read-only):

```
pii-graph files --db ./data/db4 --input /Volumes/Home/MyWork/sg
```

| Class | Meaning | What to do |
|---|---|---|
| in the database, size unchanged | recorded and identical | nothing |
| not yet imported | new file, or a batch that crashed before sealing | just re-run the same `build` |
| size changed since import | same path, different content | dedupe is by path, so it is skipped; only `--reset` (full rebuild) or a separate database gets the new content |
| no longer in the source | deleted or renamed | the data is still queryable; if it was only renamed, do **not** re-import it or the same rows land twice and `hits` doubles |

Three limits worth knowing: dedupe compares **path strings**, not content, so always use the same mount point
and spelling for the source; the file list is written **at the moment a part is sealed**, so a crashed batch is
simply re-imported next time; and the only from-scratch proof is `--reset` plus `verify`, which needs disk for
the whole rebuild - otherwise "0 missing, 0 changed" from `files` plus sampled `verify` is the strongest
available guarantee.

**How big should a batch be**: the peak is about half of one batch of input (intermediates measured at
0.47x) plus the parts already sealed (about 0.17x of the whole input). The second term follows the total, so
a smaller batch does not shrink the peak without limit - an 800 GB corpus ends up with ~140 GB of parts no
matter how it is cut. 813 GB in 200 GB batches is 5 batches peaking around 238 GB; in 32 GB batches it is 26
batches peaking around 150 GB. Smaller batches surface data earlier (a 32 GB batch seals in about 1.5 hours);
larger batches mean fewer parts and fewer sort passes.

Rules:

- **a file is the smallest unit of a batch**; a file larger than the limit becomes a batch of its own
  (files are never cut, otherwise rows would straddle batches);
- files already in the database are skipped using the `files` list in each part's `manifest.json`, so
  re-running the same command is idempotent (`skipped N files already imported`); use `--reset` to
  re-import;
- a crash only loses the current batch, and re-running resumes that batch (shared scan and split caches);
- **no restart after a part is sealed**: `serve` compares the part manifest every 2 seconds and swaps the
  in-memory store when it changes (in-flight queries finish on the old snapshot), so the counters in the page
  refresh themselves and are followed by `N parts in sync`; while loading it shows `loading new part...`, and a
  failed load shows `part load failed, serving older data` with the error - never a silent stale view.
  Pass `--no-reload` to disable;
- `--part-bytes 0` restores the old "one part for the whole input" behaviour.

### Record-table block compression: `--refs-codec`

In a mature part the record table (`refs.dat`) is 80%+ of the bytes: one group per source row,
`[record delta][count n][(kind, entity idx)×n]`. On real dumps it is extremely regular (2.489 M groups
sampled from db4: **99.7% carry the same 7 entities** — name×3, phone×2, postal×2), so plain deflate
takes it to **2–3%** with no format change and no query change.

`build` now writes it as `refs.blk` (record-aligned 32 KB blocks, zlib-6) plus `refs.bix` (20 bytes per
block: file offset, decoded length, compressed length, record count). `manifest.json` gains
`"refs_codec": "deflate"`; a part without that field (anything built before this) is read as `raw`,
so **old and new parts coexist in one `--db`** and `parts` merges them as usual.

```bash
./target/release/pii-graph build --db ./data/db4 --input /Volumes/Home/MyWork/sg --threads 8
./target/release/pii-graph build --db ./data/db5 --input /some/dir --refs-codec raw   # turn it off
```

- `--refs-codec deflate` (default) — block-compressed
- `--refs-codec raw` — plain `refs.dat`, byte-identical to v3; use it when you need to diff parts byte by byte
- reads keep an LRU of 32 decoded blocks, so expanding one node's neighbours does not re-inflate the same block
- `clean` rewrites the table in the part's own codec, so a compressed part stays compressed after cleaning

Measured on db4 part 12 (7.19 GB `refs.dat`, 271 M records): a 64 MB sample goes to 1.8% with gzip-6 and
3.1–3.3% with zlib-6, and the block size barely matters (3.22% at 64 KB, 3.10% at 256 KB, 3.08% at 1 MB).

#### Compressing parts you already have: `repack`

A part is immutable once sealed, and `clean` rewrites the table in the part's own codec, so **upgrading
the binary never shrinks existing parts by itself**. `repack` does exactly that one step: it only swaps
the record-table container — dictionaries, postings, `refs.idx`, part names, `PARTS` and `CURRENT` stay put.

```bash
./target/release/pii-graph repack --db ./data/db4 --dry-run          # how much would it save
./target/release/pii-graph repack --db ./data/db4 --jobs 6           # do it (one zlib stream per part)
./target/release/pii-graph repack --db ./data/db4 --part gen-1797…   # just one part
./target/release/pii-graph repack --db ./data/db4 --codec raw        # undo: back to plain refs.dat
```

- Reads refs, re-blocks on record boundaries, writes `refs.blk`/`refs.bix` and swaps them in place:
  upgrade does blk/bix → `manifest.json` → delete `refs.dat`; downgrade does the reverse, so **a crash
  at any point leaves the part readable**
- `refs.idx` holds **decoded** logical offsets, so it is not touched at all
- Only refs is read: no dictionary or posting rewrite, so it is an order of magnitude faster than a full
  `clean`, and the extra disk is just the compressed table (a few GB)
- A running `serve` keeps reading through its old `refs.dat` fd (same bytes), but **restart it before the
  freed space shows up in `df`** (macOS keeps unlinked but open inodes allocated)
- One zlib-6 stream runs at 10–15 MB/s; with `--jobs` you hit the disk read instead. 80 GB of record
  table ≈ 20 minutes

### Re-importing just a few files: `--redo`

Dedupe keys on the path, so re-parsing files that are already in the DB used to require `--reset`
(i.e. another full pass over the whole corpus). `--redo <substring>` makes every file whose path
contains that substring bypass dedupe and go through the **current** parse rules again, landing in a
new part:

```bash
./target/release/pii-graph build --db ./data/db4 --input /Volumes/Home/MyWork/sg \
  --threads 8 --redo CDCARD --redo HOUSE
```

Old and new parts coexist and queries union them: the mis-associated records already stored do not
disappear, but the correct associations get added. So `--redo` is for "fix this one table's column
shift"; a corpus-wide, single-standard rebuild still means `--reset`.

A successful `build` registers its generation as a new part and atomically updates `CURRENT` (kept only for
readers that still look at `CURRENT`), and removes any `gen-*` directory **not listed in `PARTS`** - leftovers
from crashed or interrupted builds that nothing can query anyway. `--reset` is the "keep only this one" path:
other parts are deleted and the manifest is reset to part 0.

### Removing dirty values without a rebuild: `clean`

The parse rules were fixed, but the dirty values already in the DB were written by the **old** rules:
`[phone] 1000002961`, `[idcard] 51010000000000`. They are not one table's fault — the source really
looks like that. Clearing them with `--reset` means another 800 GB pass, which is hours.

`clean` works on the sealed parts directly: scan the dictionaries → drop keys that fail the rules →
renumber entities → filter the record table → rewrite only the postings of the cleaned kinds.
No source files touched, no re-parsing, no rebuild.

```bash
# dry run: dictionaries only, minutes, writes nothing
./target/release/pii-graph clean --db ./data/db4 --dry-run

# real run (default: idcard + phone; old parts are deleted on success)
./target/release/pii-graph clean --db ./data/db4

# one part only, keep the old copy for comparison
./target/release/pii-graph clean --db ./data/db4 --part gen-1797138048662 --keep-old
```

The dry run also reports the shapes being dropped. `10 位·1 开头` / `9 位·0 开头` are numbers truncated
by a fixed-width field: unusable as a phone, and they weld unrelated people onto one hub.

```
  · phone 字典 71323946 个值，要清掉 45284552
      10 位·1 开头：30669498（68%）
      9 位·0 开头：7634016（17%）
```

Rules (all in `src/clean.rs`):

| Kind | Kept | Dropped |
| --- | --- | --- |
| `phone` | 11-digit mobile starting with 1; `0`-prefixed landline with a real area code; 7–8 digits that are not dates | 9–10 digits (truncated), 8-digit dates, soft-coded values |
| `idcard` | 18 digits passing checksum + birthday + province; 15-digit folded to 18 first | 14-digit, zero-padded, bad checksum |
| `name` | real names | digits inside, single char, field names and placeholders such as `身份证` / `汉族` / `null` (off by default; enable with `--kinds name,idcard,phone`) |

Trade-offs worth knowing:

- **Record numbers are preserved**; only holes are allowed. `refs.idx` stores (group offset, real record
  number), so holes cannot desync readers, and `orig.dat` keeps working.
- A record is dropped only when **no entity is left**; one survivor stays (a single-entity record has
  0 edges and links nothing). That keeps the untouched kinds' postings copied verbatim instead of
  rewritten six times.
- Peak disk ≈ the size of the cleaned kinds (not the whole part): written to `.clean-<part>-<ts>/` on the
  same volume, then two `rename` calls. Not enough space? It refuses unless you pass `--force`.
- Part names stay the same and `serve` needs no restart: `parts_stamp` now includes each part's
  `manifest.json` mtime + size, so the hot reload picks the cleaned part up within 2 seconds.
- The part manifest records `"cleaned": true` and `"clean_dropped": {"phone": 45284552}`.

### Everything is text

The corpus is text-only by contract — no column is ever interpreted as a number, and no key ever
passes through a float.

- Keys are the characters that are in the field (after normalisation), nothing else.
- A value that looks like a formatted float (`…1231.0`, `5.101E+17`, `1.38E+10`) is **rejected**
  for ID / phone: the original digits are already gone, and keeping it would merge unrelated people
  onto one hub.
- Leading zeros survive: `010000` stays `010000`, `010-12345678` becomes `01012345678`.
- Numeric spreadsheet cells are counted and reported per file:
  `N 个 11 位以上的数字单元格` — for a text-only corpus this must be `0`. Anything else means that
  file was saved with numbers, and its phone/ID values were already rounded by the spreadsheet.

### ID cards and dirty numbers

An 18-digit ID is what glues records together, so a wrong one is far more damaging than a missing
one — a single corrupted value becomes a hub that merges hundreds of unrelated people.

- checksum fails **and** the value ends in `0000` → **dropped**. This is the Excel/Navicat float
  rounding signature (`510104199001011231` stored as a double becomes `510104199001011200`):
  different people would collapse onto the same string.
- a numeric cell above 2^53 (≈9.007e15) cannot hold 18 digits exactly any more, so the cell is
  treated as empty instead of being written as a wrong ID. If your spreadsheet stores ID cards in
  numeric format, export it as text / `.sql` / `.txt` to keep them.
- `--strict on` is the default: 18-digit values with a bad checksum, 14–22 digit dirty numbers and
  structurally invalid phones are **dropped during parsing**, never written. The progress line reports
  how many (`严格校验丢弃：身份证 N 个 …`). Pass `--strict off` to keep everything, flagged `FLAG_ID_BAD`.
- This area had a bug that let dirty IDs through **at random** (fixed): the per-chunk job cache was
  written *before* the strict filter ran, and under memory pressure a chunk is "spilled and read back,
  then merged directly" — the read-back copy skipped validation. The same file on the same machine
  produced 1643 or 820 distinct IDs depending on the run (820 is the real valid count). The filter now
  runs before the cache is written, and the spill read-back path re-applies it: eight consecutive runs
  now all report 820.

### Which files a directory walk picks up

`--input <dir>` is recursive and accepts: `txt csv tsv psv dsv dat log lst data sql
xls xlsx xlsm xlsb ods`, plus files without an extension. Anything else (images, archives,
`.md`, executables) is skipped instead of being parsed as text.

### CLI

```bash
./target/release/pii-graph query --db ./data/big-db --q 赵六 --depth 2 --fanout 20
./target/release/pii-graph audit --db ./data/big-db --q 510104199001011231 --records 10   # per-record consistency
./target/release/pii-graph scan  --input ./data/one.xls --show 20                        # per-row entities, no DB
```

### Spreadsheet formats: what is actually verified

| Format | Container | Verified end-to-end on PII rows |
|---|---|---|
| `.xlsx` | OOXML zip | ✅ 500 rows, multi-sheet workbook (500 + 200) |
| `.xlsm` | OOXML zip | ✅ 80 rows |
| `.xls` | BIFF8 binary (OLE2) | ✅ 120 rows |
| `.ods` | ODF zip | ✅ 60 rows |
| `.xlsb` | OOXML **binary** zip | ⚠️ reader-level only: a real 19 KB workbook opens, 6 sheets, string and numeric cells read correctly (`ab`, `test`, `a`/`b`/`c`), no PII-shaped fixture available to run the full pipeline |

All five share one code path (`src/parse/sheet.rs`, pure-Rust `calamine`, no Office
install): every sheet is read, a header row is detected when ≥3 known column names are
recognised (any column order), otherwise column types are sniffed from the first data row.
Rows that yield fewer than two entities are dropped. Sheets are read by streaming iterator,
so memory stays flat; the header row is skipped rather than imported as data.

Inspect any workbook before importing:

```bash
cargo run --release --example dump_sheet -- /path/to/file.xlsb 8
```


### Where the time actually goes

`sample` on a live import shows the reader threads parked in `sync_channel::send`
(`semaphore_wait_trap`) almost all the time: parsing is **not** the bottleneck, the single writer is.
Inside the writer, the stack is redb's copy-on-write B-tree: `insert_helper`, `LeafMutator::insert`,
`PagedCachedFile::write`, plus `get_page_extended` when redb's page cache is too small for the
database. Measured on this machine (8 cores, one NVMe, 32 GB RAM, machine otherwise busy):

| case | old build | current build |
|---|---|---|
| 500 k rows (39 MB) | 22 601 rows/s · 1.8 MB/s | 24 215 rows/s · 1.9 MB/s |
| 2 M rows (194 MB), 2 GB cache | 11 982 rows/s · 1.2 MB/s | 12 691 rows/s · 1.3 MB/s |
| 2 M rows, cache = RAM/4 (8 GB) | — | **13 744 rows/s · 1.4 MB/s** |

So the realistic ceiling of the single-file design on this box is **13–14 k records/s ≈ 1.4 MB/s of
text**. Three things actually moved the needle, in order of size:

1. **A hidden allocation in the sorter (17 % of writer time).** New entities were sorted with a
   comparator that called `vidx_key()`, which does `format!` — millions of `String` allocations per
   batch. Sorting by `(kind, value)` directly removed it. This was in the original code, not in the
   import path you would suspect.
2. **Page cache sized to the machine.** Default is now ¼ of physical RAM, clamped to 512 MB–8 GB
   (`PII_CACHE_MB` still overrides). Going 2 GB → 8 GB on a 5 GB+ database cut `get_page_extended`
   calls and gave ~8 %.
3. **`Eventual` durability + 1 M-row batches** (both defaults): 10–20 % on an idle machine, and it
   stops the 5 s checkpoint from forcing `F_FULLFSYNC` on every batch.

And one thing that looked right on paper but wasn't: **sorting fingerprints before insert** and
**not rewriting `NODES.hits`**. Fingerprint sorting added an O(n log n) pass for zero locality gain;
`hits` is now computed from the `POSTM` block counters at query time (cheap: one lookup per returned
node), which does save a random write per existing entity per batch, but in isolation it is worth
roughly a rounding error — the earlier "2.3 MB/s" swings were contaminated by a concurrent import on
the same disk.

### How "free memory" is measured on macOS

The `内存余量只剩 309 MB … 已强制落盘并降速` warning used to be a **false alarm**.
`vm.page_free_count` counts only genuinely idle pages, which on a normally running Mac sit at a few
hundred MB; the bulk of reclaimable memory is `Pages inactive` (often several GB), `Pages speculative`
and `Pages purgeable`, all of which the kernel drops under pressure. Judging by free pages alone turned
"6–8 GB available" into "300 MB left", which squeezed the budget to 512 MB and forced every parsed
segment straight to disk — the build looked stuck when it was just throttling itself.

The headroom is now computed as:

```
reclaimable = free + speculative + purgeable + inactive / 2   // inactive may hold swapped-out anon pages
headroom    = reclaimable + free swap
budget      = min(RAM/2, reclaimable/2 + free_swap/4)         // halved again when swap is nearly full
```

Measured at the same moment: old `43 MB + 258 MB swap = 309 MB` (budget 512 MB) → new
`6.3 GB reclaimable + 1.6 GB swap` (budget 3.6 GB). Nothing was loosened where it matters: a nearly
full swap still raises the warning and throttles the write path — it just no longer mistakes "few idle
pages" for "out of memory".

### Shape detection per value: from three allocations to none

Nine tenths of a large Oracle dump is system tables (`WWV_FLOW_*`) whose values are `'1'` or
`'2018-12-05 10:03:32'`. Decompression is not the cost — these dumps expand ~27× under gzip, and pure
inflate runs at 341 MB/s per core, which already saturates a gigabit link. The cost is that **every
value goes through shape detection**: one `norm_text` copy, one `compact` copy, one pass of address
keywords.

None of the changes alter the rules; they only remove work that was never needed:

| change | before | after |
|---|---|---|
| normalisation | `norm_text` copied every value | `needs_norm()` first: clean values borrow the input (`Cow::Borrowed`) |
| `compact` | built for every value | only when "has a digit and length 6–40" (IDs/timestamps/postcodes) |
| address keywords | 20 × `str::contains` over the whole string | ASCII returns 0 immediately; otherwise one `chars()` pass + bitmask, two-char words via `contains` |
| multi-phone split | `collect::<Vec<_>>` for every value | only when `, ， 、 ; ； / \|` is present |
| suffix test | one `last.to_string()` allocation per value | `[char; 10]` + `contains(&char)` |
| single-token cells | rebuild `cur` char by char, then `detect` | `detect` once when the cell is already one token |

Measured (8 cores / 32 GB, `--threads 4 --precheck off`, same box, same files):

| corpus | before | after |
|---|---|---|
| 102 MB Oracle-style dump (2.2 M `INSERT … VALUES ('n')`) | 2.6–2.9 MB/s | **5.2–6.2 MB/s** |
| 61 MB / 400 k-row CSV (1 ID + 2 phones + 2 addresses + name per row) | 1.6 MB/s | **3.2–3.7 MB/s** |

Field-by-field the two builds agree on the same data: `entities [4232, 399867, 0, 1098, 3, 0] ·
edges 11 199 307` on both sides.

One edge that must be protected: the "no digit, no phone" fast path in `norm_phone` **cannot look for
ASCII digits only** — full-width `１３８８００１６５５９` becomes a valid number after `norm_text`, so an
ASCII-only check silently kills it. The code also accepts `EF BC 90..99` (the UTF-8 bytes of full-width
０-９) and a unit test guards it.

With this in place, 13 files in parallel went from ~6.5 MB/s to the link limit: the next bottleneck is
the network, not the code (Wi‑Fi `dd` gives ~11 MB/s single-stream, 12.8 MB/s aggregated over 4). Going
faster means gigabit/USB3 or a direct NAS link.

### The cliff: when the database gets bigger than RAM

There is a hard knee, and it is worth knowing before you import 10 GB. redb commits by walking every
dirty page and rewriting its checksum. As long as the page cache holds the dirty set that is nearly
free. Once the database outgrows the cache, those pages have been evicted, so the commit has to
`pread` them back — a stack sample of a 17 GB database on a 32 GB machine showed 2 582 samples in
`pread` against 739 in `pwrite`, all inside `WriteTransaction::commit`. Throughput collapsed from
1.3 MB/s to **0.2 MB/s**, and it keeps sliding as the file grows.

Measured on a deliberately cache-starved database (325 MB file, `PII_CACHE_MB=128`), batch size
behaves exactly as the model predicts:

| `--batch` | throughput |
|---|---|
| 500 000 | 16 551 rows/s |
| 50 000 | 18 852 rows/s |
| 10 000 | 5 379 rows/s |

So a batch must be **big enough to amortise the commit, small enough that its dirty pages still fit
in cache**. That is why `--batch` now defaults to `0` = auto: `cache_MB × 12`, clamped to
20 000–1 000 000 rows (8 GB cache → 96 000 rows). `ingest` also prints a loud warning when the
database file passes 60 % of the cache, with the four things that actually help.

What helps, in order:

1. **Free the RAM.** A 9 GB virtual machine plus browsers turned an 8 GB cache into 3.8 GB resident.
2. **Keep each database smaller than the cache.** Split the corpus into several databases of
   ≤ cache size, import each at full speed, and query them side by side.
3. **`PII_CACHE_MB=<free RAM − 4 GB>`.**
4. **Change the write path** (the sort-based build below). Everything else is ±15 %.

Consequences:

- More readers do nothing. `--per-disk 1|2|4` measured identical for a single large file.
- `--durable-immediate` restores fsync-per-commit; use it only if the machine may lose power.
- Past ~14 k rows/s the only lever left is **N independent databases written by N processes**
  (sharding). The entity ID is a deterministic hash of `(kind, normalised value)`, so the same person
  gets the same 8-byte ID in every shard and query-time merging is a union by ID — but hot nodes are
  then split across shards, so `hits`/degree become sums of partial views. Not enabled by default;
  30 TB at 1.4 MB/s is ~8 months, so it is the only way to finish such a corpus in weeks.

### Why a long build "just stops" — logs, heartbeat, and interrupts

The nastiest failure mode for a multi-hour build is a progress line frozen at 80% followed by
silence and an exit. It is rarely the data. Two things combine:

1. `Ctrl-C`, closing the terminal, and `kill` all deliver the signal to the **whole process group** —
   the parent (watchdog) dies immediately by default and never gets to say anything;
2. when the child is `SIGKILL`ed its destructors never run, so dozens of GB of `*.tmp` half-products
   are left behind in `jobs/`.

What happens now:

- The parent catches `SIGINT` / `SIGTERM` / `SIGHUP`, forwards them to the child, waits for a clean
  shutdown, then prints the reason and exits with `128+signal`:

  ```
  ⏸  got SIGINT (Ctrl-C): shut down cleanly, checkpoints and finished segments are intact.
     resume: run the same command again (it continues from ./data/db4).
     log: ./data/db4/build.log
  ```

  A user interrupt does **not** trigger auto-resume (that is for crashes only), so your Ctrl-C is not
  immediately undone by a restart.
- The child's stdout/stderr are teed into `<db>/build.log`, with timestamps, the full argv of every
  launch, and the reason for every exit. Close the terminal, come back tomorrow — it is all there.
- Every 30 s a heartbeat is written to `<db>/progress.json` (atomic rename). Even after `kill -9`,
  `cat progress.json` tells you when it last ran and how far it got:
  `{"gen":"gen-…","pid":12345,"pct":80.8,"jobs_done":9,"jobs_total":13,"records":162350656,"bytes":30500000000}`
- On startup the build removes `jobs/*.tmp` and `spool/*.tmp` older than ten minutes (resume only
  consumes `.bin`; those files are never reused, yet they can add up to tens of GB).

## Storage v2 — the segmented store (implemented)

The redb cliff has a way out that is also 20× smaller on disk: sort the keys once, front-code them
into 4 KB blocks, delta-encode the postings, and delete the edge table — "these two entities are
related" is exactly "they appear in the same record", so the record table *is* the edge list.

One segment is a directory of append-only files:

| File | Content |
|---|---|
| `manifest.json` | format version, counts per kind, byte totals |
| `dict-<kind>.dat` | sorted keys, 4 KB blocks, `[shared-prefix u8][suffix][0x00]` (front coding) |
| `dict-<kind>.idx` | one entry per block: offset, first key, key length — the entire in-RAM index |
| `post-<kind>.dat` | posting list per entity: record IDs as delta varint |
| `cnt-<kind>.bin` | posting count per entity (varint), so a posting list is located in O(1) |
| `refs.dat` / `refs.idx` | record → its entities (`u64 = kind << 56 \| index`), offset every 1 024 records |

The node ID is `(kind << 56) | index`, so a node costs 8 bytes everywhere and expanding it is one
dictionary lookup plus one posting scan. Identical values become one dictionary entry *by
construction* — dedup is no longer a hash table you maintain, it is a consequence of sorting.

Why not a literal trie over characters (the "store each Chinese character once" idea): a name is
2–4 characters, so a pointer trie adds 2–4 pointer hops before you reach a value, and a mobile
number is 11 digits — 11 dependent lookups instead of 2 binary-search compares inside a 4 KB block
that is already in cache. The sorted block *is* a compressed trie, with the prefix sharing done for
free and no pointer per node. Numbers and reasoning in
[docs/design-v2.md](docs/design-v2.md).

Measured on 203 MB / 2 M rows: **0.36×** the raw text against **8.3×** for redb, 8 s against
25 min, purely sequential writes, no exclusive lock — so a rebuild into a new directory can run
while the old segment is still being served.

Extrapolated for a 10 GB dump: **≈ 3.6 GB on disk**, roughly **7–8 minutes** on one 8-core machine
with a single NVMe (23 MB/s measured, no decay as the corpus grows — the cost per record is flat).

## Limitations

- **Not a person-level resolver.** The graph joins *entities*, not identities. "赵六 born
  1970" and "赵六 born 1990" remain two branches under one name node unless you add a rule
  that groups name + ID card into a person vertex. This is deliberate: the requested query
  ("how many people carry this name, and what do they connect to") works today.
- **`deg` is a sampled lower bound.** Degree is computed at query time with a cap (300
  records for a child, 20 k records per expansion, 1.2 k distinct peers for the badge). Hot
  nodes (a case handler appearing 800 k times) get `≥` semantics; the badge may under-count,
  it never fabricates.
- **redb is not an in-memory database — but it behaves like one until it runs out of RAM.**
  It is a single-file on-disk B-tree with an in-process page cache, and every commit walks the
  dirty pages to rewrite their checksums. That walk is free only while those pages are still
  resident. Past that point each commit `pread`s them back, and throughput drops by an order of
  magnitude (see *The cliff* above: 1.3 MB/s → 0.2 MB/s at 17 GB). So the honest answer to "can a
  single redb file hold several TB" is **no**: keep each database comfortably smaller than RAM
  (a practical ceiling of ~5–8 GB on a 32 GB machine), or move to the sort-based build, which
  writes purely sequentially and has no per-commit random-read step.
- **Record IDs are `u32` in v1** — the ceiling is 4.29 B stored records (≈ 1 TB of text). v2 uses
  `u32` record numbers too, but they are per segment, and a segment is meant to be one disk's worth,
  not the whole corpus.
- **v2 `build` is all-or-nothing.** Parsing and sorting are multi-threaded (≈ 23 MB/s end-to-end at
  4 entities/row on 8 cores), but killing it mid-way leaves an incomplete segment directory that must
  be deleted and rebuilt — there is no per-file checkpoint like v1 `ingest` has. The final merge into
  dictionary / postings / refs is inherently one ordered pass and is now the floor (≈ 3 s per 200 MB,
  i.e. ~65 MB/s).
- **v2 keeps one segment per database.** Query-time fan-out over many segments (the 30 TB case) is
  designed but not implemented; today you either keep one segment per machine/disk and query them
  separately, or wait for the fan-out layer.
- **v2 stores values verbatim apart from front coding.** A corpus whose addresses are all unique and
  100+ characters long costs roughly the size of those strings; the win over v1 comes from dropping
  page overhead and the edge table, not from compressing payload bytes (zstd on value blocks is on
  the list, ≈ 25–35 % more).
- **Single writer.** Parsing is parallel, landing is serialised by design (redb is
  single-writer). On one NVMe, 4 workers saturate it; more workers do not help.
- **B-tree write amplification.** redb costs ~1.5–2× page overhead and double-grows the
  file; run `compact` after a large import.
- **One DB per process.** `ingest` and `serve` cannot share a database file (exclusive
  lock). Serving during an import means importing into a second DB and swapping.
- **A whole worksheet is loaded into memory.** `calamine` has no streaming reader for
  xlsx/xlsb, so peak RSS is proportional to the largest single sheet (≈ 10× the
  uncompressed sheet XML). A 1 GB `.xlsx` can need several GB of RAM — convert such
  monsters to CSV/TSV with `in2csv` or Excel "Save as CSV" for large-scale ingestion.
- **Sheet checkpoints are `(sheet, row)`, and resuming re-parses the workbook header.**
  The offset is exact and the data written before a crash is never re-written (dedup
  absorbs the overlap), but the container must be opened again from row 0, so the
  skip-ahead saving is smaller than for text files.
- **Format auto-detection can guess wrong.** Each file is decided on its own (see above), but a
  single file that mixes conventions — half the lines labeled `姓名：…`, half pure pipe rows —
  gets one global decision plus a per-line fallback; the minority style in that file may still be
  dropped. Split such files, or use `--format regex` with named groups.
- **Rows yielding fewer than 2 entities are dropped** (`row_from_fields`). A line with only a name
  and nothing else cannot form an edge, so it is not stored. `scan` shows the count per file.
- **No access control, no TLS, no audit log.** The HTTP server is meant for a trusted
  network. PII at this scale is regulated — put it behind auth before exposing it.
- **10 GB is verified by extrapolation, not by a full run.** The real 3.86 GB files are still
  blocked by macOS TCC in the development environment; the numbers above are measured on
  690 MB and scaled linearly.

## No real personal data in this repository

Every example in this repo — README snippets, unit-test fixtures, `gen-demo` output — is fabricated:

- ID cards use the reserve-style Chengdu prefixes `510104` / `510107` / `510108` with `19900101`-style birthdays and sequential tails (`510104199001011230`), or the GB 11643 sample `11010519491231002X`;
- phones are in the `138000000xx` / `139000000xx` test ranges, landlines are `028-8888xxxx`;
- names are 张三 / 李四 / 王五 / 赵六, addresses are `示例路` / `示例花园` / `示例大厦`; buildings that exist in the real world were replaced on purpose.

No dataset is ever committed: `/data`, `*.redb`, `*.redb.lock` and demo output are in `.gitignore`, and the binary makes no network calls — it only reads the paths you pass on the command line.

## Repository layout

```
src/
  main.rs          CLI (ingest / serve / stats / query / gen-demo / compact / size-scan)
  model.rs         entity kinds, flags
  normalize.rs     full-width, phone, ID checksum, address cleanup
  parse/           labeled / delimited / sql / regex parsers + header mapping
  ingest.rs        workers, checkpoints, interning, flush, fingerprint dedup
  store.rs         redb schema, ID hashing, posting join, prefix search
  graph.rs         BFS subgraph, node views, search
  api.rs           axum routes
  demo.rs          dirty-sample and household-benchmark generators
web/index.html     single-page canvas force-directed UI (no dependencies)
docs/              design notes (v1 / v2 storage)
run-real.sh        one-command real-data import
```

## License

Internal / unlicensed unless stated otherwise.
