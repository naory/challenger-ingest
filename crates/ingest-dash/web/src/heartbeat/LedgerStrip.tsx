import { scaleBand, scaleLinear } from 'd3-scale';
import type { LedgerRow } from '../api';
import { reducedMotion } from '../motion';
import { sourceKind } from './LiveChip';

const W = 512;
const H = 40;

/** Up to 256 columns, one per ledger, height = tx_count. Pure SVG; marks carry data attributes. */
export function LedgerStrip({ cadence, gaps, slide }: { cadence: LedgerRow[]; gaps: number[]; slide: boolean }) {
  const rows = cadence.slice(-256);
  if (rows.length === 0) return <svg class="strip" viewBox={`0 0 ${W} ${H}`} role="img" aria-label="No ledgers yet" />;
  const x = scaleBand<number>().domain(rows.map((_, i) => i)).range([0, W]).paddingInner(0.2);
  const step = x.step();
  const bw = x.bandwidth();
  const max = Math.max(1, ...rows.map((r) => r.tx_count));
  const y = scaleLinear().domain([0, max]).range([0, H - 3]);
  const first = rows[0]!.seq;
  const last = rows[rows.length - 1]!.seq;
  // A gap sits on the boundary after the last column older than it.
  const gapXs = [...new Set(gaps)]
    .filter((g) => g > first)
    .map((g) => {
      const i = rows.findIndex((r) => r.seq > g);
      const idx = i === -1 ? rows.length : i;
      return { g, x: idx * step - (step - bw) / 2 };
    });
  const nb = rows.filter((r) => sourceKind(r.source) === 'backfill').length;
  const nu = rows.filter((r) => sourceKind(r.source) === 'unknown').length;
  const label = `Transactions in the last ${rows.length} ledgers (#${first} to #${last}); ` +
    `${nb} backfilled, ${nu} provenance unknown, ${gapXs.length} gaps`;
  return (
    <svg class="strip" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label={label}>
      <defs>
        <linearGradient id="strip-grad" gradientUnits="userSpaceOnUse" x1="0" y1={H} x2="0" y2="0">
          <stop offset="0" stop-color="var(--violet)" />
          <stop offset="1" stop-color="var(--cyan)" />
        </linearGradient>
      </defs>
      <g key={slide ? last : 'static'} class={slide && !reducedMotion.value ? 'strip-slide' : ''} style={{ '--slide': `${step}px` }}>
        {rows.map((r, i) => {
          const h = Math.max(1.5, y(r.tx_count));
          return (
            <rect
              key={r.seq}
              class="col"
              data-seq={r.seq}
              data-source={sourceKind(r.source)}
              x={x(i)}
              y={H - h}
              width={bw}
              height={h}
              fill="url(#strip-grad)"
            />
          );
        })}
        {gapXs.map(({ g, x: gx }) => (
          <line key={`g${g}`} class="gap" data-seq={g} x1={gx} x2={gx} y1="0" y2={H} />
        ))}
      </g>
    </svg>
  );
}
