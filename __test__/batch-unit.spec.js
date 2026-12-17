const {
  Context,
  PermanentError,
  ProsodyClient,
  TransientError,
  TransientStateError,
  batch,
} = require("../index.js");
const { METHOD_BITS, batchRegistry, methodsOf } = require("../lib/batch");
const { StateHandle } = require("../lib/state/handle");
const { mockConfig } = require("./support");

// Batch classes with one optional method each.
class Sized {
  get size() {
    return 0;
  }

  async flush() {}
}

class Merged {
  merge() {}
  async flush() {}
}

// A batch class whose `flush` is a field, not a method.
class Fields {
  flush = async () => {};
}

// A class as a compiler emits it for ES5: a function that requires `new`,
// with `flush` as a field.
function Compiled() {
  if (!new.target) throw new TypeError("Cannot call a class as a function");
  this.flush = async () => {};
}

// A batch class with every method. Its size getter counts its reads.
class Rows {
  static sizeReads = 0;
  #rows = [];

  add(row) {
    this.#rows.push(row);
  }

  get rows() {
    return this.#rows;
  }

  get size() {
    Rows.sizeReads += 1;
    return this.#rows.length;
  }

  async flush() {}
  async preFlush() {}
  async postFlush() {}
  async abort() {}
  merge(other) {
    this.#rows.push(...other.rows);
  }
}

// A native error that carries its category the way the native layer does.
const tagged = (category, message = "refused") =>
  Object.assign(new Error(message), { cause: new Error(category) });

// A context over a fake native context. Each lease of the fake records its
// release, and the fake records each native call.
async function fakeContext(definitions, native = {}) {
  const registry = batchRegistry(definitions);
  const leases = [];
  const nativeContext = {
    async batch(index) {
      const { id } = await registry.native.definitions[index].make();
      const lease = { id, released: 0, release: () => (lease.released += 1) };
      leases.push(lease);
      return lease;
    },
    ...native,
  };
  return { context: new Context(nativeContext, registry), leases, registry };
}

describe("batch definitions (unit)", () => {
  // Each method sets its own bit, and the size test runs no getter.
  it("reads the method mask without running a getter", () => {
    expect(methodsOf(Rows.prototype)).toBe(
      Object.values(METHOD_BITS).reduce((mask, bit) => mask | bit, 0),
    );
    expect(methodsOf({ flush() {} })).toBe(METHOD_BITS.flush);
    expect(methodsOf({ size: 0, merge() {} })).toBe(
      METHOD_BITS.size | METHOD_BITS.merge,
    );
    expect(Rows.sizeReads).toBe(0);
  });

  // The camelCase options become Prosody's names. Any other key passes
  // quoted, so Prosody rejects it, and it sets no value.
  it("passes the option keys to Prosody with Prosody's names", () => {
    const ROWS = batch(Rows, {
      maxWaitMs: 50,
      maxSize: 10,
      maxMessages: 4,
      maxWiat: 1,
      max_size: 99,
    });
    const [native] = batchRegistry([ROWS]).native.definitions;
    expect(native).toMatchObject({
      name: "Rows",
      classMethods: methodsOf(Rows.prototype),
      keys: ["max_wait", "max_size", "max_messages", '"maxWiat"', '"max_size"'],
      maxWaitMs: 50,
      maxSize: 10,
      maxMessages: 4,
    });
  });

  // A function factory has no class methods, so Prosody checks each object.
  it("gives a function factory no class methods", () => {
    const factory = async () => new Rows();
    const [native] = batchRegistry([batch(factory)]).native.definitions;
    expect(native).toMatchObject({ name: "factory", classMethods: undefined });
  });

  it("rejects a definition that batch() did not make, and a repeat", () => {
    const ROWS = batch(Rows);
    expect(() => batchRegistry([{ name: "Rows" }])).toThrow(TypeError);
    expect(() => batchRegistry([ROWS, ROWS])).toThrow(/appears twice/);
  });

  // Prosody checks the option keys and the class methods when the client
  // subscribes. A class with `size` and no `merge` takes `maxSize` but not
  // `maxWaitMs`, and the reverse holds for `merge` without `size`.
  it.each([
    [batch(Rows, { maxWiat: 1 }), /batch option "maxWiat"/],
    [batch(Rows, { max_size: 1 }), /batch option "max_size"/],
    [batch(Fields), /no flush method/],
    [batch(Sized, { maxSize: 5 }), undefined],
    [batch(Sized, { maxWaitMs: 5 }), /merge/],
    [batch(Merged, { maxWaitMs: 5 }), undefined],
    [batch(Merged, { maxSize: 5 }), /size/],
    [batch(Rows, { maxWaitMs: 5, maxSize: 5, maxMessages: 5 }), undefined],
  ])("passes the definition %# to Prosody", async (definition, error) => {
    const client = await ProsodyClient.create(mockConfig({}));
    try {
      const subscribed = client.subscribe(
        { onMessage: () => null, onExcise: () => null, onTimer: () => {} },
        definition,
      );
      await (error === undefined
        ? expect(subscribed).resolves.toBeUndefined()
        : expect(subscribed).rejects.toThrow(error));
    } finally {
      await client.shutdown();
    }
  });
});

