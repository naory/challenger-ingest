// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import fixture from '../__fixtures__/batch-1h.json';
import { isBatchReport, type BatchData } from '../api';
import { BatchTab } from './BatchTab';
import { windowSel } from '../store';
import { fmtShare, fmtXrp, hhmm, shortAccount } from './format';
import { batchAt, batchError, batchReport, loadBatch } from './store';

const data = (): BatchData => structuredClone(fixture) as BatchData;
const statText = (c: Element, k: string) =>
  [...c.querySelectorAll('.stat')].find((e) => e.querySelector('.k')!.textContent === k)?.textContent ?? '';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  batchReport.value = null; batchError.value = null; batchAt.value = null; windowSel.value = '1h';
});

/** Stubs `fetch` with one response per call: a body, an HTTP status, or a promise of either. */
function stubFetch(...answers: (unknown | Promise<unknown>)[]) {
  const f = vi.fn(async () => {
    const a = await answers.shift();
    return typeof a === 'number'
      ? new Response('{"error":"database unavailable"}', { status: a })
      : new Response(JSON.stringify(a), { status: 200 });
  });
  vi.stubGlobal('fetch', f);
  return f;
}

describe('batch contract', () => {
  it('fixture satisfies the BatchReport guard', () => {
    expect(isBatchReport(fixture)).toBe(true);
    expect(isBatchReport({ running: false, reason: 'not started' })).toBe(true);
  });
  it('rejects mangled reports', () => {
    expect(isBatchReport({ ...fixture, window: '2h' })).toBe(false);
    expect(isBatchReport({ ...fixture, series: [{ t: 1, all: 'x' }] })).toBe(false);
    expect(isBatchReport({ ...fixture, totals: { ...fixture.totals, applied_share: 'x' } })).toBe(false);
    expect(isBatchReport({ ...fixture, coverage: { ...fixture.coverage, lag_ledgers: 'x' } })).toBe(false);
    expect(isBatchReport({ ...fixture, pairs: [{ assets: 'XRP', label: 'XRP', count: 1, applied_share: null }] })).toBe(false);
    expect(isBatchReport({ running: false })).toBe(false);
    const { window_end: _, ...noEnd } = fixture;
    expect(isBatchReport(noEnd)).toBe(false);
    expect(isBatchReport({ ...fixture, window_start: 'x' })).toBe(false);
  });
  it('accepts null shares and null coverage ledgers', () => {
    const d = data();
    d.totals.applied_share = null;
    d.coverage = { first_ledger: null, last_ledger: null, ledgers_in_window: 0, gap_ledgers: 0, lag_ledgers: null };
    d.patterns[0]!.applied_share = null;
    expect(isBatchReport(d)).toBe(true);
  });
});

