import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import {
  apiFetch,
  ApiUnauthorizedError,
  type CohortExportFormat,
  type CohortScope,
  compactDatasets,
  type DatasetVersionsReport,
  deleteStudy,
  downloadCohortExport,
  fetchDatasetVersions,
  fetchStats,
  getAuthToken,
  ingestDirectory,
  reembedDatasets,
  type SearchMode,
  searchStudies,
  seedPhantoms,
  setAuthToken,
  uploadDicomFiles,
  type SeriesSummary,
  type StoreStats,
  type StudySummary,
} from './api/client';
import { DicomWorkspace } from './cornerstone/DicomWorkspace';
import { purgeCornerstoneMemory } from './cornerstone/init';

const MODALITY_FILTERS = ['ALL', 'CT', 'MR', 'SR', 'SEG'];
const SEARCH_MODES: { id: SearchMode; label: string }[] = [
  { id: 'hybrid', label: 'Hybrid' },
  { id: 'bm25', label: 'BM25' },
  { id: 'vector', label: 'Vector' },
];

function SeriesThumbnail({ url, modality }: { url: string | null; modality: string }) {
  const hasToken = Boolean(getAuthToken());
  const [blobSrc, setBlobSrc] = useState<string | null>(null);

  useEffect(() => {
    if (!url || !hasToken) {
      setBlobSrc(null);
      return;
    }
    let cancelled = false;
    let objectUrl: string | null = null;
    void apiFetch(url)
      .then((res) => (res.ok ? res.blob() : null))
      .then((blob) => {
        if (cancelled || !blob) return;
        objectUrl = URL.createObjectURL(blob);
        setBlobSrc(objectUrl);
      })
      .catch(() => {
        if (!cancelled) setBlobSrc(null);
      });
    return () => {
      cancelled = true;
      if (objectUrl) {
        URL.revokeObjectURL(objectUrl);
      }
    };
  }, [url, hasToken]);

  const effectiveSrc = url ? (hasToken ? blobSrc : url) : null;
  if (!effectiveSrc) {
    return (
      <div className="series-thumb-placeholder" aria-hidden="true">
        {modality}
      </div>
    );
  }
  return (
    <img
      src={effectiveSrc}
      alt={`${modality} thumbnail`}
      className="series-thumb"
      width={44}
      height={44}
    />
  );
}

