# Zero-`pylance` DuckDB SQL & Lakehouse Interop

This example queries Tomo's **Lance v2.2** tables (`dicom_series.lance` and `dicom_frames.lance`) directly using **DuckDB** and the official DuckDB `lance` extension — **no `pylance`, no `pyarrow`, no ETL copies, and no running Tomo server required** once data is ingested.

All analytical queries project only scalar metadata, DICOM JSON headers, full-text indexes, and 768-d embeddings, skipping out-of-line `Blob V2` (`pixel_frame_blob`) sidecars.

## Quickstart (`uv`)

Seed a local Tomo lakehouse (or reuse an existing `./data/lance`), stop the server so Lance locks are released (or query read-only from another host/object store), then run:

```bash
# 1. Start Tomo once with seeded CT + SR + SEG & Brain MR phantoms, then Ctrl-C
cargo run --release --bin tomo -- --seed-on-start --data-dir ./data

# 2. Query Lance directly from DuckDB via uv (zero pylance!)
cd examples/lakehouse-sql
uv sync --locked
uv run tomo-sql --lance-dir ../../data/lance --fts "spiculated nodule" --export-parquet /tmp/tomo_cohort.parquet

# Or query an S3 / MinIO lakehouse prefix directly:
AWS_ENDPOINT=http://127.0.0.1:9000 AWS_ACCESS_KEY_ID=minioadmin AWS_SECRET_ACCESS_KEY=minioadmin \
  AWS_ALLOW_HTTP=true AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false \
  uv run tomo-sql --lance-dir s3://tomo-lakehouse/tomo/lance
```

## Standalone DuckDB CLI

You can also run the pure SQL script directly in the DuckDB CLI:

```bash
duckdb < examples/lakehouse-sql/queries.sql
```

## Integration Tests

The pytest suite spins up the compiled `tomo` binary with `--seed-on-start` into a temporary directory, asserts `pylance` (`lance`) is **not** installed or imported, and verifies:

- `ATTACH ... (TYPE LANCE)` discovery of `dicom_series` and `dicom_frames`
- Series-to-frame SQL joins and 3D spatial (`ipp_z`) QC without pixel blob I/O
- In-SQL DICOM tag extraction from `dicom_json_header` via `json_extract_string`
- `lance_fts` BM25 search and `lance_vector_search` over 768-d embeddings
- Zero-ETL `COPY ... (FORMAT PARQUET)` cohort export

```bash
cd examples/lakehouse-sql
uv sync --locked
uv run ruff check
uv run pytest -v
```

See [../../docs/LAKEHOUSE.md](../../docs/LAKEHOUSE.md) for **Apache Doris**, **Apache DataFusion**, **Polars**, **Apache Spark**, and **Ray Data** integration patterns.
