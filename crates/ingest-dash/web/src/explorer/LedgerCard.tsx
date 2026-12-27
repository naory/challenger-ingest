import { Component, h, type FunctionComponent } from 'preact';
import { useMemo, useState } from 'preact/hooks';
import { OTHER_COLOR } from '../activity/palette';
import { isGapCard, type ExplorerCard, type ExplorerLedger, type ExplorerValue } from '../api';
import { fmtXrp, int } from '../batch/format';
import { now } from '../clock';
import { clockOffsetS } from '../store';
import { formatAgo } from '../time';
import { tileSize } from './colors';
import { decodeTiles } from './tiles';

interface Props {
  card: ExplorerCard;
  /** The newest ledger: marked. */
  live: boolean;
  /** Just arrived while the strip follows the newest: its tiles pop in and its bars grow. */
  enter?: boolean;
  colors: ReadonlyMap<string, string>;
  /** The largest dollar amount among the cards on screen: the full length of a bar. */
  usdMax: number;
  valueRunning: boolean;
}

/** Draws again only when a prop changes. With hundreds of cards held, most stay as they are. */
function memo<P extends object>(C: FunctionComponent<P>): FunctionComponent<P> {
  class Memo extends Component<P> {
    shouldComponentUpdate(next: P) {
      const prev = this.props as Record<string, unknown>;
      return Object.keys(next).some((k) => (next as Record<string, unknown>)[k] !== prev[k]);
    }
    render() { return h(C as FunctionComponent<object>, this.props); }
  }
  return Memo as unknown as FunctionComponent<P>;
}

/** The only part of a card that follows the clock. */
function Age({ closeTime }: { closeTime: number }) {
  const age = Math.max(0, Math.round(now.value / 1000 + clockOffsetS.value - closeTime));
  return <span class="xc-ago">{formatAgo(age)} ago</span>;
}

