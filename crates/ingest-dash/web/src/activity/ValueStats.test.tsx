// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settle } from '../__fixtures__/flush';
import fixture from '../__fixtures__/value-1h.json';
import { isValueReport, type ValueData } from '../api';
import { App } from '../app';
import { hhmm } from '../batch/format';
import { clockOffsetS, snapshot, streamUp, tabSel, windowSel } from '../store';
import { StatRow } from './StatRow';
import { bucket, snapOf, T0 } from './testutil';
import { compactUsd } from './ValueStats';
import { valueAt, valueError, valueReport } from './value';

const data = (): ValueData => structuredClone(fixture) as ValueData;
const stat = (c: Element, k: string) =>
  [...c.querySelectorAll('.stat')].find((e) => e.querySelector('.k')!.textContent!.startsWith(k))!;
const statText = (c: Element, k: string) => stat(c, k).textContent ?? '';
const tipOf = (c: Element, k: string) => {
  const btn = stat(c, k).querySelector('button')!;
  return { btn, pop: c.ownerDocument.getElementById(btn.getAttribute('aria-controls')!)! };
};
/** A real key press: keydown then keyup (the browser's own click, if any, is swallowed). */
const press = (el: Element, key: string) => { fireEvent.keyDown(el, { key }); fireEvent.keyUp(el, { key }); };
const snap = () => snapOf([], {}, {
  totals: { by_type: {}, txs: 10, ledgers: 4, txs_per_ledger: 12.34, success_rate: 0.987, fees_per_hour_drops: 2_500_000 },
  coverage: { ledgers: { light: 90, backfill: 5, unknown: 0 }, gaps: 5, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
});

beforeEach(() => { snapshot.value = snap(); });
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  snapshot.value = null; valueReport.value = null; valueError.value = null; valueAt.value = null; windowSel.value = '1h';
});

describe('value contract', () => {
  it('fixture satisfies the ValueReport guard', () => {
    expect(isValueReport(fixture)).toBe(true);
    expect(isValueReport({ running: false, reason: 'not started' })).toBe(true);
  });
  it('rejects mangled reports and accepts nulls', () => {
    expect(isValueReport({ ...fixture, window: '2h' })).toBe(false);
    expect(isValueReport({ ...fixture, paid: { ...fixture.paid, usd: 'x' } })).toBe(false);
    expect(isValueReport({ ...fixture, x402: { ...fixture.x402, payers: null } })).toBe(false);
    expect(isValueReport({ ...fixture, coverage: { ...fixture.coverage, ledgers_in_window: null } })).toBe(false);
    expect(isValueReport({ running: false })).toBe(false);
    const d = data();
    d.paid.usd = null; d.paid.typical_usd = null; d.x402.usd = null;
    d.xrp_price = { value: null, samples: 0, as_of: null };
    d.coverage = { first_ledger: null, last_ledger: null, ledgers_in_window: 0, expected_ledgers: null, lag_ledgers: null };
    expect(isValueReport(d)).toBe(true);
  });
});

