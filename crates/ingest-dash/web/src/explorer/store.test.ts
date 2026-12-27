import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ExplorerCard, ExplorerPage } from '../api';
import { cards, explorerError, followNewest, goTo, lead, loadNewer, loadNewest, loadOlder, MAX_CARDS, meta, PAGE, pending, resetExplorer, setLead } from './store';

const led = (seq: number): ExplorerCard => ({
  seq, close_time: seq, source: 'light', tx_count: 0, complete: true, types: [], tiles: '', value: null,
});
/** A fake server holding ledgers `oldest..=newest`. */
let newest = 100;
const oldest = 10;
function serve(before?: number, limit = PAGE): ExplorerPage {
  const hi = before === undefined ? newest : Math.min(Math.max(before - 1, oldest), newest);
  const lo = Math.max(hi - limit + 1, oldest);
  const ledgers: ExplorerCard[] = [];
  for (let s = hi; s >= lo; s--) ledgers.push(led(s));
  return { newest, oldest, oldest_with_txs: oldest, value_running: true, xrp_price: 2, ledgers };
}
const seqs = () => cards.value.map((c) => c.seq);
let calls: string[] = [];

beforeEach(() => {
  newest = 100;
  calls = [];
  resetExplorer();
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    calls.push(url);
    const q = new URL(url, 'http://x').searchParams;
    const before = q.get('before');
    const body = serve(before === null ? undefined : Number(before), Number(q.get('limit') ?? PAGE));
    return { ok: true, status: 200, json: async () => body };
  }));
});
afterEach(() => { vi.unstubAllGlobals(); });

