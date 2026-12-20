import { useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { Snapshot } from '../api';
import { pageHidden, reducedMotion } from '../motion';
import { loadEpoch, snapshot } from '../store';
import { colorFor } from './palette';
import { seriesForChart } from './series';
import { Sparkline } from './Sparkline';
import './activity.css';

type SortKey = 'type' | 'count' | 'share';
interface Row { key: string; count: number; tes: number; tec: number; other: number }

const pct = (n: number, d: number) => (d === 0 ? '0%' : `${Math.round((n / d) * 100)}%`);

function rowsOf(s: Snapshot): Row[] {
  return Object.entries(s.totals.by_type).map(([key, c]) => ({
    key, tes: c.tes, tec: c.tec, other: c.other, count: c.tes + c.tec + c.other,
  }));
}

function sortKeys(rows: Row[], key: SortKey, dir: 1 | -1): string[] {
  const cmp = (a: Row, b: Row) =>
    key === 'type' ? (a.key < b.key ? -1 : a.key > b.key ? 1 : 0) : a.count - b.count;
  return [...rows]
    .sort((a, b) => dir * cmp(a, b) || (a.key < b.key ? -1 : 1))
    .map((r) => r.key);
}

export function TypeTable() {
  const s = snapshot.value;
  const epoch = loadEpoch.value;
  const [sort, setSort] = useState<{ key: SortKey; dir: 1 | -1 }>({ key: 'count', dir: -1 });
  const [hover, setHover] = useState(false);
  const frozen = useRef<{ epoch: number; sort: typeof sort | null; keys: string[]; resorted: boolean }>(
    { epoch: -1, sort: null, keys: [], resorted: false },
  );
  const body = useRef<HTMLTableSectionElement>(null);
  const tops = useRef(new Map<string, number>());
  const [focus, setFocus] = useState(false);
  const f = frozen.current;

  // FLIP: only after a resort (snapshot reload or header sort), and only with motion allowed.
  useLayoutEffect(() => {
    const el = body.current;
    if (!el) return;
    const next = new Map<string, number>();
    for (const tr of el.querySelectorAll<HTMLElement>('tr[data-key]')) {
      const top = tr.getBoundingClientRect().top;
      next.set(tr.dataset.key!, top);
      const prev = tops.current.get(tr.dataset.key!);
      if (f.resorted && prev !== undefined && prev !== top && !reducedMotion.value && !pageHidden.value) {
        tr.animate?.([{ transform: `translateY(${prev - top}px)` }, { transform: 'translateY(0)' }], { duration: 250, easing: 'ease-out' });
      }
    }
    tops.current = next;
  });
  if (!s) return null;

  const rows = rowsOf(s);
  // Order is recomputed only on a user sort or a (re)loaded snapshot, never on a live event,
  // and a reload is deferred while the pointer is over the table.
  const sortChanged = f.sort !== sort;
  f.resorted = false;
  if (f.keys.length === 0 || sortChanged || (f.epoch !== epoch && !hover && !focus)) {
    f.resorted = f.keys.length > 0;
    f.keys = sortKeys(rows, sort.key, sort.dir);
    f.epoch = epoch;
    f.sort = sort;
  }
  const byKey = new Map(rows.map((r) => [r.key, r]));
  const known = new Set(f.keys);
  const ordered = [
    ...f.keys.filter((k) => byKey.has(k)),
    ...sortKeys(rows.filter((r) => !known.has(r.key)), 'count', -1),
  ].map((k) => byKey.get(k)!);

  const total = rows.reduce((n, r) => n + r.count, 0);
  const chart = seriesForChart(s, 5);
  const all = seriesForChart(s, Number.MAX_SAFE_INTEGER).rows;
  const per = s.bucket_secs / 60;
  const sparkFor = (k: string) => all.map((r) => (r.values[k] === undefined ? undefined : r.values[k]! / per));

  const th = (key: SortKey, label: string, cls = '') => {
    const active = sort.key === key;
    return (
      <th scope="col" class={cls} aria-sort={active ? (sort.dir === 1 ? 'ascending' : 'descending') : undefined}>
        <button type="button" class="sort" onClick={() => setSort({ key, dir: active ? (sort.dir === 1 ? -1 : 1) : key === 'type' ? 1 : -1 })}>
          {label}
          <span aria-hidden="true" class="sort-ind">{active ? (sort.dir === 1 ? '▲' : '▼') : ''}</span>
        </button>
      </th>
    );
  };

  return (
    <section class="chart-card" aria-labelledby="types-h">
      <h2 class="chart-title" id="types-h">Transaction types</h2>
      <table class="types" onPointerEnter={() => setHover(true)} onPointerLeave={() => setHover(false)}
        onFocusIn={() => setFocus(true)} onFocusOut={() => setFocus(false)}>
        <thead>
          <tr>
            {th('type', 'Type')}
            {th('count', 'Count', 'r')}
            {th('share', 'Share', 'r')}
            <th scope="col" class="hide-sm">Trend (per min)</th>
            <th scope="col" class="r">tes / tec / other</th>
          </tr>
        </thead>
        <tbody ref={body}>
          {ordered.map((r) => {
            const c = colorFor(chart.keys, chart.keys.includes(r.key) ? r.key : 'Other');
            return (
              <tr key={r.key} data-key={r.key}>
                <th scope="row">
                  <span class="sw" style={{ background: c }} aria-hidden="true" />
                  <span class="tname">{r.key}</span>
                </th>
                <td class="r num">{r.count.toLocaleString('en-US')}</td>
                <td class="r num">{pct(r.count, total)}</td>
                <td class="hide-sm"><Sparkline values={sparkFor(r.key)} color={c} /></td>
                <td class="r num split">{pct(r.tes, r.count)} / {pct(r.tec, r.count)} / {pct(r.other, r.count)}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </section>
  );
}
