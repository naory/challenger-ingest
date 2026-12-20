import { signal } from '@preact/signals';

export type Motion = 'full' | 'reduced';
const KEY = 'motion';

const osReduced = (): boolean =>
  typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
const stored = (): string | null => {
  try { return localStorage.getItem(KEY); } catch { return null; }
};
const compute = (): boolean => stored() === 'reduced' || osReduced();

/** OS `prefers-reduced-motion` OR the in-app switch (`localStorage.motion === 'reduced'`). */
export const reducedMotion = signal(compute());
/** True while the tab is hidden; animations pause. */
export const pageHidden = signal(typeof document !== 'undefined' && document.hidden);

export function setMotion(m: Motion): void {
  try { localStorage.setItem(KEY, m); } catch { /* storage unavailable */ }
  reducedMotion.value = m === 'reduced' || osReduced();
}

/** Calls `cb(hidden)` on every visibility change. Returns an unsubscriber. */
export function onVisible(cb: (hidden: boolean) => void): () => void {
  const h = () => cb(document.hidden);
  document.addEventListener('visibilitychange', h);
  return () => document.removeEventListener('visibilitychange', h);
}

if (typeof document !== 'undefined') {
  onVisible((h) => { pageHidden.value = h; });
  if (typeof matchMedia === 'function') {
    matchMedia('(prefers-reduced-motion: reduce)').addEventListener?.('change', () => {
      reducedMotion.value = compute();
    });
  }
}
