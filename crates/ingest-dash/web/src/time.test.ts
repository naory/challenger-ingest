import { describe, expect, it } from 'vitest';
import { formatAgo, liveState } from './time';

describe('liveState', () => {
  it('live_state_uses_server_offset_and_clamps', () => {
    expect(liveState(1000, 900, 110, true)).toEqual({ state: 'live', ageS: 10 });
    expect(liveState(1000, 2000, 0, true)).toEqual({ state: 'stale', ageS: 1000 });
    expect(liveState(1000, 900, 0, true).ageS).toBe(0);
    expect(liveState(1000, 900, 110, false).state).toBe('offline');
    expect(liveState(null, 900, 0, true).state).toBe('empty');
  });
  it('boundary: 30 s is live, 31 s is stale', () => {
    expect(liveState(1000, 1030, 0, true).state).toBe('live');
    expect(liveState(1000, 1031, 0, true).state).toBe('stale');
  });
  it('formats ages with a tilde', () => {
    expect(formatAgo(3)).toBe('~3 s');
    expect(formatAgo(120)).toBe('~2 min');
  });
});
