// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import tokensFixture from '../__fixtures__/value-tokens-1h.json';
import seriesFixture from '../__fixtures__/value-series-1h.json';
import valueFixture from '../__fixtures__/value-1h.json';
import type { TokenRef, ValueData, ValueSeries, ValueTokens } from '../api';
import { valueReport } from '../activity/value';
import { hhmm } from '../batch/format';
import { windowSel } from '../store';
import { valueSeries, valueTokens, valueTokensAt, valueTokensError } from './store';
import { HOVER_CLOSE_MS } from './TokenName';
import { shownNames, TokenTables } from './TokenTables';
import { ValueTab } from './ValueTab';

const data = (): ValueTokens => structuredClone(tokensFixture) as ValueTokens;
const table = (c: Element, title: string) =>
  [...c.querySelectorAll('section.rank')].find((s) => s.querySelector('h2')!.textContent === title)!;
const rows = (c: Element, title: string) => [...table(c, title).querySelectorAll('tbody tr')];
/** A row's visible name (pair sides joined by " / "; the closed popovers left out). */
const rowName = (tr: Element) => [...tr.querySelectorAll('.tok-name')].map((b) => b.textContent).join(' / ');
const cells = (tr: Element) => [rowName(tr), ...[...tr.querySelectorAll('td')].map((e) => e.textContent)];
/** The visible names in a table, in row order. */
const names = (c: Element, title: string) => rows(c, title).map(rowName);
const nameBtn = (c: Element, title: string, row: number, side = 0) =>
  rows(c, title)[row]!.querySelectorAll<HTMLButtonElement>('.tok-name')[side]!;
const popOf = (btn: HTMLButtonElement) => document.getElementById(btn.getAttribute('aria-controls')!)!;
const isOpen = (btn: HTMLButtonElement) => btn.getAttribute('aria-expanded') === 'true' && !popOf(btn).hidden;

afterEach(() => {
  cleanup(); vi.unstubAllGlobals();
  valueReport.value = null; valueSeries.value = null; valueTokens.value = null;
  valueTokensError.value = null; valueTokensAt.value = null; windowSel.value = '1h';
});

