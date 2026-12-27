// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settle } from './__fixtures__/flush';
import { App } from './app';
import { snapOf, bucket, T0 } from './activity/testutil';
import { clockOffsetS, snapshot, streamUp, tabSel, windowSel } from './store';
import batchFixture from './__fixtures__/batch-1h.json';
import valueFixture from './__fixtures__/value-1h.json';
import seriesFixture from './__fixtures__/value-series-1h.json';
import tokensFixture from './__fixtures__/value-tokens-1h.json';
import routeFixture from './__fixtures__/route-1h.json';
import botsFixture from './__fixtures__/bots-1h.json';
import unusualFixture from './__fixtures__/unusual.json';
import explorerFixture from './__fixtures__/explorer.json';
import { resetExplorer } from './explorer/store';
import { botsReport } from './bots/store';
import { unusualReport } from './events/store';
import { valueError, valueReport } from './activity/value';
import { batchReport } from './batch/store';
import { routeReport } from './route/store';
import { valueSeries, valueSeriesError, valueTokens, valueTokensError } from './value/store';

class ES { addEventListener() {} close() {} readyState = 0; }

beforeEach(() => {
  vi.stubGlobal('EventSource', ES);
  const s = snapOf([bucket(T0 - 60, { Payment: 5 }, 4, 15)], { Payment: 5 }, { tip: { seq: 1, hash: 'H', close_time: T0 - 3, tx_count: 5, source: 'light' } });
  const body = (url: string) =>
    url.startsWith('/api/batch') ? batchFixture
      : url.startsWith('/api/bots') ? botsFixture
      : url.startsWith('/api/unusual') ? unusualFixture
      : url.startsWith('/api/explorer') ? explorerFixture
      : url.startsWith('/api/route') ? routeFixture
      : url.startsWith('/api/value/series') ? seriesFixture
        : url.startsWith('/api/value/tokens') ? tokensFixture
        : url.startsWith('/api/value') ? valueFixture
          : s;
  vi.stubGlobal('fetch', vi.fn(async (url: string) => new Response(JSON.stringify(body(url)), { status: 200 })));
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(T0 * 1000);
  clockOffsetS.value = 0;
});
afterEach(() => {
  cleanup(); snapshot.value = null; streamUp.value = false; batchReport.value = null; routeReport.value = null; botsReport.value = null; unusualReport.value = null; tabSel.value = 'activity'; windowSel.value = '1h';
  valueReport.value = null; valueError.value = null; valueSeries.value = null; valueSeriesError.value = null;
  valueTokens.value = null; valueTokensError.value = null; resetExplorer();
  history.replaceState(null, '', '/'); vi.useRealTimers(); vi.unstubAllGlobals();
});
const calls = (f: (u: string) => boolean) => (fetch as unknown as { mock: { calls: [string][] } }).mock.calls.filter(([u]) => f(u));
const batchCalls = () => calls((u) => u.startsWith('/api/batch'));
const seriesCalls = () => calls((u) => u.startsWith('/api/value/series'));
const tokenCalls = () => calls((u) => u.startsWith('/api/value/tokens'));
const valueCalls = () => calls((u) => u.startsWith('/api/value?'));
const selected = (getByRole: (r: string, o: { name: string }) => HTMLElement, name: string) =>
  getByRole('tab', { name }).getAttribute('aria-selected') === 'true';
const flush = async () => { await act(settle); };

