// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import fixture from '../__fixtures__/route-1h.json';
import { isRouteReport, type RouteData } from '../api';
import { windowSel } from '../store';
import { RouteTab } from './RouteTab';
import { loadRoute, routeAt, routeError, routeReport } from './store';

const data = (): RouteData => structuredClone(fixture) as RouteData;
const stat = (c: Element, k: string) =>
  [...c.querySelectorAll('.stat')].find((e) => e.querySelector('.k')!.textContent === k)?.textContent ?? '';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  routeReport.value = null; routeError.value = null; routeAt.value = null; windowSel.value = '1h';
});

describe('route contract', () => {
  it('accepts the real server JSON, a not-running answer and null shares', () => {
    expect(isRouteReport(fixture)).toBe(true);
    expect(isRouteReport({ running: false, reason: 'not started' })).toBe(true);
    expect(isRouteReport({ ...fixture, flips: { count: 0, sales: 0, share: null } })).toBe(true);
  });
  it('rejects mangled reports', () => {
    expect(isRouteReport({ ...fixture, window: '2h' })).toBe(false);
    expect(isRouteReport({ ...fixture, routes: { amm: 1 } })).toBe(false);
    expect(isRouteReport({ ...fixture, tokens: [{ label: 'X' }] })).toBe(false);
    expect(isRouteReport({ ...fixture, bursts: [{ failures: 1 }] })).toBe(false);
    expect(isRouteReport({ ...fixture, coverage: {} })).toBe(false);
    expect(isRouteReport({ ...fixture, combined: { split: 1 } })).toBe(false);
  });
});

describe('RouteTab', () => {
  it('shows the headline numbers', () => {
    routeReport.value = data();
    const { container } = render(<RouteTab />);
    expect(stat(container, 'Swaps')).toContain('1,700');
    expect(stat(container, 'Failure bursts')).toContain('6');
    expect(stat(container, 'Failure bursts')).toContain('2,976');
    expect(stat(container, 'Other failures')).toContain('27');
    expect(stat(container, 'Same-ledger resales')).toContain('84%');
  });

  it('shows the route mix as labelled shares of successful swaps', () => {
    routeReport.value = data();
    const { container } = render(<RouteTab />);
    const items = [...container.querySelectorAll('.mix-key li')].map((e) => e.textContent);
    expect(items).toEqual(['AMM only 44% · 750', 'DEX only 37% · 628', 'AMM + DEX 19% · 322']);
    expect(container.querySelectorAll('.mix-bar > *')).toHaveLength(3);
    expect(container.textContent).toContain('DEX here means offers on the order book');
  });

  it('breaks AMM + DEX down into split and multi-step, as shares of those swaps', () => {
    const d = data();
    d.routes.both = 4;
    d.combined = { split: 2, multi_step: 1, split_multi_step: 1 };
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    const rows = [...container.querySelectorAll('.mix-kinds li')].map((e) => e.querySelector('.kind')!.textContent);
    expect(rows).toEqual(['Split 50% · 2', 'Multi-step 25% · 1', 'Split + multi-step 25% · 1']);
  });

  it('counts combined swaps of unknown kind rather than hiding them', () => {
    const d = data();
    d.routes.both = 4;
    d.combined = { split: 1, multi_step: 2, split_multi_step: 0 };
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    const rows = [...container.querySelectorAll('.mix-kinds .kind')].map((e) => e.textContent);
    expect(rows).toEqual(['Split 25% · 1', 'Multi-step 50% · 2', 'Split + multi-step 0% · 0', 'Unclear 25% · 1']);
  });

  it('has no breakdown when no swap combined the two', () => {
    const d = data();
    d.routes.both = 0;
    d.combined = { split: 0, multi_step: 0, split_multi_step: 0 };
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    expect(container.querySelector('.mix-kinds')).toBeNull();
  });

  it('names swaps that used neither only when there are some', () => {
    const d = data();
    d.routes.none = 1;
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    expect(container.querySelector('.mix-key')!.textContent).toContain('Neither <1% · 1');
  });

  it('lists tokens and bursts in the server order', () => {
    const d = data();
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    const [tokens, bursts] = [...container.querySelectorAll('table.types')];
    expect(tokens!.querySelectorAll('tbody tr')).toHaveLength(d.tokens.length);
    expect(tokens!.querySelector('tbody tr')!.textContent).toContain(d.tokens[0]!.label);
    expect(bursts!.querySelectorAll('tbody tr')).toHaveLength(d.bursts.length);
    expect(bursts!.querySelector('tbody tr')!.textContent).toContain(d.bursts[0]!.failures.toLocaleString('en-US'));
  });

  it('tells two tokens with one label apart', () => {
    const d = data();
    const t = d.tokens[0]!;
    d.tokens = [{ ...t, label: 'USD', issuer: 'rAaaa111' }, { ...t, label: 'USD', issuer: 'rBbbb222' }];
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    const names = [...container.querySelector('table.types')!.querySelectorAll('.tok-name')].map((e) => e.textContent);
    expect(names).toEqual(['USD · rAaa', 'USD · rBbb']);
  });

  it('says how much of the window is covered and how far behind it is', () => {
    const d = data();
    d.coverage = { ...d.coverage, ledgers_in_window: 4999, expected_ledgers: 5589, lag_ledgers: 40 };
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    const c = container.querySelector('.cov-line')!.textContent;
    expect(c).toContain('Covers 4,999 of 5,589 ledgers');
    expect(c).toContain('40 ledgers behind');
  });

  it('does not show an unprocessed window as zero swaps', () => {
    const d = data();
    d.coverage = { first_ledger: null, last_ledger: null, ledgers_in_window: 0, expected_ledgers: 900, lag_ledgers: 2000 };
    routeReport.value = d;
    const { container } = render(<RouteTab />);
    expect(container.textContent).toContain('No ledgers processed in this window yet');
    expect(container.querySelector('.stat')).toBeNull();
  });

  it('shows why it is not running', () => {
    routeReport.value = { running: false, reason: 'not started' };
    const { container } = render(<RouteTab />);
    expect(container.textContent).toContain('Swap analysis is not running');
    expect(container.textContent).toContain('not started');
  });

  it('marks data for another window and after a failed refresh', () => {
    routeReport.value = data();
    windowSel.value = '6h';
    const { container, rerender } = render(<RouteTab />);
    expect(container.querySelector('.stale-note')!.textContent).toBe('Loading 6h…');
    routeError.value = 'Error: route 500';
    rerender(<RouteTab />);
    expect(container.querySelector('.stale-note')!.textContent).toContain('refresh failed');
  });
});

describe('loadRoute', () => {
  it('drops a response for a window that is no longer selected', async () => {
    let answer!: (r: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((r) => { answer = r; })));
    const p = loadRoute('1h');
    windowSel.value = '6h';
    answer(new Response(JSON.stringify(fixture)));
    await p;
    expect(routeReport.value).toBeNull();
  });
  it('keeps the last report when a refresh fails', async () => {
    routeReport.value = data();
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 500 })));
    await loadRoute();
    expect(routeReport.value).not.toBeNull();
    expect(routeError.value).toContain('route 500');
  });
});
