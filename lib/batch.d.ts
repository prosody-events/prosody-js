/**
 * Batch objects: work that a handler collects for another system, such as
 * bulk index lines, rows, or an open database transaction.
 * @module lib/batch
 */

import type { MaybePromise } from "./payload";

/**
 * A batch object. The factory makes an object at the first access in an
 * attempt, and the calls of a run share it. Prosody flushes each object once
 * in an attempt that succeeds: after the handler calls, or earlier at a
 * `commit()`. The next access after a `commit()` gets a new object. Make
 * `flush` idempotent: a retry or a failed group can flush the same work again.
 *
 * Only `flush` is required. Prosody calls each optional method only when the
 * object has it.
 */
export interface Batch {
  /**
   * Makes the collected work durable. Stop as soon as you can when `signal`
   * aborts. A rejection fails the attempt by its category, as a handler
   * error does.
   */
  flush(signal: AbortSignal): MaybePromise<void>;

  /**
   * Makes the work ready for a second phase. Prosody calls it in the first
   * phase, at the same time as the other flushes, the keyed-state step, and
   * the held records. When every first-phase step succeeds, Prosody calls
   * `flush` in the second phase. This is not an atomic commit. Use it only
   * for a first step that expires by itself, such as a payment authorization.
   */
  preFlush?(signal: AbortSignal): MaybePromise<void>;

  /**
   * Runs after Prosody saves the keyed state and marks the message done, for
   * each object that flushed. Best effort: Prosody logs its error.
   */
  postFlush?(): MaybePromise<void>;

  /**
   * Releases the work of a failed attempt. Prosody calls it at most once, and
   * only when the object's flush did not succeed. A failed flush can have
   * succeeded in part, so do not undo committed work. Best effort.
   */
  abort?(): MaybePromise<void>;

  /**
   * The size of the collected work, in the unit of `maxSize`. Prosody reads
   * it with the `in` operator and then as a property, so use a getter.
   * Prosody reads it after each call of a run, so keep it fast. A definition
   * with `maxSize` requires it.
   */
  readonly size?: number;
}

/**
 * A batch object that can take the work of another object of its
 * definition. A definition with `maxWaitMs` requires it. Groups start only
 * with `maxWaitMs`, and without it Prosody never calls `merge`. A group
 * flushes a new object from the factory, so `flush` must get all its work
 * through `merge`.
 */
export interface Mergeable {
  /**
   * Adds the work of `other` to this object, as `Array.prototype.push`
   * adds items. Change only this object. Read `other`, and do not change it.
   */
  merge: (other: DeepReadonly<this>) => MaybePromise<void>;
}

/** A read-only view of a value and of every value that it holds. */
export type DeepReadonly<T> = T extends (...args: never[]) => unknown
  ? T
  : T extends object
    ? { readonly [K in keyof T]: DeepReadonly<T[K]> }
    : T;

/** The limits of a batch definition. Prosody checks each value. */
export interface BatchOptions {
  /**
   * The longest time in milliseconds that an attempt waits for the attempts
   * of other keys to join its group. The group flushes one object from the
   * factory. Requires `merge`. A class without `merge` fails `subscribe`.
   * An object without `merge` from a factory function fails its event as
   * transient, and Prosody retries the event until you fix the factory.
   */
  readonly maxWaitMs?: number;
  /**
   * The largest size of one object. A run ends after the call that brings the
   * object to this size. Requires `size`.
   */
  readonly maxSize?: number;
  /**
   * The most messages in one object. A run ends after the call that brings
   * the object to this count.
   */
  readonly maxMessages?: number;
}

/**
 * The options that a batch of type `T` accepts: `maxWaitMs` only with
 * `merge`, and `maxSize` only with `size`.
 */
export type BatchOptionsFor<T extends Batch> = Pick<
  BatchOptions,
  | "maxMessages"
  | (T extends { merge: (other: never) => unknown } ? "maxWaitMs" : never)
  | (T extends { readonly size: number } ? "maxSize" : never)
>;

/** A batch definition. Register it with `subscribe`. */
export interface BatchDefinition<T extends Batch> {
  /** The name in errors, logs, and spans: the class or function name. */
  readonly name: string;
  /** @internal Carries the object type. */
  readonly __batch?: T;
}

/**
 * Defines a batch from a class. Prosody constructs the class with `new` for
 * each object. It reads the batch methods from the prototype when the client
 * subscribes, so declare them as methods, not as fields.
 *
 * @param factory - A class whose prototype has `flush`.
 * @param options - The limits.
 * @throws TypeError if `factory` is not a function.
 */
export function batch<T extends Batch>(
  factory: new () => T,
  options?: BatchOptionsFor<T>,
): BatchDefinition<T>;

/**
 * Defines a batch from a factory function. The function can be async, and it
 * can do I/O, such as opening a transaction.
 *
 * @param factory - Makes one object.
 * @param options - The limits.
 * @throws TypeError if `factory` is not a function.
 */
export function batch<T extends Batch>(
  factory: () => MaybePromise<T>,
  options?: BatchOptionsFor<T>,
): BatchDefinition<T>;
