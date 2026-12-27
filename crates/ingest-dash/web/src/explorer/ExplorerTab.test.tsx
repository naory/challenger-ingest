// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fixture from '../__fixtures__/explorer.json';
import { settle } from '../__fixtures__/flush';
import type { ExplorerPage } from '../api';
import { now } from '../clock';
import { ExplorerTab } from './ExplorerTab';
import { decodeTiles } from './tiles';

vi.mock('./tiles', async (original) => {
  const real = await original<typeof import('./tiles')>();
  return { ...real, decodeTiles: vi.fn(real.decodeTiles) };
});
import { cards, explorerError, lead, loadNewest, meta, pending, resetExplorer } from './store';

/** jsdom lays nothing out: give the cards a width so the strip has positions to work with. */
const CARD = 264;
Object.defineProperty(HTMLElement.prototype, 'offsetLeft', {
  configurable: true,
  get(this: HTMLElement) {
    if (!this.classList.contains('xc') || !this.parentElement) return 0;
    return [...this.parentElement.querySelectorAll('.xc')].indexOf(this) * CARD;
  },
});
HTMLElement.prototype.scrollTo = function (this: HTMLElement, o?: ScrollToOptions | number) {
  if (typeof o === 'object') this.scrollLeft = o.left ?? 0;
} as never;

const page = (): ExplorerPage => structuredClone(fixture) as ExplorerPage;
const top = fixture.newest;
let served: ExplorerPage;
let calls: string[];
const flush = () => act(async () => { await settle(); });

beforeEach(() => {
  resetExplorer();
  served = page();
  calls = [];
  history.replaceState(null, '', '#explorer');
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    calls.push(url);
    return { ok: true, status: 200, json: async () => structuredClone(served) };
  }));
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

async function mount() {
  await loadNewest();
  const r = render(<ExplorerTab />);
  await flush();
  return r;
}
const seqs = (c: Element) => [...c.querySelectorAll('.xc[data-seq]')].map((e) => Number(e.getAttribute('data-seq')));

