-- Standalone DuckDB SQL walkthrough over a seeded Tomo lakehouse directory (`./data/lance`).
-- Run from the repository root after starting `tomo --seed-on-start`:
--   duckdb < examples/lakehouse-sql/queries.sql

INSTALL lance;
LOAD lance;

-- 1. Mount Tomo's Lance v2.2 tables as a native DuckDB catalog (no ETL, no pylance)
ATTACH './data/lance' AS tomo (TYPE LANCE);
SHOW ALL TABLES;

-- 2. Cohort summary across all modalities & patients
SELECT
    modality,
    body_part_examined,
    patient_name,
    COUNT(*) AS series_count,
    SUM(frame_count) AS total_frames
FROM tomo.main.dicom_series
GROUP BY 1, 2, 3
ORDER BY 1, 3;

-- 3. Multi-table JOIN for volumetric slice QC (projects scalar columns only; zero blob I/O)
SELECT
    s.patient_name,
    s.modality,
    s.series_description,
    COUNT(f.sop_instance_uid) AS frames,
    ROUND(MIN(f.ipp_z), 2) AS z_min_mm,
    ROUND(MAX(f.ipp_z), 2) AS z_max_mm,
    MIN(f.slice_thickness) AS slice_thickness_mm
FROM tomo.main.dicom_series s
JOIN tomo.main.dicom_frames f
  USING (study_instance_uid, series_instance_uid)
GROUP BY 1, 2, 3
ORDER BY 1, 2;

-- 4. Parse PS3.18 DICOM JSON tags directly inside SQL
SELECT
    sop_instance_uid,
    instance_number,
    ROUND(ipp_z, 2) AS ipp_z_mm,
    json_extract_string(dicom_json_header, '$."00080060".Value[0]') AS modality,
    json_extract_string(dicom_json_header, '$."00020010".Value[0]') AS transfer_syntax_uid
FROM tomo.main.dicom_frames
ORDER BY series_instance_uid, slice_sort_index
LIMIT 10;

-- 5. Lance BM25 full-text search over series descriptions + DICOM SR findings
SELECT patient_name, modality, series_description, _score
FROM lance_fts('./data/lance/dicom_series.lance', 'searchable_text', 'spiculated nodule', k=5);

-- 6. Zero-ETL Parquet snapshot for downstream BI or tabular pipelines
COPY (
    SELECT
        study_instance_uid,
        series_instance_uid,
        patient_id,
        patient_name,
        modality,
        body_part_examined,
        frame_count,
        cohort_tags
    FROM tomo.main.dicom_series
) TO '/tmp/tomo_cohort_series.parquet' (FORMAT PARQUET);
