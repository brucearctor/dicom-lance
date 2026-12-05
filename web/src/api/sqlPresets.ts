export interface SqlPreset {
  id: string;
  label: string;
  description: string;
  sql: string;
}

export const SQL_LAKEHOUSE_PRESETS: readonly SqlPreset[] = [
  {
    id: 'cohort-summary',
    label: 'Cohort Summary',
    description: 'Series and frame counts grouped by modality and body part',
    sql: [
      'SELECT',
      '  modality,',
      '  body_part_examined,',
      '  COUNT(*) AS series_count,',
      '  SUM(frame_count) AS total_frames',
      'FROM dicom_series',
      'GROUP BY modality, body_part_examined',
      'ORDER BY modality, body_part_examined',
    ].join('\n'),
  },
  {
    id: 'geometry-qc',
    label: '3D Geometry QC',
    description: 'Join dicom_series + dicom_frames for slice Z-extent verification (zero pixel blob reads)',
    sql: [
      'SELECT',
      '  s.modality,',
      '  s.series_description,',
      '  COUNT(f.sop_instance_uid) AS frames,',
      '  ROUND(MIN(f.ipp_z), 2) AS z_min_mm,',
      '  ROUND(MAX(f.ipp_z), 2) AS z_max_mm',
      'FROM dicom_series s',
      'JOIN dicom_frames f USING (study_instance_uid, series_instance_uid)',
      'GROUP BY s.modality, s.series_description',
      'ORDER BY s.modality, s.series_description',
    ].join('\n'),
  },
  {
    id: 'embedding-provenance',
    label: 'Embedding Provenance',
    description: 'Active embedding models and series coverage across Lance catalog',
    sql: [
      'SELECT',
      '  modality,',
      '  embedding_model,',
      '  COUNT(*) AS series_count',
      'FROM dicom_series',
      'GROUP BY modality, embedding_model',
      'ORDER BY modality, embedding_model',
    ].join('\n'),
  },
  {
    id: 'transfer-syntaxes',
    label: 'Frame Transfer Syntaxes',
    description: 'Inspect source transfer syntax UIDs and photometric interpretations across frames',
    sql: [
      'SELECT',
      '  transfer_syntax_uid,',
      '  photometric_interpretation,',
      '  COUNT(*) AS frames',
      'FROM dicom_frames',
      'GROUP BY transfer_syntax_uid, photometric_interpretation',
      'ORDER BY frames DESC',
    ].join('\n'),
  },
];

export function formatSqlCellValue(value: unknown): string {
  if (value === null || value === undefined) {
    return 'NULL';
  }
  if (typeof value === 'string') {
    return value;
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  return JSON.stringify(value);
}

function escapeCsvCell(raw: string): string {
  if (/[",\r\n]/.test(raw)) {
    return `"${raw.replaceAll('"', '""')}"`;
  }
  return raw;
}

export function buildSqlCsvContent(
  columns: ReadonlyArray<{ name: string }>,
  rows: ReadonlyArray<ReadonlyArray<unknown>>,
): string {
  if (columns.length === 0) {
    return '';
  }
  const header = columns.map((c) => escapeCsvCell(c.name)).join(',');
  const lines = rows.map((row) => {
    const cells = row.map((cell) => {
      if (cell === null || cell === undefined) {
        return '';
      }
      return escapeCsvCell(formatSqlCellValue(cell));
    });
    if (cells.length === 1 && cells[0] === '') {
      // Disambiguate a single-column empty/NULL row from a blank line in RFC 4180 CSV.
      return '""';
    }
    return cells.join(',');
  });
  return `${[header, ...lines].join('\n')}\n`;
}
