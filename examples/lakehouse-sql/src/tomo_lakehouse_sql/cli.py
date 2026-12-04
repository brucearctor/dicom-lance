"""CLI for running zero-pylance DuckDB SQL queries over a Tomo Lance directory."""

from __future__ import annotations

import argparse
import json
from pathlib import Path

from tomo_lakehouse_sql.queries import (
    cohort_summary,
    connect_tomo,
    export_cohort_parquet,
    inspect_dicom_json_headers,
    search_fts,
    search_similar_series,
    series_geometry_qc,
)


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="tomo-sql",
        description="Query Tomo Lance v2.2 datasets directly with DuckDB (zero pylance required).",
    )
    parser.add_argument(
        "--lance-dir",
        type=str,
        default="./data/lance",
        help="Path or s3:// URI to Tomo's lance prefix containing dicom_series.lance and dicom_frames.lance.",
    )
    parser.add_argument(
        "--fts",
        default="spiculated nodule",
        help="BM25 full-text query string run via lance_fts on dicom_series.lance.",
    )
    parser.add_argument(
        "--seed-modality",
        default="CT",
        help="Seed modality used for 768-d cosine/L2 similarity search.",
    )
    parser.add_argument(
        "--export-parquet",
        type=Path,
        default=None,
        help="Optional Parquet output path for the joined cohort summary.",
    )
    args = parser.parse_args()

    con = connect_tomo(args.lance_dir)
    try:
        report: dict[str, object] = {
            "cohort_summary": cohort_summary(con),
            "series_geometry_qc": series_geometry_qc(con),
            "dicom_json_headers": inspect_dicom_json_headers(con, limit=5),
            "fts_hits": search_fts(con, args.lance_dir, args.fts, k=5),
            "similar_series": search_similar_series(
                con, args.lance_dir, seed_modality=args.seed_modality, k=4
            ),
        }
        if args.export_parquet is not None:
            exported = export_cohort_parquet(con, args.export_parquet)
            report["exported_parquet"] = str(exported)
        print(json.dumps(report, indent=2, default=str))
    finally:
        con.close()


if __name__ == "__main__":
    main()
