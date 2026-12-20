import type { BatchData, PairRow, PatternRow, TraderRow } from '../api';
import { BatchStats } from './BatchStats';
import { windowSel } from '../store';
import { fmtShare, fmtXrp, hhmm, int } from './format';
import { OutcomeChart } from './OutcomeChart';
import { Account, RankTable, type Col } from './RankTable';
import { Shape } from './Shape';
import { batchAt, batchError, batchReport } from './store';
import '../activity/activity.css';
import './batch.css';

const count = { label: 'Count', num: true, cell: (r: { count: number }) => int(r.count) };
const applied = { label: 'Applied', num: true, cell: (r: { applied_share: number | null }) => fmtShare(r.applied_share) };

const PATTERN_COLS: Col<PatternRow>[] = [{ label: 'Pattern', cell: (r) => <span class="pattern">{r.pattern}</span> }, count, applied];
const TRADER_COLS: Col<TraderRow>[] = [
  { label: 'Trader', cell: (r) => <Account a={r.trader} /> },
  { label: 'Batches', num: true, cell: (r) => int(r.count) },
  { label: 'Senders', num: true, wide: true, cell: (r) => int(r.senders) },
  applied,
  { label: 'Fees (XRP)', num: true, wide: true, cell: (r) => fmtXrp(r.fee_drops) },
];
const PAIR_COLS: Col<PairRow>[] = [{ label: 'Assets', cell: (r) => <span title={r.assets.join(' / ')}>{r.label}</span> }, count, applied];

function Running({ r }: { r: BatchData }) {
  return (
    <>
      <BatchStats t={r.totals} />
      <p class="explainer">A batch's own result is always success; outcome here counts the transactions inside it.</p>
      <OutcomeChart r={r} />
      <div class="batch-grid">
        <RankTable id="patterns-h" title="Patterns" cols={PATTERN_COLS} rows={r.patterns} rowKey={(p) => p.pattern} empty="No batches in this window" />
        <RankTable id="traders-h" title="Who's behind it" cols={TRADER_COLS} rows={r.traders} rowKey={(t) => t.trader} empty="No batches in this window" />
        <RankTable id="pairs-h" title="Token pairs" cols={PAIR_COLS} rows={r.pairs} rowKey={(p) => p.assets.join(' / ')} empty="No asset amounts in this window" />
        <Shape s={r.shape} />
      </div>
    </>
  );
}

/** The Batch tab body: renders the latest `/api/batch` report (polling is started by the app). */
export function BatchTab() {
  const r = batchReport.value;
  const err = batchError.value;
  const at = batchAt.value;
  const sel = windowSel.value;
  if (!r) {
    return <section class="chart-card batch-state" aria-live="polite">{err ? `Could not load batch analysis: ${err}` : 'Loading batch analysis…'}</section>;
  }
  // The report shown is not the one asked for: say so rather than pass old data off as current.
  const stale = err
    ? `Showing data from ${at === null ? 'earlier' : hhmm(at)}; refresh failed`
    : r.running && r.window !== sel ? `Loading ${sel}…` : null;
  return (
    <>
      {stale === null ? null : <p class="stale-note" role="status">{stale}</p>}
      {r.running ? <Running r={r} /> : (
        <section class="chart-card batch-state">
          <p class="state-title">Batch analysis is not running</p>
          <p class="reason">{r.reason}</p>
        </section>
      )}
    </>
  );
}
