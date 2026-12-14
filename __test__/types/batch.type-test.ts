import {
  batch,
  type Batch,
  type BatchDefinition,
  type Context,
  type DeepReadonly,
  type Mergeable,
} from "../../index";

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2
    ? true
    : false;
declare function assertTrue<T extends true>(): void;

declare const context: Context;

class Plain implements Batch {
  rows: string[] = [];
  async flush() {}
}

class Grouped implements Batch, Mergeable {
  rows: string[] = [];
  get size() {
    return this.rows.length;
  }
  merge(other: DeepReadonly<this>) {
    this.rows.push(...other.rows);
  }
  async flush() {}
}

const PLAIN = batch(Plain, { maxMessages: 10 });
const GROUPED = batch(Grouped, { maxWaitMs: 50, maxSize: 100 });
const FACTORY = batch(async () => new Plain());
assertTrue<Equal<typeof PLAIN, BatchDefinition<Plain>>>();
assertTrue<Equal<typeof FACTORY, BatchDefinition<Plain>>>();
assertTrue<Equal<typeof GROUPED, BatchDefinition<Grouped>>>();

// A group needs merge, and a size limit needs size.
// @ts-expect-error maxWaitMs requires merge.
batch(Plain, { maxWaitMs: 50 });
// @ts-expect-error maxSize requires size.
batch(Plain, { maxSize: 10 });
// @ts-expect-error an unknown option.
batch(Plain, { maxWiat: 10 });

// merge reads other and must not change it.
class Mutating implements Batch, Mergeable {
  rows: string[] = [];
  merge(other: DeepReadonly<this>) {
    // @ts-expect-error other is read-only.
    other.rows.push("x");
  }
  async flush() {}
}
void Mutating;

// The callback gets the object type, and batch returns its result.
async function lease(): Promise<void> {
  const count = await context.batch(GROUPED, (rows) => rows.rows.length);
  assertTrue<Equal<typeof count, number>>();
  const sent: void = context.send("topic", "key", { id: "e1" });
  void sent;
  // @ts-expect-error a payload must be JSON-compatible.
  context.send("topic", "key", { at: new Date() });
  await context.commit();
}
void lease;
