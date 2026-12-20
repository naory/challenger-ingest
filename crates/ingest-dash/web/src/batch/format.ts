export const int = (n: number) => n.toLocaleString('en-US');

const pad2 = (n: number) => String(n).padStart(2, '0');
/** Unix seconds as local `hh:mm`. */
export const hhmm = (t: number) => { const d = new Date(t * 1000); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`; };

/** `rDdCYqPZ…kxtzjs` → `rDdCY…tzjs`; short strings are kept whole. */
export const shortAccount = (a: string) => (a.length > 12 ? `${a.slice(0, 5)}…${a.slice(-4)}` : a);

/** Drops as XRP: 2 decimals, or 2 significant digits below 0.01. */
export function fmtXrp(drops: number): string {
  const x = drops / 1e6;
  if (x === 0) return '0';
  return x < 0.01
    ? x.toLocaleString('en-US', { maximumSignificantDigits: 2, maximumFractionDigits: 6 })
    : x.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
}

/**
 * A share in whole percent; `null` (no batches) is "–". Shares that would round to 0% or 100%
 * without being exactly that are "<1%" and ">99%".
 */
export function fmtShare(s: number | null): string {
  if (s === null) return '–';
  if (s > 0 && s < 0.005) return '<1%';
  if (s >= 0.995 && s < 1) return '>99%';
  return `${Math.round(s * 100)}%`;
}

export const MODE_LABEL: Record<string, string> = {
  all_or_nothing: 'All or nothing',
  only_one: 'Only one',
  until_failure: 'Until failure',
  independent: 'Independent',
  unknown: 'Unknown',
};
