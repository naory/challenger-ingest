import { scaleLinear } from 'd3-scale';
import { line } from 'd3-shape';
import { BOTTOM, Plot, SoloPoints, TOP, type Frame, type VRow } from './plot';

const usd3 = (v: number) => `$${v.toLocaleString('en-US', { minimumFractionDigits: 3, maximumFractionDigits: 3 })}`;

/** The on-ledger XRP price per bucket (XRP-volume-weighted median of the bucket's trades); no trades, no point. */
export function PriceLine({ f }: { f: Frame }) {
  const { rows } = f;
  const pv = (r: VRow) => r.b?.price.value ?? null;
  const vals = rows.map(pv).filter((v): v is number => v !== null);
  const empty = vals.length === 0;
  let lo = empty ? 0 : Math.min(...vals);
  let hi = empty ? 1 : Math.max(...vals);
  if (!empty && hi - lo < 0.01) { lo -= 0.005; hi += 0.005; }
  const y = scaleLinear().domain([lo, hi]).nice(3).range([BOTTOM, TOP]);
  const py = (r: VRow) => { const v = pv(r); return v === null ? null : y(v); };

  return (
    <section class="chart-card vchart vchart-price" aria-label="XRP price over time">
      <h2 class="chart-title">XRP price · RLUSD per XRP<span class="unit"> · volume-weighted median of each bucket's on-ledger trades</span></h2>
      <Plot f={f} note={empty && rows.some((r) => r.b) ? 'No XRP/RLUSD trades in this window' : null}
        label="Line chart of the on-ledger XRP price in RLUSD per bucket."
        yTicks={empty ? [] : y.ticks(3).map((v) => ({ y: y(v), label: usd3(v) }))}>
        {(g) => empty ? null : (
          <>
            <path class="price" fill="none" d={line<VRow>().defined((r) => pv(r) !== null).x((r) => g.xc(r.t)).y((r) => py(r)!)(rows) ?? ''} />
            <SoloPoints g={g} rows={rows} y={py} />
          </>
        )}
      </Plot>
    </section>
  );
}
