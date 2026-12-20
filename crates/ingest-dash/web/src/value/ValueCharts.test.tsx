// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, describe, expect, it } from 'vitest';
import seriesFixture from '../__fixtures__/value-series-1h.json';
import valueFixture from '../__fixtures__/value-1h.json';
import type { ValueData, ValueSeries } from '../api';
import { valueReport } from '../activity/value';
import { hhmm } from '../batch/format';
import { windowSel } from '../store';
import { valueSeries, valueSeriesAt, valueSeriesError } from './store';
import { ValueCharts } from './ValueCharts';
import { ValueTab } from './ValueTab';

const data = (): ValueSeries => structuredClone(seriesFixture) as ValueSeries;
const CHARTS = ['Paid over time', 'Traded over time', 'XRP price over time', 'x402 over time'];
const chart = (c: Element, name: string) => c.querySelector(`section[aria-label="${name}"]`)!;
const bars = (c: Element, name: string) => [...chart(c, name).querySelectorAll<SVGRectElement>('rect.vbar')];
const barAt = (c: Element, name: string, t: number) => chart(c, name).querySelector(`rect.vbar[data-t="${t}"]`);
const path = (c: Element, name: string, cls: string) => chart(c, name).querySelector(`path.${cls}`)?.getAttribute('d') ?? '';
const moves = (d: string) => (d.match(/M/g) ?? []).length;
const readout = (c: Element) => c.querySelector('.value-charts-readout')!.textContent!;
const cursorT = (c: Element, name: string) => chart(c, name).querySelector('.vcursor')?.getAttribute('data-t');

/** The window's start, the bucket times it omits (breaks) and the partial bucket. */
const s0 = data();
const missing: number[] = [];
for (let t = s0.window_start; t < s0.window_end; t += s0.bucket_secs) {
  if (!s0.series.some((b) => b.t === t)) missing.push(t);
}
const partial = s0.series.find((b) => b.expected !== null && b.ledgers < b.expected)!;
const lastIdx = (s0.window_end - s0.window_start) / s0.bucket_secs - 1;
const idxOf = (t: number) => (t - s0.window_start) / s0.bucket_secs;

afterEach(() => {
  cleanup();
  valueSeries.value = null; valueSeriesError.value = null; valueSeriesAt.value = null;
  valueReport.value = null; windowSel.value = '1h';
});

