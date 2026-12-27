import { describe, expect, it } from 'vitest';
import fixture from './__fixtures__/snapshot-1h.json';
import explorer from './__fixtures__/explorer.json';
import { isExplorerPage, isSnapshot } from './api';
import { recomputeTotals } from './store';

describe('snapshot contract (real server JSON)', () => {
  it('satisfies the Snapshot type guard', () => {
    expect(isSnapshot(fixture)).toBe(true);
  });
  it('rejects mangled snapshots', () => {
    expect(isSnapshot({ ...fixture, tip: 5 })).toBe(false);
    expect(isSnapshot({ ...fixture, series: [{ t: 'x' }] })).toBe(false);
    expect(isSnapshot({ ...fixture, window: '2h' })).toBe(false);
    expect(isSnapshot({ ...fixture, totals: { ...fixture.totals, fees_per_hour_drops: 'x' } })).toBe(false);
  });
  it('accepts a null fees rate (no covered time)', () => {
    expect(isSnapshot({ ...fixture, totals: { ...fixture.totals, fees_per_hour_drops: null } })).toBe(true);
  });
  it('client totals recomputation matches the server', () => {
    const t = recomputeTotals(fixture.series as never, fixture.bucket_secs);
    expect(t.txs).toBe(fixture.totals.txs);
    expect(t.ledgers).toBe(fixture.totals.ledgers);
    expect(t.by_type).toEqual(fixture.totals.by_type);
    expect(t.fees_per_hour_drops).toBe(fixture.totals.fees_per_hour_drops);
    expect(t.success_rate).toBeCloseTo(fixture.totals.success_rate, 12);
  });
});

describe('explorer contract', () => {
  it('satisfies the ExplorerPage type guard', () => {
    expect(isExplorerPage(explorer)).toBe(true);
    expect(isExplorerPage({ ...explorer, newest: null, oldest: null, oldest_with_txs: null, xrp_price: null, ledgers: [] })).toBe(true);
  });
  it('rejects mangled pages', () => {
    const { ledgers: _l, ...rest } = explorer;
    expect(isExplorerPage(rest)).toBe(false);
    const { tiles: _t, ...noTiles } = explorer.ledgers[0] as Record<string, unknown>;
    expect(isExplorerPage({ ...explorer, ledgers: [noTiles] })).toBe(false);
    expect(isExplorerPage({ ...explorer, ledgers: [{ seq: 1, gap: false }] })).toBe(false);
    expect(isExplorerPage({ ...explorer, value_running: 'yes' })).toBe(false);
  });
});
