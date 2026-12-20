// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/preact';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import seriesFixture from '../__fixtures__/value-series-1h.json';
import valueFixture from '../__fixtures__/value-1h.json';
import type { ValueData, ValueSeries } from '../api';
import { snapOf, T0 } from '../activity/testutil';
import { valueAt, valueError, valueReport } from '../activity/value';
import { hhmm } from '../batch/format';
import { snapshot, windowSel } from '../store';
import { valueSeries, valueSeriesError } from './store';
import { ValueTab } from './ValueTab';

const data = (): ValueData => structuredClone(valueFixture) as ValueData;
const stat = (c: Element, k: string) =>
  [...c.querySelectorAll('.stat')].find((e) => e.querySelector('.k')!.textContent!.startsWith(k));
const statText = (c: Element, k: string) => stat(c, k)?.textContent ?? '';

beforeEach(() => {
  snapshot.value = snapOf([], {}, {
    coverage: { ledgers: { light: 90, backfill: 5, unknown: 0 }, gaps: 5, not_aggregated: 0, earliest_seq: null, backfill_servers: [] },
  });
});
afterEach(() => {
  cleanup();
  snapshot.value = null; valueReport.value = null; valueError.value = null; valueAt.value = null;
  valueSeries.value = null; valueSeriesError.value = null; windowSel.value = '1h';
});

describe('ValueTab headline', () => {
  it('shows Paid, Traded, x402, XRP price and Coverage, labels not links', () => {
    valueReport.value = data();
    valueSeries.value = structuredClone(seriesFixture) as ValueSeries;
    const { container } = render(<ValueTab />);
    const keys = [...container.querySelectorAll('.stat .k')].map((k) => k.textContent);
    expect(keys).toEqual(['Paid', 'Traded', 'x402', 'XRP price', 'Coverage']);
    expect(statText(container, 'Paid')).toContain('$4.1M');
    expect(statText(container, 'Traded')).toContain('$18.7k');
    expect(statText(container, 'x402')).toContain('133');
    expect(statText(container, 'Coverage')).toContain('95% · 5 gaps · 5 backfilled · 0 unknown');
    // On the Value tab itself the labels do not link to it.
    expect(container.querySelector('a[href="#value"]')).toBeNull();
    expect(container.querySelector('.value-charts')).not.toBeNull();
  });

  it('xrp_price_stat', () => {
    valueReport.value = data();
    const { container } = render(<ValueTab />);
    const t = statText(container, 'XRP price');
    expect(stat(container, 'XRP price')!.querySelector('.v')!.textContent).toBe('$0.758');
    expect(t).toContain('1,214 trades');
    expect(t).not.toContain('as of');
  });

  it('xrp_price_as_of_and_unknown', () => {
    valueReport.value = { ...data(), xrp_price: { value: 0.75, samples: 0, as_of: T0 - 7200 } };
    const a = render(<ValueTab />);
    expect(stat(a.container, 'XRP price')!.querySelector('.v')!.textContent).toBe('$0.750');
    expect(statText(a.container, 'XRP price')).toContain('0 trades');
    expect(statText(a.container, 'XRP price')).toContain(`as of ${hhmm(T0 - 7200)}`);
    cleanup();
    valueReport.value = { ...data(), xrp_price: { value: null, samples: 0, as_of: null } };
    const b = render(<ValueTab />);
    expect(stat(b.container, 'XRP price')!.querySelector('.v')!.textContent).toBe('–');
    expect(statText(b.container, 'XRP price')).toContain('XRP price unknown');
  });

  it('a price for another window is not shown under the selected one', () => {
    valueReport.value = data();
    windowSel.value = '6h';
    const { container } = render(<ValueTab />);
    expect(stat(container, 'XRP price')!.querySelector('.v')!.textContent).toBe('–');
    expect(stat(container, 'XRP price')!.querySelector('.sub')).toBeNull();
  });

  it('not_running_shows_reason', () => {
    valueReport.value = { running: false, reason: 'schema version mismatch' };
    const { container } = render(<ValueTab />);
    expect(container.textContent).toContain('Value not running');
    expect(container.textContent).toContain('schema version mismatch');
    expect(container.querySelector('.value-charts')).toBeNull();
    cleanup();
    valueReport.value = null;
    valueSeries.value = { running: false, reason: 'unavailable' };
    const b = render(<ValueTab />);
    expect(b.container.textContent).toContain('Value not running');
    expect(b.container.textContent).toContain('unavailable');
  });

  it('series loading and errors show in the chart slot', () => {
    valueReport.value = data();
    const { container } = render(<ValueTab />);
    expect(container.querySelector('.value-charts')!.textContent).toContain('Loading value over time');
    cleanup();
    valueSeriesError.value = 'Error: value series 502';
    const b = render(<ValueTab />);
    expect(b.container.querySelector('.value-charts')!.textContent).toContain('Could not load value over time: Error: value series 502');
  });
});
