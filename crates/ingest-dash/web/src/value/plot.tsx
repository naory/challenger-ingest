import type { ComponentChildren } from 'preact';
import { useEffect, useId, useRef, useState } from 'preact/hooks';
import { scaleLinear } from 'd3-scale';
import type { ValueBucket } from '../api';
import { BreakCols } from '../batch/OutcomeChart';
import { hhmm } from '../batch/format';

/** Plot height and margins, the same for every Value chart so their time axes line up. */
export const H = 150;
export const M = { l: 52, r: 12, t: 10, b: 24 };
export const TOP = M.t;
export const BOTTOM = H - M.b;

/** One bucket of the window; `b` is unset where the value stage processed no ledger (a break). */
export interface VRow { t: number; b: ValueBucket | undefined }

/** What all charts share: the buckets, the picked one, and the pointer and key handlers. */
export interface Frame {
  rows: VRow[];
  step: number;
  /** Index of the bucket the readout shows; -1 when there is none. */
  idx: number;
  pick: (clientX: number, el: Element, iw: number) => void;
  onKey: (e: KeyboardEvent) => void;
}

/** Horizontal geometry of one plot. */
export interface Geo {
  x: (t: number) => number;
  /** Centre of a bucket. */
  xc: (t: number) => number;
  /** Fill for a partial bucket's bar (hatched). */
  hatch: string;
}

export const isPartial = (b: ValueBucket) => b.expected !== null && b.ledgers < b.expected;

/**
 * The plot area of one Value chart: grid and labels, x axis, break columns, the picked bucket's
 * outline and an optional centred note; the chart draws its marks in `children`.
 */
export function Plot({ f, label, yTicks, note, children }: {
  f: Frame;
  label: string;
  yTicks: { y: number; label: string }[];
  note: string | null;
  children: (g: Geo) => ComponentChildren;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(640);
  const hatchId = `vh${useId().replace(/\W/g, '')}`;
  useEffect(() => {
    const el = box.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(() => { if (el.clientWidth > 0) setW(el.clientWidth); });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const { rows, step } = f;
  const iw = Math.max(1, w - M.l - M.r);
  const t0 = rows[0]?.t ?? 0;
  const x = scaleLinear().domain([t0, t0 + rows.length * step]).range([M.l, M.l + iw]);
  const g: Geo = { x, xc: (t) => x(t + step / 2), hatch: `url(#${hatchId})` };
  const cur = rows[f.idx];
  const nx = Math.min(5, rows.length);
  const xTicks = Array.from({ length: nx }, (_, k) => rows[Math.round((k * Math.max(0, rows.length - 1)) / Math.max(1, nx - 1))]!);

  return (
    <div class="plot" ref={box}>
      <svg width={w} height={H} viewBox={`0 0 ${w} ${H}`} role="img" tabIndex={0}
        aria-label={`${label} ${rows.length} buckets. Use arrow keys to inspect.`}
        onPointerMove={(e) => f.pick(e.clientX, e.currentTarget, iw)} onPointerDown={(e) => f.pick(e.clientX, e.currentTarget, iw)}
        onKeyDown={f.onKey}>
        <defs>
          <pattern id={hatchId} patternUnits="userSpaceOnUse" width="4" height="4" patternTransform="rotate(45)">
            <rect width="4" height="4" fill="currentColor" fill-opacity="0.2" />
            <line x1="0" y1="0" x2="0" y2="4" stroke="currentColor" stroke-width="1.5" />
          </pattern>
        </defs>
        {yTicks.map((t) => (
          <g key={t.label}>
            <line x1={M.l} x2={M.l + iw} y1={t.y} y2={t.y} stroke="#fff" stroke-opacity="0.06" />
            <text x={M.l - 6} y={t.y + 4} text-anchor="end" class="axis">{t.label}</text>
          </g>
        ))}
        {xTicks.map((row, i) => (
          <text key={row.t + ':' + i} x={Math.min(M.l + iw - 14, Math.max(M.l + 14, g.xc(row.t)))} y={H - 6} text-anchor="middle" class="axis">{hhmm(row.t)}</text>
        ))}
        <BreakCols ts={rows.map((r) => r.t)} missing={rows.map((r) => r.b === undefined)} x={x} step={step} top={TOP} height={BOTTOM - TOP} stage="value" />
        {children(g)}
        {note === null ? null : <text x={M.l + iw / 2} y={(TOP + BOTTOM) / 2} text-anchor="middle" class="empty-note">{note}</text>}
        {cur ? <rect class="vcursor" data-t={cur.t} x={x(cur.t)} y={TOP} width={Math.max(1, x(t0 + step) - x(t0))} height={BOTTOM - TOP} fill="none" stroke="#E8EDF7" stroke-opacity="0.5" /> : null}
      </svg>
    </div>
  );
}

/**
 * One bar per bucket where `top` gives a value position: from `base` up to it, at least 1 px
 * tall. A partial bucket's bar is hatched.
 */
export function Bars({ g, rows, step, base, top }: {
  g: Geo; rows: VRow[]; step: number; base: number; top: (b: ValueBucket) => number | null;
}) {
  return (
    <>
      {rows.map((row) => {
        const y = row.b ? top(row.b) : null;
        if (y === null || !row.b) return null;
        const x0 = g.x(row.t);
        const bw = g.x(row.t + step) - x0;
        const gap = bw >= 4 ? 1 : 0;
        const h = Math.max(1, base - y);
        const partial = isPartial(row.b);
        return (
          <rect key={row.t} class={partial ? 'vbar partial' : 'vbar'} data-t={row.t}
            x={x0 + gap} width={Math.max(1, bw - 2 * gap)} y={base - h} height={h}
            style={partial ? { fill: g.hatch } : undefined} />
        );
      })}
    </>
  );
}

/** Dots for points with no defined neighbour, which a line alone would not show. */
export function SoloPoints({ g, rows, y }: { g: Geo; rows: VRow[]; y: (row: VRow) => number | null }) {
  const at = (i: number) => (rows[i] ? y(rows[i]!) : null);
  return (
    <>
      {rows.map((row, i) => {
        const v = at(i);
        if (v === null || at(i - 1) !== null || at(i + 1) !== null) return null;
        return <circle key={row.t} class="solo" cx={g.xc(row.t)} cy={v} r="2.5" />;
      })}
    </>
  );
}
