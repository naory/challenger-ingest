// Fails when the gzip of all dist/assets/*.js exceeds the first-load budget.
import { readdirSync, readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';
import { join } from 'node:path';

const LIMIT = 92_160;
const dir = new URL('../dist/assets/', import.meta.url).pathname;
const files = readdirSync(dir).filter((f) => f.endsWith('.js'));
if (files.length === 0) { console.error('size: no dist/assets/*.js (run pnpm build)'); process.exit(1); }
let total = 0;
for (const f of files) {
  const n = gzipSync(readFileSync(join(dir, f)), { level: 9 }).length;
  console.log(`${f}: ${n} B gzip`);
  total += n;
}
console.log(`total: ${total} B gzip (limit ${LIMIT})`);
if (total > LIMIT) { console.error('size: over budget'); process.exit(1); }