export function App() {
  const [studies, setStudies] = useState<StudySummary[]>([]);
  const [selectedSeries, setSelectedSeries] = useState<SeriesSummary | null>(null);
  const [stats, setStats] = useState<StoreStats | null>(null);
  const [query, setQuery] = useState('');
  const [modality, setModality] = useState('ALL');
  const [searchMode, setSearchMode] = useState<SearchMode>('hybrid');
  const [pendingSliceIndex, setPendingSliceIndex] = useState<number | null>(null);
  const [statusMessage, setStatusMessage] = useState('Initializing Lance v2.2 catalog...');
  const [busy, setBusy] = useState(false);

  const [authRequired, setAuthRequired] = useState(false);
  const [tokenInput, setTokenInput] = useState('');
  const [confirmDeleteStudyUid, setConfirmDeleteStudyUid] = useState<string | null>(null);

  const [dirPath, setDirPath] = useState('');
  const [selectedFiles, setSelectedFiles] = useState<FileList | null>(null);
  const [deidentifyUpload, setDeidentifyUpload] = useState(false);
  const uploadDialogRef = useRef<HTMLDialogElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const exportDialogRef = useRef<HTMLDialogElement | null>(null);
  const [datasetVersions, setDatasetVersions] = useState<DatasetVersionsReport | null>(null);
  const [loadingVersions, setLoadingVersions] = useState(false);
  const [exportScope, setExportScope] = useState<CohortScope>('series');
  const [exportFormat, setExportFormat] = useState<CohortExportFormat>('csv');
  const [exportVersion, setExportVersion] = useState('');
  const [exportModality, setExportModality] = useState('ALL');
  const [exportStudyUid, setExportStudyUid] = useState('');
  const [exportLimit, setExportLimit] = useState('');

  const maintDialogRef = useRef<HTMLDialogElement | null>(null);
  const [reembedScope, setReembedScope] = useState<'all' | 'study'>('all');
  const [reembedStudyUid, setReembedStudyUid] = useState('');
  const [reembedBatchSize, setReembedBatchSize] = useState('32');
  const [compactRetainVersions, setCompactRetainVersions] = useState('1');
  const [compactDeleteUnverified, setCompactDeleteUnverified] = useState(false);

  const handleApiError = useCallback((err: unknown, fallback: string) => {
    if (err instanceof ApiUnauthorizedError) {
      setAuthToken(null);
      setAuthRequired(true);
      setStatusMessage('Authentication required: enter bearer token to unlock catalog.');
      return;
    }
    setStatusMessage(err instanceof Error ? err.message : fallback);
  }, []);

  const refreshData = useCallback(
    async (nextQuery: string, nextModality: string, nextMode: SearchMode) => {
      const [studyResults, nextStats] = await Promise.all([
        searchStudies(nextQuery, nextModality, nextMode),
        fetchStats(),
      ]);
      setAuthRequired(false);
      setStudies(studyResults);
      setStats(nextStats);
      setSelectedSeries((prev) => {
        if (prev) {
          for (const st of studyResults) {
            const match = st.series.find(
              (s) => s.series_instance_uid === prev.series_instance_uid,
            );
            if (match) return match;
          }
        }
        for (const st of studyResults) {
          const imaging = st.series.find((s) => s.frame_count > 0 && s.modality !== 'SEG');
          if (imaging) return imaging;
        }
        for (const st of studyResults) {
          const anyFrames = st.series.find((s) => s.frame_count > 0);
          if (anyFrames) return anyFrames;
        }
        return studyResults[0]?.series[0] ?? null;
      });
      const totalSeries = studyResults.reduce((acc, st) => acc + st.series.length, 0);
      setStatusMessage(
        studyResults.length === 0
          ? 'No matching studies in Lance catalog.'
          : `Showing ${studyResults.length} studies (${totalSeries} series).`,
      );
    },
    [],
  );

  useEffect(() => {
    void refreshData('', 'ALL', 'hybrid').catch((err) => {
      handleApiError(err, 'Failed to load catalog');
    });
    return () => {
      purgeCornerstoneMemory();
    };
  }, [refreshData, handleApiError]);

  // Progressive fallback for browsers without native <dialog closedby="any">
  useEffect(() => {
    if ('closedBy' in HTMLDialogElement.prototype) return;
    const dialogs = [
      uploadDialogRef.current,
      exportDialogRef.current,
      maintDialogRef.current,
    ].filter((d): d is HTMLDialogElement => d !== null);
    if (dialogs.length === 0) return;

    const cleanups = dialogs.map((dialog) => {
      let pressedOutside = false;
      const isOutside = (e: PointerEvent) => {
        const r = dialog.getBoundingClientRect();
        return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
      };
      const onDown = (e: PointerEvent) => {
        pressedOutside = isOutside(e);
      };
      const onUp = (e: PointerEvent) => {
        if (pressedOutside && isOutside(e)) {
          dialog.close();
        }
      };
      dialog.addEventListener('pointerdown', onDown);
      dialog.addEventListener('pointerup', onUp);
      return () => {
        dialog.removeEventListener('pointerdown', onDown);
        dialog.removeEventListener('pointerup', onUp);
      };
    });
    return () => {
      for (const cleanup of cleanups) {
        cleanup();
      }
    };
  }, []);

  const handleTokenUnlock = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!tokenInput.trim()) return;
    setAuthToken(tokenInput);
    setBusy(true);
    try {
      await refreshData(query, modality, searchMode);
      setTokenInput('');
      setAuthRequired(false);
    } catch (err) {
      handleApiError(err, 'Authentication failed');
    } finally {
      setBusy(false);
    }
  };

  const handleLockSession = () => {
    setAuthToken(null);
    setStudies([]);
    setSelectedSeries(null);
    setConfirmDeleteStudyUid(null);
    setAuthRequired(true);
    setStatusMessage('Session locked: bearer token cleared from memory.');
  };

  const handleConfirmDeleteStudy = async (studyUid: string) => {
    setBusy(true);
    try {
      const report = await deleteStudy(studyUid);
      setConfirmDeleteStudyUid(null);
      if (selectedSeries?.study_instance_uid === studyUid) {
        setSelectedSeries(null);
      }
      await refreshData(query, modality, searchMode);
      setStatusMessage(
        `Deleted study (${report.series_deleted} series, ${report.frames_deleted} frames).`,
      );
    } catch (err) {
      handleApiError(err, 'Delete study failed');
    } finally {
      setBusy(false);
    }
  };

  const handleSearchSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    try {
      await refreshData(query, modality, searchMode);
    } catch (err) {
      handleApiError(err, 'Search failed');
    } finally {
      setBusy(false);
    }
  };

  const handleModalitySelect = async (nextModality: string) => {
    setModality(nextModality);
    setBusy(true);
    try {
      await refreshData(query, nextModality, searchMode);
    } catch (err) {
      handleApiError(err, 'Filter failed');
    } finally {
      setBusy(false);
    }
  };

  const handleSearchModeSelect = async (nextMode: SearchMode) => {
    setSearchMode(nextMode);
    if (!query.trim()) return;
    setBusy(true);
    try {
      await refreshData(query, modality, nextMode);
    } catch (err) {
      handleApiError(err, 'Search failed');
    } finally {
      setBusy(false);
    }
  };

  const handleNavigateToSlice = (targetSeriesUid: string, sliceSortIndex: number) => {
    setPendingSliceIndex(sliceSortIndex);
    for (const st of studies) {
      const match = st.series.find((s) => s.series_instance_uid === targetSeriesUid);
      if (match) {
        setSelectedSeries(match);
        return;
      }
    }
  };

  const handleSeedPhantoms = async () => {
    setBusy(true);
    setStatusMessage('Generating 3D CT + SR + SEG + Brain MRI phantoms into Lance v2.2...');
    try {
      const report = await seedPhantoms();
      await refreshData(query, modality, searchMode);
      setStatusMessage(
        `Ingested ${report.series_ingested} series (${report.frames_ingested} frames) into Lance v2.2.`,
      );
    } catch (err) {
      handleApiError(err, 'Phantom seed failed');
    } finally {
      setBusy(false);
    }
  };

  const openUploadDialog = () => {
    const dialog = uploadDialogRef.current;
    if (dialog && !dialog.open) {
      dialog.showModal();
    }
  };

  const handleDialogClose = () => {
    const dialog = uploadDialogRef.current;
    if (dialog) {
      dialog.returnValue = '';
    }
    setDeidentifyUpload(false);
  };

  const openExportDialog = async () => {
    setExportModality(modality);
    setExportVersion('');
    const dialog = exportDialogRef.current;
    if (dialog && !dialog.open) {
      dialog.showModal();
    }
    setLoadingVersions(true);
    try {
      const versions = await fetchDatasetVersions();
      setDatasetVersions(versions);
    } catch (err) {
      handleApiError(err, 'Failed to load Lance dataset versions');
    } finally {
      setLoadingVersions(false);
    }
  };

  const handleExportDialogClose = () => {
    const dialog = exportDialogRef.current;
    if (dialog) {
      dialog.returnValue = '';
    }
  };

  const openMaintenanceDialog = () => {
    if (!reembedStudyUid && studies.length > 0) {
      setReembedStudyUid(studies[0].study_instance_uid);
    }
    const dialog = maintDialogRef.current;
    if (dialog && !dialog.open) {
      dialog.showModal();
    }
  };

  const handleMaintDialogClose = () => {
    const dialog = maintDialogRef.current;
    if (dialog) {
      dialog.returnValue = '';
    }
  };

  const handleReembedSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    try {
      const parsedBatch = Number.parseInt(reembedBatchSize.trim(), 10);
      const batchSize =
        Number.isFinite(parsedBatch) && parsedBatch >= 1 ? Math.min(256, parsedBatch) : 32;
      const targetStudy = reembedScope === 'study' ? reembedStudyUid.trim() || null : null;
      const report = await reembedDatasets({
        ...(targetStudy ? { study_uid: targetStudy } : {}),
        batch_size: batchSize,
      });
      await refreshData(query, modality, searchMode);
      maintDialogRef.current?.close();
      setStatusMessage(
        `Re-embedded ${report.series_reembedded} series (${report.frames_reembedded} frames) with ${report.embedder} in ${report.duration_ms} ms.`,
      );
    } catch (err) {
      handleApiError(err, 'Re-embedding failed');
    } finally {
      setBusy(false);
    }
  };

  const handleCompactSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    try {
      const parsedRetain = Number.parseInt(compactRetainVersions.trim(), 10);
      const retainVersions =
        Number.isFinite(parsedRetain) && parsedRetain >= 1 ? parsedRetain : 1;
      const report = await compactDatasets({
        retain_versions: retainVersions,
        delete_unverified: compactDeleteUnverified,
      });
      await refreshData(query, modality, searchMode);
      maintDialogRef.current?.close();
      const totalReclaimed = report.series.bytes_removed + report.frames.bytes_removed;
      setStatusMessage(
        `Compacted Lance datasets (series v${report.series.version}, frames v${report.frames.version}, ${totalReclaimed} bytes reclaimed).`,
      );
    } catch (err) {
      handleApiError(err, 'Compaction failed');
    } finally {
      setBusy(false);
    }
  };

  const handleExportSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    try {
      const trimmedVer = exportVersion.trim();
      const parsedVer = trimmedVer ? Number.parseInt(trimmedVer, 10) : null;
      const trimmedLim = exportLimit.trim();
      const parsedLim = trimmedLim ? Number.parseInt(trimmedLim, 10) : null;

      const result = await downloadCohortExport({
        scope: exportScope,
        format: exportFormat,
        version: parsedVer && Number.isFinite(parsedVer) && parsedVer >= 1 ? parsedVer : null,
        modality: exportModality,
        studyUid: exportStudyUid,
        limit: parsedLim && Number.isFinite(parsedLim) && parsedLim >= 1 ? parsedLim : null,
      });

      const objectUrl = URL.createObjectURL(result.blob);
      const link = document.createElement('a');
      link.href = objectUrl;
      link.download = result.filename;
      link.style.display = 'none';
      document.body.appendChild(link);
      link.click();
      document.body.removeChild(link);
      setTimeout(() => URL.revokeObjectURL(objectUrl), 0);

      exportDialogRef.current?.close();
      setStatusMessage(
        `Exported ${exportScope} cohort (${result.filename}${
          result.datasetVersion ? `, Lance v${result.datasetVersion}` : ''
        }).`,
      );
    } catch (err) {
      handleApiError(err, 'Cohort export failed');
    } finally {
      setBusy(false);
    }
  };

  const handleUploadSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setBusy(true);
    const useDeid = Boolean(stats?.deidentify_enabled) || deidentifyUpload;
    try {
      let report;
      if (selectedFiles && selectedFiles.length > 0) {
        report = await uploadDicomFiles(selectedFiles, useDeid);
      } else if (dirPath.trim() && stats?.allow_directory_ingest !== false) {
        report = await ingestDirectory(dirPath.trim(), useDeid);
      } else {
        setStatusMessage(
          stats?.allow_directory_ingest === false
            ? 'Choose one or more .dcm files (server directory ingest is disabled).'
            : 'Choose one or more .dcm files or enter a local directory path.',
        );
        setBusy(false);
        return;
      }
      if (fileInputRef.current) {
        fileInputRef.current.value = '';
      }
      setSelectedFiles(null);
      setDirPath('');
      setDeidentifyUpload(false);
      uploadDialogRef.current?.close();
      await refreshData(query, modality, searchMode);
      setStatusMessage(
        `Ingested ${report.series_ingested} series (${report.frames_ingested} frames) into Lance v2.2.`,
      );
    } catch (err) {
      handleApiError(err, 'Ingest failed');
    } finally {
      setBusy(false);
    }
  };

  const selectedStudy =
    studies.find((st) => st.study_instance_uid === selectedSeries?.study_instance_uid) ?? null;
  const scoreBadgePrefix =
    searchMode === 'bm25' ? 'BM25' : searchMode === 'vector' ? 'Vec' : 'RRF';

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand-block">
          <h1 className="brand-title">DICOM on Lance v2.2</h1>
          <div className="telemetry-pills" aria-label="Lance Storage Telemetry">
            <span className="pill">
              Lance {stats?.frames_dataset.storage_version ?? '2.2'}
            </span>
            <span className="pill">
              Blob V2: {stats?.blob_v2_kind_sample ?? 'Ready'}
            </span>
            <span className="pill">
              Series: {stats?.series_dataset.row_count ?? 0}
            </span>
            <span className="pill">
              Frames: {stats?.frames_dataset.row_count ?? 0}
            </span>
            {stats?.embedder && <span className="pill">Embedder: {stats.embedder}</span>}
            {stats?.dimse_enabled && stats?.dimse_port && (
              <span className="pill">DIMSE :{stats.dimse_port}</span>
            )}
          </div>
        </div>

        <div className="topbar-actions">
          {!authRequired && stats?.auth_enabled && (
            <button type="button" className="btn" onClick={handleLockSession}>
              Lock Session
            </button>
          )}
          <button
            type="button"
            className="btn btn-primary"
            disabled={busy || authRequired}
            onClick={() => void handleSeedPhantoms()}
          >
            Seed 3D Phantoms
          </button>
          <button type="button" className="btn" disabled={authRequired} onClick={openUploadDialog}>
            Upload DICOM
          </button>
          <button
            type="button"
            className="btn"
            disabled={authRequired}
            onClick={() => void openExportDialog()}
          >
            Export Cohort
          </button>
          <button type="button" className="btn" disabled={authRequired} onClick={openMaintenanceDialog}>
            Maintenance
          </button>
        </div>
      </header>

      <div className="workspace-grid">
        <aside className="sidebar scroller" aria-label="Studies and Series">
          {authRequired && (
            <form
              className="study-card auth-unlock-form"
              aria-label="Bearer Token Authentication"
              onSubmit={(e) => void handleTokenUnlock(e)}
            >
              <label htmlFor="api-bearer-token" className="search-label">
                Bearer Token (RAM-only session)
              </label>
              <div className="search-row">
                <input
                  id="api-bearer-token"
                  type="password"
                  className="text-input"
                  autoComplete="off"
                  placeholder="Enter API_TOKEN..."
                  value={tokenInput}
                  onChange={(e) => setTokenInput(e.target.value)}
                />
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={busy || !tokenInput.trim()}
                >
                  Unlock
                </button>
              </div>
            </form>
          )}
          <search>
            <form
              className="search-form"
              action="/api/search"
              method="GET"
              onSubmit={(e) => void handleSearchSubmit(e)}
            >
              <label htmlFor="study-search" className="search-label">
                Search studies (Hybrid BM25 + Vector)
              </label>
              <div className="search-row">
                <input
                  id="study-search"
                  name="q"
                  type="search"
                  className="text-input"
                  placeholder="spiculated, Lung-RADS, nodular..."
                  value={query}
                  autoCorrect="off"
                  autoCapitalize="none"
                  spellCheck={false}
                  enterKeyHint="search"
                  onChange={(e) => setQuery(e.target.value)}
                />
                <button type="submit" className="btn btn-primary" disabled={busy}>
                  Search
                </button>
              </div>
              {query && (
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    setQuery('');
                    void refreshData('', modality, searchMode);
                  }}
                >
                  Clear Search
                </button>
              )}
            </form>
          </search>

          <div className="modality-row" role="group" aria-label="Search mode">
            {SEARCH_MODES.map((m) => (
              <button
                key={m.id}
                type="button"
                className="btn"
                aria-pressed={searchMode === m.id}
                onClick={() => void handleSearchModeSelect(m.id)}
              >
                {m.label}
              </button>
            ))}
          </div>

          <div className="modality-row" role="group" aria-label="Modality filter">
            {MODALITY_FILTERS.map((m) => (
              <button
                key={m}
                type="button"
                className="btn"
                aria-pressed={modality === m}
                onClick={() => void handleModalitySelect(m)}
              >
                {m}
              </button>
            ))}
          </div>

          <div role="status" aria-live="polite" className="status-banner">
            {statusMessage}
          </div>

          <ul className="study-list" aria-label="DICOM Studies">
            {studies.map((study) => (
              <li key={study.study_instance_uid} className="study-card">
                <div className="study-header">
                  <div>
                    <h2 className="study-patient">{study.patient_name}</h2>
                    <div className="study-meta">
                      {study.patient_id} · {study.study_date || 'No date'} ·{' '}
                      {study.modalities.join(', ')}
                    </div>
                    <div className="study-meta">{study.study_description}</div>
                  </div>
                  <div className="study-actions">
                    {study.max_score !== null && (
                      <span className="pill">
                        {scoreBadgePrefix}{' '}
                        {study.max_score.toFixed(searchMode === 'hybrid' ? 4 : 2)}
                      </span>
                    )}
                    {confirmDeleteStudyUid === study.study_instance_uid ? (
                      <div
                        className="delete-confirm-group"
                        role="group"
                        aria-label={`Confirm delete ${study.patient_name}`}
                      >
                        <button
                          type="button"
                          className="btn btn-danger"
                          disabled={busy}
                          aria-label={`Confirm delete ${study.patient_name}`}
                          onClick={() => void handleConfirmDeleteStudy(study.study_instance_uid)}
                        >
                          Confirm
                        </button>
                        <button
                          type="button"
                          className="btn"
                          disabled={busy}
                          onClick={() => setConfirmDeleteStudyUid(null)}
                        >
                          Cancel
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-danger-outline"
                        disabled={busy}
                        aria-label={`Delete study ${study.patient_name}`}
                        onClick={() => setConfirmDeleteStudyUid(study.study_instance_uid)}
                      >
                        Delete
                      </button>
                    )}
                  </div>
                </div>

                <div className="series-list">
                  {study.series.map((ser) => {
                    const isSelected =
                      selectedSeries?.series_instance_uid === ser.series_instance_uid;
                    return (
                      <button
                        key={ser.series_instance_uid}
                        type="button"
                        className="series-btn"
                        aria-current={isSelected ? 'true' : undefined}
                        onClick={() => setSelectedSeries(ser)}
                      >
                        <SeriesThumbnail url={ser.thumbnail_url} modality={ser.modality} />
                        <div className="series-info">
                          <span className="series-title">
                            [{ser.modality}] {ser.series_description}
                          </span>
                          <span className="series-sub">
                            {ser.frame_count > 0
                              ? `${ser.frame_count} frames · ${ser.rows}×${ser.columns}`
                              : 'Structured Report'}
                          </span>
                        </div>
                      </button>
                    );
                  })}
                </div>
              </li>
            ))}
          </ul>
        </aside>

        <main className="viewer-main" aria-label="DICOM Viewport">
          <DicomWorkspace
            series={selectedSeries}
            siblingSeries={selectedStudy?.series ?? []}
            onSelectSeries={setSelectedSeries}
            onNavigateToSlice={handleNavigateToSlice}
            requestedSliceIndex={pendingSliceIndex}
            onConsumedRequestedSlice={() => setPendingSliceIndex(null)}
            deidentifyEnabled={Boolean(stats?.deidentify_enabled)}
            onCatalogUpdated={() => refreshData(query, modality, searchMode)}
          />
        </main>
      </div>

      <dialog
        ref={uploadDialogRef}
        className="upload-dialog"
        aria-labelledby="upload-dialog-title"
        onClose={handleDialogClose}
        {...({ closedby: 'any' } as Record<string, string>)}
      >
        <form className="dialog-form" method="POST" onSubmit={(e) => void handleUploadSubmit(e)}>
          <h2 id="upload-dialog-title">Ingest DICOM Files into Lance v2.2</h2>
          <div className="field-group">
            <label htmlFor="dcm-files">Select Part-10 .dcm files</label>
            <input
              ref={fileInputRef}
              id="dcm-files"
              name="files"
              type="file"
              multiple
              accept=".dcm,.dicom,application/dicom"
              autoFocus
              onChange={(e) => setSelectedFiles(e.target.files)}
            />
          </div>
          {stats?.allow_directory_ingest !== false ? (
            <div className="field-group">
              <label htmlFor="dcm-dir-path">Or scan a local server directory path</label>
              <input
                id="dcm-dir-path"
                name="directory_path"
                type="text"
                className="text-input"
                placeholder="/path/to/dicom/study"
                value={dirPath}
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                onChange={(e) => setDirPath(e.target.value)}
              />
            </div>
          ) : (
            <p className="study-meta">
              Server filesystem directory ingest is disabled by server security policy.
            </p>
          )}
          <div className="checkbox-row">
            <input
              id="dcm-deidentify"
              name="deidentify"
              type="checkbox"
              className="deid-checkbox"
              checked={Boolean(stats?.deidentify_enabled) || deidentifyUpload}
              disabled={Boolean(stats?.deidentify_enabled)}
              onChange={(e) => setDeidentifyUpload(e.target.checked)}
            />
            <label htmlFor="dcm-deidentify">
              De-identify PHI (DICOM PS3.15 Basic Profile)
              {stats?.deidentify_enabled ? ' — Enforced by server' : ''}
            </label>
          </div>
          <div className="dialog-actions">
            <button
              type="button"
              className="btn"
              onClick={() => uploadDialogRef.current?.close()}
            >
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={busy}>
              Ingest to Lance
            </button>
          </div>
        </form>
      </dialog>

      <dialog
        ref={exportDialogRef}
        className="upload-dialog export-dialog"
        aria-labelledby="export-dialog-title"
        onClose={handleExportDialogClose}
        {...({ closedby: 'any' } as Record<string, string>)}
      >
        <form
          className="dialog-form"
          action={`/api/export/${exportScope}`}
          method="GET"
          aria-labelledby="export-dialog-title"
          onSubmit={(e) => void handleExportSubmit(e)}
        >
          <h2 id="export-dialog-title">Export Lakehouse Cohort (Time-Travel)</h2>

          <fieldset className="radio-fieldset">
            <legend>Dataset scope</legend>
            <div className="radio-row">
              <span className="radio-option">
                <input
                  id="export-scope-series"
                  name="scope"
                  type="radio"
                  value="series"
                  className="radio-input"
                  checked={exportScope === 'series'}
                  autoFocus
                  onChange={() => {
                    setExportScope('series');
                    setExportVersion('');
                  }}
                />
                <label htmlFor="export-scope-series">Series Cohort</label>
              </span>
              <span className="radio-option">
                <input
                  id="export-scope-frames"
                  name="scope"
                  type="radio"
                  value="frames"
                  className="radio-input"
                  checked={exportScope === 'frames'}
                  onChange={() => {
                    setExportScope('frames');
                    setExportVersion('');
                  }}
                />
                <label htmlFor="export-scope-frames">Frames Cohort</label>
              </span>
            </div>
          </fieldset>

          <fieldset className="radio-fieldset">
            <legend>Export format</legend>
            <div className="radio-row">
              <span className="radio-option">
                <input
                  id="export-fmt-csv"
                  name="format"
                  type="radio"
                  value="csv"
                  className="radio-input"
                  checked={exportFormat === 'csv'}
                  onChange={() => setExportFormat('csv')}
                />
                <label htmlFor="export-fmt-csv">CSV (RFC 4180)</label>
              </span>
              <span className="radio-option">
                <input
                  id="export-fmt-ndjson"
                  name="format"
                  type="radio"
                  value="ndjson"
                  className="radio-input"
                  checked={exportFormat === 'ndjson'}
                  onChange={() => setExportFormat('ndjson')}
                />
                <label htmlFor="export-fmt-ndjson">NDJSON</label>
              </span>
              <span className="radio-option">
                <input
                  id="export-fmt-json"
                  name="format"
                  type="radio"
                  value="json"
                  className="radio-input"
                  checked={exportFormat === 'json'}
                  onChange={() => setExportFormat('json')}
                />
                <label htmlFor="export-fmt-json">JSON</label>
              </span>
            </div>
          </fieldset>

          <div className="field-group">
            <label htmlFor="export-version">Lance snapshot version</label>
            <select
              id="export-version"
              name="version"
              className="text-input"
              value={exportVersion}
              disabled={loadingVersions}
              onChange={(e) => setExportVersion(e.target.value)}
            >
              <option value="">
                {datasetVersions
                  ? `Latest (v${
                      exportScope === 'series'
                        ? datasetVersions.series_latest_version
                        : datasetVersions.frames_latest_version
                    })`
                  : loadingVersions
                    ? 'Loading versions...'
                    : 'Latest committed version'}
              </option>
              {(exportScope === 'series'
                ? [...(datasetVersions?.series ?? [])]
                : [...(datasetVersions?.frames ?? [])]
              )
                .sort((a, b) => b.version - a.version)
                .map((v) => (
                  <option key={v.version} value={String(v.version)}>
                    v{v.version} — {v.timestamp}
                  </option>
                ))}
            </select>
          </div>

          <div className="field-group">
            <label htmlFor="export-modality">Modality filter (optional)</label>
            <select
              id="export-modality"
              name="modality"
              className="text-input"
              value={exportModality}
              onChange={(e) => setExportModality(e.target.value)}
            >
              <option value="ALL">All modalities</option>
              <option value="CT">CT</option>
              <option value="MR">MR</option>
              <option value="SR">SR</option>
              <option value="SEG">SEG</option>
            </select>
          </div>

          <div className="field-group">
            <label htmlFor="export-study-uid">Study Instance UID (optional)</label>
            <input
              id="export-study-uid"
              name="study_uid"
              type="text"
              className="text-input"
              placeholder="All studies"
              value={exportStudyUid}
              autoCorrect="off"
              autoCapitalize="none"
              spellCheck={false}
              onChange={(e) => setExportStudyUid(e.target.value)}
            />
          </div>

          <div className="field-group">
            <label htmlFor="export-limit">Max rows (optional)</label>
            <input
              id="export-limit"
              name="limit"
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              className="text-input"
              placeholder="All matching rows"
              value={exportLimit}
              onChange={(e) => setExportLimit(e.target.value)}
            />
          </div>

          <div className="dialog-actions">
            <button
              type="button"
              className="btn"
              onClick={() => exportDialogRef.current?.close()}
            >
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={busy}>
              Download Cohort
            </button>
          </div>
        </form>
      </dialog>

      <dialog
        ref={maintDialogRef}
        className="upload-dialog maintenance-dialog"
        aria-labelledby="maint-dialog-title"
        onClose={handleMaintDialogClose}
        {...({ closedby: 'any' } as Record<string, string>)}
      >
        <h2 id="maint-dialog-title">Lance Maintenance &amp; Embeddings</h2>

        <dl className="maint-stats-grid" aria-label="Lance Maintenance Summary">
          <div className="maint-stat-cell">
            <dt>Active Embedder</dt>
            <dd>{stats?.embedder ?? 'local-multimodal-768'}</dd>
          </div>
          <div className="maint-stat-cell">
            <dt>Series Dataset</dt>
            <dd>
              v{stats?.series_dataset.version ?? 0} · {stats?.series_dataset.row_count ?? 0} rows
            </dd>
          </div>
          <div className="maint-stat-cell">
            <dt>Frames Dataset</dt>
            <dd>
              v{stats?.frames_dataset.version ?? 0} · {stats?.frames_dataset.row_count ?? 0} rows
            </dd>
          </div>
        </dl>

        <form
          className="dialog-form maint-section"
          action="/api/maintenance/reembed"
          method="POST"
          aria-labelledby="maint-reembed-heading"
          onSubmit={(e) => void handleReembedSubmit(e)}
        >
          <h3 id="maint-reembed-heading" className="maint-section-title">
            In-Place Re-Embedding (Zero Blob Rewrite)
          </h3>

          <fieldset className="radio-fieldset">
            <legend>Re-embed scope</legend>
            <div className="radio-row">
              <span className="radio-option">
                <input
                  id="reembed-scope-all"
                  name="reembed_scope"
                  type="radio"
                  value="all"
                  className="radio-input"
                  checked={reembedScope === 'all'}
                  autoFocus
                  onChange={() => setReembedScope('all')}
                />
                <label htmlFor="reembed-scope-all">All studies</label>
              </span>
              <span className="radio-option">
                <input
                  id="reembed-scope-study"
                  name="reembed_scope"
                  type="radio"
                  value="study"
                  className="radio-input"
                  checked={reembedScope === 'study'}
                  onChange={() => {
                    setReembedScope('study');
                    if (!reembedStudyUid && studies.length > 0) {
                      setReembedStudyUid(studies[0].study_instance_uid);
                    }
                  }}
                />
                <label htmlFor="reembed-scope-study">Single study</label>
              </span>
            </div>
          </fieldset>

          {reembedScope === 'study' && (
            <div className="field-group">
              <label htmlFor="maint-study-select">Target study</label>
              <select
                id="maint-study-select"
                name="study_uid"
                className="text-input"
                value={reembedStudyUid}
                onChange={(e) => setReembedStudyUid(e.target.value)}
              >
                {studies.map((st) => (
                  <option key={st.study_instance_uid} value={st.study_instance_uid}>
                    {st.patient_name} — {st.study_description || st.study_instance_uid}
                  </option>
                ))}
              </select>
            </div>
          )}

          <div className="field-group">
            <label htmlFor="maint-batch-size">Frame batch size (1–256)</label>
            <input
              id="maint-batch-size"
              name="batch_size"
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              className="text-input"
              value={reembedBatchSize}
              onChange={(e) => setReembedBatchSize(e.target.value)}
            />
          </div>

          <div className="dialog-actions">
            <button type="submit" className="btn btn-primary" disabled={busy}>
              Re-embed Vectors
            </button>
          </div>
        </form>

        <form
          className="dialog-form maint-section"
          action="/api/maintenance/compact"
          method="POST"
          aria-labelledby="maint-compact-heading"
          onSubmit={(e) => void handleCompactSubmit(e)}
        >
          <h3 id="maint-compact-heading" className="maint-section-title">
            Compaction &amp; Version Cleanup
          </h3>

          <div className="field-group">
            <label htmlFor="maint-retain-versions">Retain latest versions</label>
            <input
              id="maint-retain-versions"
              name="retain_versions"
              type="text"
              inputMode="numeric"
              pattern="[0-9]*"
              className="text-input"
              value={compactRetainVersions}
              onChange={(e) => setCompactRetainVersions(e.target.value)}
            />
          </div>

          <div className="checkbox-row">
            <input
              id="maint-delete-unverified"
              name="delete_unverified"
              type="checkbox"
              className="deid-checkbox"
              checked={compactDeleteUnverified}
              onChange={(e) => setCompactDeleteUnverified(e.target.checked)}
            />
            <label htmlFor="maint-delete-unverified">
              Prune unverified superseded blobs immediately
            </label>
          </div>

          <div className="dialog-actions">
            <button
              type="button"
              className="btn"
              onClick={() => maintDialogRef.current?.close()}
            >
              Close
            </button>
            <button type="submit" className="btn" disabled={busy}>
              Compact Storage
            </button>
          </div>
        </form>
      </dialog>
    </div>
  );
}
export default App;
