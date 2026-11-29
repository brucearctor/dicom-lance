export interface SrFindingEntry {
  label: string;
  value: string;
  sliceZMm: number | null;
}

const Z_COORD_RE = /z\s*=\s*(-?\d+(?:\.\d+)?)\s*mm/i;

export function parseSrReportSections(srText: string): SrFindingEntry[] {
  const normalized = srText.trim();
  if (!normalized) return [];

  const rawSegments: string[] = [];
  for (const line of normalized.split(/\r?\n/)) {
    for (const part of line.split(/;\s+/)) {
      const cleaned = part.trim();
      if (cleaned) {
        rawSegments.push(cleaned);
      }
    }
  }

  return rawSegments.map((segment) => {
    const zMatch = Z_COORD_RE.exec(segment);
    const parsedZ = zMatch ? Number(zMatch[1]) : Number.NaN;
    const sliceZMm = Number.isFinite(parsedZ) ? parsedZ : null;

    const colonIdx = segment.indexOf(': ');
    if (colonIdx > 0 && colonIdx < segment.length - 2) {
      return {
        label: segment.slice(0, colonIdx).trim() || 'Finding',
        value: segment.slice(colonIdx + 2).trim(),
        sliceZMm,
      };
    }

    return {
      label: 'Finding',
      value: segment,
      sliceZMm,
    };
  });
}

export function findNearestSliceIndexForZ(
  frames: ReadonlyArray<{ ipp_z: number }>,
  targetZMm: number,
): number | null {
  if (!Number.isFinite(targetZMm) || frames.length === 0) {
    return null;
  }

  let bestIdx: number | null = null;
  let bestDist = Number.POSITIVE_INFINITY;
  for (let i = 0; i < frames.length; i += 1) {
    const z = frames[i]?.ipp_z;
    if (!Number.isFinite(z)) continue;
    const dist = Math.abs(z - targetZMm);
    if (dist < bestDist) {
      bestDist = dist;
      bestIdx = i;
    }
  }
  return bestIdx;
}
