import { area, curveMonotoneX, line, stack } from 'd3-shape';
import { scaleLinear } from 'd3-scale';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { LedgerRow } from '../api';
import { now } from '../clock';
import { pageHidden, reducedMotion } from '../motion';
import { clockOffsetS, snapshot, streamUp } from '../store';
import { liveState } from '../time';
import { colorFor } from './palette';
import { seriesForChart, type ChartRow } from './series';
import './activity.css';

const H = 260;
const M = { l: 40, r: 12, t: 10, b: 24 };
const fmtRate = (n: number) => (Number.isInteger(n) ? String(n) : n.toFixed(1));
const pad2 = (n: number) => String(n).padStart(2, '0');
const hhmm = (t: number) => { const d = new Date(t * 1000); return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`; };

/** Names only the sources present; "light node" (verified) only when light ledgers are in the window. */
export function sourceText(c: { light: number; backfill: number; unknown: number }): string {
  const parts = [c.light > 0 ? 'light node' : '', c.backfill > 0 ? 'backfill' : '', c.unknown > 0 ? 'unknown provenance' : ''].filter(Boolean);
  return parts.length > 0 ? parts.join(' + ') : 'no ledgers';
}

/**
 * The glow at the chart tip. It plays once per new tip ledger, only while the feed is live and
 * motion is allowed; never on first paint, never while stale, offline or hidden. Reads the clock
 * here so the once-a-second tick re-renders this dot, not the whole chart.
 */
function TipGlow({ x, y, tip }: { x: number; y: number; tip: LedgerRow | null }) {
  const { state } = liveState(tip?.close_time ?? null, now.value / 1000, clockOffsetS.value, streamUp.value);
  const seq = tip?.seq ?? null;
  const prev = useRef<number | null>(seq);
  const fired = useRef<number | null>(null);
  if (seq !== prev.current) {
    if (prev.current !== null && seq !== null && seq > prev.current) fired.current = seq;
    prev.current = seq;
  }
  const glow = fired.current !== null && fired.current === seq && state === 'live' && !reducedMotion.value && !pageHidden.value;
  // A glow that could not play now is dropped, not replayed later (e.g. on reconnect).
  if (!glow) fired.current = null;
  return (
    <g transform={`translate(${x},${y})`}>
      {glow
        ? <circle key={seq} data-seq={seq} r="8" fill="#E8EDF7" opacity="0.18" class="tip-glow glow" />
        : <circle r="8" fill="#E8EDF7" opacity="0.18" class="tip-glow" />}
      <circle r="4" fill="#E8EDF7" stroke="#0E1524" stroke-width="2" />
    </g>
  );
}

function breakLabel(r: ChartRow): string {
  return r.notAggregated > 0 && r.expected === r.notAggregated ? 'not aggregated' : 'gap';
}

export function ActivityChart() {
  const s = snapshot.value;
  const box = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(640);
  const [selT, setSelT] = useState<number | null>(null);
  useEffect(() => {
    const el = box.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => { if (el.clientWidth > 0) setW(el.clientWidth); });
    ro.observe(el);
    return () => ro.disconnect();
  }, [s !== null]);

  const data = useMemo(() => (s ? seriesForChart(s) : null), [s]);
  if (!s || !data) return null;
  const { keys, rows } = data;
  const perMin = 60 / s.bucket_secs;
  const iw = Math.max(1, w - M.l - M.r);
  const ih = H - M.t - M.b;
  const t0 = rows[0]?.t ?? 0;
  const t1 = (rows.at(-1)?.t ?? 0) + s.bucket_secs;
  const x = scaleLinear().domain([t0, t1]).range([M.l, M.l + iw]);
  const colW = Math.max(1, x(t0 + s.bucket_secs) - x(t0));
  const xc = (r: ChartRow) => x(r.t + s.bucket_secs / 2);

  const stacked = stack<ChartRow>().keys(keys).value((r, k) => (r.values[k] ?? 0) * perMin)(rows);
  const maxY = Math.max(1, ...stacked.map((l) => Math.max(0, ...l.map((p, i) => (rows[i]!.status === 'missing' ? 0 : p[1])))));
  const y = scaleLinear().domain([0, maxY]).nice(4).range([M.t + ih, M.t]);
  const areaGen = area<[number, number] & { data: ChartRow }>()
    .x((p) => xc(p.data)).y0((p) => y(p[0])).y1((p) => y(p[1])).curve(curveMonotoneX).defined((p) => p.data.status !== 'missing');
  const lineGen = line<[number, number] & { data: ChartRow }>()
    .x((p) => xc(p.data)).y((p) => y(p[1])).curve(curveMonotoneX).defined((p) => p.data.status !== 'missing');

  const last = rows.length - 1;
  const found = selT === null ? -1 : rows.findIndex((r) => r.t === selT);
  const sel = found >= 0 ? found : null; // a selection whose bucket left the window falls back to latest
  const idx = sel ?? last;
  const cur = rows[idx];
  const setSel = (i: number | null) => setSelT(i === null ? null : rows[i]?.t ?? null);
  const tipIdx = (() => { for (let i = last; i >= 0; i--) if (rows[i]!.status !== 'missing') return i; return -1; })();
  const top = tipIdx >= 0 ? stacked[stacked.length - 1]![tipIdx]![1] : 0;

  const pick = (clientX: number, el: Element) => {
    const rect = el.getBoundingClientRect();
    const px = clientX - rect.left;
    const i = Math.floor(((px - M.l) / iw) * rows.length);
    setSel(Math.min(last, Math.max(0, i)));
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === 'ArrowLeft') { setSel(Math.max(0, idx - 1)); e.preventDefault(); }
    else if (e.key === 'ArrowRight') { setSel(Math.min(last, idx + 1)); e.preventDefault(); }
    else if (e.key === 'Escape') setSel(null);
  };

  // Runs of consecutive missing rows become one labelled break.
  const breaks: { from: number; to: number; label: string }[] = [];
  rows.forEach((r, i) => {
    if (r.status !== 'missing') return;
    const b = breaks.at(-1);
    if (b && b.to === i - 1 && b.label === breakLabel(r)) b.to = i;
    else breaks.push({ from: i, to: i, label: breakLabel(r) });
  });

  const ticks = y.ticks(4);
  const xTicks = Array.from({ length: Math.min(5, rows.length) }, (_, k) => rows[Math.round((k * Math.max(0, rows.length - 1)) / Math.max(1, Math.min(5, rows.length) - 1))]!);
  const title = `Activity by type · txs per minute · last ${s.window.replace(/(\d+)/, '$1 ')} · source: ${sourceText(s.coverage.ledgers)}`;

  return (
    <section class="chart-card" aria-label="Activity by type">
      <h2 class="chart-title">{title}</h2>
      <div class="legend">
        {keys.map((k) => (
          <span class="lg" key={k}>
            <svg width="12" height="12" aria-hidden="true"><rect width="12" height="12" rx="3" fill={colorFor(keys, k)} /></svg>
            {k}
          </span>
        ))}
      </div>
      <div class="break-key">
        <span class="lg"><svg width="14" height="14" aria-hidden="true"><path d="M7 1 13 13H1z" fill="#FF6B7A" /></svg>gap: ledgers missing, no data drawn</span>
        <span class="lg"><svg width="14" height="14" aria-hidden="true"><path d="M7 1 13 7 7 13 1 7z" fill="#A3AFC8" /></svg>not aggregated: ledgers not yet counted</span>
        <span class="lg"><svg width="14" height="14" aria-hidden="true"><rect width="14" height="14" fill="url(#hatch)" stroke="#A3AFC8" /></svg>partial: n of m ledgers</span>
      </div>
      <div class="plot" ref={box}>
        <svg width={w} height={H} viewBox={`0 0 ${w} ${H}`} role="img" tabIndex={0}
          aria-label={`Stacked area chart of transactions per minute by type. ${rows.length} buckets. Use arrow keys to inspect.`}
          onPointerMove={(e) => pick(e.clientX, e.currentTarget)} onPointerDown={(e) => pick(e.clientX, e.currentTarget)}
          onKeyDown={onKey}>
          <defs>
            <pattern id="hatch" width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <rect width="6" height="6" fill="#070B14" fill-opacity="0.35" />
              <line x1="0" y1="0" x2="0" y2="6" stroke="#E8EDF7" stroke-opacity="0.55" stroke-width="2" />
            </pattern>
            {keys.map((k, i) => (
              <linearGradient id={`g${i}`} x1="0" y1="0" x2="0" y2="1" key={k}>
                <stop offset="0" stop-color={colorFor(keys, k)} stop-opacity="0.35" />
                <stop offset="1" stop-color={colorFor(keys, k)} stop-opacity="0" />
              </linearGradient>
            ))}
          </defs>
          {ticks.map((v) => (
            <g key={v}>
              <line x1={M.l} x2={M.l + iw} y1={y(v)} y2={y(v)} stroke="#fff" stroke-opacity="0.06" />
              <text x={M.l - 6} y={y(v) + 4} text-anchor="end" class="axis">{v}</text>
            </g>
          ))}
          {xTicks.map((r, i) => (
            <text key={r.t + ':' + i} x={Math.min(M.l + iw - 14, Math.max(M.l + 14, xc(r)))} y={H - 6} text-anchor="middle" class="axis">{hhmm(r.t)}</text>
          ))}
          {breaks.map((b) => {
            const bx = x(rows[b.from]!.t);
            const bw = x(rows[b.to]!.t + s.bucket_secs) - bx;
            const gap = b.label === 'gap';
            const col = gap ? '#FF6B7A' : '#A3AFC8';
            return (
              <g class="break-col" key={b.from} role="img" aria-label={`${hhmm(rows[b.from]!.t)}: ${b.label}, no data drawn`}>
                <title>{`${hhmm(rows[b.from]!.t)}: ${b.label}, no data drawn (not counted as zero)`}</title>
                <rect x={bx} y={M.t} width={bw} height={ih} fill={col} fill-opacity="0.08" stroke={col} stroke-dasharray="3 3" stroke-opacity="0.7" />
                <g transform={`translate(${bx + bw / 2},${M.t + ih / 2})`}>
                  <path d={gap ? 'M0 -14 7 -2H-7z' : 'M0 -14 7 -8 0 -2 -7 -8z'} fill={col} />
                  {bw >= 56 ? <text y="14" text-anchor="middle" class="brk" fill={col}>{b.label}</text> : null}
                </g>
              </g>
            );
          })}
          {[...stacked].reverse().map((layer) => {
            const i = keys.indexOf(layer.key);
            return (
              <g key={layer.key}>
                <path d={areaGen(layer as never) ?? ''} fill={`url(#g${i})`} />
                <path d={lineGen(layer as never) ?? ''} fill="none" stroke={colorFor(keys, layer.key)} stroke-width="2" />
              </g>
            );
          })}
          {rows.map((r, i) => {
            const ok = (j: number) => rows[j] !== undefined && rows[j]!.status !== 'missing';
            if (r.status === 'missing' || ok(i - 1) || ok(i + 1)) return null;
            // A run of one has no curve: draw it as a short bar per layer so real data never vanishes.
            return (
              <g class="solo" key={'s' + r.t}>
                {stacked.map((layer, li) => {
                  const p = layer[i]!;
                  const h = y(p[0]) - y(p[1]);
                  return h > 0 ? <rect key={li} x={xc(r) - 3} y={y(p[1])} width="6" height={h} fill={colorFor(keys, layer.key)} fill-opacity="0.55" stroke={colorFor(keys, layer.key)} stroke-width="2" /> : null;
                })}
              </g>
            );
          })}
          {rows.map((r, i) => r.status === 'partial' ? (
            <rect class="hatch-col" key={r.t} x={x(r.t)} y={M.t} width={colW} height={ih} fill="url(#hatch)" opacity="0.5" aria-label={`${hhmm(r.t)} partial: ${r.ledgers} of ${r.expected} ledgers`}>
              <title>{`${r.ledgers} of ${r.expected} ledgers`}</title>
            </rect>
          ) : null)}
          {cur ? <rect x={x(cur.t)} y={M.t} width={colW} height={ih} fill="none" stroke="#E8EDF7" stroke-opacity="0.5" /> : null}
          {tipIdx >= 0 ? <TipGlow x={xc(rows[tipIdx]!)} y={y(top)} tip={s.tip} /> : null}
        </svg>
      </div>
      <div class="readout" role="status" aria-live="off">
        {cur ? <Readout row={cur} keys={keys} perMin={perMin} latest={idx === last && sel === null} /> : 'No data in this window'}
      </div>
    </section>
  );
}

function Readout({ row, keys, perMin, latest }: { row: ChartRow; keys: string[]; perMin: number; latest: boolean }) {
  const when = `${hhmm(row.t)}${latest ? ' (latest)' : ''}`;
  if (row.status === 'missing') {
    return <div><b class="num">{when}</b> · <span class="warn">{breakLabel(row)}: no ledgers aggregated for this bucket; not counted as zero</span></div>;
  }
  return (
    <div>
      <b class="num">{when}</b> · <span class="num">{row.ledgers} of {row.expected} ledgers</span>
      {row.status === 'partial' ? <span class="warn"> · partial</span> : null}
      <span class="unit"> · txs/min by type</span>
      <ul>
        {keys.map((k) => (
          <li key={k}>
            <svg width="10" height="10" aria-hidden="true"><rect width="10" height="10" rx="2" fill={colorFor(keys, k)} /></svg>
            {k} <span class="num">{fmtRate((row.values[k] ?? 0) * perMin)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
