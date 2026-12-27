import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Bucket, LedgerEvent, LedgerRow, Snapshot } from './api';
import { applyGap, applyLedger, GAP_REFETCH_MS, loadEpoch, recomputeTotals, snapshot, wireEvents, explorerSeqFromHash, tabFromHash } from './store';

const bucket = (t: number, tes: number, extra: Partial<Bucket> = {}): Bucket => ({
  t,
  by_type: { Payment: { tes, tec: 0, other: 0, fee_drops: tes * 10 } },
  ledgers: { light: 1, backfill: 0, unknown: 0 },
  not_aggregated: 0,
  expected: 15,
  ...extra,
});
const row = (seq: number, close_time: number): LedgerRow => ({ seq, hash: 'H' + seq, close_time, tx_count: 1, source: 'light' });
const snap = (over: Partial<Snapshot> = {}): Snapshot => ({
  server_time: 10_000,
  window: '1h',
  bucket_secs: 60,
  tip: row(1, 9_960),
  cadence: [],
  cadence_gaps: [],
  avg_close_s: null,
  series: [bucket(9_900, 5)],
  totals: { by_type: {}, txs: 0, ledgers: 0, txs_per_ledger: 0, success_rate: 0, fees_per_hour_drops: 0 },
  coverage: { ledgers: { light: 0, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
  ...over,
});
const ev = (seq: number, close: number, minute: Bucket): LedgerEvent => ({ ...row(seq, close), minute });

describe('applyLedger', () => {
  it('replaces a bucket with the same t (no double count)', () => {
    const s = applyLedger(snap(), ev(2, 9_970, bucket(9_900, 8)));
    expect(s.series).toHaveLength(1);
    expect(s.series[0]!.by_type.Payment!.tes).toBe(8);
    expect(s.totals.txs).toBe(8);
    expect(s.tip!.seq).toBe(2);
  });
  it('appends a new bucket and drops those older than the window', () => {
    const old = bucket(10_000 - 3600 - 120, 100);
    const s0 = snap({ series: [old, bucket(9_900, 5)], tip: row(1, 10_000) });
    const s = applyLedger(s0, ev(2, 10_020, bucket(9_960, 7)));
    expect(s.series.map((b) => b.t)).toEqual([9_900, 9_960]);
    expect(s.totals.txs).toBe(12);
  });
  it('keeps cadence at most 256 and totals equal the series sum', () => {
    let s = snap({ cadence: Array.from({ length: 256 }, (_, i) => row(i, 9_000 + i)) });
    s = applyLedger(s, ev(300, 9_990, bucket(9_960, 3)));
    expect(s.cadence).toHaveLength(256);
    expect(s.cadence.at(-1)!.seq).toBe(300);
    expect(s.totals.txs).toBe(s.series.reduce((n, b) => n + b.by_type.Payment!.tes, 0));
    expect(s.totals.ledgers).toBe(2);
    // 80 drops over the covered time: 2 buckets × 60 s × 1/15 ledgers = 8 s
    expect(s.totals.fees_per_hour_drops).toBe(36_000);
  });
  it('24h window: updates only tip and cadence', () => {
    const s0 = snap({ window: '24h', bucket_secs: 300 });
    const s = applyLedger(s0, ev(2, 10_100, bucket(10_080, 9)));
    expect(s.series).toEqual(s0.series);
    expect(s.totals).toEqual(s0.totals);
    expect(s.tip!.seq).toBe(2);
    expect(s.cadence.at(-1)!.seq).toBe(2);
  });
  it('applyGap records the seq', () => {
    expect(applyGap(snap(), 7).cadence_gaps).toEqual([7]);
    expect(applyGap(snap({ cadence_gaps: [7] }), 7).cadence_gaps).toEqual([7]);
  });
  it('applyGap prunes gaps below the oldest cadence ledger', () => {
    const s0 = snap({ cadence: [row(100, 9_000), row(103, 9_012)], cadence_gaps: [50, 99, 101] });
    expect(applyGap(s0, 102).cadence_gaps).toEqual([101, 102]);
    expect(applyGap(s0, 40).cadence_gaps).toEqual([101]);
  });
  it('coverage follows the series', () => {
    // The snapshot said 100% · 0 gaps; the live minute brings 1 of 15 ledgers and 2 not aggregated.
    const s0 = snap({ coverage: { ledgers: { light: 1, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 0, earliest_seq: 1, backfill_servers: ['wss://x'] } });
    const s = applyLedger(s0, ev(2, 9_970, bucket(9_960, 1, { ledgers: { light: 1, backfill: 0, unknown: 1 }, not_aggregated: 2 })));
    expect(s.coverage.ledgers).toEqual({ light: 2, backfill: 0, unknown: 1 });
    expect(s.coverage.not_aggregated).toBe(2);
    // (15 - 1 - 0) + (15 - 2 - 2)
    expect(s.coverage.gaps).toBe(25);
    expect(s.coverage.earliest_seq).toBe(1);
    expect(s.coverage.backfill_servers).toEqual(['wss://x']);
  });
});

describe('recomputeTotals', () => {
  it('fees per hour divide by covered time, null when none', () => {
    const full = bucket(0, 6, { expected: 1 }); // 60 drops, 60 s covered
    const half = bucket(60, 3, { ledgers: { light: 1, backfill: 0, unknown: 0 }, expected: 2 }); // 30 drops, 30 s
    const missing = bucket(120, 0, { ledgers: { light: 0, backfill: 0, unknown: 0 }, expected: 3 });
    expect(recomputeTotals([full, half, missing], 60).fees_per_hour_drops).toBe(Math.floor((90 * 3600) / 90));
    expect(recomputeTotals([missing], 60).fees_per_hour_drops).toBeNull();
    expect(recomputeTotals([], 60).fees_per_hour_drops).toBeNull();
  });
});

function stubStream(body: () => Snapshot = () => snap()) {
  const fetchMock = vi.fn(async () => new Response(JSON.stringify(body()), { status: 200 }));
  vi.stubGlobal('fetch', fetchMock);
  let handlers: any;
  class ES {
    constructor() { handlers = this; }
    addEventListener(n: string, f: (e: unknown) => void) { (this as any)[n] = f; }
    close() {}
  }
  vi.stubGlobal('EventSource', ES);
  const stop = wireEvents();
  const send = (name: string, data: unknown) => handlers[name]({ data: JSON.stringify(data) });
  return { fetchMock, stop, send };
}

describe('live refetches', () => {
  beforeEach(() => { vi.restoreAllMocks(); vi.useFakeTimers(); snapshot.value = null; });
  afterEach(() => { vi.useRealTimers(); snapshot.value = null; });

  it('gap events trigger one debounced background refetch', async () => {
    const { fetchMock, stop, send } = stubStream();
    snapshot.value = snap();
    const epoch = loadEpoch.value;
    send('gap', { seq: 5 });
    send('gap', { seq: 6 });
    expect(fetchMock).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(GAP_REFETCH_MS);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(loadEpoch.value).toBe(epoch); // background: the table keeps its order
    stop();
  });

  it('first ledger over an empty snapshot refetches the full window', async () => {
    const { fetchMock, stop, send } = stubStream();
    snapshot.value = snap({ tip: null, series: [] });
    const epoch = loadEpoch.value;
    send('ledger', ev(2, 9_970, bucket(9_960, 1)));
    send('ledger', ev(3, 9_974, bucket(9_960, 2)));
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(loadEpoch.value).toBe(epoch);
    // A ledger over a snapshot that already had a tip does not refetch.
    send('ledger', ev(4, 9_978, bucket(9_960, 3)));
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    stop();
  });
});

describe('resync', () => {
  beforeEach(() => vi.restoreAllMocks());
  it('resync_refetches', async () => {
    const fetchMock = vi.fn(async () => new Response(JSON.stringify(snap()), { status: 200 }));
    vi.stubGlobal('fetch', fetchMock);
    let handlers: any;
    class ES {
      constructor() { handlers = this; }
      addEventListener(n: string, f: (e: unknown) => void) { (this as any)[n] = f; }
      close() {}
    }
    vi.stubGlobal('EventSource', ES);
    const stop = wireEvents();
    handlers.resync({ data: '{}' });
    await new Promise((r) => setTimeout(r, 0));
    expect(fetchMock).toHaveBeenCalledTimes(1);
    stop();
  });
});

describe('explorer in the URL hash', () => {
  it('selects the Explorer tab with or without a ledger', () => {
    expect(tabFromHash('#explorer')).toBe('explorer');
    expect(tabFromHash('#explorer/123')).toBe('explorer');
    expect(tabFromHash('#explorers')).toBe('activity');
  });
  it('reads the ledger number, or nothing', () => {
    expect(explorerSeqFromHash('#explorer/42')).toBe(42);
    for (const h of ['#explorer', '#explorer/', '#explorer/abc', '#explorer/-1', '#explorer/1.5', '#explorer/0', '#value/42', '#explorer/12x']) {
      expect(explorerSeqFromHash(h), h).toBeNull();
    }
  });
});