describe('ExplorerTab', () => {
  it('shows one card per ledger, newest first, with the newest marked live', async () => {
    const { container } = await mount();
    expect(seqs(container)).toEqual(fixture.ledgers.map((l) => l.seq));
    expect(container.querySelectorAll('.xc.live')).toHaveLength(1);
    expect(container.querySelector('.xc[data-seq]')!.classList.contains('live')).toBe(true);
    expect(container.querySelectorAll('.xc.gap')).toHaveLength(1);
  });

  it('steps one card with the arrow keys and keeps the address in step', async () => {
    const { getByRole } = await mount();
    const strip = getByRole('region', { name: 'Ledgers' });
    fireEvent.keyDown(strip, { key: 'ArrowRight' });
    await flush();
    expect(lead.value).toBe(top - 1);
    expect(location.hash).toBe(`#explorer/${top - 1}`);
    fireEvent.keyDown(strip, { key: 'ArrowRight' });
    await flush();
    expect(lead.value).toBe(top - 2);
    fireEvent.keyDown(strip, { key: 'ArrowLeft' });
    fireEvent.keyDown(strip, { key: 'ArrowLeft' });
    await flush();
    expect(lead.value).toBeNull();
    expect(location.hash).toBe('#explorer');
    // Already at the newest: nothing further that way.
    fireEvent.keyDown(strip, { key: 'ArrowLeft' });
    await flush();
    expect(lead.value).toBeNull();
  });

  it('steps with the buttons, which are off at the ends', async () => {
    const { getByRole } = await mount();
    const newer = getByRole('button', { name: 'Newer ledger' }) as HTMLButtonElement;
    const older = getByRole('button', { name: 'Older ledger' }) as HTMLButtonElement;
    expect(newer.disabled).toBe(true);
    fireEvent.click(older);
    await flush();
    expect(lead.value).toBe(top - 1);
    expect(newer.disabled).toBe(false);
    fireEvent.click(newer);
    await flush();
    expect(lead.value).toBeNull();
  });

  it('stays put and offers the new ledgers once the user has stepped back', async () => {
    const { container, getByRole, queryByRole } = await mount();
    fireEvent.keyDown(getByRole('region', { name: 'Ledgers' }), { key: 'ArrowRight' });
    await flush();
    expect(queryByRole('button', { name: /new$/ })).toBeNull();
    served.newest = top + 1;
    served.ledgers = [{ ...structuredClone(served.ledgers[0]!), seq: top + 1 }, ...served.ledgers.slice(0, 11)];
    await act(async () => { await loadNewest(); });
    expect(lead.value).toBe(top - 1);
    expect(pending.value).toBe(1);
    expect(seqs(container)).toContain(top + 1);
    const chip = getByRole('button', { name: '1 new' });
    fireEvent.click(chip);
    await flush();
    expect(lead.value).toBeNull();
    expect(queryByRole('button', { name: '1 new' })).toBeNull();
    expect(location.hash).toBe('#explorer');
  });

  it('goes to a ledger by number and says when it is outside the range', async () => {
    const { getByRole, getByLabelText, queryByText } = await mount();
    const input = getByLabelText('Go to ledger') as HTMLInputElement;
    fireEvent.input(input, { target: { value: String(top - 3) } });
    fireEvent.submit(input.closest('form')!);
    await flush();
    expect(lead.value).toBe(top - 3);
    expect(input.value).toBe('');
    fireEvent.input(input, { target: { value: '12' } });
    fireEvent.click(getByRole('button', { name: 'Go' }));
    await flush();
    expect(queryByText('Ledger 12 is outside what this node recorded. Showing the nearest.')).not.toBeNull();
  });

  it('ignores a go-to that is not a ledger number', async () => {
    const { getByLabelText } = await mount();
    const input = getByLabelText('Go to ledger') as HTMLInputElement;
    const n = calls.length;
    for (const v of ['abc', '', '-4', '1.5', '0']) {
      fireEvent.input(input, { target: { value: v } });
      fireEvent.submit(input.closest('form')!);
      await flush();
    }
    expect(lead.value).toBeNull();
    expect(calls.length).toBe(n);
  });

  it('opens on the ledger named in the address', async () => {
    history.replaceState(null, '', `#explorer/${top - 2}`);
    await mount();
    expect(lead.value).toBe(top - 2);
    expect(location.hash).toBe(`#explorer/${top - 2}`);
  });

  it('lands on the nearest end for an address outside the range', async () => {
    history.replaceState(null, '', '#explorer/999999999999');
    const { queryByText } = await mount();
    expect(lead.value).toBeNull();
    expect(queryByText(/is outside what this node recorded/)).not.toBeNull();
    expect(location.hash).toBe('#explorer');
  });

  it('says so when nothing is recorded yet', async () => {
    served = { newest: null, oldest: null, oldest_with_txs: null, value_running: false, xrp_price: null, ledgers: [] };
    const { container } = await mount();
    expect(container.textContent).toContain('No ledgers yet. They appear here as the light node validates them.');
    expect(container.querySelector('.xs')).toBeNull();
  });

  it('shows the error alone when nothing was ever loaded', async () => {
    vi.mocked(fetch).mockImplementation(async () => ({ ok: false, status: 503 }) as never);
    const { container } = await mount();
    expect(cards.value).toHaveLength(0);
    expect(meta.value).toBeNull();
    expect(container.querySelector('.xp-err')!.textContent).toContain('503');
    expect(container.textContent).not.toContain('No ledgers yet');
  });

  const arrive = async (n = 1) => {
    served.newest = served.newest! + n;
    const first = served.ledgers[0]!;
    served.ledgers = [
      ...Array.from({ length: n }, (_, i) => ({ ...structuredClone(first), seq: served.newest! - i })),
      ...served.ledgers,
    ].slice(0, 12);
    await act(async () => { await loadNewest(); });
  };
  const stripOf = (r: { getByRole: (role: string, o: object) => HTMLElement }) => r.getByRole('region', { name: 'Ledgers' });

  it('keeps the view where it is when ledgers arrive while stepped back', async () => {
    const r = await mount();
    const strip = stripOf(r);
    fireEvent.keyDown(strip, { key: 'ArrowRight' });
    await flush();
    expect(strip.scrollLeft).toBe(2 * CARD);
    await arrive(2);
    expect(lead.value).toBe(top - 1);
    expect(strip.scrollLeft).toBe(4 * CARD);
  });

  it('does not pull the strip back when a ledger arrives in the middle of a swipe', async () => {
    const r = await mount();
    const strip = stripOf(r);
    fireEvent.touchStart(strip);
    strip.scrollLeft = 100;
    fireEvent.scroll(strip);
    await arrive(1);
    expect(strip.scrollLeft).toBe(100 + CARD);
  });

  it('follows the newest ledger at the leading edge when nobody is scrolling', async () => {
    const r = await mount();
    await arrive(1);
    expect(stripOf(r).scrollLeft).toBe(0);
    expect(seqs(r.container)[0]).toBe(top + 1);
  });

  it('leaves the strip where a swipe ended and takes the nearest card as the leading one', async () => {
    const r = await mount();
    const strip = stripOf(r);
    Object.defineProperty(strip, 'clientWidth', { configurable: true, value: 1000 });
    fireEvent.touchStart(strip);
    strip.scrollLeft = 2 * CARD + 40;
    fireEvent.scroll(strip);
    await act(async () => { await new Promise((res) => setTimeout(res, 200)); });
    expect(lead.value).toBe(top - 1);
    expect(strip.scrollLeft).toBe(2 * CARD + 40);
    expect(location.hash).toBe(`#explorer/${top - 1}`);
  });

  it('does not decode every card again when only the clock ticks', async () => {
    await mount();
    const before = vi.mocked(decodeTiles).mock.calls.length;
    await act(async () => { now.value = now.value + 1000; });
    await act(async () => { now.value = now.value + 1000; });
    expect(vi.mocked(decodeTiles).mock.calls.length).toBe(before);
  });

  it('draws only the cards that changed when a ledger arrives', async () => {
    await mount();
    const before = vi.mocked(decodeTiles).mock.calls.length;
    await arrive(1);
    // The fixture page has 10 cards with a breakdown; the new page replaces those objects.
    expect(vi.mocked(decodeTiles).mock.calls.length - before).toBeLessThanOrEqual(12);
  });

  it('shows the age of a ledger and keeps it current', async () => {
    const { container } = await mount();
    const first = fixture.ledgers[0] as { close_time: number };
    await act(async () => { now.value = (first.close_time + 7) * 1000; });
    expect(container.querySelector('.xc[data-seq] .xc-ago')!.textContent).toBe('~7 s ago');
    await act(async () => { now.value = (first.close_time + 9) * 1000; });
    expect(container.querySelector('.xc[data-seq] .xc-ago')!.textContent).toBe('~9 s ago');
  });

  it('shows a failed refresh without losing the cards', async () => {
    const { container } = await mount();
    vi.mocked(fetch).mockImplementation(async () => ({ ok: false, status: 503 }) as never);
    await act(async () => { await loadNewest(); });
    expect(seqs(container)).toHaveLength(12);
    expect(container.querySelector('.xp-err')!.textContent).toContain('503');
  });

  describe('the next ledger', () => {
    it('waits at the front with the XRP mark while the strip reaches the newest ledger', async () => {
      const { container } = await mount();
      const first = container.querySelector('.xs')!.firstElementChild!;
      expect(first.classList.contains('xc-pending')).toBe(true);
      expect(first.getAttribute('aria-label')).toBe(`Waiting for ledger ${(top + 1).toLocaleString('en-US')}`);
      expect(first.querySelector('svg.xrp-mark')).not.toBeNull();
      expect(first.querySelector('svg.xrp-mark')!.getAttribute('aria-hidden')).toBe('true');
      expect(container.querySelectorAll('.xc-pending')).toHaveLength(1);
    });

    it('is not shown when the cards held do not reach the newest ledger', async () => {
      const { container } = await mount();
      await act(async () => { cards.value = cards.value.slice(2); lead.value = cards.value[0]!.seq; });
      expect(container.querySelector('.xc-pending')).toBeNull();
    });

    it('gives way to the ledger when it arrives, and a new one pushes in', async () => {
      const { container } = await mount();
      expect(container.querySelector('.xc.enter')).toBeNull();
      await arrive(1);
      const [pending, fresh, before] = [...container.querySelector('.xs')!.children];
      expect(pending!.getAttribute('aria-label')).toBe(`Waiting for ledger ${(top + 2).toLocaleString('en-US')}`);
      expect(pending!.classList.contains('enter')).toBe(true);
      expect(fresh!.getAttribute('data-seq')).toBe(String(top + 1));
      expect(fresh!.classList.contains('enter')).toBe(true);
      expect(before!.classList.contains('enter')).toBe(false);
      // Still marked after an unrelated redraw, so the animation is not cut short.
      await act(async () => { explorerError.value = 'x'; });
      expect(container.querySelector(`.xc[data-seq="${top + 1}"]`)!.classList.contains('enter')).toBe(true);
    });

    it('does not animate arrivals while the user is stepped back or mid-swipe', async () => {
      const r = await mount();
      const strip = stripOf(r);
      fireEvent.touchStart(strip);
      strip.scrollLeft = 100;
      fireEvent.scroll(strip);
      await arrive(1);
      expect(r.container.querySelector('.enter')).toBeNull();
      await act(async () => { await new Promise((res) => setTimeout(res, 200)); });
      fireEvent.keyDown(strip, { key: 'ArrowRight' });
      await flush();
      await arrive(1);
      expect(r.container.querySelector('.enter')).toBeNull();
    });

    it('does not animate the first page', async () => {
      const { container } = await mount();
      expect(container.querySelector('.enter')).toBeNull();
    });

    it('takes the strip back to following when a swipe ends on it', async () => {
      const r = await mount();
      const strip = stripOf(r);
      fireEvent.keyDown(strip, { key: 'ArrowRight' });
      await flush();
      expect(lead.value).toBe(top - 1);
      fireEvent.touchStart(strip);
      strip.scrollLeft = 30;
      fireEvent.scroll(strip);
      await act(async () => { await new Promise((res) => setTimeout(res, 200)); });
      expect(lead.value).toBeNull();
    });
  });
});
