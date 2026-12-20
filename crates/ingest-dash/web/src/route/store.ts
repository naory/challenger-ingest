import { effect, signal, untracked } from '@preact/signals';
import { fetchRoute, type RouteReport, type Window } from '../api';
import { onVisible } from '../motion';
import { windowSel } from '../store';

export const routeReport = signal<RouteReport | null>(null);
export const routeError = signal<string | null>(null);
/** Client time (Unix seconds) when `routeReport` was last loaded. */
export const routeAt = signal<number | null>(null);
/** The server caches each window for up to 10 s, so polling faster gains nothing. */
export const ROUTE_POLL_MS = 10_000;

let lastSeq = 0;

/**
 * Fetches window `w`. A response is dropped when its window is no longer selected or when a
 * later request was started, so an older response never overwrites a newer one.
 */
export async function loadRoute(w: Window = windowSel.peek()): Promise<void> {
  const seq = ++lastSeq;
  const current = () => seq === lastSeq && w === windowSel.peek();
  try {
    const r = await fetchRoute(w);
    if (!current()) return;
    routeReport.value = r;
    routeAt.value = Date.now() / 1000;
    routeError.value = null;
  } catch (err) {
    if (current()) routeError.value = String(err);
  }
}

/**
 * Fetches now and every 10 s while the page is visible; fetches at once when the window changes
 * or the page becomes visible again. The caller runs it only while the Swaps tab is selected.
 * Returns a stopper.
 */
export function startRoutePolling(): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => { clearInterval(timer); timer = undefined; };
  const kick = () => {
    stop();
    if (document.hidden) return;
    void loadRoute();
    timer = setInterval(() => { void loadRoute(); }, ROUTE_POLL_MS);
  };
  const dispose = effect(() => {
    void windowSel.value;
    // An error belongs to the window it was fetched for.
    untracked(() => { routeError.value = null; kick(); });
  });
  const unsub = onVisible((hidden) => (hidden ? stop() : kick()));
  return () => { stop(); dispose(); unsub(); };
}
