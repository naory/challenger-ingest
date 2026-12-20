// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LedgerRow, Snapshot } from '../api';
import { setMotion } from '../motion';
import { clockOffsetS, snapshot, streamUp } from '../store';
import { Heartbeat } from './Heartbeat';

const T = 1_800_000_000;
const row = (seq: number, ago: number, source = 'light', tx = 10): LedgerRow =>
  ({ seq, hash: 'H' + seq, close_time: T - ago, tx_count: tx, source });
const snap = (cadence: LedgerRow[], over: Partial<Snapshot> = {}): Snapshot => ({
  server_time: T, window: '1h', bucket_secs: 60, tip: cadence.at(-1) ?? null, cadence,
  cadence_gaps: [], avg_close_s: 3.9, series: [],
  totals: { by_type: {}, txs: 0, ledgers: 0, txs_per_ledger: 0, success_rate: 0, fees_per_hour_drops: 0 },
  coverage: { ledgers: { light: 0, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
  ...over,
});

describe('heartbeat height variable', () => {
  it('publishes its height as --hb-h on the root element', () => {
    const spy = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(83);
    render(<Heartbeat />);
    expect(document.documentElement.style.getPropertyValue('--hb-h')).toBe('83px');
    spy.mockRestore();
  });
});

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(T * 1000);
  clockOffsetS.value = 0;
  streamUp.value = true;
  setMotion('full');
});
afterEach(() => {
  cleanup();
  snapshot.value = null;
  vi.useRealTimers();
});

describe('Heartbeat', () => {
  it('chip_text_per_state', () => {
    snapshot.value = snap([row(1, 3)]);
    const { container } = render(<Heartbeat />);
    expect(container.textContent).toContain('LIVE · verified by light node');
    act(() => { vi.advanceTimersByTime(31_000); }); // age 34 s
    expect(container.textContent).toContain('No new verified ledger for 34 s');
    expect(container.textContent).toContain('closed ~34 s ago');
    expect(container.textContent).not.toContain('LIVE');
    act(() => { streamUp.value = false; });
    expect(container.textContent).toContain('Dashboard offline');
  });

  it('unknown_tip_is_not_called_verified', () => {
    snapshot.value = snap([row(1, 3, 'unknown')]);
    const { container } = render(<Heartbeat />);
    expect(container.textContent).toContain('provenance unknown');
    expect(container.textContent).not.toContain('verified by light node');
    cleanup();
    snapshot.value = snap([row(1, 3, 'backfill')]);
    const r = render(<Heartbeat />);
    expect(r.container.textContent).toContain('backfilled');
    expect(r.container.textContent).not.toContain('verified by light node');
  });

  it('strip_marks_sources_and_gaps', () => {
    snapshot.value = snap([row(10, 12, 'light'), row(12, 8, 'backfill'), row(13, 4, 'unknown')], { cadence_gaps: [11] });
    const { container } = render(<Heartbeat />);
    const cols = [...container.querySelectorAll('.col')];
    expect(cols.map((c) => c.getAttribute('data-source'))).toEqual(['light', 'backfill', 'unknown']);
    expect(container.querySelectorAll('.gap')).toHaveLength(1);
  });

  it('ring_fires_only_on_new_tip', () => {
    snapshot.value = snap([row(1, 3)]);
    const { container } = render(<Heartbeat />);
    expect(container.querySelectorAll('.ring')).toHaveLength(0);
    act(() => { snapshot.value = snap([row(1, 3)]); });
    expect(container.querySelectorAll('.ring')).toHaveLength(0);
    act(() => { snapshot.value = snap([row(1, 3), row(2, 0)]); });
    expect(container.querySelectorAll('.ring')).toHaveLength(1);
    act(() => { snapshot.value = snap([row(1, 3), row(2, 0)]); });
    expect(container.querySelectorAll('.ring')).toHaveLength(1);
  });

  it('reduced_motion_has_no_ring', () => {
    setMotion('reduced');
    snapshot.value = snap([row(1, 3)]);
    const { container } = render(<Heartbeat />);
    act(() => { snapshot.value = snap([row(1, 3), row(2, 0)]); });
    expect(container.querySelectorAll('.ring')).toHaveLength(0);
  });

  it('ledger_number_is_not_aria_live', () => {
    snapshot.value = snap([row(1, 3)]);
    const { container } = render(<Heartbeat />);
    const live = container.querySelectorAll('[aria-live]');
    expect(live).toHaveLength(1);
    expect(live[0]!.closest('.chip')).not.toBeNull();
    expect(live[0]!.textContent).toBe(''); // empty while live: only stale/offline announce
  });

  it('non_light_live_tip_has_amber_mark_and_no_ring', () => {
    snapshot.value = snap([row(1, 3, 'unknown')]);
    const { container } = render(<Heartbeat />);
    expect(container.querySelector('.mark')!.className).toContain('mark-amber');
    expect(container.querySelector('.mark-verified')).toBeNull();
    act(() => { snapshot.value = snap([row(1, 3, 'unknown'), row(2, 0, 'backfill')]); });
    expect(container.querySelector('.mark')!.className).toContain('mark-amber');
    expect(container.querySelectorAll('.ring')).toHaveLength(0);
  });

  it('burst_of_tips_starts_at_most_3_animations_per_second', () => {
    snapshot.value = snap([row(1, 0)]);
    const { container } = render(<Heartbeat />);
    const started = new Set<string>();
    const cad = [row(1, 0)];
    for (let i = 2; i <= 11; i++) {
      cad.push(row(i, 0));
      act(() => { vi.advanceTimersByTime(95); snapshot.value = snap([...cad]); });
      const r = container.querySelector('.ring');
      if (r) started.add(r.getAttribute('data-seq')!);
    }
    expect(started.size).toBeGreaterThan(0);
    expect(started.size).toBeLessThanOrEqual(3);
  });

  it('seq_jump_does_not_animate', () => {
    snapshot.value = snap([row(1, 0)]);
    const { container } = render(<Heartbeat />);
    act(() => { snapshot.value = snap([row(1, 0), row(50, 0)]); });
    expect(container.querySelectorAll('.ring')).toHaveLength(0);
  });
});
