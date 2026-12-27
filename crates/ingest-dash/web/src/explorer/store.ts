import { computed, effect, signal, untracked } from '@preact/signals';
import { fetchExplorer, type ExplorerCard, type ExplorerPage } from '../api';
import { onVisible } from '../motion';
import { lastLedgerSeq } from '../store';

/** Ledgers asked for at a time. */
export const PAGE = 12;
/** The most cards held; past it, cards are dropped from the end away from where the user is. */
export const MAX_CARDS = 240;
/** A card's value arrives a little after the ledger, so the newest page is re-read this often. */
export const EXPLORER_POLL_MS = 10_000;

export type ExplorerMeta = Omit<ExplorerPage, 'ledgers'>;

/** The cards held: newest first, contiguous. */
export const cards = signal<ExplorerCard[]>([]);
export const meta = signal<ExplorerMeta | null>(null);
export const explorerError = signal<string | null>(null);
/** The ledger at the leading edge of the strip; `null` means "follow the newest". */
export const lead = signal<number | null>(null);
/** The newest ledger the user has been shown at the leading edge. */
const seenNewest = signal<number | null>(null);
/** Ledgers that arrived since the user stepped back. */
export const pending = computed(() => {
  const n = meta.value?.newest ?? null;
  return lead.value === null || n === null || seenNewest.value === null ? 0 : Math.max(0, n - seenNewest.value);
});

let generation = 0;
let newestReq = 0;
let newestBusy: Promise<void> | null = null;
let newestAgain = false;

export function resetExplorer(): void {
  generation++;
  newestBusy = null;
  newestAgain = false;
  cards.value = [];
  meta.value = null;
  explorerError.value = null;
  lead.value = null;
  seenNewest.value = null;
}

const metaOf = ({ ledgers: _ledgers, ...m }: ExplorerPage): ExplorerMeta => m;
const fail = (err: unknown) => { explorerError.value = String(err); };

/** `held` with `page` laid over it; both newest first. The result is contiguous if they touch. */
function merge(held: ExplorerCard[], page: ExplorerCard[]): ExplorerCard[] {
  const bySeq = new Map(held.map((c) => [c.seq, c]));
  for (const c of page) bySeq.set(c.seq, c);
  return [...bySeq.values()].sort((a, b) => b.seq - a.seq);
}
const touches = (held: ExplorerCard[], page: ExplorerCard[]): boolean =>
  held.length > 0 && page.length > 0
  && page.at(-1)!.seq <= held[0]!.seq + 1 && page[0]!.seq >= held.at(-1)!.seq - 1;

/**
 * Reads the newest page. While following, new ledgers join at the front; once the user has
 * stepped back, the cards stay where they are unless the page touches them.
 */
export function loadNewest(): Promise<void> {
  // One request at a time: a burst of ledger events asks once more afterwards, not once each.
  if (newestBusy) { newestAgain = true; return newestBusy; }
  const run = (async () => {
    do { newestAgain = false; await readNewest(); } while (newestAgain);
  })().finally(() => { if (newestBusy === run) newestBusy = null; });
  newestBusy = run;
  return run;
}

async function readNewest(): Promise<void> {
  const req = ++newestReq;
  const gen = generation;
  try {
    const p = await fetchExplorer(undefined, PAGE);
    if (req !== newestReq || gen !== generation) return;
    explorerError.value = null;
    meta.value = metaOf(p);
    const held = cards.peek();
    if (touches(held, p.ledgers)) {
      const merged = merge(held, p.ledgers);
      const at = lead.peek();
      const cut = merged.length - MAX_CARDS;
      if (at === null) cards.value = merged.slice(0, MAX_CARDS);
      else if (cut <= 0) cards.value = merged;
      // Stepped back and full: let the newest cards go, as long as that keeps the user's card.
      // From then on the newest page no longer touches what is held, and `pending` keeps count.
      else if (merged.findIndex((c) => c.seq === at) >= cut) cards.value = merged.slice(cut);
    } else if (lead.peek() === null) {
      cards.value = p.ledgers;
    }
    if (lead.peek() === null) seenNewest.value = p.newest;
  } catch (err) {
    if (req === newestReq && gen === generation) fail(err);
  }
}

