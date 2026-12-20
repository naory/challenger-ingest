import type { ComponentChildren } from 'preact';
import type { PaidTokenRow, TokenRef, TradedPairRow, ValueTokens } from '../api';
import { compactUsd } from '../activity/ValueStats';
import { fmtShare, int } from '../batch/format';
import { RANK_MAX } from '../batch/RankTable';
import { TokenName } from './TokenName';

/** Identifies a token among others. */
export const tokenKey = (t: TokenRef) => `${t.currency}\u0000${t.issuer}`;

/**
 * Each token's shown name: its label, plus a prefix of its issuer when another token in the same
 * table shows the same label ("USD · rhub"). An issuer-less token (an MPT), or one sharing its
 * issuer with another of the same label, takes a prefix of its code instead. Prefixes start at 4
 * characters and grow, per label, until every token of that label reads differently.
 */
export function shownNames(tokens: TokenRef[]): Map<string, string> {
  const byLabel = new Map<string, Map<string, TokenRef>>();
  for (const t of tokens) {
    const g = byLabel.get(t.label) ?? new Map<string, TokenRef>();
    g.set(tokenKey(t), t);
    byLabel.set(t.label, g);
  }
  const names = new Map<string, string>();
  for (const [label, g] of byLabel) {
    const group = [...g];
    if (group.length === 1) {
      names.set(group[0]![0], label);
      continue;
    }
    const issuers = new Map<string, number>();
    for (const [, t] of group) issuers.set(t.issuer, (issuers.get(t.issuer) ?? 0) + 1);
    const tags = group.map(([, t]) => (t.issuer && issuers.get(t.issuer) === 1 ? t.issuer : t.currency));
    const longest = Math.max(...tags.map((x) => x.length));
    let n = 4;
    while (n < longest && new Set(tags.map((x) => x.slice(0, n))).size < tags.length) n++;
    group.forEach(([k], i) => names.set(k, `${label} · ${tags[i]!.slice(0, n)}`));
  }
  return names;
}

const plural = (n: number, one: string) => `${int(n)} ${one}${n === 1 ? '' : 's'}`;

/** The popover's line on how a paid token was priced; XRP and RLUSD have none. */
function pricedNote(r: PaidTokenRow): string | null {
  if (r.priced_by === null) return null;
  return r.usd !== null
    ? `Priced from ${plural(r.priced_by, 'trade')}`
    : `Not priced (${plural(r.priced_by, 'XRP trade')} in this window)`;
}

/** One ranked table in the Batch tab's style; its rows scroll sideways when they do not fit. */
function Table({ id, title, note, head, count, rows, empty }: {
  id: string; title: string; note?: string; head: string; count: string;
  rows: { key: string; name: ComponentChildren; count: number; usd: number | null; share: number | null }[];
  empty: string;
}) {
  return (
    <section class="chart-card rank" aria-labelledby={id}>
      <h2 class="chart-title" id={id}>{title}</h2>
      {note ? <p class="tok-note">{note}</p> : null}
      <div class="tok-scroll">
        <table class="types">
          <thead>
            <tr>
              <th scope="col">{head}</th>
              <th scope="col" class="r">{count}</th>
              <th scope="col" class="r">USD</th>
              <th scope="col" class="r">Share</th>
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, RANK_MAX).map((r) => (
              <tr key={r.key}>
                <th scope="row">{r.name}</th>
                <td class="r num">{int(r.count)}</td>
                <td class="r num">{compactUsd(r.usd)}</td>
                <td class="r num">{fmtShare(r.share)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {rows.length === 0 ? <p class="none-note">{empty}</p> : null}
    </section>
  );
}

/** Top paid tokens and top traded pairs for the window, as ordered by the server. */
export function TokenTables({ t }: { t: ValueTokens }) {
  const paidNames = shownNames(t.paid.rows);
  const pairNames = shownNames(t.traded.rows.flatMap((r) => [r.a, r.b]));
  const side = (s: TokenRef) => <TokenName t={s} name={pairNames.get(tokenKey(s))!} />;
  return (
    <div class="value-tokens">
      <Table id="paid-tokens-h" title="Top paid tokens" note="includes tokens priced from their XRP trades"
        head="Token" count="Payments" empty="No payments in this window"
        rows={t.paid.rows.map((r: PaidTokenRow) => ({
          key: tokenKey(r), count: r.payments, usd: r.usd, share: r.share,
          name: <TokenName t={r} name={paidNames.get(tokenKey(r))!} note={pricedNote(r)} />,
        }))} />
      <Table id="traded-pairs-h" title="Top traded pairs" head="Pair" count="Fills" empty="No fills in this window"
        rows={t.traded.rows.map((r: TradedPairRow) => ({
          key: `${tokenKey(r.a)}/${tokenKey(r.b)}`, count: r.fills, usd: r.usd, share: r.share,
          name: <span class="tok-pair">{side(r.a)}<span class="sep"> / </span>{side(r.b)}</span>,
        }))} />
    </div>
  );
}
