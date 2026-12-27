/** One transaction of a ledger: its type, as an index into the ledger's `types`, and how it ended. */
export interface Tile { type: number; cls: 'tes' | 'tec' | 'other' }

const DIGITS = '0123456789abcdefghijklmnopqrstuvwxyz';
const CLASSES = { a: 'tes', b: 'tec', c: 'other' } as const;

/**
 * Reads the server's `tiles` string: two characters per transaction, a base-36 type index and
 * `a` (success), `b` (`tec`) or `c` (anything else). A string that does not fit gives no tiles.
 */
export function decodeTiles(tiles: string): Tile[] {
  if (tiles.length % 2 !== 0) return [];
  const out: Tile[] = [];
  for (let i = 0; i < tiles.length; i += 2) {
    const type = DIGITS.indexOf(tiles[i]!);
    const cls = CLASSES[tiles[i + 1] as keyof typeof CLASSES];
    if (type < 0 || cls === undefined) return [];
    out.push({ type, cls });
  }
  return out;
}
