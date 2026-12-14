/**
 * The event context passed to handlers: cancellation, timers, state, batch
 * objects, held records, and checkpoints.
 * @module lib/context
 * @private
 */

const { AsyncLocalStorage } = require("node:async_hooks");
const { scoped } = require("./batch");
const { TransientError, TransientStateError } = require("./errors");
const {
  defineHidden,
  injectedCarrier,
  toHandlerError,
  toStateError,
} = require("./state/bridge");
const { eventMetadata, toJson } = require("./state/codec");
const { stateDefinitionAccess } = require("./state/definitions");

// The batch definitions whose lease callbacks enclose the current async
// context. A commit, or a second lease of one of them, waits for the open
// lease. It would wait forever, so it fails at once.
const openLeases = new AsyncLocalStorage();

// The registry of a context whose subscription registered no batches.
const NO_BATCHES = Object.freeze({ indices: new Map(), objects: new Map() });

// The frozen demand of each native context, read on first access. The key is
// the native context, so the cache also works through a Proxy with a `set`
// trap. An entry goes away with its native context.
const demands = new WeakMap();

/** The event context that handlers receive. Each call propagates the trace. */
class Context {
  constructor(nativeContext, batches = NO_BATCHES) {
    // The vended state handles, cached by definition object, so repeated
    // state(definition) calls within one event return the same handle.
    // `batches` is the registry of the subscription's batch objects.
    defineHidden(this, { nativeContext, batches, stateHandles: new Map() });
  }

  get shouldCancel() {
    return this.nativeContext.shouldCancel;
  }

  get demand() {
    let demand = demands.get(this.nativeContext);
    if (demand === undefined) {
      demand = Object.freeze({ ...this.nativeContext.demand });
      demands.set(this.nativeContext, demand);
    }
    return demand;
  }

  async onCancel() {
    return this.nativeContext.onCancel();
  }

  async schedule(time) {
    return this.nativeContext.schedule(time, injectedCarrier());
  }

  async clearAndSchedule(time) {
    return this.nativeContext.clearAndSchedule(time, injectedCarrier());
  }

  async unschedule(time) {
    return this.nativeContext.unschedule(time, injectedCarrier());
  }

  async clearScheduled() {
    return this.nativeContext.clearScheduled(injectedCarrier());
  }

  async scheduled() {
    return this.nativeContext.scheduled(injectedCarrier());
  }

  async batch(definition, callback) {
    const index = this.batches.indices.get(definition);
    if (index === undefined) {
      throw new TransientError(
        "batch: pass a definition that the subscription registered",
      );
    }
    const open = openLeases.getStore() ?? new Set();
    if (open.has(definition)) {
      throw new TransientError(
        `batch: the callback of a ${definition.name} lease is still running. A second lease would wait for it forever`,
      );
    }

    let lease;
    try {
      lease = await this.nativeContext.batch(index, injectedCarrier());
    } catch (error) {
      throw toHandlerError(error);
    }
    const { proxy, revoke } = scoped(this.batches.objects.get(lease.id));
    try {
      return await openLeases.run(new Set(open).add(definition), () =>
        callback(proxy),
      );
    } finally {
      revoke();
      lease.release();
    }
  }

  send(topic, key, payload) {
    const json = toJson(payload, TransientError);
    try {
      this.nativeContext.send(topic, key, json, eventMetadata(payload));
    } catch (error) {
      throw toHandlerError(error);
    }
  }

  excise(topic, key) {
    try {
      this.nativeContext.excise(topic, key);
    } catch (error) {
      throw toHandlerError(error);
    }
  }

  async commit() {
    if (openLeases.getStore()?.size > 0) {
      throw new TransientError(
        "commit: a batch callback is still running. The commit would wait for it forever",
      );
    }
    try {
      await this.nativeContext.commit(injectedCarrier());
    } catch (error) {
      throw toHandlerError(error);
    }
  }

  state(definition) {
    const access = stateDefinitionAccess.get(definition);
    if (access === undefined) {
      throw new TransientStateError(
        "state: definition must come from a Prosody state definition constructor",
      );
    }
    const cached = this.stateHandles.get(definition);
    if (cached !== undefined) return cached;
    try {
      const handle = access.owned(this.nativeContext, definition.name);
      this.stateHandles.set(definition, handle);
      return handle;
    } catch (error) {
      throw toStateError(error);
    }
  }
}

module.exports = {
  Context,
};