/** Adds the page below the oldest card held. Does nothing at the oldest recorded ledger. */
export async function loadOlder(): Promise<void> {
  const held = cards.peek();
  const last = held.at(-1);
  const oldest = meta.peek()?.oldest ?? null;
  if (!last || oldest === null || last.seq <= oldest) return;
  const gen = generation;
  try {
    const p = await fetchExplorer(last.seq, PAGE);
    if (gen !== generation) return;
    const merged = merge(cards.peek(), p.ledgers);
    cards.value = merged.slice(Math.max(0, merged.length - MAX_CARDS));
  } catch (err) {
    if (gen === generation) fail(err);
  }
}

/** Adds the page above the newest card held, after a jump far back. */
export async function loadNewer(): Promise<void> {
  const first = cards.peek()[0];
  const newest = meta.peek()?.newest ?? null;
  if (!first || newest === null || first.seq >= newest) return;
  const gen = generation;
  try {
    const p = await fetchExplorer(Math.min(newest, first.seq + PAGE) + 1, PAGE);
    if (gen !== generation) return;
    meta.value = metaOf(p);
    cards.value = merge(cards.peek(), p.ledgers).slice(0, MAX_CARDS);
  } catch (err) {
    if (gen === generation) fail(err);
  }
}

/**
 * Puts ledger `seq` at the leading edge. A number outside what was recorded goes to the nearest
 * end, and `clamped` says so.
 */
export async function goTo(seq: number): Promise<{ clamped: boolean }> {
  const clamp = (m: ExplorerMeta): number | null =>
    m.newest === null || m.oldest === null ? null : Math.min(Math.max(seq, m.oldest), m.newest);
  /** Makes `target` the leading card. */
  const land = (target: number): { clamped: boolean } => {
    if (target === meta.peek()?.newest) followNewest();
    else {
      if (lead.peek() === null) seenNewest.value = meta.peek()?.newest ?? null;
      lead.value = target;
    }
    return { clamped: target !== seq };
  };
  const known = meta.peek();
  const held = known ? clamp(known) : null;
  if (held !== null && cards.peek().some((c) => c.seq === held)) return land(held);
  // The server clamps too, so one request gives both the range and the page at the target.
  const gen = ++generation;
  newestReq++;
  try {
    const p = await fetchExplorer(seq + 1, PAGE);
    if (gen !== generation) return { clamped: false };
    explorerError.value = null;
    meta.value = metaOf(p);
    cards.value = p.ledgers;
    const target = clamp(p);
    if (target === null) return { clamped: false };
    const out = land(target);
    // The ledgers just above come too, so they can be reached by scrolling as well as stepping.
    await loadNewer();
    return out;
  } catch (err) {
    if (gen === generation) fail(err);
    return { clamped: false };
  }
}

/** Back to the newest ledger, following new ones as they arrive. */
export function followNewest(): void {
  lead.value = null;
  seenNewest.value = meta.peek()?.newest ?? null;
  const m = meta.peek();
  // After a jump far back the newest cards are not held: start again from them.
  if (m && m.newest !== null && cards.peek()[0]?.seq !== m.newest) {
    generation++;
    cards.value = [];
    void loadNewest();
  }
}

/** Steps away from the newest: remembers what the user had seen, so `pending` counts from there. */
export function setLead(seq: number | null): void {
  const m = meta.peek();
  if (seq === null || (m && seq === m.newest)) {
    if (lead.peek() !== null) followNewest();
    return;
  }
  if (lead.peek() === null) seenNewest.value = m?.newest ?? null;
  lead.value = seq;
}

/**
 * Loads the newest page now, on every ledger or gap the event stream reports, and every 10 s
 * while the page is visible. The caller runs it only while the Explorer tab is selected.
 * Returns a stopper.
 */
export function startExplorer(): () => void {
  let timer: ReturnType<typeof setInterval> | undefined;
  const stop = () => { clearInterval(timer); timer = undefined; };
  const kick = () => {
    stop();
    if (document.hidden) return;
    void loadNewest();
    timer = setInterval(() => { void loadNewest(); }, EXPLORER_POLL_MS);
  };
  kick();
  let first = true;
  const dispose = effect(() => {
    void lastLedgerSeq.value;
    if (first) { first = false; return; }
    untracked(() => { if (!document.hidden) void loadNewest(); });
  });
  const unsub = onVisible((hidden) => (hidden ? stop() : kick()));
  return () => { stop(); dispose(); unsub(); };
}