describe('explorer store', () => {
  it('loads the newest page', async () => {
    await loadNewest();
    expect(seqs()[0]).toBe(100);
    expect(seqs()).toHaveLength(PAGE);
    expect(meta.value?.newest).toBe(100);
    expect(lead.value).toBeNull();
    expect(pending.value).toBe(0);
  });

  it('prepends a new ledger without duplicates', async () => {
    await loadNewest();
    newest = 101;
    await loadNewest();
    expect(seqs().slice(0, 3)).toEqual([101, 100, 99]);
    expect(new Set(seqs()).size).toBe(seqs().length);
    expect(pending.value).toBe(0);
  });

  it('takes the fresh copy of a ledger it already holds', async () => {
    await loadNewest();
    const fetchMock = vi.mocked(fetch);
    fetchMock.mockImplementationOnce(async () => {
      const body = serve();
      (body.ledgers[0] as { tx_count: number }).tx_count = 7;
      return { ok: true, status: 200, json: async () => body } as never;
    });
    await loadNewest();
    expect((cards.value[0] as { tx_count: number }).tx_count).toBe(7);
  });

  it('starts again from the newest page after falling far behind while following', async () => {
    await loadNewest();
    newest = 500;
    await loadNewest();
    expect(seqs()[0]).toBe(500);
    expect(seqs()).toHaveLength(PAGE);
  });

  it('counts new ledgers and stays put once the user has stepped back', async () => {
    await loadNewest();
    lead.value = 98;
    newest = 103;
    await loadNewest();
    expect(lead.value).toBe(98);
    expect(pending.value).toBe(3);
    expect(seqs()).toContain(98);
    followNewest();
    expect(lead.value).toBeNull();
    expect(pending.value).toBe(0);
  });

  it('loads older ledgers and stops at the oldest', async () => {
    await loadNewest();
    await loadOlder();
    expect(seqs()).toHaveLength(2 * PAGE);
    expect(seqs().at(-1)).toBe(100 - 2 * PAGE + 1);
    for (let i = 0; i < 20; i++) await loadOlder();
    expect(seqs().at(-1)).toBe(oldest);
    const n = calls.length;
    await loadOlder();
    expect(calls.length).toBe(n);
    expect(new Set(seqs()).size).toBe(seqs().length);
  });

  it('goes to a ledger it holds without asking the server', async () => {
    await loadNewest();
    const n = calls.length;
    expect(await goTo(97)).toEqual({ clamped: false });
    expect(lead.value).toBe(97);
    expect(calls.length).toBe(n);
  });

  it('goes to a ledger far back, then can step newer again', async () => {
    await loadNewest();
    expect(await goTo(40)).toEqual({ clamped: false });
    expect(lead.value).toBe(40);
    expect(seqs()[0]).toBe(40 + PAGE);
    await loadNewer();
    expect(seqs()[0]).toBe(40 + 2 * PAGE);
    expect(seqs()).toContain(40);
    expect(new Set(seqs()).size).toBe(seqs().length);
  });

  it('goes to the nearest end for a number outside the range', async () => {
    await loadNewest();
    expect(await goTo(5)).toEqual({ clamped: true });
    expect(lead.value).toBe(oldest);
    expect(await goTo(100_000)).toEqual({ clamped: true });
    expect(lead.value).toBeNull();
    expect(seqs()[0]).toBe(100);
  });

  it('goes to a ledger before anything was loaded', async () => {
    expect(await goTo(50)).toEqual({ clamped: false });
    expect(lead.value).toBe(50);
    expect(seqs()).toContain(50);
  });

  it('goes to a ledger even when the first load starts right after it', async () => {
    // What happens when the page opens on `#explorer/<seq>`: the jump, then the tab's own load.
    const jump = goTo(50);
    const load = loadNewest();
    expect(await jump).toEqual({ clamped: false });
    await load;
    expect(lead.value).toBe(50);
    expect(seqs()).toContain(50);
    expect(meta.value?.newest).toBe(100);
  });

  it('goes to a ledger whichever of the jump and the first load answers last', async () => {
    for (const slowFirst of [true, false]) {
      resetExplorer();
      let release!: () => void;
      const gate = new Promise<void>((r) => { release = r; });
      let n = 0;
      vi.mocked(fetch).mockImplementation((async (url: string) => {
        const mine = n++;
        // Hold back either the jump's reply (the first request) or the load's (the second).
        if ((mine === 0) === slowFirst) await gate;
        const q = new URL(url, 'http://x').searchParams;
        const before = q.get('before');
        const body = serve(before === null ? undefined : Number(before), PAGE);
        return { ok: true, status: 200, json: async () => body };
      }) as never);
      const jump = goTo(50);
      const load = loadNewest();
      await new Promise((r) => setTimeout(r, 5));
      release();
      await Promise.all([jump, load]);
      expect(lead.value, `slowFirst=${slowFirst}`).toBe(50);
      expect(seqs(), `slowFirst=${slowFirst}`).toContain(50);
      expect(meta.value?.newest).toBe(100);
    }
  });

  it('says a first jump was outside the range', async () => {
    expect(await goTo(5)).toEqual({ clamped: true });
    expect(lead.value).toBe(oldest);
    resetExplorer();
    expect(await goTo(100_000)).toEqual({ clamped: true });
    expect(lead.value).toBeNull();
    expect(seqs()[0]).toBe(100);
  });

  it('keeps the cards and reports an error when a fetch fails', async () => {
    await loadNewest();
    vi.mocked(fetch).mockImplementationOnce(async () => ({ ok: false, status: 503 }) as never);
    await loadNewest();
    expect(explorerError.value).toMatch(/503/);
    expect(seqs()[0]).toBe(100);
    await loadNewest();
    expect(explorerError.value).toBeNull();
  });

  it('shows what arrived while a slow request was in flight', async () => {
    await loadNewest();
    let release!: () => void;
    const slow = new Promise<void>((r) => { release = r; });
    const stale = serve();
    vi.mocked(fetch).mockImplementationOnce(async () => {
      await slow;
      return { ok: true, status: 200, json: async () => stale } as never;
    });
    const first = loadNewest();
    newest = 102;
    const second = loadNewest();
    release();
    await Promise.all([first, second]);
    expect(seqs()[0]).toBe(102);
    expect(meta.value?.newest).toBe(102);
  });

  it('never holds more than the cap', async () => {
    await loadNewest();
    newest = 100 + MAX_CARDS + 30;
    for (let s = 101; s <= newest; s += 5) {
      const keep = newest;
      newest = s;
      await loadNewest();
      newest = keep;
    }
    expect(seqs().length).toBeLessThanOrEqual(MAX_CARDS);
  });

  it('never holds more than the cap while stepped back either', async () => {
    await loadNewest();
    setLead(99);
    for (let s = 105; s <= 100 + MAX_CARDS + 60; s += 5) {
      newest = s;
      await loadNewest();
    }
    expect(seqs().length).toBeLessThanOrEqual(MAX_CARDS);
    expect(seqs()).toContain(99);
    expect(lead.value).toBe(99);
    expect(pending.value).toBe(newest - 100);
    // Going back to the newest still works once the newest cards were let go.
    followNewest();
    await loadNewest();
    expect(seqs()[0]).toBe(newest);
  });

  it('sends one request at a time for the newest page, and one more for what came meanwhile', async () => {
    await loadNewest();
    calls = [];
    newest = 101;
    const all = [loadNewest(), loadNewest(), loadNewest(), loadNewest(), loadNewest()];
    newest = 103;
    await Promise.all(all);
    expect(calls).toHaveLength(2);
    expect(seqs()[0]).toBe(103);
  });

  it('holds the ledgers just above a far jump too, so they can be reached by scrolling', async () => {
    await loadNewest();
    expect(await goTo(50)).toEqual({ clamped: false });
    expect(lead.value).toBe(50);
    expect(seqs()).toContain(51);
    expect(seqs()).toContain(50 + PAGE);
    expect(seqs()).toContain(50 - PAGE + 1);
    for (let i = 1; i < seqs().length; i++) expect(seqs()[i]).toBe(seqs()[i - 1]! - 1);
  });
});
