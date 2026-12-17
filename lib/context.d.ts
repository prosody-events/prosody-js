/**
 * The event context passed to handlers, and the demand that started it.
 * @module lib/context
 */

import type { Batch, BatchDefinition } from "./batch";
import type { JsonCompatible, MaybePromise, Message } from "./payload";
import type {
  DequeDefinition,
  MapDefinition,
  MessageDequeDefinition,
  MessageMapDefinition,
  MessageValueDefinition,
  SetDefinition,
  ValueDefinition,
} from "./state/definitions";
import type { DequeState } from "./state/deque";
import type { MapState } from "./state/map";
import type { SetState } from "./state/set";
import type { ValueState } from "./state/value";

/**
 * The demand that started a handler invocation.
 */
export interface Demand {
  /** `"normal"` for a first attempt, or `"failure"` for a retry. */
  readonly kind: "normal" | "failure";
  /**
   * The retry count: 0 for normal demand and 1 on the first retry. It is
   * an estimate. Keep an exact attempt count in keyed state if you need one.
   */
  readonly retry: number;
}

/**
 * The event context that a handler receives. Each call propagates the active
 * trace context.
 *
 * `state()` caches one handle per definition object, so repeated calls with
 * the same definition return the same handle. It throws a
 * {@link TransientStateError} for an object that no definition constructor
 * made.
 */
export declare class Context {
  private constructor();

  /**
   * The demand that started this handler invocation. The value is frozen.
   */
  get demand(): Demand;

  /**
   * Checks whether cancellation has been signaled.
   * Cancellation includes message-level cancellation (e.g., timeout) and partition shutdown. During shutdown, cancellation is delayed until near the end of the shutdown timeout to allow in-flight work to complete.
   *
   * @returns True if cancellation was requested, otherwise false.
   */
  get shouldCancel(): boolean;

  /**
   * Waits for a cancellation signal.
   * Cancellation includes message-level cancellation (e.g., timeout) and partition shutdown. During shutdown, cancellation is delayed until near the end of the shutdown timeout to allow in-flight work to complete.
   *
   * @returns A promise that resolves when cancellation is signaled.
   */
  onCancel(): Promise<void>;

  /**
   * Schedule a timer at the given time.
   *
   * @param time - The UTC timestamp to schedule.
   * @returns A promise that resolves when the timer has been scheduled.
   * @throws Error if time conversion or scheduling fails.
   */
  schedule(time: Date): Promise<void>;

  /**
   * Clear existing timers and schedule a new one at the given time.
   *
   * @param time - The UTC timestamp to schedule.
   * @returns A promise that resolves when the timer has been scheduled.
   * @throws Error if time conversion or scheduling fails.
   */
  clearAndSchedule(time: Date): Promise<void>;

  /**
   * Unschedules the timer for the specified time.
   * @param time - The time to unschedule.
   * @returns A promise that resolves when the timer has been unscheduled.
   * @throws Error if unscheduling fails.
   */
  unschedule(time: Date): Promise<void>;

  /**
   * Clears all scheduled timers.
   * @returns A promise that resolves when all timers have been cleared.
   * @throws Error if clearing schedules fails.
   */
  clearScheduled(): Promise<void>;

  /**
   * Retrieves all scheduled times.
   * @returns An array of scheduled times as Date objects.
   * @throws Error if retrieval fails.
   */
  scheduled(): Promise<Array<Date>>;

  /**
   * Runs `callback` with the current object of a batch definition. The
   * definition's factory makes the object at the first call in the attempt.
   * Later calls in the attempt, and the calls of a run, get the same object
   * until a {@link Context.commit} flushes it.
   *
   * The object is valid only until the callback settles. A later use of the
   * object or of its methods throws. Do not keep a value that you read from
   * it, such as an array or a method of a frozen object. A commit and the
   * end of the attempt wait for the callback.
   *
   * @param definition - A definition that the subscription registered.
   * @param callback - Adds work to the object.
   * @returns The value of the callback.
   * @throws TransientError at once for a second call with the same
   *   definition inside its own callback, because it would wait forever.
   * @throws TransientError or PermanentError if Prosody refuses the call or
   *   the factory fails.
   */
  batch<T extends Batch, R>(
    definition: BatchDefinition<T>,
    callback: (object: T) => MaybePromise<R>,
  ): Promise<R>;

