import { useMemo, useState } from 'preact/hooks';
import type { ValueBucket, ValueSeries } from '../api';
import { compactUsd, smallUsd } from '../activity/ValueStats';
import { fillBuckets } from '../batch/OutcomeChart';
import { hhmm, int } from '../batch/format';
import { LogBars } from './LogBars';
import { M, isPartial, type Frame, type VRow } from './plot';
import { PriceLine } from './PriceLine';
import { X402Bars } from './X402Bars';
import '../activity/activity.css';
import '../batch/batch.css';
import './value.css';

/**
 * Paid, Traded, XRP price and x402 over the window, on one time axis. Pointer or arrow keys on
 * any chart pick a bucket on all of them; one readout shows it.
 */
export function ValueCharts({ s }: { s: ValueSeries }) {
  const step = s.bucket_secs;
  const rows: VRow[] = useMemo(() => fillBuckets(s.series, step, s.window_start, s.window_end), [s.series, step, s.window_start, s.window_end]);
  const [selT, setSelT] = useState<number | null>(null);

  const last = rows.length - 1;
  let lastCovered = last;
  while (lastCovered >= 0 && !rows[lastCovered]!.b) lastCovered--;
  const found = selT === null ? -1 : rows.findIndex((r) => r.t === selT);
  // Unselected, the readout shows the newest covered bucket (none: nothing to read out).
  const idx = found >= 0 ? found : lastCovered;
  const setSel = (i: number | null) => setSelT(i === null ? null : rows[i]?.t ?? null);
  const f: Frame = {
    rows, step, idx,
    pick: (clientX, el, iw) => {
      const px = clientX - el.getBoundingClientRect().left;
      setSel(Math.min(last, Math.max(0, Math.floor(((px - M.l) / iw) * rows.length))));
    },
    onKey: (e) => {
      const from = idx >= 0 ? idx : last + 1;
      if (e.key === 'ArrowLeft') { setSel(Math.max(0, from - 1)); e.preventDefault(); }
      else if (e.key === 'ArrowRight') { setSel(Math.min(last, from + 1)); e.preventDefault(); }
      else if (e.key === 'Escape') setSel(null);
    },
  };
  const cur = idx >= 0 ? rows[idx] : undefined;

  return (
    <>
      <div class="legend value-key">
        <span class="lg"><svg width="12" height="12" aria-hidden="true"><rect width="12" height="12" rx="2" fill="#A3AFC8" fill-opacity="0.35" stroke="#A3AFC8" stroke-dasharray="2 2" /></svg>hatched: some ledgers of the bucket not processed</span>
        <span class="lg"><svg width="14" height="14" aria-hidden="true"><path d="M7 1 13 7 7 13 1 7z" fill="#A3AFC8" /></svg>break: no ledgers processed, no data drawn</span>
      </div>
      <div class="readout value-charts-readout" role="status" aria-live="off">
        {cur ? <Readout row={cur} latest={idx === last} /> : 'No ledgers processed in this window'}
      </div>
      <LogBars f={f} kind="paid" />
      <LogBars f={f} kind="traded" />
      <PriceLine f={f} />
      <X402Bars f={f} />
    </>
  );
}

const usdOr = (n: number | null) => (n === null ? 'XRP price unknown' : compactUsd(n));

function Measure({ name, m }: { name: string; m: ValueBucket['paid'] }) {
  return (
    <li>
      <span>
        {name} <span class="num">{usdOr(m.usd)}</span>
        <span class="unit"> · typical ledger </span><span class="num">{usdOr(m.typical_usd)}</span>
        {m.unpriced > 0 ? <><span class="unit"> · </span><span class="num">{int(m.unpriced)}</span><span class="unit"> in other tokens</span></> : null}
      </span>
    </li>
  );
}

function Readout({ row, latest }: { row: VRow; latest: boolean }) {
  const when = `${hhmm(row.t)}${latest ? ' (latest)' : ''}`;
  const b = row.b;
  if (!b) return <div><b class="num">{when}</b> · <span class="warn">no ledgers processed; not counted as zero</span></div>;
  const p = b.price;
  return (
    <div>
      <b class="num">{when}</b>
      {' · '}
      {isPartial(b)
        ? <span class="warn num">{int(b.ledgers)} of {int(b.expected!)} ledgers</span>
        : <span class="num">{int(b.ledgers)} {b.ledgers === 1 ? 'ledger' : 'ledgers'}</span>}
      <ul>
        <Measure name="Paid" m={b.paid} />
        <Measure name="Traded" m={b.traded} />
        <li>
          {p.value === null
            ? <span>XRP price: no trades</span>
            : <span>XRP <span class="num">${p.value.toLocaleString('en-US', { minimumFractionDigits: 3, maximumFractionDigits: 3 })}</span><span class="unit"> · </span><span class="num">{int(p.samples)}</span><span class="unit"> {p.samples === 1 ? 'trade' : 'trades'}</span></span>}
        </li>
        <li>
          <span><span class="num">{int(b.x402.payments)}</span> x402 {b.x402.payments === 1 ? 'payment' : 'payments'}<span class="unit"> · </span><span class="num">{smallUsd(b.x402.usd)}</span></span>
        </li>
      </ul>
    </div>
  );
}
