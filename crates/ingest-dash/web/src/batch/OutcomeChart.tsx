import { area, curveMonotoneX, line, stack } from 'd3-shape';
import { scaleLinear } from 'd3-scale';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import type { BatchData } from '../api';
import { hhmm, int } from './format';
import '../activity/activity.css';
import './batch.css';

const H = 220;
const M = { l: 40, r: 12, t: 10, b: 24 };
const fmtRate = (n: number) => (Number.isInteger(n) ? String(n) : n.toFixed(1));

export type Outcome = 'none' | 'partial' | 'all';
/** Bottom to top. "None applied" is muted so the applied minority stands out. */
export const OUTCOMES: readonly Outcome[] = ['none', 'partial', 'all'];
export const OUTCOME_LABEL: Record<Outcome, string> = { none: 'None applied', partial: 'Partly applied', all: 'All applied' };
export const OUTCOME_COLOR: Record<Outcome, string> = { none: '#7C8AA8', partial: '#2FA8D4', all: '#8B7BFF' };
const FILL_OPACITY: Record<Outcome, number> = { none: 0.14, partial: 0.35, all: 0.35 };

export interface OutcomeRow { t: number; missing: boolean; all: number; partial: number; none: number }

/** Every bucket start of the window `[start, end)` with its bucket from `series`; `b` is unset where the series has none. */
export function fillBuckets<B extends { t: number }>(series: readonly B[], step: number, start: number, end: number): { t: number; b: B | undefined }[] {
  const byT = new Map(series.map((b) => [b.t, b]));
  const rows: { t: number; b: B | undefined }[] = [];
  for (let t = start; t < end; t += step) rows.push({ t, b: byT.get(t) });
  return rows;
}

/** Every bucket of the window `[start, end)`; an uncovered one is a missing row (a break, never zero). */
export function outcomeRows(series: BatchData['series'], step: number, start: number, end: number): OutcomeRow[] {
  return fillBuckets(series, step, start, end).map(({ t, b }) =>
    b ? { t, missing: false, all: b.all, partial: b.partial, none: b.none } : { t, missing: true, all: 0, partial: 0, none: 0 });
}

/** Runs of consecutive missing rows, as inclusive index ranges. */
export function breakRuns(missing: readonly boolean[]): { from: number; to: number }[] {
  const runs: { from: number; to: number }[] = [];
  missing.forEach((m, i) => {
    if (!m) return;
    const b = runs.at(-1);
    if (b && b.to === i - 1) b.to = i;
    else runs.push({ from: i, to: i });
  });
  return runs;
}

/**
 * The break columns of a chart: one dashed column with a diamond per run of buckets that `stage`
 * processed no ledger in, labelled "hh:mm: no ledgers processed, no data drawn".
 */
export function BreakCols({ ts, missing, x, step, top, height, stage }: {
  ts: readonly number[]; missing: readonly boolean[]; x: (t: number) => number; step: number; top: number; height: number; stage: string;
}) {
  return (
    <>
      {breakRuns(missing).map((b) => {
        const bx = x(ts[b.from]!);
        const bw = x(ts[b.to]! + step) - bx;
        return (
          <g class="break-col" key={b.from} role="img" aria-label={`${hhmm(ts[b.from]!)}: no ledgers processed, no data drawn`}>
            <title>{`${hhmm(ts[b.from]!)}: no ledgers processed by the ${stage} stage (not counted as zero)`}</title>
            <rect x={bx} y={top} width={bw} height={height} fill="#A3AFC8" fill-opacity="0.08" stroke="#A3AFC8" stroke-dasharray="3 3" stroke-opacity="0.7" />
            <path transform={`translate(${bx + bw / 2},${top + height / 2})`} d="M0 -14 7 -8 0 -2 -7 -8z" fill="#A3AFC8" />
          </g>
        );
      })}
    </>
  );
}

