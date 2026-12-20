import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { openEvents } from './api';
import { streamUp, wireEvents } from './store';

class FakeES {
  static all: FakeES[] = [];
  readyState = 0;
  closed = false;
  ls: Record<string, (e: unknown) => void> = {};
  constructor(public url: string) { FakeES.all.push(this); }
  addEventListener(n: string, f: (e: unknown) => void) { this.ls[n] = f; }
  close() { this.closed = true; this.readyState = 2; }
  fire(n: string) { this.ls[n]?.({}); }
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeES.all = [];
  vi.stubGlobal('EventSource', FakeES);
  streamUp.value = false;
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const handlers = () => ({ ledger() {}, gap() {}, heartbeat() {}, resync() {}, open: vi.fn(), error: vi.fn() });

describe('EventSource reconnect', () => {
  it('reopens after CLOSED with 1 s, 2 s, 4 s ... capped at 30 s', () => {
    openEvents(handlers());
    const delays: number[] = [];
    for (let i = 0; i < 8; i++) {
      const es = FakeES.all.at(-1)!;
      es.readyState = 2;
      es.fire('error');
      expect(es.closed).toBe(true);
      const n = FakeES.all.length;
      let waited = 0;
      while (FakeES.all.length === n) { vi.advanceTimersByTime(500); waited += 500; }
      delays.push(waited);
    }
    expect(delays).toEqual([1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
  });

  it('does not replace an EventSource that is still CONNECTING (browser retries itself)', () => {
    const h = handlers();
    openEvents(h);
    const es = FakeES.all[0]!;
    es.readyState = 0;
    es.fire('error');
    vi.advanceTimersByTime(60_000);
    expect(FakeES.all).toHaveLength(1);
    expect(h.error).toHaveBeenCalled();
  });

  it('resets the backoff on a successful open', () => {
    openEvents(handlers());
    for (let i = 0; i < 3; i++) {
      FakeES.all.at(-1)!.readyState = 2;
      FakeES.all.at(-1)!.fire('error');
      vi.advanceTimersByTime(30_000);
    }
    FakeES.all.at(-1)!.fire('open');
    FakeES.all.at(-1)!.readyState = 2;
    FakeES.all.at(-1)!.fire('error');
    const n = FakeES.all.length;
    vi.advanceTimersByTime(999);
    expect(FakeES.all).toHaveLength(n);
    vi.advanceTimersByTime(1);
    expect(FakeES.all).toHaveLength(n + 1);
  });

  it('refetches via resync on the first open after an outage, not on a clean first open', () => {
    const h = handlers();
    const resync = vi.fn();
    openEvents({ ...h, resync });
    FakeES.all[0]!.fire('open');
    expect(resync).not.toHaveBeenCalled();
    FakeES.all[0]!.readyState = 2;
    FakeES.all[0]!.fire('error');
    vi.advanceTimersByTime(1000);
    FakeES.all[1]!.fire('open');
    expect(resync).toHaveBeenCalledTimes(1);
    FakeES.all[1]!.fire('open');
    expect(resync).toHaveBeenCalledTimes(1);
  });

  it('the closer stops reconnecting', () => {
    const stop = openEvents(handlers());
    FakeES.all[0]!.readyState = 2;
    FakeES.all[0]!.fire('error');
    stop();
    vi.advanceTimersByTime(60_000);
    expect(FakeES.all).toHaveLength(1);
  });

  it('streamUp is false while closed or reconnecting and true after open', () => {
    const stop = wireEvents();
    FakeES.all[0]!.fire('open');
    expect(streamUp.value).toBe(true);
    FakeES.all[0]!.readyState = 2;
    FakeES.all[0]!.fire('error');
    expect(streamUp.value).toBe(false);
    vi.advanceTimersByTime(1000);
    expect(FakeES.all).toHaveLength(2);
    expect(streamUp.value).toBe(false);
    FakeES.all[1]!.fire('open');
    expect(streamUp.value).toBe(true);
    stop();
  });
});
