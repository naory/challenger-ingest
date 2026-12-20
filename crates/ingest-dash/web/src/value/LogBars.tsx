import { line } from 'd3-shape';
import { BOTTOM, Bars, Plot, SoloPoints, TOP, type Frame, type VRow } from './plot';
import { logScale, logTicks, usdTick } from './scale';

const LABEL = { paid: 'Paid', traded: 'Traded' } as const;
/** Positive values only: zero and unknown draw nothing on a log scale. */
const pos = (v: number | null | undefined) => (v !== null && v !== undefined && v > 0 ? v : null);

/**
 * Paid or Traded per bucket: a bar for the bucket's total USD and a line for its typical
 * (median) ledger, on one log scale so both read.
 */
export function LogBars({ f, kind }: { f: Frame; kind: 'paid' | 'traded' }) {
  const { rows, step } = f;
  const name = LABEL[kind];
  const unit = step === 60 ? 'minute' : `${step / 60} minutes`;
  const covered = rows.flatMap((r) => (r.b ? [r.b[kind]] : []));
  const y = logScale(covered.flatMap((m) => [m.usd, m.typical_usd]), [BOTTOM, TOP]);
  // A bucket with XRP value and no window price has no USD: drawn as nothing, and said so.
  const unknown = covered.some((m) => m.usd === null);
  // A window with no value ledgers is all breaks, not zero: no note (the breaks say it).
  const note = y !== null || covered.length === 0 ? null : unknown ? 'XRP price unknown' : 'No value moved';
  const ty = (r: VRow) => { const v = pos(r.b?.[kind].typical_usd); return y && v !== null ? y(v) : null; };

  return (
    <section class={`chart-card vchart vchart-${kind}`} aria-label={`${name} over time`}>
      <h2 class="chart-title">{name} · USD per {unit}<span class="unit"> · log scale</span></h2>
      <div class="legend">
        <span class="lg"><svg width="12" height="12" aria-hidden="true"><rect width="12" height="12" rx="2" class="sw-bar" /></svg>Total</span>
        <span class="lg"><svg width="16" height="12" aria-hidden="true"><path d="M1 6h14" class="sw-line" /></svg>Typical ledger</span>
        {unknown && y !== null ? <span class="lg warn">XRP price unknown</span> : null}
      </div>
      <Plot f={f} note={note}
        label={`Bar chart of ${name} in USD per ${unit} on a log scale, with the typical ledger as a line.`}
        yTicks={y ? logTicks(y).map((v) => ({ y: y(v), label: usdTick(v) })) : []}>
        {(g) => y === null ? null : (
          <>
            <Bars g={g} rows={rows} step={step} base={BOTTOM} top={(b) => { const v = pos(b[kind].usd); return v === null ? null : y(v); }} />
            <path class="typical" fill="none"
              d={line<VRow>().defined((r) => ty(r) !== null).x((r) => g.xc(r.t)).y((r) => ty(r)!)(rows) ?? ''} />
            <SoloPoints g={g} rows={rows} y={ty} />
          </>
        )}
      </Plot>
    </section>
  );
}
