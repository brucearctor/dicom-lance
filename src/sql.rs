use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arrow_array::array::{
    Array, BinaryArray, BooleanArray, FixedSizeBinaryArray, FixedSizeListArray, LargeBinaryArray,
};
use arrow_array::cast::AsArray;
use arrow_array::types::{
    Float32Type, Float64Type, Int16Type, Int32Type, Int64Type, Int8Type, UInt16Type, UInt32Type,
    UInt64Type, UInt8Type,
};
use arrow_array::RecordBatch;
use arrow_cast::display::{ArrayFormatter, FormatOptions};
use arrow_csv::WriterBuilder as CsvWriterBuilder;
use arrow_json::{ArrayWriter as JsonArrayWriter, LineDelimitedWriter as NdjsonWriter};
use arrow_schema::DataType;
use datafusion::logical_expr::LogicalPlan;
use datafusion::prelude::SessionContext;
use futures::StreamExt;
use lance::datafusion::LanceTableProvider;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::export::escape_csv_field;
use crate::store::{DicomLanceStore, StoreError};

pub const DEFAULT_SQL_MAX_ROWS: usize = 500;
pub const MAX_SQL_MAX_ROWS: usize = 5_000;
pub const DEFAULT_SQL_TIMEOUT_MS: u64 = 15_000;
pub const MAX_SQL_TIMEOUT_MS: u64 = 60_000;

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
    #[error("SQL query timed out after {0} ms")]
    TimedOut(u64),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("DataFusion query error: {0}")]
    DataFusion(#[from] datafusion::error::DataFusionError),
    #[error("Arrow serialization error: {0}")]
    Arrow(#[from] arrow_schema::ArrowError),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlQueryColumn {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlQueryResult {
    pub columns: Vec<SqlQueryColumn>,
    pub rows: Vec<Vec<Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub series_version: Option<u64>,
    pub frames_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreSqlOptions {
    pub max_rows: usize,
    pub timeout_ms: u64,
    pub series_version: Option<u64>,
    pub frames_version: Option<u64>,
}

impl Default for StoreSqlOptions {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_SQL_MAX_ROWS,
            timeout_ms: DEFAULT_SQL_TIMEOUT_MS,
            series_version: None,
            frames_version: None,
        }
    }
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

async fn register_store_tables(
    store: &DicomLanceStore,
    dataset_label: &str,
    series_version: Option<u64>,
    frames_version: Option<u64>,
) -> Result<SessionContext, SqlQueryError> {
    let ctx = SessionContext::new();
    let mut registered = 0usize;

    if let Some(series_ds) = store.open_series_dataset_at(series_version).await? {
        ctx.register_table(
            "dicom_series",
            Arc::new(LanceTableProvider::new(series_ds, false, false)),
        )?;
        registered += 1;
    }
    if let Some(frames_ds) = store.open_frames_dataset_at(frames_version).await? {
        ctx.register_table(
            "dicom_frames",
            Arc::new(LanceTableProvider::new(frames_ds, false, false)),
        )?;
        registered += 1;
    }

    if registered == 0 {
        return Err(SqlQueryError::NoDatasets(dataset_label.to_string()));
    }
    Ok(ctx)
}

/// Converts a single Arrow array cell into JSON while replacing raw binary blobs and
/// fixed-size embedding vectors with compact placeholders suitable for HTTP tables.
pub fn arrow_cell_to_json(col: &dyn Array, row_idx: usize) -> Value {
    if col.is_null(row_idx) {
        return Value::Null;
    }

    match col.data_type() {
        DataType::Boolean => col
            .as_any()
            .downcast_ref::<BooleanArray>()
            .map_or(Value::Null, |a| Value::Bool(a.value(row_idx))),
        DataType::Int8 => Value::from(col.as_primitive::<Int8Type>().value(row_idx)),
        DataType::Int16 => Value::from(col.as_primitive::<Int16Type>().value(row_idx)),
        DataType::Int32 => Value::from(col.as_primitive::<Int32Type>().value(row_idx)),
        DataType::Int64 => Value::from(col.as_primitive::<Int64Type>().value(row_idx)),
        DataType::UInt8 => Value::from(col.as_primitive::<UInt8Type>().value(row_idx)),
        DataType::UInt16 => Value::from(col.as_primitive::<UInt16Type>().value(row_idx)),
        DataType::UInt32 => Value::from(col.as_primitive::<UInt32Type>().value(row_idx)),
        DataType::UInt64 => Value::from(col.as_primitive::<UInt64Type>().value(row_idx)),
        DataType::Float32 => {
            let v = f64::from(col.as_primitive::<Float32Type>().value(row_idx));
            serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
        }
        DataType::Float64 => {
            let v = col.as_primitive::<Float64Type>().value(row_idx);
            serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
        }
        DataType::Binary => {
            let len = col
                .as_any()
                .downcast_ref::<BinaryArray>()
                .map_or(0, |a| a.value(row_idx).len());
            Value::String(format!("<binary {len} bytes>"))
        }
        DataType::LargeBinary => {
            let len = col
                .as_any()
                .downcast_ref::<LargeBinaryArray>()
                .map_or(0, |a| a.value(row_idx).len());
            Value::String(format!("<binary {len} bytes>"))
        }
        DataType::FixedSizeBinary(size) => {
            let len = col
                .as_any()
                .downcast_ref::<FixedSizeBinaryArray>()
                .map_or((*size).max(0) as usize, |a| a.value(row_idx).len());
            Value::String(format!("<binary {len} bytes>"))
        }
        DataType::FixedSizeList(_, n) => {
            let len = col
                .as_any()
                .downcast_ref::<FixedSizeListArray>()
                .map_or((*n).max(0) as usize, |a| a.value_length().max(0) as usize);
            Value::String(format!("<vector[{len}]>"))
        }
        _ => {
            let fmt_opts = FormatOptions::default().with_display_error(true);
            match ArrayFormatter::try_new(col, &fmt_opts) {
                Ok(fmt) => match fmt.value(row_idx).try_to_string() {
                    Ok(s) => Value::String(s),
                    Err(_) => Value::String("<complex>".to_string()),
                },
                Err(_) => Value::String("<complex>".to_string()),
            }
        }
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
    let ctx = register_store_tables(
        &store,
        &opts.dataset_uri,
        opts.series_version,
        opts.frames_version,
    )
    .await?;

    let df = ctx.sql(&cleaned_sql).await?;
    ensure_readonly_plan(df.logical_plan())?;
    let batches = df.collect().await?;
    Ok(batches)
}

/// Executes a bounded read-only SQL query against an already-initialized `DicomLanceStore`
/// (reusing cached dataset handles when versions are unset) with row-cap truncation and timeout.
pub async fn execute_store_sql(
    store: &DicomLanceStore,
    sql: &str,
    opts: &StoreSqlOptions,
) -> Result<SqlQueryResult, SqlQueryError> {
    let cleaned_sql = validate_readonly_sql(sql)?;
    let max_rows = opts.max_rows.clamp(1, MAX_SQL_MAX_ROWS);
    let timeout_ms = opts.timeout_ms.clamp(100, MAX_SQL_TIMEOUT_MS);
    let started = Instant::now();
    let label = store.storage_root().display_uri();

    let (columns, rows, truncated) = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        async {
            let ctx = register_store_tables(
                store,
                &label,
                opts.series_version,
                opts.frames_version,
            )
            .await?;

            let df = ctx.sql(&cleaned_sql).await?;
            ensure_readonly_plan(df.logical_plan())?;

            let arrow_schema = df.schema().as_arrow();
            let columns: Vec<SqlQueryColumn> = arrow_schema
                .fields()
                .iter()
                .map(|f| SqlQueryColumn {
                    name: f.name().clone(),
                    data_type: f.data_type().to_string(),
                })
                .collect();

            let mut stream = df.execute_stream().await?;
            let mut rows: Vec<Vec<Value>> = Vec::new();
            let mut truncated = false;

            while let Some(batch_res) = stream.next().await {
                let batch = batch_res?;
                let num_cols = batch.num_columns();
                for row_idx in 0..batch.num_rows() {
                    if rows.len() >= max_rows {
                        truncated = true;
                        break;
                    }
                    let mut out_row = Vec::with_capacity(num_cols);
                    for col_idx in 0..num_cols {
                        out_row.push(arrow_cell_to_json(batch.column(col_idx).as_ref(), row_idx));
                    }
                    rows.push(out_row);
                }
                if truncated {
                    break;
                }
            }

            Ok::<_, SqlQueryError>((columns, rows, truncated))
        },
    )
    .await
    .map_err(|_| SqlQueryError::TimedOut(timeout_ms))??;

    let row_count = rows.len();
    Ok(SqlQueryResult {
        columns,
        rows,
        row_count,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
        series_version: opts.series_version,
        frames_version: opts.frames_version,
    })
}

fn format_json_cell_for_csv(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Serializes a `SqlQueryResult` into RFC 4180 CSV (empty string when `columns` is empty).
pub fn format_sql_result_csv(result: &SqlQueryResult) -> String {
    if result.columns.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let header: Vec<String> = result
        .columns
        .iter()
        .map(|c| escape_csv_field(&c.name))
        .collect();
    out.push_str(&header.join(","));
    out.push('\n');

    for row in &result.rows {
        let cells: Vec<String> = row
            .iter()
            .map(|cell| escape_csv_field(&format_json_cell_for_csv(cell)))
            .collect();
        if cells.len() == 1 && cells[0].is_empty() {
            // Disambiguate a single-column empty/NULL row from a blank line in RFC 4180 CSV.
            out.push_str("\"\"");
        } else {
            out.push_str(&cells.join(","));
        }
        out.push('\n');
    }
    out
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
    use arrow_array::{
        BinaryArray, FixedSizeListArray, Float32Array, Float64Array, Int32Array, StringArray,
    };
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

    #[test]
    fn arrow_cell_to_json_and_csv_handle_binary_vectors_and_nulls() {
        let bin = BinaryArray::from_opt_vec(vec![Some(b"\x89PNG".as_slice()), None]);
        assert_eq!(
            arrow_cell_to_json(&bin, 0),
            Value::String("<binary 4 bytes>".to_string())
        );
        assert_eq!(arrow_cell_to_json(&bin, 1), Value::Null);

        let vec_values = Float32Array::from(vec![0.1_f32; 4]);
        let fsl = FixedSizeListArray::try_new(
            Arc::new(Field::new("item", DataType::Float32, true)),
            4,
            Arc::new(vec_values),
            None,
        )
        .unwrap();
        assert_eq!(
            arrow_cell_to_json(&fsl, 0),
            Value::String("<vector[4]>".to_string())
        );

        let floats = Float64Array::from(vec![Some(1.5), Some(f64::NAN)]);
        assert_eq!(arrow_cell_to_json(&floats, 0), serde_json::json!(1.5));
        assert_eq!(arrow_cell_to_json(&floats, 1), Value::Null);

        let res = SqlQueryResult {
            columns: vec![
                SqlQueryColumn {
                    name: "modality".to_string(),
                    data_type: "Utf8".to_string(),
                },
                SqlQueryColumn {
                    name: "desc".to_string(),
                    data_type: "Utf8".to_string(),
                },
            ],
            rows: vec![vec![
                Value::String("CT".to_string()),
                Value::String("Chest, \"High\" Res".to_string()),
            ]],
            row_count: 1,
            truncated: false,
            elapsed_ms: 2,
            series_version: None,
            frames_version: None,
        };
        let csv = format_sql_result_csv(&res);
        assert_eq!(csv, "modality,desc\nCT,\"Chest, \"\"High\"\" Res\"\n");
    }
}
