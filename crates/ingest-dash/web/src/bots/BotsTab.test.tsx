// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import fixture from '../__fixtures__/bots-1h.json';
import { isBotsReport, type BotsData } from '../api';
import { windowSel } from '../store';
import { BotsTab } from './BotsTab';
import { botsAt, botsError, botsReport, loadBots } from './store';

const data = (): BotsData => ({
  ...(structuredClone(fixture) as BotsData),
  who: {
    groups: { accounts: 915, succeeded: 10, failed: 900 },
    arbitrage: { accounts: 40, succeeded: 600, failed: 5 },
    frequent: { accounts: 10, succeeded: 290, failed: 5 },
    others: { accounts: 300, succeeded: 100, failed: 25 },
  },
  arbitrage: {
    accounts: 2, trips: 12, profitable: 11, gross_drops: 30_000_000, fee_drops: 10_000_000,
    top: [
      { account: 'rWinnerWinnerWinner', trips: 10, gross_drops: 29_000_000, fee_drops: 5_000_000 },
      { account: 'rLoserLoserLoserLoser', trips: 2, gross_drops: 1_000_000, fee_drops: 5_000_000 },
    ],
  },
  groups: [
    { accounts: 235, example: 'rExampleExampleExample', bursts: 12, failed: 800, succeeded: 9, fee_drops: 2_000_000, batches: 40, sends_for: { account: 'rBossBossBossBossBoss', share: 1 }, own_share: 0 },
    { accounts: 450, example: 'rOtherOtherOtherOther', bursts: 5, failed: 100, succeeded: 1, fee_drops: 1_000_000, batches: 7, sends_for: null, own_share: 1 },
  ],
  group_totals: { groups: 14, accounts: 1200 },
});
const stat = (c: Element, k: string) =>
  [...c.querySelectorAll('.stat')].find((e) => e.querySelector('.k')!.textContent === k)?.textContent ?? '';
const show = (d: BotsData) => { botsReport.value = d; return render(<BotsTab />).container; };

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  botsReport.value = null; botsError.value = null; botsAt.value = null; windowSel.value = '1h';
});

describe('bots contract', () => {
  it('accepts the real server JSON, a not-running answer and unknown fees', () => {
    expect(isBotsReport(fixture)).toBe(true);
    expect(isBotsReport({ running: false, reason: 'not started' })).toBe(true);
    const d = data();
    d.arbitrage.fee_drops = null; d.arbitrage.top[0]!.fee_drops = null; d.groups[0]!.fee_drops = null;
    expect(isBotsReport(d)).toBe(true);
  });
  it('rejects mangled reports', () => {
    expect(isBotsReport({ ...fixture, window: '2h' })).toBe(false);
    expect(isBotsReport({ ...fixture, who: { others: {} } })).toBe(false);
    expect(isBotsReport({ ...fixture, arbitrage: { trips: 1 } })).toBe(false);
    expect(isBotsReport({ ...data(), group_totals: undefined })).toBe(false);
    expect(isBotsReport({ ...fixture, groups: [{ accounts: 1 }] })).toBe(false);
    expect(isBotsReport({ ...data(), groups: [{ ...data().groups[0], sends_for: {} }] })).toBe(false);
  });
});

describe('BotsTab', () => {
  it('shows the headline numbers', () => {
    const c = show(data());
    expect(stat(c, 'Swaps by bots')).toContain('90%');
    expect(stat(c, 'Arbitrage profit')).toContain('20.00 XRP');
    expect(stat(c, 'Account groups')).toContain('14 · 1,200 accounts');
    // 100 of 125: what people see, without the bots' failures.
    expect(stat(c, 'Success without bots')).toContain('80%');
  });

  it('shows who made the successful swaps, with each share', () => {
    const c = show(data());
    expect([...c.querySelectorAll('.mix-key li')].map((e) => e.textContent)).toEqual([
      'Arbitrage 60% · 600', 'Frequent traders 29% · 290', 'Account groups 1% · 10', 'Everyone else 10% · 100',
    ]);
  });

  it('shows arbitrage after fees, and a loss as a loss', () => {
    const rows = [...show(data()).querySelector('table.types')!.querySelectorAll('tbody tr')];
    expect(rows[0]!.textContent).toContain('24.00');
    expect(rows[1]!.textContent).toContain('−4.00');
  });

  it('does not call profit known when the fees are not', () => {
    const d = data();
    d.arbitrage.fee_drops = null;
    for (const t of d.arbitrage.top) t.fee_drops = null;
    const c = show(d);
    expect(stat(c, 'Arbitrage profit')).toContain('30.00 XRP before fees');
    expect(c.querySelector('table.types tbody tr')!.textContent).toContain('–');
  });

  it('lists the groups and who they send batches for', () => {
    const rows = [...show(data()).querySelectorAll('table.types')[1]!.querySelectorAll('tbody tr')];
    expect(rows[0]!.textContent).toContain('235');
    expect(rows[0]!.textContent).toContain('rBoss…Boss');
    expect(rows[1]!.textContent).toContain('450');
    expect(rows[1]!.textContent).toContain('own accounts');
  });

  it('does not say who a group sends batches for when it sent none, or it is unknown', () => {
    const d = data();
    d.groups = [{ ...d.groups[1]!, batches: 0, own_share: null }, { ...d.groups[1]!, example: 'rB', batches: null, own_share: null }];
    const rows = [...show(d).querySelectorAll('table.types')[1]!.querySelectorAll('tbody tr')];
    expect(rows.map((r) => r.querySelector('td:last-child')!.textContent)).toEqual(['none', '–']);
  });

  it('does not call batches for several outsiders its own', () => {
    const d = data();
    d.groups = [{ ...d.groups[1]!, own_share: 0.1 }];
    expect(show(d).querySelectorAll('table.types')[1]!.querySelector('td:last-child')!.textContent).toBe('several accounts');
  });

  it('says that acting together does not prove one owner', () => {
    expect(show(data()).textContent).toContain('does not prove they have one owner');
  });

  it('does not show an unprocessed window as zero', () => {
    const d = data();
    d.coverage = { first_ledger: null, last_ledger: null, ledgers_in_window: 0, expected_ledgers: 900, lag_ledgers: 2000 };
    const c = show(d);
    expect(c.textContent).toContain('No ledgers processed in this window yet');
    expect(c.querySelector('.stat')).toBeNull();
  });

  it('shows why it is not running', () => {
    botsReport.value = { running: false, reason: 'not started' };
    const { container } = render(<BotsTab />);
    expect(container.textContent).toContain('Bot analysis is not running');
    expect(container.textContent).toContain('not started');
  });

  it('marks data for another window and after a failed refresh', () => {
    botsReport.value = data();
    windowSel.value = '6h';
    const { container, rerender } = render(<BotsTab />);
    expect(container.querySelector('.stale-note')!.textContent).toBe('Loading 6h…');
    botsError.value = 'Error: bots 500';
    rerender(<BotsTab />);
    expect(container.querySelector('.stale-note')!.textContent).toContain('refresh failed');
  });
});

describe('loadBots', () => {
  it('drops a response for a window that is no longer selected', async () => {
    let answer!: (r: Response) => void;
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((r) => { answer = r; })));
    const p = loadBots('1h');
    windowSel.value = '6h';
    answer(new Response(JSON.stringify(fixture)));
    await p;
    expect(botsReport.value).toBeNull();
  });
});
