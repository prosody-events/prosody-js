/**
 * Calls into native code: trace carriers, error categories, value rendering,
 * and the hidden native handle properties.
 * @module lib/state/bridge
 * @private
 */

const { types } = require("node:util");
const { context: otelContext, propagation } = require("@opentelemetry/api");
const {
  PermanentError,
  PermanentStateError,
  TransientError,
  TransientStateError,
} = require("../errors");

/**
 * Injects the active OpenTelemetry context into a fresh carrier for one native
 * operation. Native glue activates the carrier without recording a binding
 * span, so the core semantic operation span joins the JavaScript trace directly.
 * @returns {Record<string, string>} The populated carrier.
 * @private
 */
function injectedCarrier() {
  const carrier = {};
  propagation.inject(otelContext.active(), carrier);
  return carrier;
}

/**
 * Builds a converter from a category-tagged native error into the matching
 * typed error. The native layer sets the error's `cause` to an error whose
 * message is exactly `"permanent"` or `"transient"`. The human message is never
 * parsed. An untagged error, such as an argument conversion `TypeError`,
 * passes through unchanged.
 *
 * The checks use `util.types.isNativeError`, which works across realms. A napi
 * error comes from the addon's realm. Under a vm context, a worker thread, or a
 * second module copy, `instanceof Error` is false for it.
 * @param {Function} Transient - The class of a transient error.
 * @param {Function} Permanent - The class of a permanent error.
 * @returns {(error: unknown) => unknown} The converter. It returns the typed
 *   error, or the original error if untagged.
 * @private
 */
function categorized(Transient, Permanent) {
  return (error) => {
    if (!types.isNativeError(error)) return error;
    const cause = error.cause;
    const category = types.isNativeError(cause) ? cause.message : undefined;
    if (category !== "permanent" && category !== "transient") return error;
    const Typed = category === "permanent" ? Permanent : Transient;
    return new Typed(error.message, { cause: error });
  };
}

/** Converts a native state error into a typed state error. @private */
const toStateError = categorized(TransientStateError, PermanentStateError);

/** Converts a native batch, send, or commit error into a handler error. @private */
const toHandlerError = categorized(TransientError, PermanentError);

/**
 * Renders a value for a diagnostic message without ever throwing.
 * `JSON.stringify` throws on a BigInt or a cycle, and a template literal throws
 * on a Symbol. A raw `TypeError` from either would skip the state error
 * classes. The function returns the value's `typeof` when it cannot serialize
 * the value.
 * @param {*} value - The value to describe.
 * @returns {string} A safe, human-readable rendering.
 * @private
 */
function describeValue(value) {
  try {
    const rendered = JSON.stringify(value);
    return rendered === undefined ? typeof value : rendered;
  } catch {
    return typeof value;
  }
}

/**
 * Runs one async native state operation with a fresh carrier, translating a
 * category-tagged failure into the matching typed state error.
 * @param {(carrier: Record<string, string>) => Promise<*>} operation - The native call.
 * @returns {Promise<*>} The operation's resolved value.
 * @private
 */
async function stateOp(operation) {
  try {
    return await operation(injectedCarrier());
  } catch (error) {
    throw toStateError(error);
  }
}

/**
 * Stores internal fields on a wrapper as writable properties that do not
 * enumerate, so `console.log` shows no internals. A data property also reads
 * correctly when a getter or method runs with a Proxy as `this`.
 * @param {object} object - The wrapper object.
 * @param {Record<string, *>} fields - The internal fields and their values.
 * @private
 */
function defineHidden(object, fields) {
  for (const [name, value] of Object.entries(fields)) {
    Object.defineProperty(object, name, { value, writable: true });
  }
}

module.exports = {
  defineHidden,
  describeValue,
  injectedCarrier,
  stateOp,
  toHandlerError,
  toStateError,
};