describe('App', () => {
  it('shows Boot until a snapshot with a tip arrives, then table and live region only on the chip', async () => {
    const { container, getByRole, queryByRole } = render(<App />);
    expect(container.textContent).toContain('Loading snapshot');
    await act(async () => { await Promise.resolve(); await Promise.resolve(); await new Promise((r) => setTimeout(r, 0)); });
    expect(container.querySelector('table.types')).not.toBeNull();
    expect(container.querySelectorAll('[aria-live="polite"]')).toHaveLength(1);
    expect(container.querySelector('[aria-live="polite"]')!.closest('.chip')).not.toBeNull();
    fireEvent.click(getByRole('button', { name: 'Why trust?' }));
    expect(getByRole('dialog')).not.toBeNull();
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(queryByRole('dialog')).toBeNull();
  });

  it('hash_selects_batch_tab', async () => {
    location.hash = '#batch';
    const { getByRole } = render(<App />);
    await flush();
    expect(getByRole('tab', { name: 'Batch' }).getAttribute('aria-selected')).toBe('true');
    expect(getByRole('tab', { name: 'Activity' }).getAttribute('aria-selected')).toBe('false');
    expect(getByRole('tabpanel').textContent).toContain('Batches');
    fireEvent.click(getByRole('tab', { name: 'Activity' }));
    expect(location.hash).toBe('');
    expect(getByRole('tab', { name: 'Activity' }).getAttribute('aria-selected')).toBe('true');
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    expect(location.hash).toBe('#batch');
    fireEvent.keyDown(getByRole('tab', { name: 'Batch' }), { key: 'ArrowLeft' });
    expect(getByRole('tab', { name: 'Activity' }).getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(getByRole('tab', { name: 'Activity' }));
  });

  it('polls_every_10s_only_when_selected', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const { getByRole } = render(<App />);
    await flush();
    await act(async () => { await vi.advanceTimersByTimeAsync(25_000); });
    expect(batchCalls()).toHaveLength(0);
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    await flush();
    expect(batchCalls()).toHaveLength(1);
    expect(batchCalls()[0]![0]).toBe('/api/batch?window=1h');
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(batchCalls()).toHaveLength(2);
    // A window change refetches at once.
    fireEvent.click(getByRole('button', { name: '6h' }));
    await flush();
    expect(batchCalls()).toHaveLength(3);
    expect(batchCalls()[2]![0]).toBe('/api/batch?window=6h');
    fireEvent.click(getByRole('tab', { name: 'Activity' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(batchCalls()).toHaveLength(3);
  });

  it('batch polling pauses while the page is hidden', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    location.hash = '#batch';
    render(<App />);
    await flush();
    expect(batchCalls()).toHaveLength(1);
    const hide = (h: boolean) => {
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
      document.dispatchEvent(new Event('visibilitychange'));
    };
    hide(true);
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(batchCalls()).toHaveLength(1);
    hide(false);
    await flush();
    expect(batchCalls()).toHaveLength(2);
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
  });
  it('hash_selects_value_tab', async () => {
    location.hash = '#value';
    const { getByRole } = render(<App />);
    await flush();
    expect(selected(getByRole, 'Value')).toBe(true);
    expect(selected(getByRole, 'Activity')).toBe(false);
    expect(getByRole('tabpanel').querySelector('.value-charts')).not.toBeNull();
    fireEvent.click(getByRole('tab', { name: 'Activity' }));
    expect(location.hash).toBe('');
    fireEvent.click(getByRole('tab', { name: 'Value' }));
    expect(location.hash).toBe('#value');
    expect(selected(getByRole, 'Value')).toBe(true);
  });

  it('arrow keys cycle the seven tabs', async () => {
    const { getByRole } = render(<App />);
    await flush();
    const order = [...document.querySelectorAll('[role="tab"]')].map((t) => t.textContent);
    expect(order).toEqual(['Activity', 'Batch', 'Value', 'Swaps', 'Bots', 'Events', 'Explorer']);
    fireEvent.keyDown(getByRole('tab', { name: 'Activity' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Batch')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Batch' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Value')).toBe(true);
    expect(document.activeElement).toBe(getByRole('tab', { name: 'Value' }));
    fireEvent.keyDown(getByRole('tab', { name: 'Value' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Swaps')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Swaps' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Bots')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Bots' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Events')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Events' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Explorer')).toBe(true);
    expect(location.hash).toBe('#explorer');
    fireEvent.keyDown(getByRole('tab', { name: 'Explorer' }), { key: 'ArrowRight' });
    expect(selected(getByRole, 'Activity')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Activity' }), { key: 'ArrowLeft' });
    expect(selected(getByRole, 'Explorer')).toBe(true);
    fireEvent.keyDown(getByRole('tab', { name: 'Explorer' }), { key: 'ArrowLeft' });
    expect(selected(getByRole, 'Events')).toBe(true);
    expect(location.hash).toBe('#events');
  });

  it('polls_only_on_value_tab', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const { getByRole } = render(<App />);
    await flush();
    // Activity: the value stats poll, the series does not.
    expect(valueCalls()).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(25_000); });
    expect(seriesCalls()).toHaveLength(0);
    expect(tokenCalls()).toHaveLength(0);
    expect(valueCalls()).toHaveLength(3);
    // Value: both poll every 10 s; switching from Activity does not restart the value stats.
    fireEvent.click(getByRole('tab', { name: 'Value' }));
    await flush();
    expect(seriesCalls()).toHaveLength(1);
    expect(seriesCalls()[0]![0]).toBe('/api/value/series?window=1h');
    // The token tables poll with the series.
    expect(tokenCalls()).toHaveLength(1);
    expect(tokenCalls()[0]![0]).toBe('/api/value/tokens?window=1h');
    expect(valueCalls()).toHaveLength(3);
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(seriesCalls()).toHaveLength(2);
    expect(tokenCalls()).toHaveLength(2);
    expect(valueCalls()).toHaveLength(4);
    // A window change refetches both at once.
    fireEvent.click(getByRole('button', { name: '6h' }));
    await flush();
    expect(seriesCalls()).toHaveLength(3);
    expect(seriesCalls()[2]![0]).toBe('/api/value/series?window=6h');
    expect(tokenCalls()[2]![0]).toBe('/api/value/tokens?window=6h');
    expect(valueCalls()).toHaveLength(5);
    // Batch: neither polls.
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(seriesCalls()).toHaveLength(3);
    expect(tokenCalls()).toHaveLength(3);
    expect(valueCalls()).toHaveLength(5);
    // Activity again: value stats only.
    fireEvent.click(getByRole('tab', { name: 'Activity' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(seriesCalls()).toHaveLength(3);
    expect(tokenCalls()).toHaveLength(3);
    expect(valueCalls()).toHaveLength(7);
  });

  it('the route report polls only on the Swaps tab, where the value stats do not', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const routeCalls = () => calls((u) => u.startsWith('/api/route'));
    const { getByRole } = render(<App />);
    await flush();
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(routeCalls()).toHaveLength(0);
    const values = valueCalls().length;
    location.hash = '#swaps';
    fireEvent(window, new HashChangeEvent('hashchange'));
    await flush();
    expect(selected(getByRole, 'Swaps')).toBe(true);
    expect(getByRole('tabpanel').textContent).toContain('Failure bursts');
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(routeCalls().map(([u]) => u)).toEqual(['/api/route?window=1h', '/api/route?window=1h']);
    expect(valueCalls()).toHaveLength(values);
  });

  it('the bots report polls only on the Bots tab', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const botsCalls = () => calls((u) => u.startsWith('/api/bots'));
    const { getByRole } = render(<App />);
    await flush();
    fireEvent.click(getByRole('tab', { name: 'Swaps' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(botsCalls()).toHaveLength(0);
    fireEvent.click(getByRole('tab', { name: 'Bots' }));
    await flush();
    expect(location.hash).toBe('#bots');
    expect(getByRole('tabpanel').textContent).toContain('Swaps by bots');
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(botsCalls()).toHaveLength(2);
  });

  it('the events poll only on the Events tab, which has no time window', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const eventCalls = () => calls((u) => u.startsWith('/api/unusual'));
    const { getByRole, queryByRole } = render(<App />);
    await flush();
    expect(eventCalls()).toHaveLength(0);
    expect(queryByRole('group', { name: 'Time window' })).not.toBeNull();
    fireEvent.click(getByRole('tab', { name: 'Events' }));
    await flush();
    expect(getByRole('tabpanel').textContent).toContain('Unusual events');
    expect(queryByRole('group', { name: 'Time window' })).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(eventCalls()).toHaveLength(2);
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(20_000); });
    expect(eventCalls()).toHaveLength(2);
  });

  it('activity value labels link to the Value tab and keep the window', async () => {
    const { getByRole, container } = render(<App />);
    await flush();
    fireEvent.click(getByRole('button', { name: '6h' }));
    await flush();
    for (const name of ['Paid', 'Traded', 'x402']) {
      const a = getByRole('link', { name });
      expect(a.getAttribute('href')).toBe('#value');
      // Next to the info button, not around it.
      expect(a.querySelector('button')).toBeNull();
      expect(a.parentElement!.querySelector(`button[aria-label="About ${name}"]`)).not.toBeNull();
    }
    expect(container.querySelectorAll('a[href="#value"]')).toHaveLength(3);
    fireEvent.click(getByRole('link', { name: 'Traded' }));
    await flush();
    expect(selected(getByRole, 'Value')).toBe(true);
    expect(location.hash).toBe('#value');
    expect(windowSel.value).toBe('6h');
    expect(getByRole('button', { name: '6h' }).getAttribute('aria-pressed')).toBe('true');
    expect(document.activeElement).toBe(getByRole('tab', { name: 'Value' }));
  });

  it('explorer_tab_loads_only_while_selected_and_has_no_time_window', async () => {
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(T0 * 1000);
    const explorerCalls = () => calls((u) => u.startsWith('/api/explorer'));
    const { getByRole, queryByRole } = render(<App />);
    await flush();
    expect(explorerCalls()).toHaveLength(0);
    fireEvent.click(getByRole('tab', { name: 'Explorer' }));
    await flush();
    expect(getByRole('tabpanel').querySelectorAll('.xc[data-seq]')).toHaveLength(12);
    expect(queryByRole('group', { name: 'Time window' })).toBeNull();
    expect(explorerCalls()).toHaveLength(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    expect(explorerCalls()).toHaveLength(2);
    fireEvent.click(getByRole('tab', { name: 'Batch' }));
    await flush();
    await act(async () => { await vi.advanceTimersByTimeAsync(30_000); });
    expect(explorerCalls()).toHaveLength(2);
  });
});
