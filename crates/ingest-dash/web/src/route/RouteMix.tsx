import type { RouteData } from '../api';
import { fmtShare, int } from '../batch/format';
import { ShareBar } from './ShareBar';

/**
 * Colours validated with the dataviz checker (dark, surface #0E1524, this adjacency order): all
 * checks pass, worst adjacent CVD dE 9.9. "Neither" is the neutral text-3.
 */
const KINDS = [
  { k: 'amm', label: 'AMM only', color: '#8B7BFF' },
  { k: 'book', label: 'DEX only', color: '#2FA8D4' },
  { k: 'both', label: 'AMM + DEX', color: '#4A64D8' },
  { k: 'none', label: 'Neither', color: '#7C8AA8' },
] as const;

const COMBINED = [
  { k: 'split', label: 'Split', what: 'one pair, filled partly by the AMM and partly by the DEX' },
  { k: 'multi_step', label: 'Multi-step', what: 'the AMM and the DEX traded different pairs' },
  { k: 'split_multi_step', label: 'Split + multi-step', what: 'several pairs, at least one filled by both' },
] as const;

/** How the swaps that used both venues combined them, as shares of those swaps. */
function Combined({ c, total }: { c: RouteData['combined']; total: number }) {
  if (total === 0) return null;
  const unclear = total - COMBINED.reduce((s, { k }) => s + c[k], 0);
  const rows: { label: string; what: string; n: number }[] = COMBINED.map(({ k, label, what }) => ({ label, what, n: c[k] }));
  if (unclear > 0) rows.push({ label: 'Unclear', what: 'the ledger does not show every pair traded', n: unclear });
  return (
    <div class="mix-kinds">
      <h3>Of the AMM + DEX swaps</h3>
      <ul>
        {rows.map(({ label, what, n }) => (
          <li key={label}><span class="kind num">{`${label} ${fmtShare(n / total)} · ${int(n)}`}</span><span class="what">{what}</span></li>
        ))}
      </ul>
    </div>
  );
}

/** What successful swaps traded with: one bar split into shares, every part named in its key. */
export function RouteMix({ routes, combined }: Pick<RouteData, 'routes' | 'combined'>) {
  const total = KINDS.reduce((s, { k }) => s + routes[k], 0);
  return (
    <section class="chart-card" aria-labelledby="mix-h">
      <h2 class="chart-title" id="mix-h">Route of successful swaps</h2>
      {total === 0 ? <p class="none-note">No successful swaps in this window</p> : (
        <>
          <ShareBar parts={KINDS.map((p) => ({ ...p, n: routes[p.k] }))} />
          <Combined c={combined} total={routes.both} />
          <p class="mix-note">DEX here means offers on the order book. Shares count swaps, not their value.</p>
        </>
      )}
    </section>
  );
}