describe("batch registry (unit)", () => {
  it("keeps each object until Prosody releases its ID", async () => {
    const { native, objects } = batchRegistry([batch(Rows)]);
    const { id, methods } = await native.definitions[0].make();
    expect(objects.get(id)).toBeInstanceOf(Rows);
    expect(methods).toBe(methodsOf(Rows.prototype));

    native.release([id]);
    expect(objects.has(id)).toBe(false);
  });

  // A compiled class is a function that requires `new`, so Prosody
  // constructs each function that has a prototype.
  it("constructs a class that a compiler emits as a function", async () => {
    const { native, objects } = batchRegistry([batch(Compiled)]);
    const { id, methods } = await native.definitions[0].make();
    expect(objects.get(id)).toBeInstanceOf(Compiled);
    expect(methods).toBe(METHOD_BITS.flush);
  });

  it("rejects a factory result that is not an object", async () => {
    const { native } = batchRegistry([batch(() => 5)]);
    await expect(native.definitions[0].make()).rejects.toBeInstanceOf(
      TransientError,
    );
  });

  // A flush gets a signal that aborts when Prosody cancels the step.
  it("aborts the signal of a flush when Prosody cancels it", async () => {
    const { native, objects } = batchRegistry([batch(Rows)]);
    const { id } = await native.definitions[0].make();
    let signal;
    objects.get(id).flush = async (given) => {
      signal = given;
      await new Promise((resolve) => given.addEventListener("abort", resolve));
    };
    await native.call([id, "flush", null, { cancelled: async () => true }]);
    expect(signal.aborted).toBe(true);
  });

  it("merges the other object into the receiver", async () => {
    const { native, objects } = batchRegistry([batch(Rows)]);
    const [first, second] = await Promise.all([
      native.definitions[0].make(),
      native.definitions[0].make(),
    ]);
    objects.get(second.id).add("b");
    await native.call([first.id, "merge", second.id, null]);
    expect(objects.get(first.id).rows).toEqual(["b"]);
    await expect(native.size([first.id])).resolves.toBe(1);
  });
});

