import { effect, signal, untracked } from '@preact/signals';
import { fetchValue, type ValueReport, type Window } from '../api';
import { onVisible } from '../motion';
import { windowSel } from '../store';

export const valueReport = signal<ValueReport | null>(null);
export const valueError = signal<string | null>(null);
/** When the last good report arrived (Unix seconds); kept when a later refresh fails. */
export const valueAt = signal<number | null>(null);
/** The server caches each window for up to 10 s, so polling faster gains nothing. */
export const VALUE_POLL_MS = 10_000;

let lastSeq = 0;

/**
 * Fetches window `w`. A response is dropped when its window is no longer selected or when a
 * later request was started, so an older response never overwrites a newer one.
 */
export async function loadValue(w: Window = windowSel.peek()): Promise<void> {
  const seq = ++lastSeq;
  const current = () => seq === lastSeq && w === windowSel.peek();
  try {
    const r = await fetchValue(w);
    if (!current()) return;
    valueReport.value = r;
    valueError.value = null;
    valueAt.value = Math.floor(Date.now() / 1000);
  } catch (err) {
    if (current()) valueError.value = String(err);
  }
}

/**
 * Fetches now and every 10 s while the page is visible; fetches at once when the window changes
 * or the page becomes visible again. The caller runs it only while the Activity or Value tab is selected.
 * Returns a stopper.
 */
export function startValuePolling(): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => { clearInterval(timer); timer = undefined; };
  const kick = () => {
    stop();
    if (document.hidden) return;
    void loadValue();
    timer = setInterval(() => { void loadValue(); }, VALUE_POLL_MS);
  };
  const dispose = effect(() => {
    void windowSel.value;
    // An error belongs to the window it was fetched for.
    untracked(() => { valueError.value = null; kick(); });
  });
  const unsub = onVisible((hidden) => (hidden ? stop() : kick()));
  return () => { stop(); dispose(); unsub(); };
}
