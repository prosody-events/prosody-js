/**
 * Batch definitions, and the registry that keeps the batch objects of one
 * subscription.
 * @module lib/batch
 * @private
 */

const { AsyncLocalStorage } = require("node:async_hooks");
const { TransientError } = require("./errors");
const { describeValue } = require("./state/bridge");

/** Prosody's name for each batch option. */
const OPTION_NAMES = Object.freeze({
  __proto__: null,
  maxWaitMs: "max_wait",
  maxSize: "max_size",
  maxMessages: "max_messages",
});

// The lease scopes that enclose the current async context. A commit, or a
// second lease of the same definition, waits for an open lease. It would wait
// forever, so it fails at once. Async work that a callback starts keeps the
// store after the callback settles, so each scope records whether it is open.
const leaseScopes = new AsyncLocalStorage();

/**
 * Maps each frozen definition to its factory and native options. Only
 * {@link batch} adds entries.
 * @private
 */
const batchDefinitions = new WeakMap();

/**
 * The bit of each batch method in a method mask. `src/batch/definition.rs`
 * reads the mask with the same bits.
 */
const METHOD_BITS = Object.freeze({
  flush: 1,
  preFlush: 1 << 1,
  merge: 1 << 2,
  size: 1 << 3,
  postFlush: 1 << 4,
  abort: 1 << 5,
});

/**
 * Reads the batch methods of an object or a class prototype into a method
 * mask. The `in` test reads no getter, so a `size` getter does not run.
 * @param {object} target - The object or prototype.
 * @returns {number} The method mask.
 * @private
 */
function methodsOf(target) {
  let mask = "size" in target ? METHOD_BITS.size : 0;
  for (const name of ["flush", "preFlush", "merge", "postFlush", "abort"]) {
    if (typeof target[name] === "function") mask |= METHOD_BITS[name];
  }
  return mask;
}

/** Defines a batch from a class or a factory function. */
function batch(factory, options = {}) {
  if (typeof factory !== "function") {
    throw new TypeError("batch: factory must be a class or a function");
  }
  // Prosody checks the methods of a class prototype when the client
  // subscribes. A transpiled class has no `class` source text, but it has
  // `flush` on its prototype.
  const isClass =
    /^class\b/.test(Function.prototype.toString.call(factory)) ||
    typeof factory.prototype?.flush === "function";
  const definition = Object.freeze({ name: factory.name || "batch" });
  batchDefinitions.set(definition, {
    // A function with a prototype can be a compiled class, so Prosody
    // constructs it. Arrow and async functions have no prototype.
    make: factory.prototype === undefined ? factory : () => new factory(),
    native: {
      name: definition.name,
      classMethods: isClass ? methodsOf(factory.prototype) : undefined,
      // Prosody rejects an unknown key. Any other key passes quoted, so a
      // Prosody name such as `max_size` is unknown too.
      keys: Object.keys(options).map(
        (key) => OPTION_NAMES[key] ?? JSON.stringify(key),
      ),
      maxWaitMs: options.maxWaitMs,
      maxSize: options.maxSize,
      maxMessages: options.maxMessages,
    },
  });
  return definition;
}

/**
 * Builds the registry of one subscription. It keeps each batch object under a
 * numeric ID until Prosody releases the ID.
 * @param {object[]} definitions - The definitions that the subscription
 *   registers.
 * @returns {{ indices: Map<object, number>, objects: Map<number, object>,
 *   native: object }} The position of each definition, the live objects, and
 *   the native batch callbacks.
 * @private
 */
function batchRegistry(definitions) {
  const indices = new Map();
  const objects = new Map();
  let lastId = 0;

  const make = async (factory) => {
    const object = await factory();
    if (object === null || typeof object !== "object") {
      throw new TransientError(
        `batch: the factory must return an object, got ${describeValue(object)}`,
      );
    }
    lastId += 1;
    objects.set(lastId, object);
    return { id: lastId, methods: methodsOf(object) };
  };

  const native = definitions.map((definition, index) => {
    const access = batchDefinitions.get(definition);
    if (access === undefined) {
      throw new TypeError("subscribe: each batch must come from batch()");
    }
    if (indices.has(definition)) {
      throw new TypeError(`subscribe: batch ${definition.name} appears twice`);
    }
    indices.set(definition, index);
    return { ...access.native, make: () => make(access.make) };
  });

  // Runs one method of an object. A flush and a pre-flush get a signal that
  // aborts when Prosody cancels the step.
  const call = async ([id, step, otherId, cancel]) => {
    const object = objects.get(id);
    if (step === "merge") {
      await object.merge(objects.get(otherId));
      return;
    }
    if (cancel === null || cancel === undefined) {
      await object[step]();
      return;
    }
    const controller = new AbortController();
    cancel.cancelled().then((fired) => {
      if (fired) controller.abort(new Error(`batch ${step} cancelled`));
    });
    await object[step](controller.signal);
  };

  return {
    indices,
    objects,
    native: {
      definitions: native,
      call,
      size: async ([id]) => objects.get(id).size,
      release: ([id]) => {
        objects.delete(id);
      },
    },
  };
}

/**
 * Throws when an open lease encloses the caller. A commit waits for each open
 * lease, so a commit inside a batch callback would wait for it forever.
 * @param {Function} Transient - The transient error class of the caller.
 * @private
 */
function refuseCommitInLease(Transient) {
  if (leaseScopes.getStore()?.some((scope) => scope.open)) {
    throw new Transient(
      "commit: a batch callback is still running. The commit would wait for it forever",
    );
  }
}

/**
 * Gives a callback the object of a lease. The proxy, and each method read
 * through it, throws when the scope is no longer open. Methods run on the
 * object, so private fields work through the proxy. A proxy must return a
 * frozen own method itself, so that method has no scope check.
 * @param {object} object - The batch object.
 * @param {{ open: boolean }} scope - The lease scope.
 * @returns {{ proxy: object, revoke: () => void }} The proxy and its revoke
 *   function.
 * @private
 */
function scoped(object, scope) {
  return Proxy.revocable(object, {
    get(target, key) {
      const value = Reflect.get(target, key);
      if (typeof value !== "function") return value;
      const own = Reflect.getOwnPropertyDescriptor(target, key);
      if (own?.writable === false && !own.configurable) return value;
      return (...args) => {
        if (!scope.open) {
          throw new TypeError("batch: the callback of this lease settled");
        }
        return Reflect.apply(value, target, args);
      };
    },
    set: (target, key, value) => Reflect.set(target, key, value),
  });
}

module.exports = {
  METHOD_BITS,
  batch,
  batchRegistry,
  leaseScopes,
  methodsOf,
  refuseCommitInLease,
  scoped,
};
