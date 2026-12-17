import {
  ProsodyClient,
  batch,
  type Batch,
  type DeepReadonly,
  type EventHandler,
  type Mergeable,
} from "../index";

interface Search {
  bulk(
    lines: readonly string[],
    options: { signal: AbortSignal },
  ): Promise<void>;
}

interface Transaction {
  upsert(row: LedgerRow): Promise<void>;
  commit(): Promise<void>;
  rollback(): Promise<void>;
}

interface LedgerRow {
  id: string;
  account: string;
  cents: number;
}

declare const search: Search;
declare const pool: { begin(): Promise<Transaction> };
declare function notifyAccountOwner(account: string): Promise<void>;

// Bulk index lines. Objects of several keys merge into one group flush.
class IndexLines implements Batch, Mergeable {
  lines: string[] = [];

  get size() {
    return this.lines.length;
  }

  merge(other: DeepReadonly<this>) {
    this.lines.push(...other.lines);
  }

  // Each line carries the event id, and the index stores a line under its id.
  // So a second flush of the same lines changes nothing.
  async flush(signal: AbortSignal) {
    await search.bulk(this.lines, { signal });
  }
}

// One database transaction for each batch object. The factory opens it. An
// upsert keyed by the row id makes a second flush of the same rows harmless.
class LedgerTx implements Batch {
  constructor(private readonly tx: Transaction) {}

  record(row: LedgerRow) {
    return this.tx.upsert(row);
  }

  flush() {
    return this.tx.commit();
  }

  abort() {
    return this.tx.rollback();
  }
}

const LINES = batch(IndexLines, { maxSize: 500, maxWaitMs: 50 });
const LEDGER = batch(async () => new LedgerTx(await pool.begin()));

const handler = {
  async onMessage(context, message) {
    await context.batch(LINES, (lines) => {
      lines.lines.push(
        JSON.stringify({ id: message.payload.id, document: message.payload }),
      );
    });

    await context.batch(LEDGER, (tx) => tx.record(message.payload));
    context.send("ledger-events", message.key, {
      id: message.payload.id,
      posted: true,
    });
    await context.commit();
    await notifyAccountOwner(message.payload.account);
    return null;
  },
  async onExcise() {
    return null;
  },
  async onTimer() {},
} satisfies EventHandler<LedgerRow>;

export async function run(client: ProsodyClient): Promise<void> {
  await client.subscribe(handler, LINES, LEDGER);
}
