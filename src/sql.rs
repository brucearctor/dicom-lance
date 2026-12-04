use std::fmt::Write as _;
use std::sync::Arc;

use arrow_array::RecordBatch;
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_csv::WriterBuilder as CsvWriterBuilder;
use arrow_json::{ArrayWriter as JsonArrayWriter, LineDelimitedWriter as NdjsonWriter};
use datafusion::logical_expr::LogicalPlan;
use datafusion::prelude::SessionContext;
use lance::datafusion::LanceTableProvider;

use crate::store::{DicomLanceStore, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryFormat {
    Table,
    Json,
    Ndjson,
    Csv,
}

impl QueryFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "table" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "ndjson" | "jsonl" => Ok(Self::Ndjson),
            "csv" => Ok(Self::Csv),
            other => Err(format!(
                "invalid query format {other:?}: expected table, json, ndjson, or csv"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
            Self::Csv => "csv",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryOptions {
    pub dataset_uri: String,
    pub format: QueryFormat,
    pub series_version: Option<u64>,
    pub frames_version: Option<u64>,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            dataset_uri: "./data".to_string(),
            format: QueryFormat::Table,
            series_version: None,
            frames_version: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SqlQueryError {
    #[error("{0}")]
    InvalidSql(String),
    #[error("no Lance datasets found at {0} (expected dicom_series.lance or dicom_frames.lance)")]
    NoDatasets(String),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("DataFusion query error: {0}")]
    DataFusion(#[from] datafusion::error::DataFusionError),
    #[error("Arrow serialization error: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
}

/// Validates that `sql` is a single read-only query statement (`SELECT`/`WITH`/`SHOW`/`DESCRIBE`/`EXPLAIN`/`VALUES`).
/// Rejects empty SQL, multiple semicolon-separated statements, and DML/DDL keywords outside literals/comments.
pub fn validate_readonly_sql(sql: &str) -> Result<String, SqlQueryError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(SqlQueryError::InvalidSql(
            "SQL query must not be empty".to_string(),
        ));
    }

    let mut cut_end = trimmed.len();
    let mut in_single = false;
    let mut in_double = false;
    let mut in_line_comment = false;
    let mut block_comment_depth: usize = 0;

    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();

        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment_depth > 0 {
            if b == b'/' && next == Some(b'*') {
                block_comment_depth += 1;
                i += 2;
                continue;
            }
            if b == b'*' && next == Some(b'/') {
                block_comment_depth -= 1;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                if next == Some(b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'"' {
                if next == Some(b'"') {
                    i += 2;
                    continue;
                }
                in_double = false;
            }
            i += 1;
            continue;
        }

        if b == b'-' && next == Some(b'-') {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            block_comment_depth = 1;
            i += 2;
            continue;
        }
        if b == b'\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            i += 1;
            continue;
        }
        if b == b';' {
            let tail = trimmed[i + 1..].trim();
            if !tail.is_empty() && !tail.starts_with("--") {
                return Err(SqlQueryError::InvalidSql(
                    "multiple SQL statements are not allowed; run one read-only statement at a time"
                        .to_string(),
                ));
            }
            cut_end = i;
            break;
        }

        i += 1;
    }

    let cleaned = trimmed[..cut_end].trim();
    if cleaned.is_empty() {
        return Err(SqlQueryError::InvalidSql(
            "SQL query must not be empty".to_string(),
        ));
    }

    let first_keyword = leading_sql_keyword(cleaned).unwrap_or_default();
    match first_keyword.as_str() {
        "SELECT" | "WITH" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "VALUES" => {
            Ok(cleaned.to_string())
        }
        "" => Err(SqlQueryError::InvalidSql(
            "SQL query must start with a read-only statement (SELECT, WITH, SHOW, DESCRIBE, EXPLAIN, VALUES)".to_string(),
        )),
        other => Err(SqlQueryError::InvalidSql(format!(
            "statement {other} is not permitted: `tomo query` is read-only"
        ))),
    }
}

fn leading_sql_keyword(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied();
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && next == Some(b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == Some(b'*') {
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        break;
    }

    if i >= bytes.len() {
        return None;
    }
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if start == i {
        return None;
    }
    Some(sql[start..i].to_ascii_uppercase())
}

fn ensure_readonly_plan(plan: &LogicalPlan) -> Result<(), SqlQueryError> {
    match plan {
        LogicalPlan::Dml(_) | LogicalPlan::Ddl(_) | LogicalPlan::Copy(_) => {
            Err(SqlQueryError::InvalidSql(
                "mutating/DDL logical plans are not permitted in read-only SQL mode".to_string(),
            ))
        }
        _ => Ok(()),
    }
}

/// Executes a read-only SQL query via embedded Apache DataFusion against Tomo's
/// `dicom_series` and `dicom_frames` Lance v2.2 datasets without reading unprojected blobs.
pub async fn execute_lance_sql(
    sql: &str,
    opts: &QueryOptions,
) -> Result<Vec<RecordBatch>, SqlQueryError> {
    let cleaned_sql = validate_readonly_sql(sql)?;
    let store = DicomLanceStore::from_uri(&opts.dataset_uri)?;

    let ctx = SessionContext::new();
    let mut registered = 0usize;

    if let Some(series_ds) = store.open_series_dataset_at(opts.series_version).await? {
        ctx.register_table(
            "dicom_series",
            Arc::new(LanceTableProvider::new(series_ds, false, false)),
        )?;
        registered += 1;
    }
    if let Some(frames_ds) = store.open_frames_dataset_at(opts.frames_version).await? {
        ctx.register_table(
            "dicom_frames",
            Arc::new(LanceTableProvider::new(frames_ds, false, false)),
        )?;
        registered += 1;
    }

    if registered == 0 {
        return Err(SqlQueryError::NoDatasets(opts.dataset_uri.clone()));
    }

    let df = ctx.sql(&cleaned_sql).await?;
    ensure_readonly_plan(df.logical_plan())?;
    let batches = df.collect().await?;
    Ok(batches)
}

/// Formats Arrow `RecordBatch` query results into `table`, `json`, `ndjson`, or `csv`.
pub fn format_batches(
    batches: &[RecordBatch],
    format: QueryFormat,
) -> Result<String, SqlQueryError> {
    match format {
        QueryFormat::Json => {
            if batches.is_empty() {
                return Ok("[]\n".to_string());
            }
            let refs: Vec<&RecordBatch> = batches.iter().collect();
            let mut buf = Vec::new();
            let mut writer = JsonArrayWriter::new(&mut buf);
            writer.write_batches(&refs)?;
            writer.finish()?;
            let mut out = String::from_utf8_lossy(&buf).into_owned();
            if !out.ends_with('\n') {
                out.push('\n');
            }
            Ok(out)
        }
        QueryFormat::Ndjson => {
            if batches.is_empty() {
                return Ok(String::new());
            }
            let refs: Vec<&RecordBatch> = batches.iter().collect();
            let mut buf = Vec::new();
            let mut writer = NdjsonWriter::new(&mut buf);
            writer.write_batches(&refs)?;
            writer.finish()?;
            Ok(String::from_utf8_lossy(&buf).into_owned())
        }
        QueryFormat::Csv => {
            if batches.is_empty() {
                return Ok(String::new());
            }
            let mut buf = Vec::new();
            {
                let mut writer = CsvWriterBuilder::new().with_header(true).build(&mut buf);
                for batch in batches {
                    writer.write(batch)?;
                }
            }
            Ok(String::from_utf8_lossy(&buf).into_owned())
        }
        QueryFormat::Table => format_ascii_table(batches),
    }
}

fn format_ascii_table(batches: &[RecordBatch]) -> Result<String, SqlQueryError> {
    let Some(first) = batches.first() else {
        return Ok("(0 rows)\n".to_string());
    };
    let schema = first.schema();
    let num_cols = schema.fields().len();
    if num_cols == 0 {
        return Ok("(0 rows)\n".to_string());
    }

    let headers: Vec<String> = schema
        .fields()
        .iter()
        .map(|f| f.name().to_string())
        .collect();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    let mut rows: Vec<Vec<String>> = Vec::new();

    let fmt_opts = FormatOptions::default().with_display_error(true);
    for batch in batches {
        let formatters: Vec<Option<ArrayFormatter<'_>>> = batch
            .columns()
            .iter()
            .map(|col| ArrayFormatter::try_new(col.as_ref(), &fmt_opts).ok())
            .collect();

        for row_idx in 0..batch.num_rows() {
            let mut rendered_row = Vec::with_capacity(num_cols);
            for col_idx in 0..num_cols {
                let col = batch.column(col_idx);
                let cell = if col.is_null(row_idx) {
                    "NULL".to_string()
                } else if let Some(ref fmt) = formatters[col_idx] {
                    fmt.value(row_idx)
                        .try_to_string()
                        .unwrap_or_else(|_| "<complex>".to_string())
                } else {
                    "<complex>".to_string()
                };
                widths[col_idx] = widths[col_idx].max(cell.chars().count());
                rendered_row.push(cell);
            }
            rows.push(rendered_row);
        }
    }

    let mut out = String::new();
    let write_sep = |out: &mut String, widths: &[usize]| {
        out.push('+');
        for w in widths {
            let _ = write!(out, "-{}-+", "-".repeat(*w));
        }
        out.push('\n');
    };
    let write_row = |out: &mut String, cells: &[String], widths: &[usize]| {
        out.push('|');
        for (cell, w) in cells.iter().zip(widths.iter()) {
            let pad = w.saturating_sub(cell.chars().count());
            let _ = write!(out, " {cell}{} |", " ".repeat(pad));
        }
        out.push('\n');
    };

    write_sep(&mut out, &widths);
    write_row(&mut out, &headers, &widths);
    write_sep(&mut out, &widths);
    for row in &rows {
        write_row(&mut out, row, &widths);
    }
    write_sep(&mut out, &widths);
    let _ = writeln!(
        out,
        "({} {})",
        rows.len(),
        if rows.len() == 1 { "row" } else { "rows" }
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{Int32Array, StringArray};
    use arrow_schema::{DataType, Field, Schema};

    #[test]
    fn query_format_parses_aliases_case_insensitively() {
        assert_eq!(QueryFormat::parse("table").unwrap(), QueryFormat::Table);
        assert_eq!(QueryFormat::parse("JSON").unwrap(), QueryFormat::Json);
        assert_eq!(QueryFormat::parse("jsonl").unwrap(), QueryFormat::Ndjson);
        assert_eq!(QueryFormat::parse("ndjson").unwrap(), QueryFormat::Ndjson);
        assert_eq!(QueryFormat::parse("Csv").unwrap(), QueryFormat::Csv);
        assert!(QueryFormat::parse("parquet").is_err());
    }

    #[test]
    fn validate_readonly_sql_allows_select_and_blocks_mutations_or_multi_stmt() {
        assert_eq!(
            validate_readonly_sql("  -- comment\nSELECT 1;  ").unwrap(),
            "-- comment\nSELECT 1"
        );
        assert_eq!(
            validate_readonly_sql("/* block */ WITH x AS (SELECT ';') SELECT * FROM x").unwrap(),
            "/* block */ WITH x AS (SELECT ';') SELECT * FROM x"
        );
        assert!(validate_readonly_sql("EXPLAIN SELECT * FROM dicom_series").is_ok());

        for bad in [
            "",
            "   ",
            "DROP TABLE dicom_series",
            "DELETE FROM dicom_series",
            "INSERT INTO dicom_series VALUES ('a')",
            "UPDATE dicom_series SET modality = 'MR'",
            "COPY dicom_series TO '/tmp/x.parquet'",
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE dicom_series",
        ] {
            assert!(
                validate_readonly_sql(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn format_batches_renders_all_four_formats() {
        let schema = Arc::new(Schema::new(vec![
            Field::new("modality", DataType::Utf8, false),
            Field::new("frames", DataType::Int32, true),
        ]));
        let batch = RecordBatch::try_new(
            schema,
            vec![
                Arc::new(StringArray::from(vec!["CT", "MR"])),
                Arc::new(Int32Array::from(vec![Some(64), None])),
            ],
        )
        .unwrap();

        let batches = vec![batch];
        let table = format_batches(&batches, QueryFormat::Table).unwrap();
        assert!(table.contains("| modality | frames |"));
        assert!(table.contains("| CT       | 64     |"));
        assert!(table.contains("| MR       | NULL   |"));
        assert!(table.contains("(2 rows)"));

        let json_str = format_batches(&batches, QueryFormat::Json).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed[0]["modality"], "CT");
        assert_eq!(parsed[0]["frames"], 64);

        let ndjson = format_batches(&batches, QueryFormat::Ndjson).unwrap();
        assert_eq!(ndjson.lines().count(), 2);

        let csv = format_batches(&batches, QueryFormat::Csv).unwrap();
        assert!(csv.starts_with("modality,frames\n"));
        assert!(csv.contains("CT,64\n"));

        assert_eq!(format_batches(&[], QueryFormat::Json).unwrap(), "[]\n");
        assert_eq!(
            format_batches(&[], QueryFormat::Table).unwrap(),
            "(0 rows)\n"
        );
    }
}
