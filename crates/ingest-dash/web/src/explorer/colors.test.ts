import { describe, expect, it } from 'vitest';
import { OTHER_COLOR, TYPE_COLORS } from '../activity/palette';
import type { ExplorerCard } from '../api';
import { tileSize, typeColors } from './colors';

const led = (types: [string, number][]): ExplorerCard => ({
  seq: 1, close_time: 1, source: 'light', tx_count: 0, complete: true, tiles: '', value: null,
  types: types.map(([type, ok]) => ({ type, ok, failed: 0 })),
});

describe('typeColors', () => {
  it('gives the five busiest types the palette, in order, and the rest Other', () => {
    const c = typeColors([
      led([['A', 50], ['B', 40], ['C', 30]]),
      led([['D', 20], ['E', 10], ['F', 5], ['A', 1]]),
      { seq: 2, gap: true },
    ]);
    expect(['A', 'B', 'C', 'D', 'E'].map((t) => c.get(t))).toEqual([...TYPE_COLORS]);
    expect(c.get('F')).toBe(OTHER_COLOR);
  });
  it('counts failed transactions too', () => {
    const c = typeColors([{ ...led([['A', 1]]), types: [{ type: 'A', ok: 1, failed: 0 }, { type: 'B', ok: 0, failed: 9 }] } as ExplorerCard]);
    expect(c.get('B')).toBe(TYPE_COLORS[0]);
  });
  it('keeps a colour while the type stays in the top five', () => {
    const before = typeColors([led([['A', 50], ['B', 40], ['C', 30], ['D', 20], ['E', 10]])]);
    const after = typeColors([led([['B', 90], ['A', 50], ['C', 30], ['D', 20], ['E', 10], ['F', 1]])], before);
    for (const t of ['A', 'B', 'C', 'D', 'E']) expect(after.get(t)).toBe(before.get(t));
  });
  it('hands a freed colour to the newcomer', () => {
    const before = typeColors([led([['A', 50], ['B', 40], ['C', 30], ['D', 20], ['E', 10]])]);
    const after = typeColors([led([['A', 50], ['B', 40], ['C', 30], ['D', 20], ['Z', 15], ['E', 1]])], before);
    expect(after.get('Z')).toBe(before.get('E'));
    expect(after.get('E')).toBe(OTHER_COLOR);
    expect(new Set(['A', 'B', 'C', 'D', 'Z'].map((t) => after.get(t))).size).toBe(5);
  });
});

describe('tileSize', () => {
  it('shrinks in steps so a large ledger still fits', () => {
    expect([1, 126, 127, 216, 217, 400, 401, 420, 2000].map(tileSize)).toEqual([10, 10, 8, 8, 6, 6, 4, 4, 4]);
  });
});