describe('Token tables', () => {
  it('render 10 rows each with name, count, compact USD and share', () => {
    const { container } = render(<TokenTables t={data()} />);
    expect(rows(container, 'Top paid tokens')).toHaveLength(10);
    expect(rows(container, 'Top traded pairs')).toHaveLength(10);
    const head = (t: string) => [...table(container, t).querySelectorAll('thead th')].map((e) => e.textContent);
    expect(head('Top paid tokens')).toEqual(['Token', 'Payments', 'USD', 'Share']);
    expect(head('Top traded pairs')).toEqual(['Pair', 'Fills', 'USD', 'Share']);
    const paid = rows(container, 'Top paid tokens');
    expect(cells(paid[0]!)).toEqual(['RLUSD', '4,210', '$2.1M', '53%']);
    expect(cells(paid[1]!)).toEqual(['XRP', '18,345', '$1.7M', '42%']);
    expect(cells(paid[2]!)).toEqual(['USD · rhub', '312', '$120.5k', '3%']);
    expect(cells(paid[5]!)).toEqual(['UNKNOWN · rABC', '12', '$1.3k', '<1%']);
    // Unpriced: "–" for both.
    expect(cells(paid[6]!)).toEqual(['UNKNOWN · 0000', '2,300', '–', '–']);
    const traded = rows(container, 'Top traded pairs');
    expect(cells(traded[0]!)).toEqual(['XRP / RLUSD', '1,214', '$812k', '70%']);
    expect(cells(traded[7]!)).toEqual(['EUR / USD · rhub', '210', '–', '–']);
  });

  it('the paid table says it includes tokens priced from their XRP trades', () => {
    const { container } = render(<TokenTables t={data()} />);
    expect(table(container, 'Top paid tokens').querySelector('.tok-note')!.textContent)
      .toBe('includes tokens priced from their XRP trades');
    expect(table(container, 'Top traded pairs').querySelector('.tok-note')).toBeNull();
  });

  it('empty tables say so', () => {
    const t = data(); t.paid = { total_usd: null, rows: [] }; t.traded = { total_usd: null, rows: [] };
    const { container } = render(<TokenTables t={t} />);
    expect(table(container, 'Top paid tokens').textContent).toContain('No payments in this window');
    expect(table(container, 'Top traded pairs').textContent).toContain('No fills in this window');
  });

  it('same_name_rows_get_issuer_suffix', () => {
    const { container } = render(<TokenTables t={data()} />);
    expect(names(container, 'Top paid tokens')).toEqual([
      'RLUSD', 'XRP', 'USD · rhub', 'SOLO', 'USD · rvYA', 'UNKNOWN · rABC', 'UNKNOWN · 0000', 'UNKNOWN · rXYZ', 'EUR', 'CSC',
    ]);
    // XRP is one token however many pairs it is in; the two USDs and two UNKNOWNs are told apart.
    expect(names(container, 'Top traded pairs')).toEqual([
      'XRP / RLUSD', 'XRP / USD · rhub', 'XRP / SOLO', 'RLUSD / USD · rhub', 'XRP / UNKNOWN · rABC',
      'XRP / USD · rvYA', 'XRP / UNKNOWN · 0000', 'EUR / USD · rhub', 'SOLO / USD · rhub', 'UNKNOWN · rXYZ / USD · rvYA',
    ]);
    // A name shown once has no suffix.
    const one = data(); one.paid.rows = one.paid.rows.filter((r) => r.issuer !== 'rvYAfWj5gh67oV6fW32ZzP3Aw4Eubs59B');
    cleanup();
    const b = render(<TokenTables t={one} />);
    expect(names(b.container, 'Top paid tokens')).toContain('USD');
  });

  it('same-name suffixes grow until they differ', () => {
    // Three MPTs (no issuer) whose ids share their first 4 and first 6 characters.
    const mpt = (currency: string): TokenRef => ({ currency, issuer: '', label: 'UNKNOWN' });
    const mpts = [
      mpt('05FACC5400000000000000000000000000000000000000AA'),
      mpt('05FACC5600000000000000000000000000000000000000BB'),
      mpt('05FA679F00000000000000000000000000000000000000CC'),
    ];
    const n = shownNames(mpts);
    expect(mpts.map((t) => n.get(`${t.currency}\u0000`))).toEqual([
      'UNKNOWN · 05FACC54', 'UNKNOWN · 05FACC56', 'UNKNOWN · 05FA679F',
    ]);
    // Two UNKNOWN codes from one issuer: told apart by their codes, the other by its issuer.
    const issuer = 'rABCDEFGhijk1234567890abcdefghijk';
    const same = [
      { currency: '0158415500000000C1F76FF6ECB0BAC600000000', issuer, label: 'UNKNOWN' },
      { currency: '02AB000000000000000000000000000000000000', issuer, label: 'UNKNOWN' },
      { currency: '03CD000000000000000000000000000000000000', issuer: 'rXYZ12345', label: 'UNKNOWN' },
    ];
    const m = shownNames(same);
    expect(same.map((t) => m.get(`${t.currency}\u0000${t.issuer}`))).toEqual([
      'UNKNOWN · 0158', 'UNKNOWN · 02AB', 'UNKNOWN · rXYZ',
    ]);
  });

  it('name_opens_details', () => {
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText: vi.fn(async () => {}) } });
    const { container } = render(<TokenTables t={data()} />);
    // Click opens; the popover has the full code, the decoded name and the full issuer.
    const solo = nameBtn(container, 'Top paid tokens', 3);
    expect(isOpen(solo)).toBe(false);
    fireEvent.click(solo);
    expect(isOpen(solo)).toBe(true);
    const p = popOf(solo).textContent!;
    expect(p).toContain('534F4C4F00000000000000000000000000000000');
    expect(p).toContain('SOLO');
    expect(p).toContain('rsoLo2S1kiGeCcn6hCUXVrCpGMWLrRrLZz');
    expect(p).toContain('Priced from 37 trades');
    expect(popOf(solo).querySelectorAll('button.tok-copy')).toHaveLength(2);
    // Escape closes.
    fireEvent.keyDown(solo, { key: 'Escape' });
    expect(isOpen(solo)).toBe(false);
    // Enter and Space toggle.
    const usd = nameBtn(container, 'Top paid tokens', 2);
    fireEvent.keyDown(usd, { key: 'Enter' });
    expect(isOpen(usd)).toBe(true);
    expect(popOf(usd).textContent).toContain('rhub8VRN55s94qWKDv6jmDy1pUykJzF3wq');
    fireEvent.keyDown(usd, { key: ' ' });
    expect(isOpen(usd)).toBe(false);
    // Hover opens (leaving is in hover_reaches_the_popover).
    const xrp = nameBtn(container, 'Top traded pairs', 0, 0);
    fireEvent.mouseEnter(xrp.parentElement!);
    expect(isOpen(xrp)).toBe(true);
    // XRP: no issuer, no decoded name beyond its code, not priced from trades.
    const xp = popOf(xrp);
    expect(xp.textContent).toContain('—');
    expect(xp.textContent).not.toContain('Priced from');
    expect(xp.querySelectorAll('button.tok-copy')).toHaveLength(1);
    fireEvent.pointerDown(document.body);
    expect(isOpen(xrp)).toBe(false);
    // An outside click closes; an UNKNOWN shows only its hex code.
    const unk = nameBtn(container, 'Top paid tokens', 5);
    fireEvent.click(unk);
    expect(isOpen(unk)).toBe(true);
    const up = popOf(unk).textContent!;
    expect(up).toContain('0158415500000000C1F76FF6ECB0BAC600000000');
    expect(up).not.toContain('UNKNOWN');
    expect(up).toContain('Priced from 3 trades');
    fireEvent.pointerDown(document.body);
    expect(isOpen(unk)).toBe(false);
    // An unpriced token says how many trades it had.
    const mpt = nameBtn(container, 'Top paid tokens', 6);
    fireEvent.click(mpt);
    expect(popOf(mpt).textContent).toContain('Not priced (0 XRP trades in this window)');
    expect(popOf(mpt).textContent).toContain('—');
  });

  it('hover_reaches_the_popover', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText: vi.fn(async () => {}) } });
      const { container } = render(<TokenTables t={data()} />);
      const usd = nameBtn(container, 'Top paid tokens', 2);
      const wrap = usd.parentElement!;
      const pop = popOf(usd);
      fireEvent.mouseEnter(wrap);
      expect(isOpen(usd)).toBe(true);
      // Crossing the gap: leaving the name, then entering the popover within the delay keeps it open.
      fireEvent.mouseLeave(wrap);
      act(() => { vi.advanceTimersByTime(HOVER_CLOSE_MS - 50); });
      expect(isOpen(usd)).toBe(true);
      fireEvent.mouseEnter(pop);
      act(() => { vi.advanceTimersByTime(HOVER_CLOSE_MS * 2); });
      expect(isOpen(usd)).toBe(true);
      expect(pop.querySelectorAll('button.tok-copy')).toHaveLength(2);
      // Back on the name, then away from both: closes after the delay, not before.
      fireEvent.mouseLeave(pop);
      fireEvent.mouseEnter(wrap);
      act(() => { vi.advanceTimersByTime(HOVER_CLOSE_MS * 2); });
      expect(isOpen(usd)).toBe(true);
      fireEvent.mouseLeave(wrap);
      act(() => { vi.advanceTimersByTime(HOVER_CLOSE_MS - 1); });
      expect(isOpen(usd)).toBe(true);
      act(() => { vi.advanceTimersByTime(1); });
      expect(isOpen(usd)).toBe(false);
      // A pinned (clicked) popover does not close on leave.
      fireEvent.click(usd);
      fireEvent.mouseLeave(wrap);
      act(() => { vi.advanceTimersByTime(HOVER_CLOSE_MS * 2); });
      expect(isOpen(usd)).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a pinned popover stays open when focus leaves to nowhere (Safari clicks)', () => {
    const { container } = render(<TokenTables t={data()} />);
    const usd = nameBtn(container, 'Top paid tokens', 2);
    const wrap = usd.parentElement!;
    // Clicked: a focusout with no new focus (a click on the popover's text) keeps it open.
    fireEvent.click(usd);
    fireEvent.focusOut(usd, { relatedTarget: null });
    expect(isOpen(usd)).toBe(true);
    // Focus moving to another element outside closes it.
    const other = nameBtn(container, 'Top paid tokens', 3);
    fireEvent.focusOut(usd, { relatedTarget: other });
    expect(isOpen(usd)).toBe(false);
    // Opened by focus: focus leaving to nowhere closes it.
    fireEvent.focus(usd);
    expect(isOpen(usd)).toBe(true);
    fireEvent.focusOut(wrap, { relatedTarget: null });
    expect(isOpen(usd)).toBe(false);
  });

  it('Escape closes a hover-opened popover', () => {
    const { container } = render(<TokenTables t={data()} />);
    const usd = nameBtn(container, 'Top paid tokens', 2);
    fireEvent.mouseEnter(usd.parentElement!);
    expect(isOpen(usd)).toBe(true);
    // Focus is elsewhere: the key reaches the document, not the name.
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(isOpen(usd)).toBe(false);
  });

  it('closes when the name scrolls out of its table', () => {
    const { container } = render(<TokenTables t={data()} />);
    const usd = nameBtn(container, 'Top paid tokens', 2);
    const box = usd.closest('.tok-scroll')!;
    const rect = (left: number, right: number) => ({ left, right, top: 100, bottom: 120, width: right - left, height: 20, x: left, y: 100, toJSON() {} }) as DOMRect;
    box.getBoundingClientRect = () => rect(0, 300);
    usd.getBoundingClientRect = () => rect(10, 60);
    fireEvent.click(usd);
    expect(isOpen(usd)).toBe(true);
    // Still inside the table: it follows the name.
    usd.getBoundingClientRect = () => rect(-20, 30);
    act(() => { box.dispatchEvent(new Event('scroll')); });
    expect(isOpen(usd)).toBe(true);
    usd.getBoundingClientRect = () => rect(-80, -10);
    act(() => { box.dispatchEvent(new Event('scroll')); });
    expect(isOpen(usd)).toBe(false);
  });

  it('copy buttons copy, and are absent without navigator.clipboard', async () => {
    const writeText = vi.fn(async () => {});
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    const a = render(<TokenTables t={data()} />);
    const usd = nameBtn(a.container, 'Top paid tokens', 2);
    fireEvent.click(usd);
    const [code, issuer] = [...popOf(usd).querySelectorAll<HTMLButtonElement>('button.tok-copy')];
    fireEvent.click(issuer!);
    expect(writeText).toHaveBeenCalledWith('rhub8VRN55s94qWKDv6jmDy1pUykJzF3wq');
    fireEvent.click(code!);
    expect(writeText).toHaveBeenCalledWith('USD');
    // Copying keeps the popover open.
    expect(isOpen(usd)).toBe(true);
    cleanup();
    vi.stubGlobal('navigator', { ...navigator, clipboard: undefined });
    const b = render(<TokenTables t={data()} />);
    const solo = nameBtn(b.container, 'Top paid tokens', 3);
    fireEvent.click(solo);
    expect(popOf(solo).querySelector('button.tok-copy')).toBeNull();
    expect(popOf(solo).textContent).toContain('rsoLo2S1kiGeCcn6hCUXVrCpGMWLrRrLZz');
  });

  it('hostile_label_renders_as_text', () => {
    const t = data();
    const evil = '<img src=x onerror=alert(1)>';
    t.paid.rows[9]!.label = evil;
    t.traded.rows[9]!.a.label = evil;
    const { container } = render(<TokenTables t={t} />);
    expect(container.querySelector('img')).toBeNull();
    expect(names(container, 'Top paid tokens')[9]).toBe(evil);
    expect(names(container, 'Top traded pairs')[9]).toBe(`${evil} / USD · rvYA`);
  });
});

