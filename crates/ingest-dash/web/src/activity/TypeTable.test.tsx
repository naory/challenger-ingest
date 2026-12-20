// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { snapshot, loadSnapshot, windowSel, wireEvents } from '../store';
import { setMotion } from '../motion';
import { bucket, snapOf, T0 } from './testutil';
import { sparkPath } from './Sparkline';
import { TypeTable } from './TypeTable';

const names = (c: Element) => [...c.querySelectorAll('tbody th[scope="row"] .tname')].map((e) => e.textContent);
const load = async (s: unknown) => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(s), { status: 200 })));
  await act(async () => { await loadSnapshot(); });
};

beforeEach(() => { windowSel.value = '1h'; setMotion('full'); });
afterEach(() => { cleanup(); snapshot.value = null; vi.unstubAllGlobals(); });

describe('TypeTable', () => {
  it('table_lists_every_type_including_undecoded', async () => {
    const types = { Payment: 100, OfferCreate: 80, TrustSet: 60, AccountSet: 50, NFTokenMint: 40, Clawback: 30, UNDECODED: 5, BrandNewType: 1 };
    await load(snapOf([bucket(T0 - 120, types, 4, 15)], types));
    const { container } = render(<TypeTable />);
    expect(container.querySelector('table')).not.toBeNull();
    expect(names(container)).toEqual(['Payment', 'OfferCreate', 'TrustSet', 'AccountSet', 'NFTokenMint', 'Clawback', 'UNDECODED', 'BrandNewType']);
  });

  it('table_does_not_reorder_while_hovered', async () => {
    await load(snapOf([], { A: 10, B: 5 }));
    const { container } = render(<TypeTable />);
    expect(names(container)).toEqual(['A', 'B']);
    const table = container.querySelector('table')!;
    fireEvent(table, new Event('pointerenter'));
    await load(snapOf([], { A: 1, B: 50 }));
    expect(names(container)).toEqual(['A', 'B']);
    fireEvent(table, new Event('pointerleave'));
    expect(names(container)).toEqual(['B', 'A']);
  });

  it('live_events_update_counts_but_never_reorder', async () => {
    await load(snapOf([], { A: 10, B: 5 }));
    const { container } = render(<TypeTable />);
    act(() => { snapshot.value = snapOf([], { A: 1, B: 50, C: 3 }); });
    expect(names(container)).toEqual(['A', 'B', 'C']);
    expect(container.querySelector('tbody tr:nth-child(2)')!.textContent).toContain('50');
  });

  it('empty_then_populated_renders_without_hook_errors', async () => {
    const { container } = render(<TypeTable />);
    expect(container.querySelector('table')).toBeNull();
    await load(snapOf([], { A: 2 }));
    expect(names(container)).toEqual(['A']);
  });

  it('keyboard_focus_in_table_freezes_order', async () => {
    await load(snapOf([], { A: 10, B: 5 }));
    const { container } = render(<TypeTable />);
    const btn = container.querySelector('button.sort') as HTMLElement;
    fireEvent.focusIn(btn);
    await load(snapOf([], { A: 1, B: 50 }));
    expect(names(container)).toEqual(['A', 'B']);
    fireEvent.focusOut(btn);
    expect(names(container)).toEqual(['B', 'A']);
  });

  it('24h_event_triggered_refetch_does_not_reorder', async () => {
    windowSel.value = '24h';
    const mk = (types: Record<string, number>) => snapOf([], types, {
      window: '24h', bucket_secs: 300, tip: { seq: 1, hash: 'h', close_time: T0, tx_count: 1, source: 'light' },
    });
    await load(mk({ A: 10, B: 5 }));
    const { container } = render(<TypeTable />);
    const ls: Record<string, (e: unknown) => void> = {};
    vi.stubGlobal('EventSource', class { readyState = 0; addEventListener(n: string, f: (e: unknown) => void) { ls[n] = f; } close() {} });
    vi.useFakeTimers();
    const stop = wireEvents();
    const f = vi.fn(async () => new Response(JSON.stringify(mk({ A: 1, B: 50 })), { status: 200 }));
    vi.stubGlobal('fetch', f);
    const row = { seq: 2, hash: 'h2', close_time: T0 + 4, tx_count: 1, source: 'light', minute: bucket(T0, { A: 1 }, 1, 15) };
    act(() => { ls.ledger!({ data: JSON.stringify(row) }); });
    await act(async () => { await vi.advanceTimersByTimeAsync(31_000); });
    expect(f).toHaveBeenCalledTimes(1); // the real refetch ran
    expect(container.querySelector('tbody tr:nth-child(2)')!.textContent).toContain('50'); // counts updated
    expect(names(container)).toEqual(['A', 'B']); // order did not
    stop();
    vi.useRealTimers();
    // a resync (manual/forced load) does reorder
    await load(mk({ A: 1, B: 50 }));
    expect(names(container)).toEqual(['B', 'A']);
  });

  it('header_button_sorts_by_name', async () => {
    await load(snapOf([], { B: 10, A: 5 }));
    const { container, getByRole } = render(<TypeTable />);
    fireEvent.click(getByRole('button', { name: /^Type/ }));
    expect(names(container)).toEqual(['A', 'B']);
    expect(container.querySelector('th[aria-sort]')!.getAttribute('aria-sort')).toBe('ascending');
  });

  it('shows share and tes/tec/other split', async () => {
    await load(snapOf([], { A: 75, B: 25 }));
    const { container } = render(<TypeTable />);
    expect(container.querySelector('tbody tr')!.textContent).toContain('75%');
    expect(container.querySelector('tbody tr')!.textContent).toContain('100% / 0% / 0%');
  });
});

describe('sparkPath', () => {
  it('breaks the line at missing buckets', () => {
    const d = sparkPath([1, 2, undefined, 3, 4], 100, 40);
    expect(d.match(/M/g)).toHaveLength(2);
  });
  it('a lone point still draws', () => {
    expect(sparkPath([undefined, 3, undefined], 100, 40)).toMatch(/M/);
  });
});
