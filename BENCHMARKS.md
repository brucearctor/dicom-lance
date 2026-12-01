# dicom-lance Benchmarks (`v0.10.0`)

Reproducible storage, DICOMweb retrieval, streaming WADO-RS, server-side rendering, hybrid search, vector KNN, lakehouse cohort/retention/ZIP workflows, and Python ML DataLoader benchmarks for `dicom-lance` (`v0.10.0`) backed by **Lance v2.2 (`BlobKind::Packed` sidecars + FTS + dynamic IVF_FLAT/IVF_PQ vector + BTree scalar indexes)**.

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
- `--multiframe-batch N` (default `32`): Synthetic Enhanced multi-frame SOP instance size for streaming TTFB/total & study ZIP measurement (`0` disables).
- `--compare-flat-files`: Run an apples-to-apples local flat-file PACS baseline (`.raw` pixel files + `.json` headers) on the same SSD.
- `--iters N` (default `100`): Timed iterations per retrieval/render loop (search/manifest/CSV cap `50`, KNN/stream cap `30`, retention `20`, bulk tag `10`, ZIP `5`).
- `--keep-dir PATH`: Persist generated `.lance` (and optional `flat_pacs/`) directories on disk instead of using an auto-cleaned temporary directory.
- `--json-out PATH`: Write structured JSON telemetry alongside the Markdown summary.

---

## Run A — 10,240-Frame Benchmark & Flat-File Head-to-Head (`128x128`)

### Environment & Dataset Parameters

- **Measured On (`v0.10.0`)**: Apple M2 (8 CPU cores), 24 GiB unified RAM, macOS APFS local NVMe SSD
- **Profile**: `cargo run --release --offline --locked` (`opt-level = 3` crate, `opt-level = 1` workspace dependencies)
- **Dataset**: **40 studies**, **80 series** (40 volumetric CT/MR + 40 paired clinical SR), **10,240 frames** (`128x128` 16-bit LE = **320.0 MiB** raw uncompressed pixel payload + 768-d float32 embeddings + `cohort_tags` + BM25/BTree/`IVF_FLAT` indexes) + 32-frame Enhanced CT probe
- **Storage Comparison**: Lance `2.2` (`BlobKind::Packed`): **`381.82 MiB` across `39` files** (`dicom_series.lance`: `0.34 MiB`, `dicom_frames.lance`: `381.48 MiB`) vs Flat-File PACS: **`321.78 MiB` across `20,480` files** (**`525.1x` fewer files** with Lance)

### Ingestion, Incremental Index Update & Lifecycle

| Operation | Measured Time | Notes |
| --- | ---: | --- |
| Lance Bulk Ingest (`10,240` frames + `80` series + embeddings + FTS/BTree/`IVF_FLAT`) | **2,465.2 ms** (**4,154 fps**) | `1.14x` faster than flat PACS even with full search/vector index build & reconciliation |
| Flat-File PACS Bulk Write (`20,480` `.raw` + `.json` files, no search/vector index) | **2,801.6 ms** (**3,655 fps**) | Individual per-frame filesystem create overhead dominates |
| Incremental 1-study `MergeInsert` + `OptimizeOptions::append()` (`256` frames + SR) | **173.4 ms** | Preserves existing `cohort_tags` and reconciles per-series `frame_count` |
| Delete Study + `compact_and_cleanup` | **22.6 ms** | Reclaims deleted study rows/fragments and cleans old versions |

### Query, Retrieval, Streaming, Lakehouse & Rendering Latency

