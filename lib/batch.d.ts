/**
 * Batch objects: work that a handler collects for another system, such as
 * bulk index lines, rows, or an open database transaction.
 * @module lib/batch
 */

import type { MaybePromise } from "./payload";

/**
 * A batch object. Prosody makes one object for each key and attempt. The
 * calls of a run share it, and Prosody flushes it once at the end of the
 * attempt.
 *
 * Only `flush` is required. Prosody calls each optional method only when the
 * object has it.
 */
export interface Batch {
  /**
   * Makes the collected work durable. Stop as soon as you can when `signal`
   * aborts. A rejection fails the attempt, and Prosody retries the event.
   */
  flush(signal: AbortSignal): MaybePromise<void>;

  /**
   * Phase 1 of a two-phase flush: makes the work ready to commit. Prosody
   * then calls `flush` as phase 2. Without it, the object flushes in phase 1.
   */
  preFlush?(signal: AbortSignal): MaybePromise<void>;

  /** Runs after Prosody commits the source offset. */
  postFlush?(): MaybePromise<void>;

  /** Releases the work of a failed attempt, such as a rollback. */
  abort?(): MaybePromise<void>;

  /**
   * The size of the collected work, in the unit of `maxSize`. Prosody reads
   * it with the `in` operator and then as a property, so use a getter.
   * A definition with `maxSize` requires it.
   */
  readonly size?: number;
}

/**
 * A batch object that can take the work of another object of its
 * definition. A definition with `maxWaitMs` requires it.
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
   * The longest time in milliseconds that a group of objects from several
   * keys waits for more members before one group flush. Requires `merge`.
   */
  readonly maxWaitMs?: number;
  /** The size at which an object flushes and its run ends. Requires `size`. */
  readonly maxSize?: number;
  /** The number of messages at which an object flushes and its run ends. */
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
