import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import { isGapCard } from '../api';
import { int } from '../batch/format';
import { startClock } from '../clock';
import { reducedMotion } from '../motion';
import { explorerSeqFromHash } from '../store';
import { typeColors } from './colors';
import { LedgerCard } from './LedgerCard';
import { PendingCard } from './PendingCard';
import { cards, explorerError, followNewest, goTo, lead, loadNewer, loadOlder, meta, pending, setLead } from './store';
import './explorer.css';

/** How long the "outside the range" note stays. */
const NOTE_MS = 4000;
/** More ledgers are fetched when the leading card comes this close to either end of those held. */
const EDGE_MARGIN = 6;

export function ExplorerTab() {
  const strip = useRef<HTMLDivElement>(null);
  const colors = useRef<Map<string, string>>(new Map());
  const smooth = useRef(false);
  const firstSeq = useRef<number | null>(null);
  /** A drag, swipe or wheel is under way: the strip is the user's until it comes to rest. */
  const userScroll = useRef(false);
  /** The leading card was just taken from where a scroll ended: nothing to align. */
  const fromScroll = useRef(false);
  const lastAt = useRef<number | null | undefined>(undefined);
  /** A card and where it sat, to keep the view still when cards are added in front of it. */
  const anchor = useRef<{ seq: number; left: number } | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [goValue, setGoValue] = useState('');
  /** The ledger that last arrived while the strip was following, idle: it and the waiting card animate. */
  const enterSeq = useRef<number | null>(null);
  useEffect(() => startClock(), []);

  const list = cards.value;
  const m = meta.value;
  const at = lead.value;
  const idx = at === null ? 0 : Math.max(0, list.findIndex((c) => c.seq === at));

  // Decided while drawing, so the card carries its mark from its first frame. Arrivals are only
  // animated when nobody is scrolling and the strip follows the newest: otherwise they are added
  // out of sight and the view must not move.
  const first = list[0]?.seq ?? null;
  if (first !== null && firstSeq.current !== null && first > firstSeq.current && at === null && !userScroll.current) {
    enterSeq.current = first;
  }
  firstSeq.current = first;

  const showNote = (seq: number) => {
    setNote(`Ledger ${seq} is outside what this node recorded. Showing the nearest.`);
  };
  useEffect(() => {
    if (note === null) return;
    const t = setTimeout(() => setNote(null), NOTE_MS);
    return () => clearTimeout(t);
  }, [note]);

  // A ledger named in the address is where the strip opens.
  useEffect(() => {
    const seq = explorerSeqFromHash(location.hash);
    if (seq === null) return;
    void goTo(seq).then(({ clamped }) => { if (clamped) showNote(seq); });
  }, []);

  // The address follows the leading card, without filling the back button.
  useEffect(() => {
    if (m === null) return;
    const hash = at === null ? '#explorer' : `#explorer/${at}`;
    if (location.hash !== hash) history.replaceState(null, '', hash);
  }, [at, m === null]);

  // Where the strip sits. A step or a jump aligns the leading card (smoothly). Cards added in
  // front of what the user is looking at move the scroll position by as much, so the view stays
  // still, also in the middle of a swipe. Only an idle strip that follows the newest goes back
  // to the start.
  useLayoutEffect(() => {
    const el = strip.current;
    if (!el) return;
    const leftOf = (seq: number): number | null => {
      const c = el.querySelector<HTMLElement>(`[data-seq="${seq}"]`);
      return c ? c.offsetLeft - el.offsetLeft : null;
    };
    const moved = lastAt.current !== at;
    lastAt.current = at;
    const behavior = smooth.current && !reducedMotion.peek() ? 'smooth' : 'auto';
    smooth.current = false;
    if (moved) {
      if (!fromScroll.current) {
        const left = at === null ? 0 : leftOf(at) ?? 0;
        if (Math.abs(el.scrollLeft - left) > 1) el.scrollTo?.({ left, behavior });
      }
    } else if (at === null && !userScroll.current) {
      if (el.scrollLeft > 1) el.scrollTo?.({ left: 0, behavior: 'auto' });
    } else if (anchor.current) {
      const left = leftOf(anchor.current.seq);
      if (left !== null && left !== anchor.current.left) el.scrollLeft += left - anchor.current.left;
    }
    fromScroll.current = false;
    const seq = at ?? list[0]?.seq;
    const left = seq === undefined ? null : leftOf(seq);
    anchor.current = seq === undefined || left === null ? null : { seq, left };
  }, [at, list]);

  const step = async (dir: 1 | -1) => {
    if (dir === 1) {
      const next = list[idx + 1];
      if (!next) return;
      smooth.current = true;
      setLead(next.seq);
      if (idx + 1 >= list.length - EDGE_MARGIN) void loadOlder();
      return;
    }
    if (idx === 0) {
      if (at === null) return;
      await loadNewer();
    }
    const fresh = cards.peek();
    const i = fresh.findIndex((c) => c.seq === lead.peek());
    const next = fresh[i - 1];
    if (!next) { if (i <= 0) followNewest(); return; }
    smooth.current = true;
    setLead(next.seq);
  };

  /**
   * After a drag or swipe, the card nearest the leading edge becomes the leading card. The strip
   * stays where the user left it.
   */
  const onScrollEnd = () => {
    const el = strip.current;
    if (!el || !userScroll.current) return;
    userScroll.current = false;
    let best: HTMLElement | null = null;
    for (const c of el.querySelectorAll<HTMLElement>('.xc')) {
      const d = Math.abs(c.offsetLeft - el.offsetLeft - el.scrollLeft);
      if (best === null || d < Math.abs(best.offsetLeft - el.offsetLeft - el.scrollLeft)) best = c;
    }
    if (best?.classList.contains('xc-pending')) {
      // Back at the front: follow the newest again.
      if (lead.peek() !== null) { fromScroll.current = true; setLead(null); }
      return;
    }
    const seq = Number(best?.dataset.seq);
    const held = cards.peek();
    const i = held.findIndex((c) => c.seq === seq);
    if (i < 0) return;
    const newest = meta.peek()?.newest ?? null;
    const next = seq === newest ? null : seq;
    if (next !== lead.peek()) {
      fromScroll.current = true;
      setLead(next);
    }
    if (i >= held.length - EDGE_MARGIN) void loadOlder();
    if (i < EDGE_MARGIN && newest !== null && held[0]!.seq < newest) void loadNewer();
  };
  const scrollTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const onScroll = () => {
    if (!userScroll.current) return;
    clearTimeout(scrollTimer.current);
    scrollTimer.current = setTimeout(onScrollEnd, 140);
  };
  const onUser = () => { userScroll.current = true; };
  useEffect(() => () => clearTimeout(scrollTimer.current), []);

  const onKey = (e: KeyboardEvent) => {
    const dir = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
    if (dir === 0) return;
    e.preventDefault();
    void step(dir);
  };

  const onGo = (e: Event) => {
    e.preventDefault();
    const text = goValue.trim().replace(/,/g, '');
    if (!/^[1-9]\d{0,14}$/.test(text)) return;
    const seq = Number(text);
    setGoValue('');
    smooth.current = true;
    void goTo(seq).then(({ clamped }) => { if (clamped) showNote(seq); });
  };

  if (m === null) {
    return explorerError.value
      ? <p class="xp-err" role="alert">Could not load ledgers: {explorerError.value}</p>
      : <p class="xp-empty">Loading ledgers…</p>;
  }
  if (m.newest === null || m.oldest === null || list.length === 0) {
    return <p class="xp-empty">No ledgers yet. They appear here as the light node validates them.</p>;
  }

  // The same map object as long as nothing in it changed, so cards that did not change are not
  // drawn again.
  const nextColors = typeColors(list, colors.current);
  if (nextColors.size !== colors.current.size || [...nextColors].some(([k, v]) => colors.current.get(k) !== v)) {
    colors.current = nextColors;
  }
  let usdMax = 1;
  for (const c of list) {
    if (isGapCard(c) || !c.value) continue;
    usdMax = Math.max(usdMax, c.value.paid_usd ?? 0, c.value.traded_usd ?? 0);
  }
  const atNewest = at === null;
  const atOldest = (list[idx]?.seq ?? m.oldest) <= m.oldest;
  const n = pending.value;

  return (
    <section class="xp" aria-label="Explorer">
      <div class="xp-bar">
        <h2 class="xp-title">Ledgers</h2>
        <span class="xp-sub">newest first · <span class="mono">{int(m.oldest)}</span> to <span class="mono">{int(m.newest)}</span></span>
        {n > 0 ? <button type="button" class="xp-new" onClick={() => { smooth.current = true; followNewest(); }}>{int(n)} new</button> : null}
        <span class="xp-spacer" />
        <form class="xp-goto" onSubmit={onGo}>
          <input type="text" inputMode="numeric" aria-label="Go to ledger" placeholder="Go to ledger"
            value={goValue} onInput={(e) => setGoValue((e.target as HTMLInputElement).value)} />
          <button type="submit" class="btn">Go</button>
        </form>
        <div class="xp-nav">
          <button type="button" class="btn" aria-label="Newer ledger" disabled={atNewest} onClick={() => void step(-1)}>‹</button>
          <button type="button" class="btn" aria-label="Older ledger" disabled={atOldest} onClick={() => void step(1)}>›</button>
        </div>
      </div>
      {note ? <p class="xp-msg" role="status">{note}</p> : null}
      {explorerError.value ? <p class="xp-err" role="alert">Could not refresh: {explorerError.value}</p> : null}
      <div class="xs" ref={strip} role="region" aria-label="Ledgers" tabIndex={0} onKeyDown={onKey} onScroll={onScroll}
        onPointerDown={onUser} onTouchStart={onUser} onWheel={onUser}>
        {list[0]!.seq === m.newest
          ? <PendingCard key={`next-${m.newest + 1}`} seq={m.newest + 1} enter={enterSeq.current === m.newest} />
          : null}
        {list.map((c) => (
          <LedgerCard key={c.seq} card={c} live={c.seq === m.newest} enter={c.seq === enterSeq.current} colors={colors.current}
            usdMax={usdMax} valueRunning={m.value_running} />
        ))}
      </div>
    </section>
  );
}