const RESULT = { tes: 'succeeded', tec: 'failed', other: 'failed' } as const;
const fmtRlusd = (v: number) => v.toLocaleString('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const plural = (n: number) => `${int(n)} transaction${n === 1 ? '' : 's'}`;

/** Bar length in percent, on a log scale from $1 to `max`; anything above zero shows at least 2%. */
function barPct(amount: number, max: number): number {
  if (!(amount > 0)) return 0;
  const full = Math.log10(Math.max(max, 10));
  return Math.min(100, Math.max(2, (Math.log10(amount) / full) * 100));
}

function ValueRow({ k, usd, drops, rlusd, unpriced, usdMax, cls }: {
  k: string; usd: number | null; drops: number; rlusd: number; unpriced: number; usdMax: number; cls: string;
}) {
  // Without a price the bar can only show the XRP amount.
  const pct = barPct(usd ?? drops / 1e6, usdMax);
  return (
    <div class="xv-row">
      <span class="xv-k">{k}</span>
      <span class={`xv-bar ${cls}`} title={usd === null ? 'no price yet' : undefined}><i style={{ width: `${pct}%` }} /></span>
      <span class="xv-n">
        <span class="xv-xrp mono">{fmtXrp(drops)} XRP</span>
        {rlusd >= 0.005 ? <span class="xv-rlusd mono">+ {fmtRlusd(rlusd)} RLUSD</span> : null}
        {unpriced > 0 ? <span class="xv-unpriced">+{int(unpriced)} unpriced</span> : null}
      </span>
    </div>
  );
}

function Value({ value, usdMax }: { value: ExplorerValue; usdMax: number }) {
  return (
    <div class="xv">
      <ValueRow k="Paid" cls="paid" usd={value.paid_usd} drops={value.paid_xrp_drops} rlusd={value.paid_rlusd}
        unpriced={value.paid_unpriced} usdMax={usdMax} />
      <ValueRow k="Traded" cls="traded" usd={value.traded_usd} drops={value.traded_xrp_drops} rlusd={value.traded_rlusd}
        unpriced={value.traded_unpriced} usdMax={usdMax} />
    </div>
  );
}

function Breakdown({ l, colors, fresh }: { l: ExplorerLedger; colors: ReadonlyMap<string, string>; fresh: boolean }) {
  const [dim, setDim] = useState<number | null>(null);
  const colorOf = (i: number) => colors.get(l.types[i]?.type ?? '') ?? OTHER_COLOR;
  // Legend: each coloured type, then everything else as one Other entry.
  const { legend, order, tiles } = useMemo(() => {
    const legend: { label: string; color: string; n: number }[] = [];
    let other = -1;
    l.types.forEach((t, i) => {
      const color = colorOf(i);
      if (color === OTHER_COLOR) {
        if (other < 0) other = legend.push({ label: 'Other', color, n: 0 }) - 1;
        legend[other]!.n += t.ok + t.failed;
      } else legend.push({ label: t.type, color, n: t.ok + t.failed });
    });
    if (other >= 0) legend.push(...legend.splice(other, 1));
    // Legend position of each type, so a tile knows which entry it belongs to.
    const order = l.types.map((t, i) => legend.findIndex((e) => e.label === (colorOf(i) === OTHER_COLOR ? 'Other' : t.type)));
    return { legend, order, tiles: decodeTiles(l.tiles) };
  }, [l, colors]);
  const label = `${plural(l.tx_count)}: ${legend.map((e) => `${int(e.n)} ${e.label}`).join(', ')}`;
  return (
    <>
      <div class={`xt${fresh ? ' fresh' : ''}`} role="img" aria-label={label} data-size={tileSize(tiles.length)}>
        {tiles.map((t, i) => {
          const type = l.types[t.type]?.type ?? 'Unknown';
          const at = order[t.type] ?? -1;
          const cls = `${t.cls === 'tes' ? '' : 'f'}${dim !== null && dim !== at ? ' dim' : ''}`.trim();
          return <i key={i} class={cls || undefined} style={{ '--c': colorOf(t.type), '--i': fresh ? i : undefined }}
            title={`${type} · ${RESULT[t.cls]}`} />;
        })}
      </div>
      <ul class="xl" data-dim={dim ?? undefined}>
        {legend.map((e, i) => (
          <li key={e.label} tabIndex={0} style={{ '--c': e.color }}
            onMouseEnter={() => setDim(i)} onMouseLeave={() => setDim(null)}
            onFocus={() => setDim(i)} onBlur={() => setDim(null)}>
            {e.label} <span class="mono">{int(e.n)}</span>
          </li>
        ))}
      </ul>
    </>
  );
}

export const LedgerCard = memo(function LedgerCard({ card, live, enter, colors, usdMax, valueRunning }: Props) {
  if (isGapCard(card)) {
    return (
      <article class="xc gap" data-seq={card.seq} aria-label={`Ledger ${int(card.seq)}, not recorded`}>
        <header class="xc-top"><span class="xc-seq mono">{int(card.seq)}</span></header>
        <p class="xc-gap">Not recorded</p>
      </article>
    );
  }
  const failed = card.types.reduce((n, t) => n + t.failed, 0);
  const why = !valueRunning ? 'stage is off' : card.source === 'backfill' ? 'not in the live log' : 'catching up';
  return (
    <article class={`xc${live ? ' live' : ''}${enter ? ' enter' : ''}`} data-seq={card.seq} aria-label={`Ledger ${int(card.seq)}`}>
      <header class="xc-top">
        <span class="xc-seq mono">{live ? <span class="xc-dot" aria-hidden="true" /> : null}{int(card.seq)}</span>
        <Age closeTime={card.close_time} />
      </header>
      <p class="xc-count">{plural(card.tx_count)}{card.complete ? `, ${int(failed)} failed` : ''}</p>
      {card.complete
        ? <Breakdown l={card} colors={colors} fresh={enter === true} />
        : <p class="xc-gone">Breakdown no longer stored</p>}
      <hr class="xc-hr" />
      {card.value ? <Value value={card.value} usdMax={usdMax} /> : <p class="xv-none">Value: {why}</p>}
    </article>
  );
});
