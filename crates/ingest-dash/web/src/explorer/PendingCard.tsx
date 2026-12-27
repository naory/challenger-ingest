import { int } from '../batch/format';

/** The XRP mark, drawn as two strokes so it can be traced. */
export function XrpMark() {
  return (
    <svg class="xrp-mark" viewBox="-12 -12 536 448" aria-hidden="true">
      <path pathLength={1} d="M437,0h74L357,152.48c-55.77,55.19-146.19,55.19-202,0L.94,0H75L192,115.83a91.11,91.11,0,0,0,127.91,0Z" />
      <path pathLength={1} d="M74.05,424H0L155,270.58c55.77-55.19,146.19-55.19,202,0L512,424H438L320,307.23a91.11,91.11,0,0,0-127.91,0Z" />
    </svg>
  );
}

const GHOSTS = Array.from({ length: 54 }, (_, i) => i);

/**
 * The ledger after the newest one: a place held at the front of the strip until the light node
 * validates it. `enter` slides it in, pushing the row along.
 */
export function PendingCard({ seq, enter }: { seq: number; enter: boolean }) {
  return (
    <article class={`xc xc-pending${enter ? ' enter' : ''}`} aria-label={`Waiting for ledger ${int(seq)}`}>
      <header class="xc-top">
        <span class="xc-seq mono">{int(seq)}</span>
        <span class="xc-ago">next</span>
      </header>
      <div class="xq-mark"><XrpMark /></div>
      <p class="xq-text">Waiting for validation<span class="xq-dots" aria-hidden="true"><i>.</i><i>.</i><i>.</i></span></p>
      <div class="xq-ghost" aria-hidden="true">
        {GHOSTS.map((i) => <i key={i} style={{ '--i': i }} />)}
      </div>
    </article>
  );
}
