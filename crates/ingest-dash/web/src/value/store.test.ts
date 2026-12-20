// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settle } from '../__fixtures__/flush';
import fixture from '../__fixtures__/value-series-1h.json';
import tokensFixture from '../__fixtures__/value-tokens-1h.json';
import { isValueSeries, isValueSeriesReport, isValueTokens, isValueTokensReport, type ValueSeries, type ValueTokens } from '../api';
import { windowSel } from '../store';
import {
  loadValueSeries, loadValueTokens, startValueSeriesPolling, valueSeries, valueSeriesAt, valueSeriesError,
  valueTokens, valueTokensAt, valueTokensError,
} from './store';

const data = (): ValueSeries => structuredClone(fixture) as ValueSeries;
const allCalls = () => (fetch as unknown as { mock: { calls: [string][] } }).mock.calls.map(([u]) => u);
const seriesCalls = () => allCalls().filter((u) => u.startsWith('/api/value/series'));
const tokenCalls = () => allCalls().filter((u) => u.startsWith('/api/value/tokens'));
const tokens = (): ValueTokens => structuredClone(tokensFixture) as ValueTokens;
/** The fixture for the URL's endpoint, stamped with the URL's window. */
const reply = (url: string) => new Response(JSON.stringify({
  ...(url.startsWith('/api/value/tokens') ? tokensFixture : fixture), window: url.split('=')[1],
}), { status: 200 });
const flush = settle;
const hide = (h: boolean) => {
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => h });
  document.dispatchEvent(new Event('visibilitychange'));
};

afterEach(() => {
  valueSeries.value = null; valueSeriesError.value = null; valueSeriesAt.value = null; windowSel.value = '1h';
  valueTokens.value = null; valueTokensError.value = null; valueTokensAt.value = null;
  vi.useRealTimers(); vi.unstubAllGlobals();
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
});

describe('value series contract', () => {
  it('fixture is a 1h series with two omitted buckets, one partial, one without a price', () => {
    expect(isValueSeries(fixture)).toBe(true);
    expect(isValueSeriesReport(fixture)).toBe(true);
    expect(fixture.bucket_secs).toBe(60);
    expect(fixture.window_end - fixture.window_start).toBe(3600);
    expect(fixture.series).toHaveLength(58);
    expect(fixture.series.filter((b) => b.ledgers < b.expected)).toHaveLength(1);
    expect(fixture.series.filter((b) => b.price.value === null)).toHaveLength(1);
  });

  it('rejects a bucket missing expected or with a string usd; accepts nulls', () => {
    const noExpected = data();
    delete (noExpected.series[0] as Partial<ValueSeries['series'][number]>).expected;
    expect(isValueSeries(noExpected)).toBe(false);
    const strUsd = data();
    (strUsd.series[0]!.paid as { usd: unknown }).usd = '1.5';
    expect(isValueSeries(strUsd)).toBe(false);
    expect(isValueSeries({ ...data(), window: '2h' })).toBe(false);
    const nulls = data();
    const b = nulls.series[0]!;
    b.expected = null; b.paid.usd = null; b.paid.typical_usd = null; b.traded.usd = null;
    b.traded.typical_usd = null; b.price.value = null; b.x402.usd = null;
    expect(isValueSeries(nulls)).toBe(true);
  });

  it('not running carries a reason', () => {
    expect(isValueSeriesReport({ running: false, reason: 'not started' })).toBe(true);
    expect(isValueSeriesReport({ running: false })).toBe(false);
    expect(isValueSeries({ running: false, reason: 'not started' })).toBe(false);
  });
});

describe('value series store', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async (url: string) => reply(url)));
  });

  it('stale_series_dropped', async () => {
    let release: (r: Response) => void = () => {};
    const slow = new Promise<Response>((r) => { release = r; });
    vi.stubGlobal('fetch', vi.fn((url: string) =>
      url === '/api/value/series?window=1h'
        ? slow
        : Promise.resolve(new Response(JSON.stringify({ ...fixture, window: '6h' }), { status: 200 }))));
    const first = loadValueSeries('1h');
    windowSel.value = '6h';
    await loadValueSeries('6h');
    release(new Response(JSON.stringify(fixture), { status: 200 }));
    await first;
    const r = valueSeries.value;
    expect(r && r.running && r.window).toBe('6h');
  });

  it('an error for a window no longer selected is dropped', async () => {
    let fail: (r: Response) => void = () => {};
    const slow = new Promise<Response>((r) => { fail = r; });
    vi.stubGlobal('fetch', vi.fn(() => slow));
    const first = loadValueSeries('1h');
    windowSel.value = '6h';
    fail(new Response('', { status: 502 }));
    await first;
    expect(valueSeriesError.value).toBeNull();
  });

  it('polls_every_10s_while_visible', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    const stop = startValueSeriesPolling();
    await flush();
    expect(seriesCalls()).toEqual(['/api/value/series?window=1h']);
    const r = valueSeries.value;
    expect(r && r.running && r.series).toHaveLength(58);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(seriesCalls()).toHaveLength(2);
    // A window change refetches at once.
    windowSel.value = '24h';
    await flush();
    expect(seriesCalls()).toHaveLength(3);
    expect(seriesCalls()[2]).toBe('/api/value/series?window=24h');
    stop();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(seriesCalls()).toHaveLength(3);
  });

  it('pauses_when_hidden', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    const stop = startValueSeriesPolling();
    await flush();
    expect(seriesCalls()).toHaveLength(1);
    hide(true);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(seriesCalls()).toHaveLength(1);
    hide(false);
    await flush();
    expect(seriesCalls()).toHaveLength(2);
    stop();
  });

  it('a failed fetch sets the error; a later good one clears it', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status: 502 })));
    await loadValueSeries('1h');
    expect(valueSeriesError.value).toContain('502');
    expect(valueSeriesAt.value).toBeNull();
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(fixture), { status: 200 })));
    await loadValueSeries('1h');
    expect(valueSeriesError.value).toBeNull();
    expect(valueSeries.value).not.toBeNull();
    // When it was loaded, for the stale note after a later failure.
    expect(valueSeriesAt.value).toBeCloseTo(Date.now() / 1000, -1);
  });
});

