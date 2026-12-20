import { scaleLog, type ScaleLogarithmic } from 'd3-scale';
import { compactUsd } from '../activity/ValueStats';

/** The log axis never starts below one cent. */
export const LOG_MIN = 0.01;

/**
 * The largest power of ten at or below the smallest positive value, at least $0.01; `null` when
 * no value is positive (zero and unknown values draw nothing).
 */
export function logFloor(values: readonly (number | null)[]): number | null {
  let min = Infinity;
  for (const v of values) if (v !== null && v > 0 && v < min) min = v;
  if (min === Infinity) return null;
  let k = Math.floor(Math.log10(min));
  // Guard the float edge: log10 of an exact power of ten may land just below the integer.
  if (10 ** (k + 1) <= min) k++;
  return Math.max(LOG_MIN, Number((10 ** k).toPrecision(1)));
}

/**
 * A log scale from the floor to at least the largest value (at least a decade, so one value
 * still draws one bar), mapped onto `range` (bottom, top); `null` when nothing is positive.
 */
export function logScale(values: readonly (number | null)[], range: [number, number]): ScaleLogarithmic<number, number> | null {
  const lo = logFloor(values);
  if (lo === null) return null;
  let hi = lo * 10;
  for (const v of values) if (v !== null && v > hi) hi = v;
  return scaleLog().domain([lo, hi]).range(range).clamp(true);
}

/** Powers of ten inside the scale's domain, thinned to at most four. */
export function logTicks(y: ScaleLogarithmic<number, number>): number[] {
  const [lo, hi] = y.domain() as [number, number];
  const decades: number[] = [];
  for (let k = Math.round(Math.log10(lo)); 10 ** k <= hi * (1 + 1e-9); k++) decades.push(Number((10 ** k).toPrecision(1)));
  const every = Math.ceil(decades.length / 4);
  return decades.filter((_, i) => (decades.length - 1 - i) % every === 0);
}

/** Axis label: `$0.01`, `$0.1`, then compact USD (`$100`, `$1k`, `$1M`). */
export const usdTick = (v: number): string => (v < 1 ? `$${v}` : compactUsd(v));