describe("Context batch, send, and commit (unit)", () => {
  // The lease ends when the callback settles, on success and on error, and
  // a use after that throws.
  it("releases the lease and closes the object when the callback settles", async () => {
    const ROWS = batch(Rows);
    const { context, leases } = await fakeContext([ROWS]);

    let escaped;
    let add;
    const total = await context.batch(ROWS, (rows) => {
      escaped = rows;
      add = rows.add;
      rows.add("a");
      return rows.rows.length;
    });
    expect(total).toBe(1);
    expect(() => escaped.add("b")).toThrow(TypeError);
    expect(() => add("b")).toThrow(TypeError);

    const failure = new Error("callback failed");
    await expect(
      context.batch(ROWS, () => {
        throw failure;
      }),
    ).rejects.toBe(failure);
    expect(leases.map((lease) => lease.released)).toEqual([1, 1]);
  });

  // A proxy must return a frozen method itself, so the callback can still
  // use a frozen object.
  it("gives the callback the methods of a frozen object", async () => {
    const FROZEN = batch(() =>
      Object.freeze({
        rows: [],
        add(row) {
          this.rows.push(row);
        },
        async flush() {},
      }),
    );
    const { context } = await fakeContext([FROZEN]);
    const total = context.batch(FROZEN, (rows) => {
      rows.add("a");
      return rows.rows.length;
    });
    await expect(total).resolves.toBe(1);
  });

  // A second lease of one definition inside its own callback, or a context
  // or state handle commit there, waits for the open lease. Each fails at
  // once instead.
  it("refuses a nested lease of the same definition and a nested commit", async () => {
    const ROWS = batch(Rows);
    const OTHER = batch(class Other extends Rows {});
    const commits = [];
    const commit = async (carrier) => commits.push(carrier);
    const { context, leases } = await fakeContext([ROWS, OTHER], { commit });
    const handle = new StateHandle({ commit });

    await context.batch(ROWS, async () => {
      await expect(context.batch(ROWS, () => {})).rejects.toBeInstanceOf(
        TransientError,
      );
      await expect(context.commit()).rejects.toThrow(/batch callback/);
      await expect(handle.commit()).rejects.toBeInstanceOf(TransientStateError);
      await context.batch(OTHER, () => {});
    });
    expect(leases).toHaveLength(2);
    expect(commits).toHaveLength(0);

    await context.commit();
    await handle.commit();
    expect(commits).toHaveLength(2);
  });

  // Async work that a callback starts keeps its async context after the
  // callback settles. Its commit and its lease do not wait for a lease.
  it("allows a commit and a lease from work that outlives the callback", async () => {
    const ROWS = batch(Rows);
    const commits = [];
    const { context, leases } = await fakeContext([ROWS], {
      commit: async (carrier) => commits.push(carrier),
    });

    let start;
    const started = new Promise((resolve) => (start = resolve));
    let later;
    await context.batch(ROWS, () => {
      later = started.then(async () => {
        await context.commit();
        await context.batch(ROWS, () => {});
      });
    });
    start();
    await later;
    expect(commits).toHaveLength(1);
    expect(leases).toHaveLength(2);
  });

  it("rejects a definition that the subscription did not register", async () => {
    const { context } = await fakeContext([]);
    await expect(context.batch(batch(Rows), () => {})).rejects.toBeInstanceOf(
      TransientError,
    );
  });

  // A held send gives the native layer the JSON text and the event metadata.
  it("passes a held send and excise to the native context", async () => {
    const calls = [];
    const { context } = await fakeContext([], {
      send: (...args) => calls.push(["send", ...args]),
      excise: (...args) => calls.push(["excise", ...args]),
    });
    expect(context.send("t", "k", { id: "e1", type: "x", n: 1 })).toBe(
      undefined,
    );
    context.excise("t", "k");
    expect(calls).toEqual([
      [
        "send",
        "t",
        "k",
        JSON.stringify({ id: "e1", type: "x", n: 1 }),
        { eventId: "e1", eventType: "x" },
      ],
      ["excise", "t", "k"],
    ]);
  });

  // The native category picks the handler error class.
  it("classifies native send, lease, and commit errors", async () => {
    const ROWS = batch(Rows);
    const { context } = await fakeContext([ROWS], {
      send: () => {
        throw tagged("permanent");
      },
      batch: async () => {
        throw tagged("transient");
      },
      commit: async () => {
        throw tagged("permanent");
      },
    });
    expect(() => context.send("t", "k", {})).toThrow(PermanentError);
    await expect(context.batch(ROWS, () => {})).rejects.toBeInstanceOf(
      TransientError,
    );
    await expect(context.commit()).rejects.toBeInstanceOf(PermanentError);
  });
});