describe('Value charts', () => {
  it('log_scale_keeps_small_values_visible', () => {
    const s = data();
    s.series = s.series.slice(0, 12).map((b, i) => ({
      ...b,
      paid: { usd: i === 3 ? 4e6 : 50 + i * 75, typical_usd: 10 + i, unpriced: 0 },
    }));
    s.window_end = s.window_start + 12 * s.bucket_secs;
    const { container } = render(<ValueCharts s={s} />);
    const b = bars(container, 'Paid over time');
    expect(b).toHaveLength(12);
    for (const r of b) expect(Number(r.getAttribute('height'))).toBeGreaterThanOrEqual(1);
    // The $50 bar stays visible next to the $4M one.
    expect(Number(barAt(container, 'Paid over time', s.series[0]!.t)!.getAttribute('height'))).toBeGreaterThanOrEqual(1);
    const d = path(container, 'Paid over time', 'typical');
    expect(moves(d)).toBe(1);
    expect((d.match(/[ML]/g) ?? []).length).toBe(12);
  });

  it('missing_bucket_is_a_break', () => {
    const { container } = render(<ValueCharts s={data()} />);
    expect(missing).toHaveLength(2);
    for (const name of CHARTS) {
      const labels = [...chart(container, name).querySelectorAll('.break-col')].map((g) => g.getAttribute('aria-label'));
      expect(labels).toEqual(missing.map((t) => `${hhmm(t)}: no ledgers processed, no data drawn`));
      for (const t of missing) expect(barAt(container, name, t)).toBeNull();
    }
    // Lines never join across a break: the typical line has one segment per run.
    expect(moves(path(container, 'Paid over time', 'typical'))).toBe(3);
    expect(moves(path(container, 'Traded over time', 'typical'))).toBe(3);
  });

  it('partial_bucket_is_hatched', () => {
    const { container } = render(<ValueCharts s={data()} />);
    for (const name of ['Paid over time', 'Traded over time', 'x402 over time']) {
      const all = bars(container, name);
      expect(barAt(container, name, partial.t)!.classList.contains('partial')).toBe(true);
      expect(all.filter((r) => r.classList.contains('partial'))).toHaveLength(1);
    }
    const svg = chart(container, 'Paid over time').querySelector('.plot svg')!;
    for (let i = lastIdx; i > idxOf(partial.t); i--) fireEvent.keyDown(svg, { key: 'ArrowLeft' });
    expect(readout(container)).toContain(hhmm(partial.t));
    expect(readout(container)).toContain('10 of 16 ledgers');
  });

  it('line_splits_at_gaps', () => {
    const { container } = render(<ValueCharts s={data()} />);
    // Price: the two breaks plus the one bucket without samples → four runs.
    expect(moves(path(container, 'XRP price over time', 'price'))).toBe(4);
    // A zero typical draws no point and splits the line too.
    const s = data();
    s.series[30]!.paid.typical_usd = 0;
    cleanup();
    const b = render(<ValueCharts s={s} />);
    expect(moves(path(b.container, 'Paid over time', 'typical'))).toBe(4);
  });

  it('price_unknown_note', () => {
    const s = data();
    // Buckets with XRP lose their USD; the first five are RLUSD-only and keep it.
    const xrp = s.series.slice(5);
    for (const b of xrp) { b.paid.usd = null; b.paid.typical_usd = null; }
    const { container } = render(<ValueCharts s={s} />);
    const paid = chart(container, 'Paid over time');
    expect(paid.textContent).toContain('XRP price unknown');
    expect(bars(container, 'Paid over time').map((r) => Number(r.getAttribute('data-t')))).toEqual(s.series.slice(0, 5).map((b) => b.t));
    for (const b of xrp.slice(0, 3)) expect(barAt(container, 'Paid over time', b.t)).toBeNull();
    expect(paid.textContent).not.toContain('No value moved');
    // Traded still has its price.
    expect(chart(container, 'Traded over time').textContent).not.toContain('XRP price unknown');
  });

  it('no positive value: no bars and "No value moved"', () => {
    const s = data();
    for (const b of s.series) b.traded = { usd: 0, typical_usd: 0, unpriced: 0 };
    const { container } = render(<ValueCharts s={s} />);
    expect(bars(container, 'Traded over time')).toHaveLength(0);
    expect(chart(container, 'Traded over time').textContent).toContain('No value moved');
  });

  it('readout_follows_pointer_and_keys', () => {
    const s = data();
    const { container } = render(<ValueCharts s={s} />);
    const latest = s.series.at(-1)!;
    // Unselected: the newest bucket, on every chart.
    for (const name of CHARTS) expect(cursorT(container, name)).toBe(String(latest.t));
    expect(readout(container)).toContain(`${hhmm(latest.t)} (latest)`);

    const first = s.series[0]!;
    const svg = chart(container, 'x402 over time').querySelector('.plot svg')!;
    fireEvent.keyDown(svg, { key: 'ArrowLeft' });
    const prev = s.series.at(-2)!;
    for (const name of CHARTS) expect(cursorT(container, name)).toBe(String(prev.t));

    // Pointer: the leftmost pixel of the plot picks the first bucket on all charts.
    fireEvent.pointerDown(chart(container, 'Paid over time').querySelector('.plot svg')!, { clientX: 53 });
    for (const name of CHARTS) expect(cursorT(container, name)).toBe(String(first.t));
    const r = readout(container);
    expect(r).toContain(hhmm(first.t));
    expect(r).toContain('15 ledgers');
    expect(r).toContain('Paid $77.3k');
    expect(r).toContain('typical ledger $1.1k');
    expect(r).toContain('1 in other tokens');
    expect(r).toContain('Traded $1.3k');
    expect(r).toContain('typical ledger $42');
    expect(r).toContain('XRP $0.761');
    expect(r).toContain('28 trades');
    expect(r).toContain('2 x402 payments');
    expect(r).toContain('<$0.01');

    // A break reads as one; Escape returns to the latest.
    const gap = missing[0]!;
    for (let i = 0; i < idxOf(gap); i++) fireEvent.keyDown(svg, { key: 'ArrowRight' });
    expect(readout(container)).toContain(`${hhmm(gap)}`);
    expect(readout(container)).toContain('no ledgers processed; not counted as zero');
    fireEvent.keyDown(svg, { key: 'Escape' });
    expect(cursorT(container, 'Paid over time')).toBe(String(latest.t));
  });

  it('x402 USD keeps cents in the readout', () => {
    const s = data();
    s.series.at(-1)!.x402 = { payments: 250, usd: 0.25 };
    const { container } = render(<ValueCharts s={s} />);
    expect(readout(container)).toContain('250 x402 payments');
    expect(readout(container)).toContain('$0.25');
  });
});

