import { loadError, loadSnapshot, snapshot, streamUp } from '../store';
import './boot.css';

type St = 'done' | 'active' | 'todo';
const ICON: Record<St, string> = { done: 'M3 8.5l3.2 3.2L13 4.8', active: 'M8 4.5V8l2.6 1.6', todo: 'M5 8h6' };

function Step({ label, st }: { label: string; st: St }) {
  return (
    <li class={`step step-${st}`}>
      <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
        <path d={ICON[st]} fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
      <span>{label}</span>
      <span class="sr-only">{st === 'done' ? ' (done)' : st === 'active' ? ' (in progress)' : ' (waiting)'}</span>
    </li>
  );
}

/** Boot and degraded-start screen: skeletons shaped like the final layout plus the real steps. */
export function Boot() {
  const s = snapshot.value;
  const err = loadError.value;
  const up = streamUp.value;
  const empty = s !== null && s.tip === null;
  const steps: [string, St][] = [
    ['Connecting', up ? 'done' : 'active'],
    ['Loading snapshot', s ? 'done' : err ? 'todo' : 'active'],
    ['Waiting for first ledger', s && !empty ? 'done' : s ? 'active' : 'todo'],
  ];
  return (
    <div class="boot">
      <ol class="steps" aria-label="Start-up progress">
        {steps.map(([l, st]) => <Step key={l} label={l} st={st} />)}
      </ol>
      {err && (
        <div class="boot-msg boot-err">
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" /></svg>
          <span>Could not load: {err}</span>
          <button type="button" class="btn" onClick={() => { void loadSnapshot(); }}>Retry</button>
        </div>
      )}
      {empty && !err && (
        <div class="boot-msg boot-empty">
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.2" fill="none" stroke="currentColor" stroke-width="1.6" /><path d="M8 4.5V8l2.6 1.6" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
          <span>No ledgers yet – is ingest-process running?</span>
        </div>
      )}
      <div class="skeletons" aria-hidden="true">
        <div class="skeleton sk-stats" />
        <div class="skeleton sk-chart" />
        <div class="skeleton sk-table" />
      </div>
    </div>
  );
}