export function OutcomeChart({ r }: { r: BatchData }) {
  const box = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(640);
  const [selT, setSelT] = useState<number | null>(null);
  useEffect(() => {
    const el = box.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => { if (el.clientWidth > 0) setW(el.clientWidth); });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const step = r.window === '24h' ? 300 : 60;
  const perMin = 60 / step;
  const t0 = r.window_start;
  const t1 = r.window_end;
  const rows = useMemo(() => outcomeRows(r.series, step, t0, t1), [r.series, step, t0, t1]);
  const iw = Math.max(1, w - M.l - M.r);
  const ih = H - M.t - M.b;
  const x = scaleLinear().domain([t0, t1]).range([M.l, M.l + iw]);
  const xc = (row: OutcomeRow) => x(row.t + step / 2);
  const stacked = stack<OutcomeRow>().keys(OUTCOMES).value((row, k) => row[k as Outcome] * perMin)(rows);
  const maxY = Math.max(1, ...rows.map((row) => (row.missing ? 0 : (row.all + row.partial + row.none) * perMin)));
  const y = scaleLinear().domain([0, maxY]).nice(4).range([M.t + ih, M.t]);
  type P = [number, number] & { data: OutcomeRow };
  const areaGen = area<P>().x((p) => xc(p.data)).y0((p) => y(p[0])).y1((p) => y(p[1])).curve(curveMonotoneX).defined((p) => !p.data.missing);
  const lineGen = line<P>().x((p) => xc(p.data)).y((p) => y(p[1])).curve(curveMonotoneX).defined((p) => !p.data.missing);

  const last = rows.length - 1;
  let lastCovered = last;
  while (lastCovered >= 0 && rows[lastCovered]!.missing) lastCovered--;
  const found = selT === null ? -1 : rows.findIndex((row) => row.t === selT);
  // Unselected, the readout shows the newest covered bucket (none: nothing to read out).
  const idx = found >= 0 ? found : lastCovered;
  const cur = idx >= 0 ? rows[idx] : undefined;
  const setSel = (i: number | null) => setSelT(i === null ? null : rows[i]?.t ?? null);
  const pick = (clientX: number, el: Element) => {
    const px = clientX - el.getBoundingClientRect().left;
    setSel(Math.min(last, Math.max(0, Math.floor(((px - M.l) / iw) * rows.length))));
  };
  const onKey = (e: KeyboardEvent) => {
    const from = idx >= 0 ? idx : last + 1;
    if (e.key === 'ArrowLeft') { setSel(Math.max(0, from - 1)); e.preventDefault(); }
    else if (e.key === 'ArrowRight') { setSel(Math.min(last, from + 1)); e.preventDefault(); }
    else if (e.key === 'Escape') setSel(null);
  };

  const empty = r.totals.batches === 0;
  const c = r.coverage;
  const lag = c.lag_ledgers !== null && c.lag_ledgers > 10 ? c.lag_ledgers : null;
  const ticks = y.ticks(4);
  const nx = Math.min(5, rows.length);
  const xTicks = Array.from({ length: nx }, (_, k) => rows[Math.round((k * Math.max(0, rows.length - 1)) / Math.max(1, nx - 1))]!);

  return (
    <section class="chart-card" aria-label="Batch outcome">
      <h2 class="chart-title">
        Outcome · batches per minute
        {c.first_ledger !== null && c.last_ledger !== null
          ? <span class="num"> · ledgers {int(c.first_ledger)} – {int(c.last_ledger)}</span> : null}
      </h2>
      <div class="cov-line">
        <span class="num">{int(c.ledgers_in_window)} ledgers processed</span>
        {c.gap_ledgers > 0 ? <span class="num"> · {int(c.gap_ledgers)} gap ledgers skipped</span> : null}
        {lag !== null ? (
          <span class="lag num">
            <svg class="ico" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M6 1 11 6 6 11 1 6z" fill="currentColor" /></svg>
            {int(lag)} ledgers behind
          </span>
        ) : null}
      </div>
      <div class="legend">
        {OUTCOMES.map((k) => (
          <span class="lg" key={k}>
            <svg width="12" height="12" aria-hidden="true"><rect width="12" height="12" rx="3" fill={OUTCOME_COLOR[k]} /></svg>
            {OUTCOME_LABEL[k]}
          </span>
        ))}
        <span class="lg"><svg width="14" height="14" aria-hidden="true"><path d="M7 1 13 7 7 13 1 7z" fill="#A3AFC8" /></svg>break: no ledgers processed, no data drawn</span>
      </div>
      <div class="plot" ref={box}>
        <svg width={w} height={H} viewBox={`0 0 ${w} ${H}`} role="img" tabIndex={0}
          aria-label={`Stacked area chart of batches per minute by outcome. ${rows.length} buckets. Use arrow keys to inspect.`}
          onPointerMove={(e) => pick(e.clientX, e.currentTarget)} onPointerDown={(e) => pick(e.clientX, e.currentTarget)}
          onKeyDown={onKey}>
          <defs>
            {OUTCOMES.map((k) => (
              <linearGradient id={`bo-${k}`} x1="0" y1="0" x2="0" y2="1" key={k}>
                <stop offset="0" stop-color={OUTCOME_COLOR[k]} stop-opacity={FILL_OPACITY[k]} />
                <stop offset="1" stop-color={OUTCOME_COLOR[k]} stop-opacity="0" />
              </linearGradient>
            ))}
          </defs>
          {ticks.map((v) => (
            <g key={v}>
              <line x1={M.l} x2={M.l + iw} y1={y(v)} y2={y(v)} stroke="#fff" stroke-opacity="0.06" />
              <text x={M.l - 6} y={y(v) + 4} text-anchor="end" class="axis">{v}</text>
            </g>
          ))}
          {xTicks.map((row, i) => (
            <text key={row.t + ':' + i} x={Math.min(M.l + iw - 14, Math.max(M.l + 14, xc(row)))} y={H - 6} text-anchor="middle" class="axis">{hhmm(row.t)}</text>
          ))}
          <BreakCols ts={rows.map((row) => row.t)} missing={rows.map((row) => row.missing)} x={x} step={step} top={M.t} height={ih} stage="batch" />
          {empty ? null : [...stacked].reverse().map((layer) => {
            const k = layer.key as Outcome;
            return (
              <g key={k}>
                <path d={areaGen(layer as never) ?? ''} fill={`url(#bo-${k})`} />
                <path d={lineGen(layer as never) ?? ''} fill="none" stroke={OUTCOME_COLOR[k]} stroke-width="2" stroke-linecap="round" stroke-opacity={k === 'none' ? 0.7 : 1} />
              </g>
            );
          })}
          {empty ? null : rows.map((row, i) => {
            const ok = (j: number) => rows[j] !== undefined && !rows[j]!.missing;
            if (row.missing || ok(i - 1) || ok(i + 1)) return null;
            // A covered bucket between breaks has no curve: draw it as a short bar so it never vanishes.
            return (
              <g class="solo" key={'s' + row.t}>
                {stacked.map((layer) => {
                  const p = layer[i]!;
                  const h = y(p[0]) - y(p[1]);
                  const col = OUTCOME_COLOR[layer.key as Outcome];
                  return h > 0 ? <rect key={layer.key} x={xc(row) - 3} y={y(p[1])} width="6" height={h} fill={col} fill-opacity="0.55" stroke={col} stroke-width="2" /> : null;
                })}
              </g>
            );
          })}
          {empty ? <text x={M.l + iw / 2} y={M.t + ih / 2} text-anchor="middle" class="empty-note">No batches in this window</text> : null}
          {cur ? <rect x={x(cur.t)} y={M.t} width={Math.max(1, x(t0 + step) - x(t0))} height={ih} fill="none" stroke="#E8EDF7" stroke-opacity="0.5" /> : null}
        </svg>
      </div>
      <div class="readout" role="status" aria-live="off">
        {cur ? <Readout row={cur} perMin={perMin} latest={idx === last} /> : 'No ledgers processed in this window'}
      </div>
    </section>
  );
}

function Readout({ row, perMin, latest }: { row: OutcomeRow; perMin: number; latest: boolean }) {
  const when = `${hhmm(row.t)}${latest ? ' (latest)' : ''}`;
  if (row.missing) return <div><b class="num">{when}</b> · <span class="warn">no ledgers processed; not counted as zero</span></div>;
  return (
    <div>
      <b class="num">{when}</b><span class="unit"> · batches/min by outcome</span>
      <ul>
        {[...OUTCOMES].reverse().map((k) => (
          <li key={k}>
            <svg width="10" height="10" aria-hidden="true"><rect width="10" height="10" rx="2" fill={OUTCOME_COLOR[k]} /></svg>
            {OUTCOME_LABEL[k]} <span class="num">{fmtRate(row[k] * perMin)}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