describe('value tokens contract', () => {
  it('fixture is a 1h report with 10 paid and 10 traded rows', () => {
    expect(isValueTokens(tokensFixture)).toBe(true);
    expect(isValueTokensReport(tokensFixture)).toBe(true);
    expect(tokensFixture.paid.rows).toHaveLength(10);
    expect(tokensFixture.traded.rows).toHaveLength(10);
    expect(tokensFixture.window_end - tokensFixture.window_start).toBe(3600);
  });

  it('rejects a row missing label; accepts nulls', () => {
    const noLabel = tokens();
    delete (noLabel.paid.rows[0] as Partial<ValueTokens['paid']['rows'][number]>).label;
    expect(isValueTokens(noLabel)).toBe(false);
    const noSideLabel = tokens();
    delete (noSideLabel.traded.rows[0]!.b as Partial<ValueTokens['traded']['rows'][number]['b']>).label;
    expect(isValueTokens(noSideLabel)).toBe(false);
    const strUsd = tokens();
    (strUsd.traded.rows[0] as { usd: unknown }).usd = '1.5';
    expect(isValueTokens(strUsd)).toBe(false);
    expect(isValueTokens({ ...tokens(), window: '2h' })).toBe(false);
    const nulls = tokens();
    nulls.paid.total_usd = null; nulls.traded.total_usd = null;
    for (const r of nulls.paid.rows) { r.usd = null; r.share = null; r.priced_by = null; }
    for (const r of nulls.traded.rows) { r.usd = null; r.share = null; }
    expect(isValueTokens(nulls)).toBe(true);
  });

  it('not running carries a reason', () => {
    expect(isValueTokensReport({ running: false, reason: 'not started' })).toBe(true);
    expect(isValueTokensReport({ running: false })).toBe(false);
    expect(isValueTokens({ running: false, reason: 'not started' })).toBe(false);
  });
});

describe('value tokens store', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async (url: string) => reply(url)));
  });

  it('polled_with_the_series', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    const stop = startValueSeriesPolling();
    await flush();
    expect(tokenCalls()).toEqual(['/api/value/tokens?window=1h']);
    const t = valueTokens.value;
    expect(t && t.running && t.paid.rows).toHaveLength(10);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(tokenCalls()).toHaveLength(2);
    expect(seriesCalls()).toHaveLength(2);
    windowSel.value = '6h';
    await flush();
    expect(tokenCalls()).toHaveLength(3);
    expect(tokenCalls()[2]).toBe('/api/value/tokens?window=6h');
    hide(true);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(tokenCalls()).toHaveLength(3);
    hide(false);
    await flush();
    expect(tokenCalls()).toHaveLength(4);
    stop();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(tokenCalls()).toHaveLength(4);
  });

  it('stale_tokens_dropped', async () => {
    let release: (r: Response) => void = () => {};
    const slow = new Promise<Response>((r) => { release = r; });
    vi.stubGlobal('fetch', vi.fn((url: string) =>
      url === '/api/value/tokens?window=1h' ? slow : Promise.resolve(reply(url))));
    const first = loadValueTokens('1h');
    windowSel.value = '6h';
    await loadValueTokens('6h');
    release(new Response(JSON.stringify(tokensFixture), { status: 200 }));
    await first;
    const t = valueTokens.value;
    expect(t && t.running && t.window).toBe('6h');
  });

  it('an error for a window no longer selected is dropped; a current one is kept until a good load', async () => {
    let fail: (r: Response) => void = () => {};
    const slow = new Promise<Response>((r) => { fail = r; });
    vi.stubGlobal('fetch', vi.fn(() => slow));
    const first = loadValueTokens('1h');
    windowSel.value = '6h';
    fail(new Response('', { status: 502 }));
    await first;
    expect(valueTokensError.value).toBeNull();
    vi.stubGlobal('fetch', vi.fn(async () => new Response('', { status: 502 })));
    await loadValueTokens('6h');
    expect(valueTokensError.value).toContain('502');
    vi.stubGlobal('fetch', vi.fn(async (url: string) => reply(url)));
    await loadValueTokens('6h');
    expect(valueTokensError.value).toBeNull();
    expect(valueTokensAt.value).toBeCloseTo(Date.now() / 1000, -1);
  });
});