| Operation | Samples | Min (ms) | p50 (ms) | p95 (ms) | p99 (ms) | Max (ms) | Throughput (ops/s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `Lance take_blobs` full frame | 100 | 3.26 | **4.90** | 6.70 | 7.23 | 8.14 | **197.1** |
| `Lance take_blobs` range (`0..4096`) | 100 | 2.97 | **4.11** | 7.09 | 8.20 | 8.25 | **225.9** |
| WADO-RS `/frames` (`ExplicitVRLittleEndian`) | 100 | 2.56 | **3.74** | 4.71 | 5.72 | 7.10 | **266.2** |
| WADO-RS `/frames` (`RLELossless` PackBits Annex G) | 100 | 2.09 | **2.50** | 3.45 | 3.77 | 3.82 | **383.3** |
| WADO-RS stream 32-frame **TTFB** (`ExplicitVRLittleEndian`) | 30 | 2.17 | **2.60** | 3.99 | 4.03 | 4.03 | **366.0** |
| WADO-RS stream 32-frame **total** (`ExplicitVRLittleEndian`) | 30 | 3.70 | **4.86** | 6.01 | 6.09 | 6.09 | **208.2** |
| WADO-RS `/rendered` (`image/png`, `viewport=256,256`) | 100 | 2.84 | **3.30** | 3.89 | 4.23 | 4.36 | **297.7** |
| WADO-RS `/rendered` (`image/jpeg`, `quality=85`, `viewport=256,256`) | 100 | 3.14 | **3.52** | 4.26 | 5.11 | 5.33 | **275.6** |
| `GET /frames-manifest` (256-slice series descriptors, zero pixel I/O) | 50 | 1.95 | **2.23** | 2.83 | 3.12 | 3.12 | **438.6** |
| Series Search (`BM25 FTS`) | 50 | 1.36 | **1.57** | 2.22 | 2.65 | 2.65 | **623.1** |
| Series Search (`768-d Vector`) | 50 | 1.70 | **2.14** | 2.83 | 3.35 | 3.35 | **458.7** |
| Series Search (`Hybrid RRF`, `k = 60`) | 50 | 3.14 | **3.80** | 4.83 | 5.42 | 5.42 | **258.7** |
| `Find Similar Slices` (`768-d Cosine KNN` across >10k frames) | 30 | 4.65 | **6.06** | 7.86 | 11.13 | 11.13 | **156.2** |
| `GET /api/export/series?format=csv` (RFC 4180 zero-blob export) | 50 | 1.39 | **1.90** | 6.02 | 9.09 | 9.09 | **400.5** |
| `POST /api/tags/bulk` (`8`-series single-commit `MergeInsert`) | 10 | 0.89 | **1.04** | 10.60 | 10.60 | 10.60 | **500.1** |
| `POST /api/maintenance/retention` (`dry_run`, tag protection) | 20 | 1.23 | **1.37** | 1.71 | 2.65 | 2.65 | **686.8** |
| `GET /api/studies/.../archive.zip` (32-frame Part-10 PKZIP) | 5 | 5.45 | **5.92** | 7.67 | 7.67 | 7.67 | **153.7** |
| *Baseline*: Flat PACS per-file full frame `fs::read` (warm cache) | 100 | 0.02 | **0.02** | 0.03 | 0.04 | 0.04 | **41,155.0** |
| *Baseline*: Flat PACS per-file range (`0..4096`) | 100 | 0.01 | **0.01** | 0.02 | 0.02 | 0.06 | **67,714.3** |
| *Baseline*: Flat PACS series manifest (`read_dir` + 256× JSON parse) | 50 | 5.05 | **5.85** | 8.06 | 9.52 | 9.52 | **164.4** |
| *Baseline*: Flat PACS buffered 32-frame multipart (`TTFB = total`) | 30 | 0.79 | **0.94** | 1.29 | 1.36 | 1.36 | **1,051.9** |

---

## Run B — Diagnostic `512x512` Resolution Benchmark (`2.0 GiB` Pixel Volume)

- **Dataset**: **16 studies**, **32 series**, **4,096 frames** (`512x512` 16-bit LE = **2,048.0 MiB** / **2.0 GiB** raw uncompressed pixel payload, chunked at `8` studies = `2` ingest batches exercising incremental index optimization) + `16.0 MiB` 32-frame Enhanced CT probe
- **Storage**: Lance `2.2` (`Packed`): **`2,072.97 MiB` across `66` files** (`dicom_series.lance`: `0.18 MiB`, `dicom_frames.lance`: `2,072.79 MiB`) vs Flat-File PACS: **`2,048.71 MiB` across `8,192` files** (**`124.1x` fewer files** with Lance)

| Metric | `dicom-lance` (Lance v2.2 + Axum) | Flat-File PACS (`.raw` + `.json`) | Comparison |
| --- | ---: | ---: | --- |
| Bulk Ingest (8-study chunks) | **7,803.5 ms** (**525 fps**) | 3,125.9 ms (1,310 fps) | Lance builds BM25 + BTree + IVF_FLAT inline |
| Incremental 1-study MergeInsert (`256` frames = `128 MiB`) | **408.3 ms** | — | Incremental `OptimizeOptions::append()` index update |
| Delete Study + `compact_and_cleanup` | **28.8 ms** | — | Full MVCC deletion + Blob V2 cleanup |
| Single Frame Read p50 (`512 KiB`) | **3.65 ms** (`take_blobs`) / **2.31 ms** (WADO-RS) | **0.40 ms** (`fs::read`, warm APFS cache) | Warm local NVMe syscall wins single-file reads |
| Byte-Range Read p50 (`0..4096`) | **2.20 ms** | **0.01 ms** | Syscall-level `read_exact` vs DataFusion plan |
| WADO-RS `/rendered` (`PNG` / `JPEG` `256x256`) | **4.95 ms** PNG / **5.45 ms** JPEG | Not built-in | Native server-side VOI LUT + encode |
| `GET /frames-manifest` (256 slices, zero pixel I/O) | **2.16 ms** p50 (**422.4 ops/s**) | **5.71 ms** p50 (124.6 ops/s) | **2.64x faster** metadata manifest in Lance |
| 32-Frame Enhanced CT WADO-RS (`16.0 MiB`) **TTFB** p50 | **2.99 ms** (streaming total **7.08 ms**) | **6.30 ms** (buffered `TTFB = total`) | **2.11x faster TTFB** + O(1) 8-frame buffer |
| `Find Similar Slices` (768-d KNN across `4,096` `512x512` frames) | **5.60 ms** p50 (**172.2 ops/s**) | Not built-in | Built-in `IVF_FLAT` vector index |
| `GET /api/export/series?format=csv` | **1.07 ms** p50 (**910.3 ops/s**) | Not built-in | Columnar metadata scan (zero blob I/O) |
| `POST /api/tags/bulk` (`8` series `MergeInsert`) | **0.84 ms** p50 (**595.6 ops/s**) | Not built-in | Atomic single-commit cohort tag update |
| `POST /api/maintenance/retention` (`dry_run`) | **1.09 ms** p50 (**873.5 ops/s**) | Not built-in | Date/tag policy evaluation with zero pixel I/O |
| `GET /api/studies/.../archive.zip` (`16.0 MiB` study) | **42.01 ms** p50 | Not built-in | Full Part-10 reconstruction + PKZIP Deflate/Store |

---

## Run C — Python ML DataLoader Head-to-Head (`pylance` vs SQLite + Flat `.raw` Files)

Measured on the same Apple M2 with `2,048` diagnostic **`512x512`** 16-bit LE frames (**1,024.0 MiB** / **1.0 GiB** raw pixels), decoding random `batch_size=32` mini-batches (`64` batches = `2,048` sampled frames) and a full sequential epoch directly into stacked `float32` NumPy tensors:

| Metric | Lance v2.2 Blob V2 (`pylance`) | SQLite WAL + Flat `.raw` Files | Delta / Ratio |
| --- | ---: | ---: | --- |
| Write / Ingest Time (ms) | **884.0** (`2,317 fps`) | 528.5 (`3,875 fps`) | `0.60x` (1-pass columnar + sidecar pack) |
| Total Files on Disk | **9** | **2,049** | **227.7x fewer files** |
| Total Disk Footprint (MiB) | **1,024.11** | **1,024.72** | **-0.61 MiB** (`1.000x` zero bloat) |
| Random Mini-Batch p50 (ms) | **33.65** (`914 fps`) | **26.60** (`1,146 fps`) | `0.79x` on warm local APFS cache |
| Random Mini-Batch p95 (ms) | **46.99** | **34.97** | `0.74x` |
| Full Sequential Epoch (ms) | **1,224.4** (**`1,673 fps`**) | **1,311.1** (`1,562 fps`) | **`1.07x` faster** in `pylance` (`take_blobs`) |
| Filtered Metadata Scan p50 (ms) | **0.98** | **0.35** | SQLite B-tree point query vs Lance DataFusion |

---

## When Lance Wins vs. When Flat Files Are Competitive

1. **Where `dicom-lance` Wins Decisively**:
   - **No File/Object Explosion (`124x–525x` fewer files)**: Replacing `20,480` per-frame objects with `39` packed files eliminates inode exhaustion locally and avoids expensive S3/GCS `LIST`, `PUT`, and small-object `GET` request amplification in cloud deployments.
   - **Single-Binary Consolidation & Lakehouse Ops**: Replaces object/file PACS + relational DB + vector engine with one transactional directory (`1.57–3.80 ms` BM25/Vector/Hybrid search, `5.60 ms` 768-d slice KNN across `4,096` diagnostic frames, `0.84–1.04 ms` atomic bulk cohort tagging, and `1.07–1.90 ms` zero-blob cohort CSV export / retention checks).
   - **Columnar Zero-Pixel-I/O Metadata Manifests (`2.6x` faster)**: `/frames-manifest` reads only geometry/UID columns in `2.16–2.23 ms` p50 vs `5.71–5.85 ms` parsing `256` individual JSON sidecars.
   - **Streaming Multi-Frame WADO-RS & Sequential ML Epochs**: Chunked `Body::from_stream` delivers **`2.99 ms` p50 TTFB** (`2.11x` faster than buffered `6.30 ms` flat-file assembly on `16 MiB` `512×512` volumes) with O(1) memory, and sequential `pylance` `take_blobs` epochs run **`1.07x` faster** (`1,673 fps` vs `1,562 fps`) than SQLite + `2,048` loose `.raw` files.
2. **Where Warm Local-NVMe Flat Files Are Competitive**:
   - **Warm OS Page-Cache Point Reads**: When reading single `.raw` files from a warm local APFS SSD (`std::fs::read` at `0.02–0.40 ms` or random `batch_size=32` mini-batches at `26.60 ms` in SQLite vs `33.65 ms` in `pylance`), POSIX `open+read` skips DataFusion planning and row-ID indirection (~`2 ms` fixed floor in Lance).
   - **Ingest CPU Work on Large Frames**: At `512×512` (`2.0 GiB`), inline 768-d embedding computation + FTS/BTree/`IVF_FLAT` indexing puts Lance ingest at `7.80 s` vs `3.13 s` for raw unindexed `.raw`/`.json` writes (`v0.10.0` also enforces series `frame_count` reconciliation across incremental uploads), whereas at `128×128` across `20,480` files Lance ingest is **`1.14x` faster** (`2.47 s` vs `2.80 s`) because per-file filesystem creation overhead dominates.

### Known Trade-Offs

- **Single-writer lock**: Concurrent multi-writer ingestion across independent nodes should shard by study or serialize through an ingestion queue; transactional multi-writer catalogs benefit from Lance's dataset versioning.
- **`IVF_PQ` scale transition**: At `25,000+` indexed frames, the first ingestion crossing `IVF_PQ_MIN_ROWS` retrains centroids/PQ codebooks once before resuming incremental `OptimizeOptions::append()` delta merges.
