import { describe, expect, it } from 'vitest';
import { bucket, snapOf, T0 } from './testutil';
import { seriesForChart } from './series';

describe('seriesForChart', () => {
  it('unknown_types_fold_into_other', () => {
    const types = { Payment: 90, OfferCreate: 80, TrustSet: 70, NFTokenMint: 60, AMMDeposit: 50, OfferCancel: 40, AccountSet: 30, UNDECODED: 5, BrandNewType: 2 };
    const s = snapOf([bucket(T0, types, 4, 4)], types);
    const r = seriesForChart(s);
    expect(r.keys.length).toBe(6);
    expect(r.keys.at(-1)).toBe('Other');
    expect(r.keys).not.toContain('UNDECODED');
    expect(r.rows[0]!.values.Other).toBe(30 + 40 + 5 + 2);
    const sum = Object.values(r.rows[0]!.values).reduce((a, b) => a + b, 0);
    expect(sum).toBe(Object.values(types).reduce((a, b) => a + b, 0));
  });

  it('missing_and_partial_status', () => {
    const s = snapOf([
      bucket(T0, { Payment: 0 }, 0, 0),
      bucket(T0 + 60, { Payment: 3 }, 3, 4),
      bucket(T0 + 120, { Payment: 2 }, 2, 4, 2),
    ], { Payment: 5 });
    expect(seriesForChart(s).rows.map((r) => r.status)).toEqual(['missing', 'partial', 'partial']);
  });

  it('missing_bucket_values_are_not_zero_filled', () => {
    const s = snapOf([bucket(T0, { Payment: 9 }, 4, 4), bucket(T0 + 60, {}, 0, 0), bucket(T0 + 120, { Payment: 9 }, 4, 4)], { Payment: 18 });
    const r = seriesForChart(s);
    expect(r.rows[1]!.values).toEqual({});
    expect(r.rows[0]!.status).toBe('ok');
  });

  it('absent_buckets_inside_the_window_become_missing_rows', () => {
    const s = snapOf([bucket(T0, { Payment: 1 }, 4, 4), bucket(T0 + 180, { Payment: 1 }, 4, 4)], { Payment: 2 });
    const r = seriesForChart(s);
    expect(r.rows.map((x) => x.status)).toEqual(['ok', 'missing', 'missing', 'ok']);
    expect(r.rows[1]!.values).toEqual({});
  });

  it('few_types_have_no_empty_other', () => {
    const s = snapOf([bucket(T0, { Payment: 1 }, 1, 1)], { Payment: 1 });
    expect(seriesForChart(s).keys).toEqual(['Payment']);
  });
});
