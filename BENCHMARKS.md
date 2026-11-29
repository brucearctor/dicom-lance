# dicom-lance Benchmarks

Reproducible storage, DICOMweb retrieval, streaming WADO-RS, server-side rendering, hybrid search, vector KNN, and Python ML DataLoader benchmarks for `dicom-lance` backed by **Lance v2.2 (`BlobKind::Packed` sidecars + FTS + dynamic IVF_FLAT/IVF_PQ vector + BTree scalar indexes)**.

## Quick Reproduction

Run the bundled release Rust benchmark (with optional `--compare-flat-files` local PACS baseline and multi-frame streaming TTFB):

```bash
# 10,240 frames (128x128) + flat-file PACS comparison + 32-frame WADO-RS streaming
cargo run --release --offline --locked --bin dicom-lance-bench -- \
  --studies 40 --slices 256 --dim 128 --compare-flat-files --multiframe-batch 32

# Diagnostic 512x512 scale (4,096 frames = 2.0 GiB raw pixels)
cargo run --release --offline --locked --bin dicom-lance-bench -- \
  --studies 16 --slices 256 --dim 512 --chunk-studies 8 --iters 60 --compare-flat-files --multiframe-batch 32

# Python ML DataLoader head-to-head: pylance Blob V2 vs SQLite + flat .raw files (512x512, 1.0 GiB)
cd examples/pylance-embeddings
uv run --offline --locked python -m dicom_lance_embed.bench --frames 2048 --dim 512 --batch-size 32 --batches 64
```

Optional Rust CLI flags:

- `--studies N` (default `40`): Number of synthetic CT/MR + SR study pairs (`2 * N` series total).
- `--slices N` (default `256`): Pixel frames per volumetric series (`studies * slices` total frames).
- `--dim N` (default `128`): Pixel width and height for 16-bit monochrome frames.
- `--chunk-studies N` (default `0`, single batch): Chunk size in studies for multi-fragment streaming ingest.
- `--multiframe-batch N` (default `32`): Synthetic Enhanced multi-frame SOP instance size for streaming TTFB/total measurement (`0` disables).
- `--compare-flat-files`: Run an apples-to-apples local flat-file PACS baseline (`.raw` pixel files + `.json` headers) on the same SSD.
- `--iters N` (default `100`): Timed iterations per retrieval/render loop (search/manifest cap `50`, KNN/stream cap `30`).
- `--keep-dir PATH`: Persist generated `.lance` (and optional `flat_pacs/`) directories on disk instead of using an auto-cleaned temporary directory.
- `--json-out PATH`: Write structured JSON telemetry alongside the Markdown summary.

---

## Run A — 10,240-Frame Benchmark & Flat-File Head-to-Head (`128x128`)

### Environment & Dataset Parameters

- **Hardware**: Apple M2 (8 CPU cores), 24 GiB unified RAM (`25,769,803,776` bytes), macOS APFS local NVMe SSD
- **Profile**: `cargo run --release --offline --locked` (`opt-level = 3` crate, `opt-level = 1` workspace dependencies)
- **Dataset**: **40 studies**, **80 series** (40 volumetric CT/MR + 40 paired clinical SR), **10,240 frames** (`128x128` 16-bit LE = **320.0 MiB** raw uncompressed pixel payload + 768-d float32 frame embeddings + BM25/BTree/`IVF_FLAT` indexes) + 32-frame Enhanced CT streaming probe
- **Storage Comparison**: Lance `2.2` (`BlobKind::Packed`): **`381.82 MiB` across `39` files** (`dicom_series.lance`: `0.34 MiB`, `dicom_frames.lance`: `381.47 MiB`) vs Flat-File PACS: **`321.78 MiB` across `20,480` files** (**`525.1x` fewer files** with Lance)

### Ingestion, Incremental Index Update & Lifecycle

| Operation | Measured Time | Notes |
| --- | ---: | --- |
| Lance Bulk Ingest (`10,240` frames + `80` series + embeddings + FTS/BTree/`IVF_FLAT`) | **968.2 ms** (**10,576 fps**) | `1.90x` faster than flat PACS even with full search/vector index build |
| Flat-File PACS Bulk Write (`20,480` `.raw` + `.json` files, no search/vector index) | **1,839.9 ms** (**5,565 fps**) | Individual per-frame filesystem create overhead dominates |
| Incremental 1-study `MergeInsert` + `OptimizeOptions::append()` (`256` frames + SR) | **64.7 ms** | `9.4x` faster than full index rebuild (`606.6 ms` in `v0.4.0`) |
| Delete Study + `compact_and_cleanup` | **12.5 ms** | Reclaims deleted study rows/fragments and cleans old versions |

### Query, Retrieval, Streaming & Rendering Latency

