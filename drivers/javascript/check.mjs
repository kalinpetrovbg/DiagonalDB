// Consume credentials over stdin only. No package installation is required.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { Client, MISSING, ServerError } from './diagonaldb.mjs';

const { port, keys, period, offset, checkOnly } = JSON.parse(readFileSync(0, 'utf8'));
const steps = JSON.parse(readFileSync(new URL('../warehouse.json', import.meta.url), 'utf8'));
const sites = {};
const value = x => x === 'MISSING' ? MISSING : x === null ? null : BigInt(x);
const result = ([revision, partners, ...rows]) => ({
  revision: BigInt(revision + offset), partners,
  rows: rows.map(([rev, id, sent, received]) => ({
    revision: BigInt(rev + offset), period, id, sender: 'London', receiver: 'Paris',
    sent: value(sent), received: value(received),
  })),
});

try {
  await assert.rejects(new Client('Paris', keys.London, { port }).connect(),
    e => e instanceof ServerError && e.code === 'AUTH');
  for (const [site, key] of Object.entries(keys)) {
    sites[site] = await new Client(site, key, { port }).connect();
  }
  if (checkOnly) {
    const row = (await sites.Paris.pair(period, 'A', offset + 2)).rows[0];
    assert.deepEqual([row.sent, row.received], [120n, 118n]);
  } else {
    await assert.rejects(sites.London.pair(period, 'A\nDIAGONAL'), TypeError);
    await assert.rejects(sites.London.report(period, 'A', 'London', 'Paris', 2 ** 60), TypeError);
    await assert.rejects(sites.London.report(period, 'A', 'London', 'Paris', 2n ** 63n), RangeError);
    for (const [site, op, args, expected] of steps) {
      const client = sites[site];
      if (op === 'reconnect') {
        client.close();
        await client.connect();
        continue;
      }
      if (op === 'report') args[3] = value(args[3]);
      if (op === 'diagonal' && args.length) args[0] += offset;
      if (op !== 'diagonal') args.unshift(period);
      const query = client[op](...args);
      if (typeof expected === 'string') {
        await assert.rejects(query, e => e instanceof ServerError && e.code === expected);
      } else {
        assert.deepEqual(await query, result(expected));
      }
    }
  }
} finally {
  for (const c of Object.values(sites)) c.close();
}
