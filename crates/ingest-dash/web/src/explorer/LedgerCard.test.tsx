// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, describe, expect, it } from 'vitest';
import fixture from '../__fixtures__/explorer.json';
import type { ExplorerCard, ExplorerLedger, ExplorerPage } from '../api';
import { now } from '../clock';
import { clockOffsetS } from '../store';
import { typeColors } from './colors';
import { LedgerCard } from './LedgerCard';

const page = fixture as ExplorerPage;
const colors = typeColors(page.ledgers);
const NOW = (page.ledgers[0] as ExplorerLedger).close_time + 12;
const show = (card: ExplorerCard, over: Partial<Parameters<typeof LedgerCard>[0]> = {}) => {
  now.value = NOW * 1000;
  clockOffsetS.value = 0;
  return render(<LedgerCard card={card} live={false} colors={colors} usdMax={1_000_000} valueRunning {...over} />).container;
};
const by = (seq: number) => page.ledgers.find((l) => l.seq === seq)!;
const top = page.newest!;
afterEach(cleanup);

describe('LedgerCard', () => {
  it('draws one tile per transaction, hollow where it failed', () => {
    const l = by(top) as ExplorerLedger;
    const c = show(l, { live: true });
    const failed = l.types.reduce((n, t) => n + t.failed, 0);
    expect(c.querySelectorAll('.xt i')).toHaveLength(l.tx_count);
    expect(c.querySelectorAll('.xt i.f')).toHaveLength(failed);
    expect(c.querySelector('.xc-seq')!.textContent).toBe('109,273,601');
    expect(c.querySelector('.xc-dot')).not.toBeNull();
    expect(c.querySelector('.xc-ago')!.textContent).toBe('~12 s ago');
    expect(c.querySelector('.xc-count')!.textContent).toBe(`${l.tx_count} transactions, ${failed} failed`);
    expect(c.querySelector('.xt')!.getAttribute('aria-label')).toMatch(new RegExp(`^${l.tx_count} transactions: ${l.types[0]!.ok + l.types[0]!.failed} ${l.types[0]!.type}`));
    expect(c.querySelector('.xt i')!.getAttribute('title')).toMatch(/ · (succeeded|failed)/);
  });

  it('fits a very large ledger by shrinking the tiles', () => {
    const c = show(by(top - 1));
    expect(c.querySelectorAll('.xt i')).toHaveLength(420);
    expect(c.querySelector('.xt')!.getAttribute('data-size')).toBe('4');
    expect(show(by(top)).querySelector('.xt')!.getAttribute('data-size')).toBe('8');
  });

  it('says "1 transaction" for one', () => {
    expect(show(by(top - 2)).querySelector('.xc-count')!.textContent).toMatch(/^1 transaction, [01] failed$/);
  });

  it('lists the types with counts and merges the rest into Other', () => {
    const l = by(top) as ExplorerLedger;
    const items = [...show(l).querySelectorAll('.xl li')].map((e) => e.textContent);
    expect(items[0]).toBe(`${l.types[0]!.type} ${l.types[0]!.ok + l.types[0]!.failed}`);
    expect(items.filter((t) => t!.startsWith('Other '))).toHaveLength(1);
    const total = items.reduce((n, t) => n + Number(t!.split(' ').at(-1)), 0);
    expect(total).toBe(l.tx_count);
  });

  it('dims the other types while one legend entry is hovered', () => {
    const c = show(by(top));
    const first = c.querySelector('.xl li')!;
    fireEvent.mouseEnter(first);
    expect(c.querySelector('.xl')!.getAttribute('data-dim')).toBe('0');
    expect(c.querySelectorAll('.xt i.dim').length).toBeGreaterThan(0);
    expect(c.querySelectorAll('.xt i.dim').length).toBeLessThan(160);
    fireEvent.mouseLeave(first);
    expect(c.querySelectorAll('.xt i.dim')).toHaveLength(0);
  });

  it('writes the amounts out and sizes the bars by dollars on a log scale', () => {
    const l = by(top) as ExplorerLedger;
    const c = show(l);
    const rows = [...c.querySelectorAll('.xv-row')];
    expect(rows.map((r) => r.querySelector('.xv-k')!.textContent)).toEqual(['Paid', 'Traded']);
    expect(rows[0]!.querySelector('.xv-xrp')!.textContent).toMatch(/^[\d,.]+ XRP$/);
    expect(rows[0]!.querySelector('.xv-rlusd')!.textContent).toMatch(/^\+ [\d,.]+ RLUSD$/);
    const w = (r: Element) => parseFloat((r.querySelector('.xv-bar i') as HTMLElement).style.width);
    expect(w(rows[0]!)).toBeCloseTo((Math.log10(l.value!.paid_usd!) / 6) * 100, 1);
    expect(w(rows[0]!)).toBeGreaterThan(w(rows[1]!));
  });

  it('leaves out an RLUSD amount of zero', () => {
    const l = structuredClone(by(top)) as ExplorerLedger;
    l.value!.traded_rlusd = 0;
    const rows = [...show(l).querySelectorAll('.xv-row')];
    expect(rows[0]!.querySelector('.xv-rlusd')).not.toBeNull();
    expect(rows[1]!.querySelector('.xv-rlusd')).toBeNull();
  });

  it('mentions unpriced amounts only when there are some', () => {
    const l = structuredClone(by(top)) as ExplorerLedger;
    l.value!.paid_unpriced = 3; l.value!.traded_unpriced = 0;
    const notes = [...show(l).querySelectorAll('.xv-unpriced')].map((e) => e.textContent);
    expect(notes).toEqual(['+3 unpriced']);
  });

  it('draws a small bar for a small amount and none for zero', () => {
    const l = structuredClone(by(top)) as ExplorerLedger;
    l.value = { ...l.value!, paid_usd: 0.5, traded_usd: 0, traded_xrp_drops: 0, traded_rlusd: 0 };
    const bars = [...show(l).querySelectorAll('.xv-bar i')].map((e) => (e as HTMLElement).style.width);
    expect(bars).toEqual(['2%', '0%']);
  });

  it('falls back to the XRP amount when there is no price', () => {
    const l = structuredClone(by(top)) as ExplorerLedger;
    l.value = { ...l.value!, paid_usd: null, paid_xrp_drops: 1000 * 1e6 };
    const bar = show(l, {}).querySelector('.xv-bar')!;
    expect(bar.getAttribute('title')).toBe('no price yet');
    expect(parseFloat((bar.querySelector('i') as HTMLElement).style.width)).toBeCloseTo(50, 1);
  });

  it('says why a card has no value', () => {
    const noValue = { ...(by(top) as ExplorerLedger), value: null };
    expect(show(noValue).querySelector('.xv-none')!.textContent).toBe('Value: catching up');
    expect(show(noValue, { valueRunning: false }).querySelector('.xv-none')!.textContent).toBe('Value: stage is off');
    expect(show(by(top - 7)).querySelector('.xv-none')!.textContent).toBe('Value: not in the live log');
  });

  it('shows a gap as not recorded', () => {
    const c = show(by(top - 4));
    expect(c.querySelector('.xc')!.classList.contains('gap')).toBe(true);
    expect(c.textContent).toContain('Not recorded');
    expect(c.querySelector('.xc-seq')!.textContent).toBe('109,273,597');
    expect(c.querySelector('.xt')).toBeNull();
  });

  it('draws no tiles when the breakdown is no longer stored', () => {
    const c = show(by(top - 6));
    expect(c.querySelector('.xt')).toBeNull();
    expect(c.querySelector('.xl')).toBeNull();
    expect(c.querySelector('.xc-count')!.textContent).toBe('88 transactions');
    expect(c.textContent).toContain('Breakdown no longer stored');
    expect(c.querySelector('.xv-row')).not.toBeNull();
  });

  it('pops its tiles in only when it has just arrived', () => {
    const l = by(top) as ExplorerLedger;
    expect(show(l, { live: true }).querySelector('.xt')!.classList.contains('fresh')).toBe(false);
    cleanup();
    const c = show(l, { live: true, enter: true });
    expect(c.querySelector('.xt')!.classList.contains('fresh')).toBe(true);
    expect((c.querySelectorAll('.xt i')[3] as HTMLElement).style.getPropertyValue('--i')).toBe('3');
  });
});
