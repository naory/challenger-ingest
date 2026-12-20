import type { Snapshot } from '../api';

export type RowStatus = 'ok' | 'partial' | 'missing';
export interface ChartRow {
  t: number;
  status: RowStatus;
  /** Raw tx counts per key. `{}` for a missing bucket: never zero-filled. */
  values: Record<string, number>;
  /** Aggregated ledgers present (light + backfill + unknown). */
  ledgers: number;
  expected: number;
  /** Ledgers expected but neither aggregated nor a recorded gap. */
  notAggregated: number;
}
export interface ChartSeries { keys: string[]; rows: ChartRow[] }

export const OTHER = 'Other';
const sum = (c: { tes: number; tec: number; other: number }) => c.tes + c.tec + c.other;

/**
 * Top `top` (5) types by window count, then `Other`. Every other type (including `UNDECODED` and any
 * type the page has never seen) is folded into `Other`, never dropped. The window's type ranking
 * comes from `totals.by_type`, but any type seen only in a bucket is counted too.
 */
export function seriesForChart(s: Snapshot, top = 5): ChartSeries {
  const totals = new Map<string, number>();
  for (const [k, c] of Object.entries(s.totals.by_type)) totals.set(k, sum(c));
  for (const b of s.series) {
    for (const k of Object.keys(b.by_type)) if (!totals.has(k)) totals.set(k, 0);
  }
  const ranked = [...totals.entries()]
    .filter(([k]) => k !== OTHER)
    .sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1))
    .map(([k]) => k);
  const head = ranked.slice(0, top);
  const named = new Set(head);
  const folds = ranked.length > top || totals.has(OTHER);
  const keys = folds ? [...head, OTHER] : head;

  const toRow = (b: Snapshot['series'][number]): ChartRow => {
    const present = b.ledgers.light + b.ledgers.backfill + b.ledgers.unknown;
    const status: RowStatus = present === 0 ? 'missing' : present < b.expected ? 'partial' : 'ok';
    const values: Record<string, number> = {};
    if (status !== 'missing') {
      for (const k of keys) values[k] = 0;
      for (const [k, c] of Object.entries(b.by_type)) {
        const key = named.has(k) ? k : OTHER;
        values[key] = (values[key] ?? 0) + sum(c);
      }
    }
    return { t: b.t, status, values, ledgers: present, expected: b.expected, notAggregated: b.not_aggregated };
  };

  const sorted = [...s.series].sort((a, b) => a.t - b.t);
  const rows: ChartRow[] = [];
  const step = s.bucket_secs;
  for (const b of sorted) {
    const prev = rows.at(-1);
    if (prev && step > 0) {
      for (let t = prev.t + step; t < b.t; t += step) {
        rows.push({ t, status: 'missing', values: {}, ledgers: 0, expected: 0, notAggregated: 0 });
      }
    }
    rows.push(toRow(b));
  }
  return { keys, rows };
}