describe('Value tab chart slot', () => {
  it('draws only the series of the selected window; another window shows loading', () => {
    valueReport.value = structuredClone(valueFixture) as ValueData;
    valueSeries.value = data();
    const a = render(<ValueTab />);
    expect(chart(a.container, 'Paid over time')).not.toBeNull();
    cleanup();
    windowSel.value = '6h';
    const b = render(<ValueTab />);
    expect(b.container.querySelector('section[aria-label="Paid over time"]')).toBeNull();
    expect(b.container.querySelector('.value-charts')!.textContent).toContain('Loading value over time');
  });

  it('a failed refresh after a good series keeps the charts and says since when', () => {
    valueReport.value = structuredClone(valueFixture) as ValueData;
    valueSeries.value = data();
    valueSeriesAt.value = 1_800_000_000;
    valueSeriesError.value = 'Error: value series 502';
    const { container } = render(<ValueTab />);
    expect(chart(container, 'Paid over time')).not.toBeNull();
    const note = container.querySelector('.value-charts .stale-note')!;
    expect(note.textContent).toBe(`Showing data from ${hhmm(1_800_000_000)}; refresh failed`);
    expect(note.getAttribute('role')).toBe('status');
  });

  it('a window with no value ledgers shows no zero-value notes', () => {
    const s = data(); s.series = [];
    const { container } = render(<ValueCharts s={s} />);
    const txt = container.textContent!;
    expect(txt).not.toContain('No value moved');
    expect(txt).not.toContain('No x402 payments in this window');
    expect(txt).not.toContain('No XRP/RLUSD trades in this window');
    expect(txt).toContain('No ledgers processed in this window');
    expect(container.innerHTML).not.toMatch(/NaN|Infinity/);
  });

  it('ledgers but no price samples says no trades, with finite SVG attributes', () => {
    const s = data();
    s.series = s.series.map((b) => ({ ...b, price: { ...b.price, value: null, samples: 0 } }));
    const { container } = render(<ValueCharts s={s} />);
    expect(chart(container, 'XRP price over time').textContent).toContain('No XRP/RLUSD trades in this window');
    expect(chart(container, 'XRP price over time').innerHTML).not.toMatch(/NaN|Infinity/);
  });

  it('the readout hides "in other tokens" when nothing is unpriced', () => {
    const s = data();
    s.series = s.series.map((b) => ({ ...b, paid: { ...b.paid, unpriced: 0 }, traded: { ...b.traded, unpriced: 0 } }));
    const { container } = render(<ValueCharts s={s} />);
    expect(readout(container)).not.toContain('in other tokens');
    const s2 = data();
    s2.series = s2.series.map((b) => ({ ...b, paid: { ...b.paid, unpriced: 3 } }));
    const r2 = render(<ValueCharts s={s2} />);
    expect(readout(r2.container)).toContain('in other tokens');
  });
});
