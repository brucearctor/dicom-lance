import type { FrameDescriptor } from '../api/client';
import { findNearestSliceIndexForZ } from './srReport';

export type CompareSyncBasis = 'ipp_z' | 'proportional';

export function getCompareSyncBasis(
  primaryFrames: FrameDescriptor[],
  secondaryFrames: FrameDescriptor[],
  primaryIndex: number,
): CompareSyncBasis {
  if (primaryFrames.length < 2 || secondaryFrames.length < 2) {
    return 'proportional';
  }
  let minPZ = Infinity;
  let maxPZ = -Infinity;
  for (const f of primaryFrames) {
    if (Number.isFinite(f.ipp_z)) {
      minPZ = Math.min(minPZ, f.ipp_z);
      maxPZ = Math.max(maxPZ, f.ipp_z);
    }
  }
  let minSZ = Infinity;
  let maxSZ = -Infinity;
  for (const f of secondaryFrames) {
    if (Number.isFinite(f.ipp_z)) {
      minSZ = Math.min(minSZ, f.ipp_z);
      maxSZ = Math.max(maxSZ, f.ipp_z);
    }
  }
  const pSpan = maxPZ - minPZ;
  const sSpan = maxSZ - minSZ;
  if (!Number.isFinite(pSpan) || !Number.isFinite(sSpan) || pSpan < 0.01 || sSpan < 0.01) {
    return 'proportional';
  }
  const clampedIdx = Math.min(Math.max(0, Math.round(primaryIndex)), primaryFrames.length - 1);
  const pZ = primaryFrames[clampedIdx]?.ipp_z;
  if (!Number.isFinite(pZ)) {
    return 'proportional';
  }
  const toleranceMm = Math.max(10, 0.25 * sSpan);
  if (pZ >= minSZ - toleranceMm && pZ <= maxSZ + toleranceMm) {
    return 'ipp_z';
  }
  return 'proportional';
}

export function resolveCompareSliceIndex(
  primaryFrames: FrameDescriptor[],
  primaryIndex: number,
  secondaryFrames: FrameDescriptor[],
): number {
  if (secondaryFrames.length <= 1 || primaryFrames.length === 0) {
    return 0;
  }
  const clampedPrimary = Math.min(
    Math.max(0, Math.round(primaryIndex)),
    primaryFrames.length - 1,
  );
  if (getCompareSyncBasis(primaryFrames, secondaryFrames, clampedPrimary) === 'ipp_z') {
    const nearest = findNearestSliceIndexForZ(
      secondaryFrames,
      primaryFrames[clampedPrimary].ipp_z,
    );
    if (nearest !== null) {
      return nearest;
    }
  }
  const denom = Math.max(1, primaryFrames.length - 1);
  const ratio = clampedPrimary / denom;
  return Math.min(
    Math.max(0, Math.round(ratio * (secondaryFrames.length - 1))),
    secondaryFrames.length - 1,
  );
}
