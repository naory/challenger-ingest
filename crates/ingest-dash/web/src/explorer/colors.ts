import { OTHER_COLOR, TYPE_COLORS } from '../activity/palette';
import { isGapCard, type ExplorerCard } from '../api';

/**
 * A colour for every type on the cards. The five types with the most transactions get the
 * palette; the rest are Other. A type that had a colour in `previous` and is still among the
 * five keeps it, so colours do not jump as ledgers arrive.
 */
export function typeColors(cards: readonly ExplorerCard[], previous?: ReadonlyMap<string, string>): Map<string, string> {
  const totals = new Map<string, number>();
  for (const c of cards) {
    if (isGapCard(c)) continue;
    for (const t of c.types) totals.set(t.type, (totals.get(t.type) ?? 0) + t.ok + t.failed);
  }
  const ranked = [...totals].sort((a, b) => b[1] - a[1] || (a[0] < b[0] ? -1 : 1)).map(([t]) => t);
  const top = ranked.slice(0, TYPE_COLORS.length);
  const out = new Map<string, string>(ranked.map((t) => [t, OTHER_COLOR]));
  const free = new Set<string>(TYPE_COLORS);
  for (const t of top) {
    const kept = previous?.get(t);
    if (kept !== undefined && free.has(kept)) { out.set(t, kept); free.delete(kept); }
  }
  for (const t of top) {
    if (out.get(t) !== OTHER_COLOR) continue;
    const next = TYPE_COLORS.find((c) => free.has(c))!;
    out.set(t, next);
    free.delete(next);
  }
  return out;
}

/** Tile edge in pixels: smaller as a ledger grows, so its tiles always fit the card. */
export function tileSize(count: number): 10 | 8 | 6 | 4 {
  return count <= 126 ? 10 : count <= 216 ? 8 : count <= 400 ? 6 : 4;
}
