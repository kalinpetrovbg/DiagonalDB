// Node.js client for one authenticated site. Call methods sequentially.
import { once } from 'node:events';
import { createConnection } from 'node:net';

export const MISSING = Symbol('MISSING');

export class ServerError extends Error {
  constructor(code) {
    super(code);
    this.name = 'ServerError';
    this.code = code;
  }
}

function name(s) {
  if (typeof s !== 'string' || !/^[a-zA-Z0-9._-]{1,64}$/.test(s)) {
    throw new TypeError('Invalid identifier');
  }
  return s;
}

function integer(n, low, high) {
  if (typeof n !== 'bigint' && !Number.isSafeInteger(n)) {
    throw new TypeError('Expected a BigInt or safe integer');
  }
  if (n < low || n > high) throw new RangeError('Integer outside protocol range');
  return String(n);
}

function quantity(n) {
  if (n === MISSING) return 'MISSING';
  if (n === null) return 'NULL';
  return integer(n, -(2n ** 63n), 2n ** 63n - 1n);
}

function decode(s) {
  if (s === 'NULL') return null;
  if (s === 'MISSING') return MISSING;
  return BigInt(s);
}

async function* lines(socket) {
  let buffer = '';
  for await (const chunk of socket) {
    buffer += chunk.toString('utf8');
    let index;
    while ((index = buffer.indexOf('\n')) !== -1) {
      if (index >= 1024) throw new Error('Invalid DiagonalDB line');
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      yield line.split(' ');
    }
    if (buffer.length >= 1024) throw new Error('Invalid DiagonalDB line');
  }
}

export class Session {
  #identity;
  #key;
  #options;
  #socket;
  #lines;
  #pending = false;

  constructor(site, key, { host = '127.0.0.1', port = 7654, timeout = 10000 } = {}, tenant) {
    this.site = name(site);
    this.#identity = tenant === undefined ? [this.site] : [name(tenant), this.site];
    if (typeof key !== 'string' || !/^[a-fA-F0-9]{64}$/.test(key)) {
      throw new TypeError('Invalid key');
    }
    this.#key = key;
    this.#options = { host, port, timeout };
  }

  async connect() {
    if (this.#pending) throw new Error('A command is pending');
    this.close();
    const socket = createConnection(this.#options);
    this.#socket = socket;
    socket.on('timeout', () => socket.destroy(new Error('DiagonalDB timeout')));
    // An idle peer may disconnect before a subsequent command.
    socket.on('error', () => {});
    try {
      await once(socket, 'connect');
      this.#lines = lines(socket);
      await this.exchange(['AUTH', ...this.#identity, this.#key]);
      return this;
    } catch (error) {
      this.close();
      throw error;
    }
  }

  close() {
    this.#socket?.destroy();
    this.#socket = undefined;
    this.#lines = undefined;
  }

  async #line() {
    const { value, done } = await this.#lines.next();
    if (done) throw new Error('Incomplete DiagonalDB reply');
    return value;
  }

  async exchange(fields, at) {
    if (at !== undefined) fields.push('AT', integer(at, 0n, 2n ** 64n - 1n));
    if (this.#pending) throw new Error('A command is pending');
    if (!this.#socket || this.#socket.destroyed) throw new Error('Call connect() first');
    this.#pending = true;
    try {
      this.#socket.write(fields.join(' ') + '\n');
      const header = await this.#line();
      if (header.length === 2 && header[0] === 'ERR') throw new ServerError(header[1]);
      if (header.length !== 4 || header[0] !== 'OK') throw new Error('Malformed DiagonalDB reply');
      const revision = BigInt(header[1]);
      const count = Number(header[2]);
      const partners = Number(header[3]);
      if (!Number.isInteger(count) || count < 0 || count > 2 ** 20 ||
          !Number.isInteger(partners) || partners < 0 || partners > count) {
        throw new Error('Invalid row or partner count');
      }
      const rows = [];
      for (let i = 0; i < count; ++i) {
        rows.push(await this.#line());
      }
      return { revision, partners, rows };
    } catch (error) {
      if (!(error instanceof ServerError)) this.close();
      throw error;
    } finally {
      this.#pending = false;
    }
  }

}

export class Client extends Session {
  async #call(fields, at) {
    const { revision, partners, rows } = await this.exchange(fields, at);
    return { revision, partners, rows: rows.map(row => {
      if (row.length !== 7) throw new Error('Malformed DiagonalDB row');
      const [rev, period, id, sender, receiver, sent, received] = row;
      return { revision: BigInt(rev), period, id, sender, receiver,
        sent: decode(sent), received: decode(received) };
    }) };
  }

  async report(period, id, sender, receiver, value) {
    return this.#call(['REPORT', name(period), name(id), name(sender), name(receiver), quantity(value)]);
  }

  async pair(period, id, at) {
    return this.#call(['PAIR', name(period), name(id)], at);
  }

  async history(period, id, at) {
    return this.#call(['HISTORY', name(period), name(id)], at);
  }

  async diagonal(at) {
    return this.#call(['DIAGONAL'], at);
  }
}
