import { describe, expect, it } from 'vitest';
import fixture from './__fixtures__/snapshot-1h.json';
import { isSnapshot } from './api';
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