describe('BatchTab', () => {
  it('renders_fixture', () => {
    batchReport.value = data();
    const { container } = render(<BatchTab />);
    expect(statText(container, 'Batches')).toContain('5,004');
    expect(statText(container, 'Applied')).toContain('9%');
    const wasted = statText(container, 'Wasted fees');
    expect(wasted).toContain('1.01 XRP');
    expect(wasted).toContain('81%');
    const who = statText(container, 'Traders');
    expect(who).toContain('29');
    expect(who).toContain('senders 2,144');

    const tables = container.querySelectorAll('table.types');
    expect(tables).toHaveLength(3);
    for (const t of tables) expect(t.querySelectorAll('tbody tr').length).toBeLessThanOrEqual(10);
    expect(tables[0]!.textContent).toContain('Payment + Payment');
    expect(tables[2]!.textContent).toContain('RLUSD / XRP');

    const shape = container.querySelector('.shape')!.textContent!;
    for (const m of ['All or nothing', 'Independent', 'Only one', 'Until failure']) expect(shape).toContain(m);
    expect(shape).toContain('2 inner');
    expect(shape).toMatch(/Multi-account/);

    // The stage's coverage is named and its uncovered minutes are breaks, not zeros.
    expect(container.textContent).toContain('109,005,196');
    expect(container.querySelectorAll('.break-col').length).toBe(1);
    expect(container.textContent).not.toContain('ledgers behind');
  });

  it('caps ranked tables at 10 rows', () => {
    const d = data();
    d.patterns = Array.from({ length: 12 }, (_, i) => ({ pattern: `P${i}`, count: 12 - i, applied_share: 0.5 }));
    batchReport.value = d;
    const { container } = render(<BatchTab />);
    expect(container.querySelectorAll('table.types')[0]!.querySelectorAll('tbody tr')).toHaveLength(10);
  });

  it('not_running_state', () => {
    batchReport.value = { running: false, reason: 'not started' };
    const { container } = render(<BatchTab />);
    expect(container.textContent).toContain('Batch analysis is not running');
    expect(container.querySelector('.reason')!.textContent).toBe('not started');
    expect(container.querySelector('table')).toBeNull();
  });

  it('empty_window', () => {
    const d = data();
    d.series = d.series.map((b) => ({ ...b, all: 0, partial: 0, none: 0 }));
    d.totals = { batches: 0, applied_share: null, fee_drops: 0, wasted_fee_drops: 0, senders: 0, traders: 0 };
    d.patterns = []; d.traders = []; d.pairs = [];
    d.shape = { mode: {}, n_inner: {}, accounts: { single: 0, multi: 0 } };
    batchReport.value = d;
    const { container } = render(<BatchTab />);
    expect(container.textContent).toContain('No batches in this window');
    expect(statText(container, 'Batches')).toContain('0');
    expect(statText(container, 'Applied')).toContain('–');
    expect(statText(container, 'Applied')).not.toContain('%');
    expect(container.querySelector('.plot svg')).not.toBeNull();
  });

  it('shows_lag_note', () => {
    const d = data();
    d.coverage.lag_ledgers = 42;
    batchReport.value = d;
    const { container } = render(<BatchTab />);
    expect(container.textContent).toContain('42 ledgers behind');
  });

  it('outcome_explainer', () => {
    batchReport.value = data();
    const { container } = render(<BatchTab />);
    expect(container.textContent).toContain("A batch's own result is always success; outcome here counts the transactions inside it.");
  });

  it('accounts are shortened with the full address in the title', () => {
    batchReport.value = data();
    const { container } = render(<BatchTab />);
    const a = container.querySelector('.acct')!;
    expect(a.textContent).toContain('rDdCY…tzjs');
    expect(a.getAttribute('title')).toContain('rDdCYqPZ2mUj6DkdJyEwYSHgcrC4kxtzjs');
    // The visible text is part of the accessible name.
    expect(a.getAttribute('aria-label')).toBe('rDdCY…tzjs (rDdCYqPZ2mUj6DkdJyEwYSHgcrC4kxtzjs), copy address');
  });

  it('chart spans the whole window: uncovered edge buckets are breaks', () => {
    const d = data();
    d.window_start -= 120;
    d.window_end += 60;
    batchReport.value = d;
    const { container } = render(<BatchTab />);
    // Two leading buckets, one trailing bucket, plus the fixture's own break.
    expect(container.querySelectorAll('.break-col').length).toBe(3);
    // The newest covered bucket is not the window's last bucket: no "(latest)".
    const r = container.querySelector('.readout')!.textContent!;
    expect(r).toContain(hhmm(d.series.at(-1)!.t));
    expect(r).not.toContain('(latest)');
  });

  it('a covered window with no data still spans the window', () => {
    const d = data();
    d.series = [];
    batchReport.value = d;
    const { container } = render(<BatchTab />);
    expect(container.querySelectorAll('.break-col').length).toBe(1);
    expect(container.querySelector('.readout')!.textContent).toContain('No ledgers processed in this window');
  });

  it('chart is keyboard-inspectable', () => {
    batchReport.value = data();
    const { container } = render(<BatchTab />);
    const svg = container.querySelector('.plot svg[role="img"]')!;
    expect(container.querySelector('.readout')!.textContent).toContain('(latest)');
    fireEvent.keyDown(svg, { key: 'ArrowLeft' });
    const r = container.querySelector('.readout')!.textContent!;
    expect(r).not.toContain('(latest)');
    expect(r).toContain('None applied');
  });

  it('shows a load error when there is no report', () => {
    batchError.value = 'batch 500';
    const { container } = render(<BatchTab />);
    expect(container.textContent).toContain('batch 500');
  });

  it('a failed refresh after a success keeps the data with a note', async () => {
    stubFetch(data(), 503);
    await loadBatch('1h');
    const { container } = render(<BatchTab />);
    expect(container.querySelector('.stale-note')).toBeNull();
    await loadBatch('1h');
    expect(batchReport.value).not.toBeNull();
    const note = container.querySelector('.stale-note')!;
    expect(note.textContent).toBe(`Showing data from ${hhmm(batchAt.value!)}; refresh failed`);
    expect(statText(container, 'Batches')).toContain('5,004');
  });

  it('a window switch shows a loading note until the new report', async () => {
    batchReport.value = data();
    const { container } = render(<BatchTab />);
    expect(container.querySelector('.stale-note')).toBeNull();
    windowSel.value = '6h';
    await Promise.resolve();
    expect(container.querySelector('.stale-note')!.textContent).toBe('Loading 6h…');
    stubFetch({ ...data(), window: '6h' });
    await loadBatch('6h');
    expect(container.querySelector('.stale-note')).toBeNull();
  });

  it('an older response never overwrites a newer one', async () => {
    let release!: (v: unknown) => void;
    const slow = new Promise((r) => { release = r; });
    const older = data();
    const newer = data();
    newer.totals.batches = 7;
    stubFetch(slow, newer);
    const a = loadBatch('1h');
    await loadBatch('1h');
    release(older);
    await a;
    expect((batchReport.value as BatchData).totals.batches).toBe(7);
  });
});

describe('format', () => {
  it('formats shares without rounding to 0% or 100%', () => {
    expect(fmtShare(null)).toBe('–');
    expect(fmtShare(0)).toBe('0%');
    expect(fmtShare(0.004)).toBe('<1%');
    expect(fmtShare(0.005)).toBe('1%');
    expect(fmtShare(0.5)).toBe('50%');
    expect(fmtShare(0.994)).toBe('99%');
    expect(fmtShare(0.995)).toBe('>99%');
    expect(fmtShare(0.9999)).toBe('>99%');
    expect(fmtShare(1)).toBe('100%');
  });
  it('shortens accounts', () => {
    expect(shortAccount('rDdCYqPZ2mUj6DkdJyEwYSHgcrC4kxtzjs')).toBe('rDdCY…tzjs');
    expect(shortAccount('rShort')).toBe('rShort');
  });
  it('formats XRP with 2 decimals, more when tiny', () => {
    expect(fmtXrp(1_014_310)).toBe('1.01');
    expect(fmtXrp(0)).toBe('0');
    // Fee columns line up: always two decimals from 0.01 up.
    expect(fmtXrp(100_000)).toBe('0.10');
    expect(fmtXrp(800_000)).toBe('0.80');
    expect(fmtXrp(150_000)).toBe('0.15');
    expect(fmtXrp(1234)).toBe('0.0012');
    expect(fmtXrp(12)).toBe('0.000012');
    expect(fmtXrp(12_345_678_900)).toBe('12,345.68');
  });
});
