# Python / AI Interop (`uv` + `pylance`)

Recompute and push 768-d multimodal embeddings directly into **`dicom_series.lance`** and **`dicom_frames.lance`** (`Lance v2.2` + `Blob V2`) from Python/NumPy/PyTorch while a `dicom-lance` server is live.

## Quickstart (CPU-Only — No GPU Required)

All embedding generation, zero-copy `Blob V2` reading, and head-to-head benchmarking run completely on CPU with no GPU or CUDA required:

```bash
cd examples/pylance-embeddings
uv sync --locked

# 1. Re-embed with pure-NumPy 768-d radiomics and invalidate live server dataset handles (CPU)
uv run dicom-lance-embed --data-dir ../../data --reload-url http://127.0.0.1:8090

# 2. Reproduce the CPU Python ML DataLoader head-to-head benchmark (pylance vs SQLite + flat files)
uv run python -m dicom_lance_embed.bench --frames 2048 --dim 512 --batch-size 32 --batches 64
```

### Foundation Model & HTTP Embedding Backends

1. **OpenAI-compatible `/v1/embeddings` (Ollama / `llama.cpp` server on CPU, TEI, OpenAI):**
   ```bash
   uv run dicom-lance-embed --backend openai \
     --embedder-url http://127.0.0.1:11434/v1/embeddings \
     --model nomic-embed-text \
     --data-dir ../../data \
     --reload-url http://127.0.0.1:8090
   ```
2. **BioMedCLIP (optional heavy dependency group, runs on CPU with `--device cpu`):**
   ```bash
   uv sync --extra biomedclip
   uv run dicom-lance-embed --backend biomedclip --device cpu --data-dir ../../data --reload-url http://127.0.0.1:8090

   # Or export BioMedCLIP vision/text ONNX + tokenizer once for pure-Rust `dicom-lance --features onnx`,
   # then migrate an existing store in-place without rewriting Blob V2 pixels via:
   # curl -sf -X POST http://127.0.0.1:8090/api/maintenance/reembed | jq
   uv run dicom-lance-export-onnx --output-dir ../../models/biomedclip-onnx --quantize-int8
   ```

## How It Works

1. **Zero-copy `Blob V2` reading (`loader.py`)**: Scans `dicom_frames.lance` metadata + `_rowid`, calls `frames_ds.take_blobs("pixel_frame_blob", ids=row_ids)`, and decodes Explicit VR Little Endian frames directly via `np.frombuffer` without copying raw pixel bytes.
2. **Columnar schema evolution (`writer.py`)**: Evolves ONLY `frame_embedding` / `series_embedding` via `drop_columns` + `add_columns(BatchUDF)`, leaving **`BlobKind::Packed`** `pixel_frame_blob` sidecar files untouched.
3. **Live cache reload**: Sends `POST /api/cache/invalidate` to the running Axum server so WADO-RS, Hybrid RRF Search, and **Similar Slices** immediately query the updated Lance versions.

## Reproducible Time-Travel Cohort Loading (CPU)

Export a reproducible training cohort manifest from the server (or via **Export Cohort** in the UI) and pin exact `Lance` dataset versions in Python without scanning pixel blobs twice:

```python
from dicom_lance_embed import list_lance_versions, load_cohort_manifest, open_lance_dataset

rows = load_cohort_manifest("cohort_frames_v1.ndjson")
versions = list_lance_versions("../../data/lance/dicom_frames.lance")
ds_v1 = open_lance_dataset("../../data/lance/dicom_frames.lance", version=1)
```

## Tests & Linting

```bash
uv sync --locked
uv run ruff check
uv run pytest -v
```
