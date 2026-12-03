"""DuckDB Lance extension queries against Tomo `dicom_series.lance` and `dicom_frames.lance`."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import duckdb


def _escape_sql_literal(value: str | Path) -> str:
    """Escape single quotes so filesystem paths can be embedded safely in DuckDB SQL."""
    return str(value).replace("'", "''")


def _dataset_uri(lance_dir: str | Path, table_name: str) -> str:
    return _escape_sql_literal(Path(lance_dir) / table_name)


def _fetch_dicts(cursor: duckdb.DuckDBPyConnection) -> list[dict[str, Any]]:
    columns = [desc[0] for desc in cursor.description]
    return [dict(zip(columns, row, strict=True)) for row in cursor.fetchall()]


def connect_tomo(lance_dir: str | Path, *, catalog: str = "tomo") -> duckdb.DuckDBPyConnection:
    """Open an in-memory DuckDB session, load the `lance` extension, and attach a Tomo lakehouse.

    Requires only DuckDB and its official `lance` extension (no `pylance` / Python Lance SDK).
    """
    root = Path(lance_dir)
    for required in ("dicom_series.lance", "dicom_frames.lance"):
        if not (root / required).exists():
            raise FileNotFoundError(f"Expected Lance dataset not found: {root / required}")

    con = duckdb.connect()
    con.execute("INSTALL lance; LOAD lance;")
    con.execute(f"ATTACH '{_escape_sql_literal(root)}' AS {catalog} (TYPE LANCE)")
    return con


def cohort_summary(con: duckdb.DuckDBPyConnection) -> list[dict[str, Any]]:
    """Aggregate series counts and frame counts across `dicom_series` without reading pixel blobs."""
    cur = con.execute(
        """
        SELECT
            modality,
            body_part_examined,
            patient_name,
            COUNT(*) AS series_count,
            SUM(frame_count) AS total_frames
        FROM tomo.main.dicom_series
        GROUP BY modality, body_part_examined, patient_name
        ORDER BY modality, patient_name
        """
    )
    return _fetch_dicts(cur)


def series_geometry_qc(con: duckdb.DuckDBPyConnection) -> list[dict[str, Any]]:
    """Join series and frame scalar columns (zero `pixel_frame_blob` reads) for volumetric QC."""
    cur = con.execute(
        """
        SELECT
            s.study_instance_uid,
            s.series_instance_uid,
            s.patient_name,
            s.modality,
            s.series_description,
            COUNT(f.sop_instance_uid) AS frames,
            ROUND(MIN(f.ipp_z), 2) AS z_min_mm,
            ROUND(MAX(f.ipp_z), 2) AS z_max_mm,
            MIN(f.slice_thickness) AS slice_thickness_mm,
            MIN(f.rows) AS rows,
            MIN(f.columns) AS columns,
            ANY_VALUE(f.transfer_syntax_uid) AS transfer_syntax_uid
        FROM tomo.main.dicom_series s
        JOIN tomo.main.dicom_frames f
          USING (study_instance_uid, series_instance_uid)
        GROUP BY
            s.study_instance_uid,
            s.series_instance_uid,
            s.patient_name,
            s.modality,
            s.series_description
        ORDER BY s.patient_name, s.modality, s.series_instance_uid
        """
    )
    return _fetch_dicts(cur)


def inspect_dicom_json_headers(
    con: duckdb.DuckDBPyConnection, *, limit: int = 10
) -> list[dict[str, Any]]:
    """Extract DICOM tags straight from `dicom_json_header` using DuckDB JSON functions."""
    cur = con.execute(
        """
        SELECT
            sop_instance_uid,
            instance_number,
            ROUND(ipp_z, 2) AS ipp_z_mm,
            json_extract_string(dicom_json_header, '$."00080060".Value[0]') AS modality,
            json_extract_string(dicom_json_header, '$."00020010".Value[0]') AS transfer_syntax_uid
        FROM tomo.main.dicom_frames
        ORDER BY series_instance_uid, slice_sort_index, instance_number
        LIMIT ?
        """,
        [limit],
    )
    return _fetch_dicts(cur)


def search_fts(
    con: duckdb.DuckDBPyConnection,
    lance_dir: str | Path,
    query: str,
    *,
    k: int = 5,
) -> list[dict[str, Any]]:
    """Run Lance BM25 full-text search over `dicom_series.lance` `searchable_text`."""
    dataset = _dataset_uri(lance_dir, "dicom_series.lance")
    escaped_query = _escape_sql_literal(query)
    cur = con.execute(
        f"""
        SELECT
            patient_name,
            modality,
            series_description,
            _score
        FROM lance_fts('{dataset}', 'searchable_text', '{escaped_query}', k={int(k)})
        ORDER BY _score DESC, modality
        """
    )
    return _fetch_dicts(cur)


def search_similar_series(
    con: duckdb.DuckDBPyConnection,
    lance_dir: str | Path,
    *,
    seed_modality: str = "CT",
    k: int = 4,
) -> list[dict[str, Any]]:
    """Run 768-d vector similarity search across `dicom_series.lance` from a seed modality."""
    row = con.execute(
        """
        SELECT series_embedding
        FROM tomo.main.dicom_series
        WHERE modality = ? AND series_embedding IS NOT NULL
        LIMIT 1
        """,
        [seed_modality],
    ).fetchone()
    if row is None or row[0] is None:
        raise ValueError(f"No series_embedding found for modality={seed_modality!r}")

    dataset = _dataset_uri(lance_dir, "dicom_series.lance")
    cur = con.execute(
        f"""
        SELECT
            patient_name,
            modality,
            series_description,
            _distance
        FROM lance_vector_search('{dataset}', 'series_embedding', ?::FLOAT[768], k={int(k)})
        ORDER BY _distance ASC, modality
        """,
        [row[0]],
    )
    return _fetch_dicts(cur)


def search_similar_frames(
    con: duckdb.DuckDBPyConnection,
    lance_dir: str | Path,
    sop_instance_uid: str,
    *,
    k: int = 5,
) -> list[dict[str, Any]]:
    """Run 768-d frame vector similarity search over `dicom_frames.lance` for a target SOP UID."""
    row = con.execute(
        """
        SELECT frame_embedding
        FROM tomo.main.dicom_frames
        WHERE sop_instance_uid = ? AND frame_embedding IS NOT NULL
        LIMIT 1
        """,
        [sop_instance_uid],
    ).fetchone()
    if row is None or row[0] is None:
        raise ValueError(f"No frame_embedding found for sop_instance_uid={sop_instance_uid!r}")

    dataset = _dataset_uri(lance_dir, "dicom_frames.lance")
    cur = con.execute(
        f"""
        SELECT
            sop_instance_uid,
            instance_number,
            ROUND(ipp_z, 2) AS ipp_z_mm,
            _distance
        FROM lance_vector_search('{dataset}', 'frame_embedding', ?::FLOAT[768], k={int(k)})
        ORDER BY _distance ASC, instance_number
        """,
        [row[0]],
    )
    return _fetch_dicts(cur)


def export_cohort_parquet(con: duckdb.DuckDBPyConnection, output_path: str | Path) -> Path:
    """Export series-level scalar cohort metrics to Parquet without reading `pixel_frame_blob`."""
    dest = Path(output_path)
    dest.parent.mkdir(parents=True, exist_ok=True)
    escaped_dest = _escape_sql_literal(dest)
    con.execute(
        f"""
        COPY (
            SELECT
                s.study_instance_uid,
                s.series_instance_uid,
                s.patient_id,
                s.patient_name,
                s.modality,
                s.body_part_examined,
                s.series_description,
                s.frame_count,
                COUNT(f.sop_instance_uid) AS indexed_frames,
                ROUND(MIN(f.ipp_z), 2) AS z_min_mm,
                ROUND(MAX(f.ipp_z), 2) AS z_max_mm
            FROM tomo.main.dicom_series s
            LEFT JOIN tomo.main.dicom_frames f
              USING (study_instance_uid, series_instance_uid)
            GROUP BY
                s.study_instance_uid,
                s.series_instance_uid,
                s.patient_id,
                s.patient_name,
                s.modality,
                s.body_part_examined,
                s.series_description,
                s.frame_count
            ORDER BY s.patient_name, s.modality, s.series_instance_uid
        ) TO '{escaped_dest}' (FORMAT PARQUET)
        """
    )
    return dest
