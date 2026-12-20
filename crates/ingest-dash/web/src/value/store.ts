import { effect, signal, untracked } from '@preact/signals';
import { fetchValueSeries, fetchValueTokens, type ValueSeriesReport, type ValueTokensReport, type Window } from '../api';
import { onVisible } from '../motion';
import { windowSel } from '../store';

export const valueSeries = signal<ValueSeriesReport | null>(null);
export const valueSeriesError = signal<string | null>(null);
/** Client time (Unix seconds) when `valueSeries` was last loaded. */
export const valueSeriesAt = signal<number | null>(null);
/** The server caches each window for up to 10 s, so polling faster gains nothing. */
export const VALUE_SERIES_POLL_MS = 10_000;

/** The token tables (`/api/value/tokens`), polled with the series. */
export const valueTokens = signal<ValueTokensReport | null>(null);
export const valueTokensError = signal<string | null>(null);
/** Client time (Unix seconds) when `valueTokens` was last loaded. */
export const valueTokensAt = signal<number | null>(null);

let lastSeq = 0;
let lastTokensSeq = 0;

/**
 * Fetches window `w`. A response is dropped when its window is no longer selected or when a
 * later request was started, so an older response never overwrites a newer one.
 */
export async function loadValueSeries(w: Window = windowSel.peek()): Promise<void> {
  const seq = ++lastSeq;
  const current = () => seq === lastSeq && w === windowSel.peek();
  try {
    const r = await fetchValueSeries(w);
    if (!current()) return;
    valueSeries.value = r;
    valueSeriesAt.value = Date.now() / 1000;
    valueSeriesError.value = null;
  } catch (err) {
    if (current()) valueSeriesError.value = String(err);
  }
}

/** Fetches the token tables for window `w`, with the same stale-response rule as the series. */
export async function loadValueTokens(w: Window = windowSel.peek()): Promise<void> {
  const seq = ++lastTokensSeq;
  const current = () => seq === lastTokensSeq && w === windowSel.peek();
  try {
    const r = await fetchValueTokens(w);
    if (!current()) return;
    valueTokens.value = r;
    valueTokensAt.value = Date.now() / 1000;
    valueTokensError.value = null;
  } catch (err) {
    if (current()) valueTokensError.value = String(err);
  }
}

const loadAll = () => { void loadValueSeries(); void loadValueTokens(); };

/**
 * Fetches the series and the token tables now and every 10 s while the page is visible; fetches
 * at once when the window changes or the page becomes visible again. The caller runs it only
 * while the Value tab is selected. Returns a stopper.
 */
export function startValueSeriesPolling(): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => { clearInterval(timer); timer = undefined; };
  const kick = () => {
    stop();
    if (document.hidden) return;
    loadAll();
    timer = setInterval(loadAll, VALUE_SERIES_POLL_MS);
  };
  const dispose = effect(() => {
    void windowSel.value;
    // An error belongs to the window it was fetched for.
    untracked(() => { valueSeriesError.value = null; valueTokensError.value = null; kick(); });
  });
  const unsub = onVisible((hidden) => (hidden ? stop() : kick()));
  return () => { stop(); dispose(); unsub(); };
}
