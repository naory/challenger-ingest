import { signal } from '@preact/signals';
import { fetchUnusual, type UnusualReport } from '../api';
import { onVisible } from '../motion';

export const unusualReport = signal<UnusualReport | null>(null);
export const unusualError = signal<string | null>(null);
/** Client time (Unix seconds) when `unusualReport` was last loaded. */
export const unusualAt = signal<number | null>(null);
/** The server caches its answer for up to 10 s, so polling faster gains nothing. */
export const UNUSUAL_POLL_MS = 10_000;

let lastSeq = 0;

/** Fetches the events. A response is dropped when a later request was started. */
export async function loadUnusual(): Promise<void> {
  const seq = ++lastSeq;
  try {
    const r = await fetchUnusual();
    if (seq !== lastSeq) return;
    unusualReport.value = r;
    unusualAt.value = Date.now() / 1000;
    unusualError.value = null;
  } catch (err) {
    if (seq === lastSeq) unusualError.value = String(err);
  }
}

/**
 * Fetches now and every 10 s while the page is visible, and at once when it becomes visible
 * again. The caller runs it only while the Events tab is selected. Returns a stopper.
 */
export function startUnusualPolling(): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => { clearInterval(timer); timer = undefined; };
  const kick = () => {
    stop();
    if (document.hidden) return;
    void loadUnusual();
    timer = setInterval(() => { void loadUnusual(); }, UNUSUAL_POLL_MS);
  };
  kick();
  const unsub = onVisible((hidden) => (hidden ? stop() : kick()));
  return () => { stop(); unsub(); };
}
