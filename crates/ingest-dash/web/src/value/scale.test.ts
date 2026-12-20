import { describe, expect, it } from 'vitest';
import { logFloor, logScale, logTicks, usdTick } from './scale';

describe('log scale rules', () => {
  it('floor is the largest power of ten at or below the smallest positive value, at least 0.01', () => {
    // 0.003 → 0.001, clamped to 0.01.
    expect(logFloor([0.003, 12, 4e6])).toBe(0.01);
    expect(logFloor([830, 4.1e6])).toBe(100);
    expect(logFloor([1000, 5])).toBe(1);
    expect(logFloor([1000])).toBe(1000);
    expect(logFloor([0.25, null, 0])).toBe(0.1);
  });

  it('no positive value: no scale ("No value moved")', () => {
    expect(logFloor([])).toBeNull();
    expect(logFloor([0, null, 0])).toBeNull();
    expect(logScale([0, null], [100, 0])).toBeNull();
  });

  it('the scale runs from the floor to at least the largest value', () => {
    const y = logScale([830, 4.1e6], [100, 0])!;
    expect(y.domain()[0]).toBe(100);
    expect(y.domain()[1]).toBeGreaterThanOrEqual(4.1e6);
    expect(y(100)).toBe(100);
    // One value draws one bar: the domain is never empty.
    const one = logScale([1000], [100, 0])!;
    expect(one.domain()[1]).toBeGreaterThan(one.domain()[0]!);
  });

  it('ticks are powers of ten, at most four, labelled in compact USD', () => {
    const t = logTicks(logScale([0.02, 4e6], [100, 0])!);
    expect(t.length).toBeLessThanOrEqual(4);
    for (const v of t) expect(Math.log10(v) % 1).toBeCloseTo(0);
    expect(usdTick(0.01)).toBe('$0.01');
    expect(usdTick(0.1)).toBe('$0.1');
    expect(usdTick(1000)).toBe('$1k');
    expect(usdTick(1e6)).toBe('$1M');
  });
});
