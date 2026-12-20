import { scaleLinear } from 'd3-scale';
import { int } from '../batch/format';
import { BOTTOM, Bars, Plot, TOP, type Frame } from './plot';

/** x402 payments per bucket, as bars; their USD is in the readout only. */
export function X402Bars({ f }: { f: Frame }) {
  const { rows, step } = f;
  const unit = step === 60 ? 'minute' : `${step / 60} minutes`;
  const max = Math.max(0, ...rows.map((r) => r.b?.x402.payments ?? 0));
  const y = scaleLinear().domain([0, Math.max(1, max)]).nice(3).range([BOTTOM, TOP]);
  const ticks = y.ticks(3).filter(Number.isInteger);

  return (
    <section class="chart-card vchart vchart-x402" aria-label="x402 over time">
      <h2 class="chart-title">x402 · payments per {unit}</h2>
      <Plot f={f} note={max === 0 && rows.some((r) => r.b) ? 'No x402 payments in this window' : null}
        label={`Bar chart of x402 payments per ${unit}.`}
        yTicks={ticks.map((v) => ({ y: y(v), label: int(v) }))}>
        {(g) => <Bars g={g} rows={rows} step={step} base={BOTTOM} top={(b) => (b.x402.payments > 0 ? y(b.x402.payments) : null)} />}
      </Plot>
    </section>
  );
}
