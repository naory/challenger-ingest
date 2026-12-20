// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ActivityChart, sourceText } from './ActivityChart';
import { coverageText, StatRow } from './StatRow';
import { bucket, snapOf, T0 } from './testutil';
import { now } from '../clock';
import { setMotion } from '../motion';
import { clockOffsetS, snapshot, streamUp } from '../store';

afterEach(() => { cleanup(); snapshot.value = null; });

describe('ActivityChart', () => {
  it('title_names_the_source_honestly', () => {
    const s0 = snapOf([bucket(T0, { Payment: 3 }, 4, 4)], { Payment: 3 });
    const s = { ...s0, coverage: { ...s0.coverage, ledgers: { light: 4, backfill: 0, unknown: 0 } } };
    snapshot.value = s;
    const a = render(<ActivityChart />);
    expect(a.container.textContent).toContain('Activity by type · txs per minute · last 1 h · source: light node');
    cleanup();
    snapshot.value = { ...s, coverage: { ...s.coverage, ledgers: { light: 4, backfill: 2, unknown: 1 } } };
    const b = render(<ActivityChart />);
    expect(b.container.textContent).toContain('source: light node + backfill + unknown provenance');
  });

  it('partial_is_hatched_and_readout_says_n_of_m', () => {
    snapshot.value = snapOf([bucket(T0, { Payment: 3 }, 4, 4), bucket(T0 + 60, { Payment: 3 }, 3, 4)], { Payment: 6 });
    const { container } = render(<ActivityChart />);
    expect(container.querySelectorAll('.hatch-col').length).toBe(1);
    fireEvent.keyDown(container.querySelector('svg[role="img"]')!, { key: 'ArrowLeft' });
    fireEvent.keyDown(container.querySelector('svg[role="img"]')!, { key: 'ArrowRight' });
    expect(container.querySelector('.readout')!.textContent).toContain('3 of 4 ledgers');
  });

  it('missing_is_a_labelled_break_not_zero', () => {
    snapshot.value = snapOf([bucket(T0, { Payment: 3 }, 4, 4), bucket(T0 + 60, {}, 0, 0, 0), bucket(T0 + 120, { Payment: 3 }, 4, 4)], { Payment: 6 },
      { coverage: { ledgers: { light: 8, backfill: 0, unknown: 0 }, gaps: 1, not_aggregated: 0, earliest_seq: null, backfill_servers: [] } });
    const { container } = render(<ActivityChart />);
    expect(container.querySelectorAll('.break-col').length).toBe(1);
    expect(container.textContent).toContain('gap');
  });

  it('undecoded_shows_in_the_legend_as_other', () => {
    const types = { A: 9, B: 8, C: 7, D: 6, E: 5, F: 4, G: 3, UNDECODED: 2 };
    snapshot.value = snapOf([bucket(T0, types, 4, 4)], types);
    const { container } = render(<ActivityChart />);
    expect(container.textContent).toContain('Other');
    expect(container.textContent).not.toContain('UNDECODED');
  });
});


describe('ActivityChart fixes', () => {
  const gapSnap = () => snapOf([bucket(T0, { Payment: 3 }, 4, 4), bucket(T0 + 60, {}, 0, 0), bucket(T0 + 120, { Payment: 3 }, 4, 4), bucket(T0 + 180, { Payment: 5 }, 4, 4), bucket(T0 + 240, { Payment: 4 }, 4, 4)], { Payment: 15 });

  it('isolated_bucket_between_gaps_still_draws_data', () => {
    snapshot.value = gapSnap();
    const { container } = render(<ActivityChart />);
    // first bucket is a run of one: drawn as a marker, not dropped
    expect(container.querySelectorAll('.solo').length).toBeGreaterThan(0);
    const paths = [...container.querySelectorAll('path')].filter((p) => (p.getAttribute('d') ?? '').length > 4 && p.getAttribute('stroke-width') === '2');
    expect(paths.length).toBeGreaterThan(0);
  });

  it('breaks_and_partials_have_title_aria_and_a_key', () => {
    snapshot.value = snapOf([bucket(T0, { Payment: 3 }, 4, 4), bucket(T0 + 60, {}, 0, 0), bucket(T0 + 120, { Payment: 3 }, 3, 4)], { Payment: 6 });
    const { container } = render(<ActivityChart />);
    const brk = container.querySelector('.break-col')!;
    expect(brk.getAttribute('aria-label')).toContain('gap');
    expect(brk.querySelector('title')!.textContent).toContain('gap');
    const part = container.querySelector('.hatch-col')!;
    expect(part.getAttribute('aria-label')).toContain('3 of 4 ledgers');
    const key = container.querySelector('.break-key')!.textContent!;
    expect(key).toContain('gap');
    expect(key).toContain('not aggregated');
    expect(key).toContain('partial: n of m ledgers');
  });

  it('selection_survives_data_changes_by_timestamp', () => {
    snapshot.value = gapSnap();
    const { container } = render(<ActivityChart />);
    const svg = container.querySelector('svg[role="img"]')!;
    act(() => { fireEvent.keyDown(svg, { key: 'ArrowLeft' }); });
    expect(container.querySelector('.readout')!.textContent).not.toContain('(latest)');
    act(() => { snapshot.value = snapOf([bucket(T0 + 9000, { Payment: 1 }, 4, 4)], { Payment: 1 }); });
    const r = container.querySelector('.readout')!.textContent!;
    expect(r).not.toContain('No data');
    expect(r).toContain('4 of 4 ledgers');
  });

  it('readout_is_per_minute_like_the_chart', () => {
    snapshot.value = snapOf([bucket(T0, { Payment: 300 }, 75, 75)], { Payment: 300 }, { bucket_secs: 300 });
    const { container } = render(<ActivityChart />);
    const r = container.querySelector('.readout')!.textContent!;
    expect(r).toContain('txs/min');
    expect(r).toMatch(/Payment\s*60/);
  });
});