describe('ValueStats', () => {
  it('renders_paid_and_traded', () => {
    valueReport.value = data();
    const { container } = render(<StatRow />);
    const paid = statText(container, 'Paid');
    expect(paid).toContain('$4.1M');
    expect(paid).toContain('typical ledger $830');
    const traded = statText(container, 'Traded');
    expect(traded).toContain('$18.7k');
    expect(traded).toContain('typical ledger $20');
    expect(traded).toContain('XRP $0.758 on-ledger');
    expect(traded).not.toContain('as of');
    // Row order: Txs/ledger, Success, Fees, Paid, Traded, x402, Coverage.
    const keys = [...container.querySelectorAll('.stat .k')].map((k) => k.textContent!.replace(/About .*/, '').trim());
    expect(keys).toEqual(['Txs / ledger', 'Success', 'Fees', 'Paid', 'Traded', 'x402', 'Coverage']);
    expect(container.querySelector('.vmark')).toBeNull();
  });

  it('compact_usd', () => {
    expect(compactUsd(830)).toBe('$830');
    expect(compactUsd(18_700)).toBe('$18.7k');
    expect(compactUsd(4_100_000)).toBe('$4.1M');
    expect(compactUsd(1_234_000_000)).toBe('$1.2B');
    expect(compactUsd(0)).toBe('$0');
    expect(compactUsd(null)).toBe('–');
    expect(compactUsd(2_000)).toBe('$2k');
    expect(compactUsd(999.6)).toBe('$1k');
    expect(compactUsd(999_960)).toBe('$1M');
  });

  it('tooltips_text', async () => {
    valueReport.value = data();
    const { container } = render(<StatRow />);
    const paid = tipOf(container, 'Paid');
    expect(paid.btn.getAttribute('aria-label')).toBe('About Paid');
    expect(paid.pop.textContent).toContain('Payments delivered to another account, at the amount delivered. XRP at the on-ledger price, RLUSD at $1. Not counted: payments to self, failed transactions, 214 payments in other tokens.');
    expect(paid.pop.textContent).toContain('A few large transfers can dominate the total; typical ledger is the median.');
    const traded = tipOf(container, 'Traded');
    expect(traded.pop.textContent).toContain('Each exchange or AMM fill counted once, valued by its XRP side, or by its RLUSD side. Not counted: 37 fills between other tokens.');
    expect(traded.pop.textContent).toContain("Includes trading bots' executed fills.");
    expect(traded.pop.textContent).toContain('A few large transfers can dominate the total; typical ledger is the median.');

    // Closed by default; Enter opens, Escape closes, Space opens, Space closes.
    const { btn, pop } = paid;
    expect(btn.getAttribute('aria-expanded')).toBe('false');
    expect(pop.hidden).toBe(true);
    expect(btn.getAttribute('aria-describedby')).toBe(pop.id);
    press(btn, 'Enter');
    expect(btn.getAttribute('aria-expanded')).toBe('true');
    expect(pop.hidden).toBe(false);
    fireEvent.keyDown(btn, { key: 'Escape' });
    expect(btn.getAttribute('aria-expanded')).toBe('false');
    expect(pop.hidden).toBe(true);
    press(btn, ' ');
    expect(pop.hidden).toBe(false);
    press(btn, ' ');
    expect(pop.hidden).toBe(true);
    // Click toggles; an outside click closes.
    await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
    fireEvent.click(btn);
    expect(pop.hidden).toBe(false);
    fireEvent.pointerDown(document.body);
    expect(pop.hidden).toBe(true);
    // Leaving the button closes it.
    fireEvent.click(btn);
    expect(pop.hidden).toBe(false);
    fireEvent.focusOut(btn, { relatedTarget: document.body });
    expect(pop.hidden).toBe(true);
  });

  it('value_down_leaves_activity_intact', () => {
    valueReport.value = { running: false, reason: 'not started' };
    const { container } = render(<StatRow />);
    for (const k of ['Paid', 'Traded', 'x402']) {
      const t = statText(container, k);
      expect(t).toContain('–');
      expect(t).toContain('Value not running');
    }
    const t = container.textContent!;
    expect(t).toContain('12.3');
    expect(t).toContain('98.7%');
    expect(t).toContain('2.5');
    expect(t).toContain('95% · 5 gaps · 5 backfilled · 0 unknown');
    expect(container.querySelector('.cov.coral')).not.toBeNull();
  });

  it('partial_window_shows_marker', () => {
    const d = data();
    d.coverage.ledgers_in_window = 400;
    d.coverage.expected_ledgers = 922;
    valueReport.value = d;
    const { container } = render(<StatRow />);
    for (const k of ['Paid', 'Traded', 'x402']) {
      expect(stat(container, k).querySelector('.vmark')).not.toBeNull();
      expect(tipOf(container, k).pop.textContent).toContain('Covers 400 of 922 ledgers in this window');
    }
    expect(container.textContent).not.toContain('ledgers behind');
  });

  it('lag_marker', () => {
    const d = data();
    d.coverage.lag_ledgers = 11;
    valueReport.value = d;
    const { container } = render(<StatRow />);
    expect(stat(container, 'Paid').querySelector('.vmark')).not.toBeNull();
    expect(tipOf(container, 'Paid').pop.textContent).toContain('11 ledgers behind');
    expect(statText(container, 'Paid')).toContain('$4.1M');
    cleanup();
    d.coverage.lag_ledgers = 10;
    valueReport.value = { ...d };
    const b = render(<StatRow />);
    expect(b.container.querySelector('.vmark')).toBeNull();
    expect(b.container.textContent).not.toContain('ledgers behind');
  });

  it('price_as_of', () => {
    const d = data();
    d.xrp_price = { value: 0.758, samples: 0, as_of: T0 - 7200 };
    valueReport.value = d;
    const { container } = render(<StatRow />);
    expect(statText(container, 'Traded')).toContain(`XRP $0.758 on-ledger, as of ${hhmm(T0 - 7200)}`);
    cleanup();
    valueReport.value = { ...d, xrp_price: { value: null, samples: 0, as_of: null } };
    const b = render(<StatRow />);
    expect(statText(b.container, 'Traded')).toContain('XRP price unknown');
  });

  it('unknown_price_says_why', () => {
    const why = 'No XRP/RLUSD trade on the ledger yet, so XRP amounts cannot be priced.';
    valueReport.value = { ...data(), xrp_price: { value: null, samples: 0, as_of: null } };
    const { container } = render(<StatRow />);
    for (const k of ['Paid', 'Traded', 'x402']) expect(tipOf(container, k).pop.textContent).toContain(why);
    cleanup();
    valueReport.value = data();
    const b = render(<StatRow />);
    expect(b.container.textContent).not.toContain(why);
  });

  it('failed_refresh_keeps_numbers_and_says_since_when', () => {
    valueReport.value = data();
    valueAt.value = T0 - 600;
    valueError.value = 'Error: 502';
    const { container } = render(<StatRow />);
    for (const k of ['Paid', 'Traded', 'x402']) {
      expect(stat(container, k).querySelector('.vmark')).not.toBeNull();
      expect(tipOf(container, k).pop.textContent).toContain(`Not updated since ${hhmm(T0 - 600)}`);
    }
    expect(statText(container, 'Paid')).toContain('$4.1M');
    expect(statText(container, 'Paid')).not.toContain('Value unavailable');
  });

  it('marker_has_accessible_text', () => {
    const d = data();
    d.coverage.ledgers_in_window = 400;
    d.coverage.expected_ledgers = 922;
    valueReport.value = d;
    const { container } = render(<StatRow />);
    const v = stat(container, 'Paid').querySelector('.v')!;
    const sr = v.querySelector('.sr-only');
    expect(sr?.textContent?.trim()).toBe('partial data');
    expect(v.querySelector('.vmark')!.getAttribute('aria-hidden')).toBe('true');
    cleanup();
    valueReport.value = data();
    const b = render(<StatRow />);
    expect(b.container.querySelector('.stat .v .sr-only')).toBeNull();
  });

  it('x402_stat', () => {
    valueReport.value = data();
    const { container } = render(<StatRow />);
    const t = statText(container, 'x402');
    expect(t).toContain('133');
    expect(t).toContain('103 payers · 9 services');
    const tip = tipOf(container, 'x402');
    expect(tip.btn.getAttribute('aria-label')).toBe('About x402');
    expect(tip.pop.textContent).toContain('Payments settled by the t54 x402 facilitator, recognised by its source tag and memo. A convention, not proof; other facilitators are not counted. Total $0.13.');
    expect(tip.pop.textContent).toContain('t54');
    expect(tip.pop.textContent).toContain('convention, not proof');
    expect(tip.pop.textContent).toContain('Also counted in Paid.');
  });

  it('a report for another window is not shown under the selected one', () => {
    valueReport.value = data();
    windowSel.value = '6h';
    const { container } = render(<StatRow />);
    expect(statText(container, 'Paid')).not.toContain('$4.1M');
    expect(statText(container, 'Paid')).toContain('–');
  });
});

