// Test process for the inventory agent. Only its own credential is available here.
import { readFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { AgentClient, ServerError } from './agents.mjs';
import { reportTask } from './a2a.mjs';

const [path, port] = process.argv.slice(2);
const [tenant, name, key] = readFileSync(path, 'ascii').trim().split(/\s+/);
const client = new AgentClient(tenant, name, key, { port: Number(port) });
try {
  await client.connect();
  for await (const line of createInterface({ input: process.stdin })) {
    const { operation, args, task } = JSON.parse(line);
    try {
      const result = operation === 'task' ? await reportTask(client, task, args)
        : await client.request(operation, args);
      console.log(JSON.stringify(result));
    } catch (e) {
      if (!(e instanceof ServerError || e instanceof TypeError)) throw e;
      console.log(JSON.stringify({ error: { code: e.code || 'INVALID_ARGUMENT' } }));
    }
  }
} finally {
  client.close();
}