describe('StatRow', () => {
  it('shows_stats_and_coverage_states', () => {
    const s = snapOf([], {}, {
      totals: { by_type: {}, txs: 10, ledgers: 4, txs_per_ledger: 12.34, success_rate: 0.987, fees_per_hour_drops: 2_500_000 },
      coverage: { ledgers: { light: 90, backfill: 5, unknown: 0 }, gaps: 5, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
    });
    snapshot.value = s;
    const { container } = render(<StatRow />);
    const t = container.textContent!;
    expect(t).toContain('12.3');
    expect(t).toContain('98.7%');
    expect(t).toContain('2.5');
    expect(t).toContain('95% · 5 gaps · 5 backfilled · 0 unknown');
    expect(container.querySelector('.cov.coral')).not.toBeNull();
  });

  it('not_aggregated_is_named_and_amber', () => {
    snapshot.value = snapOf([], {}, {
      coverage: { ledgers: { light: 90, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 10, earliest_seq: null, backfill_servers: [] },
    });
    const { container } = render(<StatRow />);
    expect(container.textContent).toContain('90% · 0 gaps · 0 backfilled · 0 unknown · 10 not aggregated');
    expect(container.querySelector('.cov.amber')).not.toBeNull();
    expect(coverageText({ ledgers: { light: 1, backfill: 0, unknown: 0 }, gaps: 0, not_aggregated: 0 })).not.toContain('not aggregated');
  });

  it('fees_without_covered_time_show_a_dash_not_zero', () => {
    snapshot.value = snapOf([], {}, {
      totals: { by_type: {}, txs: 0, ledgers: 0, txs_per_ledger: 0, success_rate: 0, fees_per_hour_drops: null },
    });
    const { container } = render(<StatRow />);
    const fees = [...container.querySelectorAll('.stat')].find((e) => e.textContent!.includes('Fees'))!;
    expect(fees.textContent).toContain('—');
    expect(fees.textContent).not.toMatch(/0\.00/);
  });
});

describe('sourceText', () => {
  it('names light node only when light ledgers are present', () => {
    expect(sourceText({ light: 0, backfill: 0, unknown: 3 })).toBe('unknown provenance');
    expect(sourceText({ light: 0, backfill: 2, unknown: 0 })).toBe('backfill');
    expect(sourceText({ light: 1, backfill: 2, unknown: 0 })).toBe('light node + backfill');
    expect(sourceText({ light: 0, backfill: 0, unknown: 0 })).not.toContain('light node');
  });
});

describe('tip glow', () => {
  const tipRow = (seq: number) => ({ seq, hash: 'H' + seq, close_time: T0 + 30, tx_count: 1, source: 'light' });
  const glowSnap = (seq: number) => snapOf([bucket(T0, { Payment: 3 }, 4, 4)], { Payment: 3 }, { tip: tipRow(seq) });
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime((T0 + 32) * 1000);
    now.value = Date.now();
    clockOffsetS.value = 0;
    streamUp.value = true;
    setMotion('full');
  });
  afterEach(() => { vi.useRealTimers(); streamUp.value = false; });

  it('glows_once_per_new_tip_only_while_live', () => {
    snapshot.value = glowSnap(1);
    const { container } = render(<ActivityChart />);
    expect(container.querySelector('.tip-glow.glow')).toBeNull(); // first paint: no new ledger yet
    act(() => { snapshot.value = glowSnap(2); });
    const g = container.querySelector('.tip-glow.glow');
    expect(g).not.toBeNull();
    expect(g!.getAttribute('data-seq')).toBe('2');
    act(() => { streamUp.value = false; });
    expect(container.querySelector('.tip-glow.glow')).toBeNull(); // offline: no animation
    act(() => { snapshot.value = glowSnap(3); });
    expect(container.querySelector('.tip-glow.glow')).toBeNull();
  });

  it('reduced_motion_has_no_glow', () => {
    setMotion('reduced');
    snapshot.value = glowSnap(1);
    const { container } = render(<ActivityChart />);
    act(() => { snapshot.value = glowSnap(2); });
    expect(container.querySelector('.tip-glow.glow')).toBeNull();
    expect(container.querySelector('.tip-glow')).not.toBeNull();
  });
});
