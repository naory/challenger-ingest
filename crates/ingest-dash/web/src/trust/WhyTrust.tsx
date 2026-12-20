import { Drawer } from '../ui/Drawer';
import { reducedMotion, setMotion } from '../motion';
import { snapshot } from '../store';

export function WhyTrust({ open, onClose }: { open: boolean; onClose: () => void }) {
  const servers = snapshot.value?.coverage.backfill_servers ?? [];
  const reduced = reducedMotion.value;
  return (
    <Drawer open={open} onClose={onClose} title="Why trust this?">
      <h3>Verified by light node</h3>
      <p>Ledgers marked <span class="ok">verified by light node</span> were checked by the light node before they were stored:</p>
      <ul>
        <li>validator signatures on the ledger</li>
        <li>an 80% quorum of the trusted validator list</li>
        <li>the ledger header hash</li>
        <li>the parent chain (each ledger links to the one before)</li>
        <li>the transaction tree root</li>
      </ul>

      <h3>Backfilled</h3>
      <p>Older ledgers fetched later are marked <span class="warn">backfilled</span>. They were checked by:</p>
      <ul>
        <li>a hash chain to a verified ledger</li>
        <li>header hashes</li>
        <li>the transaction tree root</li>
      </ul>
      <p>Backfill servers used:</p>
      {servers.length === 0 ? (
        <p>None recorded.</p>
      ) : (
        <ul>
          {servers.map((s, i) => <li key={i}>{s ?? 'server not recorded'}</li>)}
        </ul>
      )}

      <h3>Provenance unknown</h3>
      <p>
        <span class="warn">Provenance unknown</span> means the database has the ledger but not how it was obtained, so it is never shown as verified by light node.
        To fix it, run <code>ingest-process --classify-sources</code>.
      </p>

      <h3>What is not checked</h3>
      <ul>
        <li>Ledgers are not re-executed.</li>
        <li>Counts come from decoded transactions.</li>
        <li>Table order is just sorting, not a ranking of importance.</li>
      </ul>

      <h3>Credits</h3>
      <p>Built on Challenger Light (MIT). Not affiliated with its authors.</p>

      <h3>Motion</h3>
      <div class="seg-motion" role="group" aria-label="Motion">
        <button type="button" aria-pressed={!reduced} onClick={() => setMotion('full')}>Full</button>
        <button type="button" aria-pressed={reduced} onClick={() => setMotion('reduced')}>Reduced</button>
      </div>
    </Drawer>
  );
}
