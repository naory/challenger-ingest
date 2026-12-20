import type { ValueCoverage } from '../api';
import { int } from '../batch/format';
import '../batch/batch.css';

/** How much of the window the route stage has processed, and how far behind it is. */
export function Coverage({ c }: { c: ValueCoverage }) {
  const n = int(c.ledgers_in_window);
  return (
    <div class="cov-line">
      <span class="num">{c.expected_ledgers === null ? `Covers ${n} ledgers` : `Covers ${n} of ${int(c.expected_ledgers)} ledgers`}</span>
      {c.lag_ledgers !== null && c.lag_ledgers > 5 ? <span class="lag num">{int(c.lag_ledgers)} ledgers behind</span> : null}
    </div>
  );
}
