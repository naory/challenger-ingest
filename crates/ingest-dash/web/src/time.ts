export type LiveKind = 'live' | 'stale' | 'offline' | 'empty';

/** A tip closed at most this many seconds before the server's clock is "live". */
export const LIVE_MAX_AGE_S = 30;

/** Freshness of the tip. Times are unix seconds; `offsetS` is server minus client clock. */
export function liveState(
  tipClose: number | null,
  clientNow: number,
  offsetS: number,
  streamUp: boolean,
): { state: LiveKind; ageS: number } {
  if (tipClose === null) return { state: 'empty', ageS: 0 };
  const ageS = Math.max(0, Math.round(clientNow + offsetS - tipClose));
  if (!streamUp) return { state: 'offline', ageS };
  return { state: ageS <= LIVE_MAX_AGE_S ? 'live' : 'stale', ageS };
}

/** Approximate age, always with "~". */
export function formatAgo(ageS: number): string {
  if (ageS < 90) return `~${ageS} s`;
  if (ageS < 5400) return `~${Math.round(ageS / 60)} min`;
  return `~${Math.round(ageS / 3600)} h`;
}
