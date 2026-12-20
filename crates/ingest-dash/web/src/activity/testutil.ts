import type { Bucket, Snapshot, TypeCounts } from '../api';

const tc = (n: number): TypeCounts => ({ tes: n, tec: 0, other: 0, fee_drops: 0 });
export const T0 = 1_800_000_000;

export function snapOf(series: Bucket[], types: Record<string, number>, over: Partial<Snapshot> = {}): Snapshot {
  const by_type: Record<string, TypeCounts> = {};
  for (const [k, n] of Object.entries(types)) by_type[k] = tc(n);
  return {
    server_time: T0, window: '1h', bucket_secs: 60, tip: null, cadence: [], cadence_gaps: [], avg_close_s: null,
    series,
    totals: { by_type, txs: 0, ledgers: 0, txs_per_ledger: 0, success_rate: 1, fees_per_hour_drops: 0 },
    coverage: { ledgers: { light: 0, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
    ...over,
  };
}
export const bucket = (t: number, by: Record<string, number>, light: number, expected: number, na = 0): Bucket => ({
  t, by_type: Object.fromEntries(Object.entries(by).map(([k, n]) => [k, tc(n)])),
  ledgers: { light, backfill: 0, unknown: 0 }, not_aggregated: na, expected,
});

