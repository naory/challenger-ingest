import type { LiveKind } from '../time';

export type Tone = 'verified' | 'amber' | 'coral';

/** Source of the tip; anything else is treated as unknown, never as verified. */
export function sourceKind(s: string | undefined): 'light' | 'backfill' | 'unknown' {
  return s === 'light' || s === 'backfill' ? s : 'unknown';
}

export function chipFor(state: LiveKind, ageS: number, source: string | undefined): { tone: Tone; text: string; icon: 'check' | 'clock' | 'cross' | 'warn' } {
  const src = sourceKind(source);
  switch (state) {
    case 'offline': return { tone: 'coral', text: 'Dashboard offline', icon: 'cross' };
    case 'stale': return { tone: 'amber', text: `No new verified ledger for ${ageS} s`, icon: 'clock' };
    case 'empty': return { tone: 'amber', text: 'Waiting for the first ledger', icon: 'clock' };
    case 'live':
      if (src === 'light') return { tone: 'verified', text: 'LIVE · verified by light node', icon: 'check' };
      return {
        tone: 'amber', icon: 'warn',
        text: src === 'backfill' ? 'Latest ledger backfilled' : 'Latest ledger provenance unknown',
      };
  }
}

const ICONS = {
  check: 'M3 8.5l3.2 3.2L13 4.8',
  clock: 'M8 4.5V8l2.6 1.6',
  cross: 'M4.5 4.5l7 7M11.5 4.5l-7 7',
  warn: 'M8 4.5v4.2M8 11.3v.2',
} as const;

export function LiveChip({ state, ageS, source }: { state: LiveKind; ageS: number; source: string | undefined }) {
  const c = chipFor(state, ageS, source);
  return (
    <span class={`chip chip-${c.tone}`} data-state={state}>
      <svg class="chip-ico" viewBox="0 0 16 16" width="16" height="16" aria-hidden="true" focusable="false">
        {c.icon === 'clock' && <circle cx="8" cy="8" r="6.2" fill="none" stroke="currentColor" stroke-width="1.6" />}
        {c.icon === 'warn' && <path d="M8 1.8l6.6 11.6H1.4z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />}
        <path d={ICONS[c.icon]} fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
      </svg>
      <span>{c.text}</span>
      {/* The only live region: announces stale/offline transitions, not the per-second age. */}
      <span class="sr-only" role="status" aria-live="polite">
        {state === 'offline' ? 'Dashboard offline' : state === 'stale' ? 'No new verified ledger' : ''}
      </span>
    </span>
  );
}
