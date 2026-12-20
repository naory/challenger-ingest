import type { ComponentChildren } from 'preact';
import { useState } from 'preact/hooks';
import { shortAccount } from './format';
import '../activity/activity.css';
import './batch.css';

export const RANK_MAX = 10;

export interface Col<R> {
  label: string;
  /** Right-aligned numeric column. */
  num?: boolean;
  /** Hidden on narrow screens. */
  wide?: boolean;
  cell(r: R): ComponentChildren;
}

/** A top-N list in the Activity table style; the server orders it, at most 10 rows are shown. */
export function RankTable<R>({ id, title, cols, rows, rowKey, empty }: {
  id: string; title: string; cols: Col<R>[]; rows: R[]; rowKey(r: R): string; empty: string;
}) {
  const [head, ...rest] = cols;
  return (
    <section class="chart-card rank" aria-labelledby={id}>
      <h2 class="chart-title" id={id}>{title}</h2>
      <table class="types">
        <thead>
          <tr>
            {cols.map((c) => <th scope="col" key={c.label} class={`${c.num ? 'r' : ''}${c.wide ? ' hide-sm' : ''}`}>{c.label}</th>)}
          </tr>
        </thead>
        <tbody>
          {rows.slice(0, RANK_MAX).map((r) => (
            <tr key={rowKey(r)}>
              <th scope="row">{head!.cell(r)}</th>
              {rest.map((c) => <td key={c.label} class={`${c.num ? 'r num' : ''}${c.wide ? ' hide-sm' : ''}`}>{c.cell(r)}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
      {rows.length === 0 ? <p class="none-note">{empty}</p> : null}
    </section>
  );
}

/** A shortened account; the full address is in the title and copied on click. */
export function Account({ a }: { a: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard?.writeText(a).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    }, () => {});
  };
  return (
    <button type="button" class="acct mono" title={`${a} (click to copy)`} aria-label={`${shortAccount(a)} (${a}), copy address`} onClick={copy}>
      {shortAccount(a)}
      {copied ? <span class="copied"> copied</span> : null}
    </button>
  );
}
