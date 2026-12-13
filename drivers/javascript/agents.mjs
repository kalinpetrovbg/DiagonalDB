import { readFileSync } from 'node:fs';
import { Session, ServerError } from './diagonaldb.mjs';

export { ServerError };
const spec = JSON.parse(readFileSync(new URL('../agent-protocol.json', import.meta.url), 'utf8'));

function validate(op, args) {
  if (typeof op !== 'string' || !Object.hasOwn(spec.operations, op) ||
      !args || typeof args !== 'object' || Array.isArray(args)) {
    throw new TypeError('Invalid agent operation');
  }
  const fields = spec.operations[op][1];
  if (Object.keys(args).some(k => !Object.hasOwn(fields, k))) {
    throw new TypeError('Unexpected argument');
  }
  for (const [k, kind] of Object.entries(fields)) {
    if (kind.endsWith('?') && !Object.hasOwn(args, k)) continue;
    if (!Object.hasOwn(args, k) || typeof args[k] !== 'string' ||
        !new RegExp(spec.patterns[kind.replace('?', '')]).test(args[k])) {
      throw new TypeError('Invalid agent arguments');
    }
  }
}

function parseRow(op, values) {
  const keys = ['register', 'resolve'].includes(op) ? ['tenant', 'agent'] :
    op === 'watch' ? ['event', ...spec.fields] : spec.fields;
  if (keys.length !== values.length) throw new Error('Unexpected contract response');
  return Object.fromEntries(keys.map((k, i) => [k, values[i]]));
}

export class AgentClient extends Session {
  #principal;

  constructor(tenant, agent, key, { port = 7655 } = {}) {
    super(agent, key, { port, timeout: 15000 }, tenant);
    this.#principal = [tenant, agent];
  }

  async request(operation, args = {}) {
    validate(operation, args);
    const fields = Object.hasOwn(args, 'key') ? ['APPLY', args.key] : [];
    fields.push(operation.toUpperCase());
    if (operation === 'watch') {
      fields.push([...this.#principal, args.after].join('/'), args.wait_ms);
    } else {
      for (const k of Object.keys(spec.operations[operation][1])) {
        if (!['key', 'deadline', 'at'].includes(k)) fields.push(args[k]);
      }
      if (operation === 'expect') {
        fields.push(Object.hasOwn(args, 'deadline') ? args.deadline : '-', 'exact-v1');
      }
      if (Object.hasOwn(args, 'at')) fields.push('AT', args.at);
    }
    const { revision, partners, rows } = await this.exchange(fields);
    return { revision: String(revision), peers: partners, rows: rows.map(r => parseRow(operation, r)) };
  }
}