describe('Value tab token tables', () => {
  it('shows the tables of the selected window only; another window shows loading', () => {
    valueReport.value = structuredClone(valueFixture) as ValueData;
    valueSeries.value = structuredClone(seriesFixture) as ValueSeries;
    valueTokens.value = data();
    const a = render(<ValueTab />);
    expect(rows(a.container, 'Top paid tokens')).toHaveLength(10);
    cleanup();
    windowSel.value = '6h';
    const b = render(<ValueTab />);
    expect(b.container.querySelector('section.rank')).toBeNull();
    expect(b.container.querySelector('.value-tokens-slot')!.textContent).toContain('Loading top tokens');
  });

  it('a failed load says so; a failed refresh keeps the tables and says since when', () => {
    valueReport.value = structuredClone(valueFixture) as ValueData;
    valueTokensError.value = 'Error: value tokens 502';
    const a = render(<ValueTab />);
    expect(a.container.querySelector('.value-tokens-slot')!.textContent).toContain('Could not load top tokens: Error: value tokens 502');
    cleanup();
    valueTokens.value = data();
    valueTokensAt.value = 1_800_000_000;
    const b = render(<ValueTab />);
    expect(rows(b.container, 'Top paid tokens')).toHaveLength(10);
    const note = b.container.querySelector('.value-tokens-slot .stale-note')!;
    expect(note.textContent).toBe(`Showing data from ${hhmm(1_800_000_000)}; refresh failed`);
    expect(note.getAttribute('role')).toBe('status');
  });

  it('not running shows the tab\'s not-running state instead of the tables', () => {
    valueReport.value = structuredClone(valueFixture) as ValueData;
    valueSeries.value = structuredClone(seriesFixture) as ValueSeries;
    valueTokens.value = { running: false, reason: 'not started' };
    const { container } = render(<ValueTab />);
    expect(container.textContent).toContain('Value not running');
    expect(container.textContent).toContain('not started');
    expect(container.querySelector('.value-tokens-slot')).toBeNull();
  });
});
