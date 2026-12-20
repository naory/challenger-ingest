import type { BatchTotals } from '../api';
import { fmtShare, fmtXrp, int } from './format';
import '../activity/activity.css';

export function BatchStats({ t }: { t: BatchTotals }) {
  const wastedPct = t.fee_drops > 0 ? ` (${fmtShare(t.wasted_fee_drops / t.fee_drops)})` : '';
  return (
    <section class="stats" aria-label="Batch statistics">
      <div class="stat"><span class="k">Batches</span><span class="v num">{int(t.batches)}</span></div>
      <div class="stat"><span class="k">Applied</span><span class="v num">{fmtShare(t.applied_share)}</span></div>
      <div class="stat">
        <span class="k">Wasted fees</span>
        <span class="v num">{fmtXrp(t.wasted_fee_drops)}<small> XRP{wastedPct}</small></span>
      </div>
      <div class="stat">
        <span class="k">Traders</span>
        <span class="v num">{int(t.traders)}<small> · senders {int(t.senders)}</small></span>
      </div>
    </section>
  );
}
