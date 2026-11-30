import { describe, expect, it } from 'vitest';
import type { FrameDescriptor } from '../api/client';
import { getCompareSyncBasis, resolveCompareSliceIndex } from '../cornerstone/compareSync';
import { resolveWorkstationShortcut } from '../cornerstone/workstationShortcuts';

function makeFrame(idx: number, ippZ: number): FrameDescriptor {
  return {
    sop_instance_uid: `1.2.3.${idx + 1}`,
    sop_class_uid: '1.2.840.10008.5.1.4.1.1.2',
    instance_number: idx + 1,
    frame_number: 1,
    slice_sort_index: idx,
    rows: 64,
    columns: 64,
    window_center: -600,
    window_width: 1500,
    slice_location: ippZ,
    ipp_z: ippZ,
    transfer_syntax_uid: '1.2.840.10008.1.2.1',
  };
}

describe('2-Up Compare Slice Sync', () => {
  it('syncs by nearest ipp_z when both series overlap spatially', () => {
    const primary = [makeFrame(0, -10), makeFrame(1, 0), makeFrame(2, 10), makeFrame(3, 20)];
    const secondary = [makeFrame(0, -12), makeFrame(1, 1), makeFrame(2, 18)];
    expect(getCompareSyncBasis(primary, secondary, 1)).toBe('ipp_z');
    expect(resolveCompareSliceIndex(primary, 1, secondary)).toBe(1);
    expect(resolveCompareSliceIndex(primary, 3, secondary)).toBe(2);
  });

  it('falls back to proportional ratio when anatomical z ranges do not overlap', () => {
    const chest = [makeFrame(0, -200), makeFrame(1, -150), makeFrame(2, -100), makeFrame(3, -50)];
    const brain = [makeFrame(0, 500), makeFrame(1, 520), makeFrame(2, 540)];
    expect(getCompareSyncBasis(chest, brain, 2)).toBe('proportional');
    expect(resolveCompareSliceIndex(chest, 0, brain)).toBe(0);
    expect(resolveCompareSliceIndex(chest, 3, brain)).toBe(2);
  });

  it('allows [ and ] slice shortcuts in compare mode', () => {
    expect(
      resolveWorkstationShortcut('[', {}, {
        viewMode: 'compare',
        isVolumetric: false,
        hasSegmentations: false,
        hasOpenDrawer: false,
        presetCount: 5,
      }),
    ).toEqual({ type: 'sliceDelta', delta: -1 });
    expect(
      resolveWorkstationShortcut(']', {}, {
        viewMode: 'compare',
        isVolumetric: false,
        hasSegmentations: false,
        hasOpenDrawer: false,
        presetCount: 5,
      }),
    ).toEqual({ type: 'sliceDelta', delta: 1 });
  });
});
