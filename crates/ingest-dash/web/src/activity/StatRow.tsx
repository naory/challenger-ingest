import { snapshot } from '../store';
import { ValueStats } from './ValueStats';
import './activity.css';

const fmt = (n: number, d = 1) => n.toLocaleString('en-US', { minimumFractionDigits: d, maximumFractionDigits: d });

export function coverageText(c: { ledgers: { light: number; backfill: number; unknown: number }; gaps: number; not_aggregated: number }) {
  const present = c.ledgers.light + c.ledgers.backfill + c.ledgers.unknown;
  const total = present + c.gaps + c.not_aggregated;
  const pct = total === 0 ? '—' : `${Math.round((present / total) * 100)}%`;
  const na = c.not_aggregated > 0 ? ` · ${c.not_aggregated} not aggregated` : '';
  return `${pct} · ${c.gaps} gaps · ${c.ledgers.backfill} backfilled · ${c.ledgers.unknown} unknown${na}`;
}

/** Ingest coverage of the window, from the snapshot (shared by Activity and the Value tab). */
export function CoverageStat() {
  const s = snapshot.value;
  if (!s) return null;
  const c = s.coverage;
  const cov = c.gaps > 0 ? 'coral' : c.ledgers.backfill > 0 || c.ledgers.unknown > 0 || c.not_aggregated > 0 ? 'amber' : '';
  return (
    <div class={`stat cov ${cov}`}>
      <span class="k">Coverage</span>
      <span class="v sm num">
        <svg class="ico" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
          {cov === 'coral' ? <path d="M6 1 11 11H1z" fill="currentColor" /> : cov === 'amber' ? <path d="M6 1 11 6 6 11 1 6z" fill="currentColor" /> : <circle cx="6" cy="6" r="5" fill="currentColor" />}
        </svg>
        {coverageText(c)}
      </span>
    </div>
  );
}

export function StatRow() {
  const s = snapshot.value;
  if (!s) return null;
  const t = s.totals;
  return (
    <section class="stats act-stats" aria-label="Window statistics">
      <div class="stat"><span class="k">Txs / ledger</span><span class="v num">{fmt(t.txs_per_ledger)}</span></div>
      <div class="stat"><span class="k">Success</span><span class="v num">{fmt(t.success_rate * 100)}%</span></div>
      <div class="stat"><span class="k">Fees</span><span class="v num">{t.fees_per_hour_drops === null ? '—' : fmt(t.fees_per_hour_drops / 1e6, 2)}<small> XRP/h</small></span></div>
      <ValueStats link />
      <CoverageStat />
    </section>
  );
}