describe('value polling', () => {
  class ES { addEventListener() {} close() {} readyState = 0; }
  const valueCalls = () =>
    (fetch as unknown as { mock: { calls: [string][] } }).mock.calls.filter(([u]) => u.startsWith('/api/value'));
  const flush = async () => { await act(settle); };
  beforeEach(() => {
    vi.stubGlobal('EventSource', ES);
    const s = snapOf([bucket(T0 - 60, { Payment: 5 }, 4, 15)], { Payment: 5 }, { tip: { seq: 1, hash: 'H', close_time: T0 - 3, tx_count: 5, source: 'light' } });
    vi.stubGlobal('fetch', vi.fn(async (url: string) =>
      new Response(JSON.stringify(url.startsWith('/api/value') ? fixture : s), { status: 200 })));
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    clockOffsetS.value = 0;
  });
  afterEach(() => {
    streamUp.value = false; tabSel.value = 'activity';
    history.replaceState(null, '', '/'); vi.useRealTimers();
  });

  it('polls_only_on_activity', async () => {
    const { getByRole, container } = render(<App />);
    await flush();
    expect(valueCalls()).toHaveLength(1);
    expect(valueCalls()[0]![0]).toBe('/api/value?window=1h');
    expect(statText(container, 'Paid')).toContain('$4.1M');
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(valueCalls()).toHaveLength(2);
    // A window change refetches at once.
    fireEvent.click(getByRole('button', { name: '6h' }));
    await flush();
    expect(valueCalls()).toHaveLength(3);
    expect(valueCalls()[2]![0]).toBe('/api/value?window=6h');
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(valueCalls()).toHaveLength(3);
    fireEvent.click(getByRole('tab', { name: 'Activity' }));
    await flush();
    expect(valueCalls()).toHaveLength(4);
  });

  it('pauses while the page is hidden', async () => {
    render(<App />);
    await flush();
    expect(valueCalls()).toHaveLength(1);
    const hide = (h: boolean) => {
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
      document.dispatchEvent(new Event('visibilitychange'));
    };
    hide(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(valueCalls()).toHaveLength(1);
    hide(false);
    await flush();
    expect(valueCalls()).toHaveLength(2);
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
  });

  it('a good report records when it arrived', async () => {
    const { loadValue } = await import('./value');
    await loadValue('1h');
    expect(valueAt.value).toBe(T0);
    vi.setSystemTime((T0 + 60) * 1000);
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status: 502 })));
    await loadValue('1h');
    expect(valueError.value).not.toBeNull();
    expect(valueAt.value).toBe(T0);
  });

  it('an older response never overwrites a newer one', async () => {
    let release: (r: Response) => void = () => {};
    const slow = new Promise<Response>((r) => { release = r; });
    const six = { ...fixture, window: '6h', paid: { ...fixture.paid, usd: 830 } };
    vi.stubGlobal('fetch', vi.fn((url: string) =>
      url === '/api/value?window=1h' ? slow : Promise.resolve(new Response(JSON.stringify(six), { status: 200 }))));
    const { loadValue } = await import('./value');
    const first = loadValue('1h');
    windowSel.value = '6h';
    await loadValue('6h');
    release(new Response(JSON.stringify(fixture), { status: 200 }));
    await first;
    expect(valueReport.value && valueReport.value.running && valueReport.value.window).toBe('6h');
  });
});