  /**
   * Holds a record until the next {@link Context.commit} or the end of the
   * attempt. If the handler fails, Prosody drops the records that it still
   * holds. Prosody gives the record its identity.
   *
   * @param topic - The topic of the record.
   * @param key - The key of the record.
   * @param payload - The message payload (must be JSON-serializable).
   * @throws TransientError or PermanentError if Prosody refuses the record.
   */
  send<P>(topic: string, key: string, payload: P & JsonCompatible<P>): void;

  /**
   * Holds an excise record for a key, as {@link Context.send} holds a
   * record.
   *
   * @param topic - The topic of the record.
   * @param key - The key to excise.
   * @throws TransientError or PermanentError if Prosody refuses the record.
   */
  excise(topic: string, key: string): void;

  /**
   * Sends the held records, flushes the batch objects, and saves the keyed
   * state of the attempt so far. A later failure does not undo it. The retry
   * runs the handler again from the start, so the handler must give the same
   * result when it runs again. In a run, it also completes the messages
   * before this one.
   *
   * @throws TransientError at once inside a {@link Context.batch} callback,
   *   because the commit would wait for that callback forever.
   * @throws TransientError or PermanentError if a step fails.
   */
  commit(): Promise<void>;

  /**
   * Binds a registered message single-value collection, vending a handle whose
   * item is the full `Message<P>`.
   *
   * The handle and any iterator it opens are valid only within this event
   * attempt. Throws a {@link PermanentStateError} if the collection name is
   * unregistered or its registered identity mismatches.
   * @param definition - A definition from {@link messageValue}.
   */
  state<P>(definition: MessageValueDefinition<P>): ValueState<Message<P>>;
  /**
   * Binds a registered message ordered-map collection, vending a handle whose
   * values are the full `Message<P>`. Valid only within this event attempt;
   * throws {@link PermanentStateError} on an unregistered name or identity
   * mismatch.
   * @param definition - A definition from {@link messageMap}.
   */
  state<P>(definition: MessageMapDefinition<P>): MapState<Message<P>>;
  /**
   * Binds a registered message deque collection, vending a handle whose
   * elements are the full `Message<P>`. Valid only within this event attempt;
   * throws {@link PermanentStateError} on an unregistered name or identity
   * mismatch.
   * @param definition - A definition from {@link messageDeque}.
   */
  state<P>(definition: MessageDequeDefinition<P>): DequeState<Message<P>>;
  /**
   * Binds a registered single-value JSON collection. Valid only within this
   * event attempt; throws {@link PermanentStateError} on an unregistered name
   * or identity mismatch.
   * @param definition - A definition from {@link value}.
   */
  state<T>(definition: ValueDefinition<T>): ValueState<T>;
  /**
   * Binds a registered ordered-map JSON collection (string keys). Valid only
   * within this event attempt; throws {@link PermanentStateError} on an
   * unregistered name or identity mismatch.
   * @param definition - A definition from {@link map}.
   */
  state<V>(definition: MapDefinition<V>): MapState<V>;
  /**
   * Binds a registered set collection of string members. Valid only within
   * this event attempt; throws {@link PermanentStateError} on an unregistered
   * name or identity mismatch.
   * @param definition - A definition from {@link set}.
   */
  state(definition: SetDefinition): SetState;
  /**
   * Binds a registered deque JSON collection. Valid only within this event
   * attempt; throws {@link PermanentStateError} on an unregistered name or
   * identity mismatch.
   * @param definition - A definition from {@link deque}.
   */
  state<T>(definition: DequeDefinition<T>): DequeState<T>;
}