| Operation | Samples | Min (ms) | p50 (ms) | p95 (ms) | p99 (ms) | Max (ms) | Throughput (ops/s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `Lance take_blobs` full frame | 100 | 1.07 | **1.27** | 1.64 | 1.77 | 1.87 | **776.6** |
| `Lance take_blobs` range (`0..4096`) | 100 | 1.04 | **1.20** | 1.45 | 1.58 | 1.58 | **823.3** |
| WADO-RS `/frames` (`ExplicitVRLittleEndian`) | 100 | 1.04 | **1.18** | 1.41 | 2.51 | 2.57 | **814.5** |
| WADO-RS `/frames` (`RLELossless` PackBits Annex G) | 100 | 1.09 | **1.23** | 1.42 | 1.47 | 1.53 | **811.9** |
| WADO-RS stream 32-frame **TTFB** (`ExplicitVRLittleEndian`) | 30 | 1.34 | **1.41** | 1.46 | 1.48 | 1.48 | **709.1** |
| WADO-RS stream 32-frame **total** (`ExplicitVRLittleEndian`) | 30 | 2.42 | **2.54** | 2.66 | 2.68 | 2.68 | **394.2** |
| WADO-RS `/rendered` (`image/png`, `window=-600,1500`, `viewport=256,256`) | 100 | 1.52 | **1.72** | 1.90 | 2.03 | 2.05 | **580.1** |
| WADO-RS `/rendered` (`image/jpeg`, `quality=85`, `viewport=256,256`) | 100 | 1.73 | **1.96** | 2.15 | 2.53 | 2.92 | **508.2** |
| `GET /frames-manifest` (256-slice series descriptors, zero pixel I/O) | 50 | 1.01 | **1.13** | 1.32 | 1.40 | 1.40 | **884.2** |
| Series Search (`BM25 FTS`) | 50 | 0.77 | **0.84** | 1.02 | 1.44 | 1.44 | **1,154.9** |
| Series Search (`768-d Vector`) | 50 | 0.99 | **1.07** | 1.37 | 1.56 | 1.56 | **903.4** |
| Series Search (`Hybrid RRF`, `k = 60`) | 50 | 1.77 | **1.93** | 2.13 | 2.19 | 2.19 | **515.0** |
| `Find Similar Slices` (`768-d Cosine KNN` across >10k frames) | 30 | 2.98 | **3.25** | 3.59 | 7.21 | 7.21 | **294.0** |
| *Baseline*: Flat PACS per-file full frame `fs::read` (warm page cache) | 100 | 0.01 | **0.02** | 0.03 | 0.03 | 0.03 | **55,898.3** |
| *Baseline*: Flat PACS per-file range (`0..4096`) | 100 | 0.01 | **0.01** | 0.01 | 0.01 | 0.01 | **102,986.8** |
| *Baseline*: Flat PACS series manifest (`read_dir` + 256× JSON parse) | 50 | 3.66 | **4.43** | 4.85 | 5.03 | 5.03 | **226.3** |
| *Baseline*: Flat PACS buffered 32-frame multipart (`TTFB = total`) | 30 | 0.60 | **0.67** | 0.75 | 0.94 | 0.94 | **1,465.9** |

---

## Run B — Diagnostic `512x512` Resolution Benchmark (`2.0 GiB` Pixel Volume)

- **Dataset**: **16 studies**, **32 series**, **4,096 frames** (`512x512` 16-bit LE = **2,048.0 MiB** / **2.0 GiB** raw uncompressed pixel payload, chunked at `8` studies = `2` ingest batches exercising incremental index optimization) + `16.0 MiB` 32-frame Enhanced CT streaming probe
- **Storage**: Lance `2.2` (`Packed`): **`2,072.96 MiB` across `66` files** (`dicom_series.lance`: `0.18 MiB`, `dicom_frames.lance`: `2,072.79 MiB`) vs Flat-File PACS: **`2,048.71 MiB` across `8,192` files** (**`124.1x` fewer files** with Lance)

| Metric | `dicom-lance` (Lance v2.2 + Axum) | Flat-File PACS (`.raw` + `.json`) | Comparison |
| --- | ---: | ---: | --- |
| Bulk Ingest (8-study chunks) | **2,833.6 ms** (**1,446 fps**) | 2,224.8 ms (1,841 fps) | Lance builds BM25 + BTree + IVF_FLAT inline |
| Incremental 1-study MergeInsert (`256` frames = `128 MiB`) | **211.2 ms** | — | Incremental `OptimizeOptions::append()` index update |
| Delete Study + `compact_and_cleanup` | **16.7 ms** | — | Full MVCC deletion + Blob V2 cleanup |
| Single Frame Read p50 (`512 KiB`) | **1.34 ms** (`take_blobs`) / **1.41 ms** (WADO-RS) | **0.05 ms** (`fs::read`, warm APFS cache) | Warm local NVMe syscall wins single-file reads |
| Byte-Range Read p50 (`0..4096`) | **1.28 ms** | **0.01 ms** | Syscall-level `read_exact` vs DataFusion plan |
| WADO-RS `/rendered` (`PNG` / `JPEG` `256x256`) | **2.67 ms** PNG / **2.78 ms** JPEG | Not built-in | Native server-side VOI LUT + encode |
| `GET /frames-manifest` (256 slices, zero pixel I/O) | **1.08 ms** p50 (**875.3 ops/s**) | **3.78 ms** p50 (249.6 ops/s) | **3.5x faster** metadata manifest in Lance |
| 32-Frame Enhanced CT WADO-RS (`16.0 MiB`) **TTFB** p50 | **2.07 ms** (streaming total **5.70 ms**) | **3.99 ms** (buffered `TTFB = total`) | **1.93x faster TTFB** + O(1) 8-frame buffer |
| `Find Similar Slices` (768-d KNN across `4,096` `512x512` frames) | **3.01 ms** p50 (**305.5 ops/s**) | Not built-in | Built-in `IVF_FLAT` vector index |

---

## Run C — Python ML DataLoader Head-to-Head (`pylance` vs SQLite + Flat `.raw` Files)

Measured on the same Apple M2 with `2,048` diagnostic **`512x512`** 16-bit LE frames (**1,024.0 MiB** / **1.0 GiB** raw pixels), decoding random `batch_size=32` mini-batches (`64` batches = `2,048` sampled frames) directly into stacked `float32` NumPy tensors:

| Metric | Lance v2.2 Blob V2 (`pylance`) | SQLite WAL + Flat `.raw` Files | Delta / Ratio |
| --- | ---: | ---: | --- |
| Write / Ingest Time (ms) | **836.4** (`2,449 fps`) | 641.8 (`3,191 fps`) | `0.77x` (1-pass columnar + sidecar pack) |
| Total Files on Disk | **9** | **2,049** | **227.7x fewer files** |
| Total Disk Footprint (MiB) | **1,024.11** | **1,024.72** | **-0.61 MiB** (`1.000x` zero bloat) |
| Random Mini-Batch p50 (ms) | **17.18** (**1,855 fps**, **~927 MiB/s**) | 13.43 (`2,312 fps`) | `0.78x` on warm local APFS cache |
| Random Mini-Batch p95 (ms) | **19.51** | 16.59 | Tight tail without separate object store |
| Full Sequential Epoch (ms) | **872.4** (`2,347 fps`) | 476.2 (`4,301 fps`) | `0.55x` |
| Filtered Metadata Scan p50 (ms) | **0.54** | **0.18** | SQLite B-tree point query vs Lance DataFusion |

---

## When Lance Wins vs. When Flat Files Are Competitive

1. **Where `dicom-lance` Wins Decisively**:
   - **No File/Object Explosion (`124x–525x` fewer files)**: Replacing `20,480` per-frame objects with `39` packed files eliminates inode exhaustion locally and avoids expensive S3/GCS `LIST`, `PUT`, and small-object `GET` request amplification in cloud deployments.
   - **Single-Binary Consolidation**: Replaces three separate systems (object/file PACS + PostgreSQL + Elasticsearch/Qdrant) with one transactional dataset directory (`< 2 ms` Hybrid BM25 + Vector search and `~3 ms` 768-d slice KNN across thousands of diagnostic slices).
   - **Columnar Zero-Pixel-I/O Metadata Manifests (`3.5x–3.9x` faster)**: `/frames-manifest` reads only geometry/UID columns in `1.08–1.13 ms` p50 without opening hundreds of files per series.
   - **Streaming Multi-Frame WADO-RS & Fast Incremental Updates**: Chunked `Body::from_stream` delivers **`2.07 ms` p50 TTFB** on `16 MiB` `512×512` multi-frame responses with O(1) memory, while `OptimizeOptions::append()` keeps 1-study incremental upserts (`256` frames) at **`64.7 ms`** (`9.4x` faster than `v0.4.0`) and selects scaled `IVF_FLAT` (`>= 256` rows) or `IVF_PQ` (`>= 25,000` rows, `48` sub-vectors) automatically.
2. **Where Warm Local-NVMe Flat Files Are Faster**:
   - **Warm OS Page-Cache Point Reads**: When reading single small/medium `.raw` files from a warm local APFS SSD (`std::fs::read` at `0.02–0.05 ms` or SQLite + flat files at `13.43 ms` per 32-frame batch vs `17.18 ms` in `pylance`), POSIX `open+read` skips DataFusion query planning and row-ID indirection (~`1 ms` fixed floor in Lance). In ML workflows that saturate GPUs from local NVMe scratch with no metadata/vector indexing needs, SQLite + flat files can edge out `pylance` by ~`20–25%` on warm local cache, whereas `pylance` matches disk footprint (`-0.61 MiB`) with `227x` fewer files, instant columnar filtering, and seamless cloud object-store reads.

### Known Trade-Offs

- **Single-writer lock**: Concurrent multi-writer ingestion across independent nodes should shard by study or serialize through an ingestion queue; transactional multi-writer catalogs benefit from Lance's dataset versioning.
- **`IVF_PQ` scale transition**: At `25,000+` indexed frames, the first ingestion crossing `IVF_PQ_MIN_ROWS` retrains centroids/PQ codebooks once before resuming incremental `OptimizeOptions::append()` delta merges.
