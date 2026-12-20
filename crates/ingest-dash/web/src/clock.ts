import { signal } from '@preact/signals';
import { onVisible } from './motion';

/** Client wall clock in ms, refreshed once per second by one shared timer. */
export const now = signal(Date.now());

let timer: ReturnType<typeof setInterval> | undefined;
let users = 0;
let unsub: (() => void) | undefined;

function run() {
  now.value = Date.now();
  timer ??= setInterval(() => { now.value = Date.now(); }, 1000);
}
function pause() {
  clearInterval(timer);
  timer = undefined;
}

/** Starts the shared 1 s timer (ref-counted). Pauses while hidden, resumes at once on visibility. */
export function startClock(): () => void {
  if (users++ === 0) {
    unsub = onVisible((hidden) => (hidden ? pause() : run()));
    if (!document.hidden) run();
  }
  return () => {
    if (--users === 0) { pause(); unsub?.(); unsub = undefined; }
  };
}
