/**
 * One change at a time per key in strict FIFO invocation order: an optimistic or lifecycle change
 * waits for every earlier one on the same item to finish, and ownership transfers directly to the
 * next waiter so a later caller cannot barge ahead of it. Changes to different keys run side by
 * side.
 */
import { Deferred, Effect, Exit } from "effect";

export interface KeyedSerial<K> {
  readonly hasPending: (key: K) => boolean;
  /**
   * Runs `effect` once every earlier `run` with the same key has finished.
   * When `onReserved` is given, it runs synchronously right after this call reserves its FIFO
   * slot (before awaiting earlier turns), so state updates or store notifications inside it cannot
   * let a re-entrant caller reserve an earlier slot.
   */
  readonly run: <A, E, R>(
    key: K,
    effect: Effect.Effect<A, E, R>,
    onReserved?: () => void,
  ) => Effect.Effect<A, E, R>;
}

interface KeyQueue {
  busy: boolean;
  readonly waiters: Deferred.Deferred<void>[];
}

export function keyedSerial<K>(): KeyedSerial<K> {
  const queues = new Map<K, KeyQueue>();

  return {
    hasPending: (key) => queues.has(key),
    run: (key, effect, onReserved) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.suspend(() => {
          let queue = queues.get(key);

          if (queue === undefined) {
            queue = { busy: false, waiters: [] };
            queues.set(key, queue);
          }

          const current = queue;
          let acquired = false;
          let waiter: Deferred.Deferred<void> | undefined;

          if (!current.busy) {
            current.busy = true;
            acquired = true;
          } else {
            waiter = Deferred.makeUnsafe<void>();
            current.waiters.push(waiter);
          }

          const handOff = () => {
            const next = current.waiters.shift();

            if (next !== undefined) {
              // Keep `busy` true while waking the next waiter so no new caller can barge in.
              Deferred.doneUnsafe(next, Exit.void);

              return;
            }

            current.busy = false;

            if (queues.get(key) === current) {
              queues.delete(key);
            }
          };

          const releaseSlot = () => {
            if (acquired) {
              handOff();

              return;
            }

            if (waiter === undefined) {
              return;
            }

            const index = current.waiters.indexOf(waiter);

            if (index !== -1) {
              current.waiters.splice(index, 1);

              return;
            }

            // `handOff` already transferred ownership to us before interruption settled.
            handOff();
          };

          if (onReserved !== undefined) {
            try {
              onReserved();
            } catch (error) {
              releaseSlot();
              throw error;
            }
          }

          const cleanup = Effect.sync(releaseSlot);

          const wait =
            waiter === undefined
              ? Effect.void
              : restore(Deferred.await(waiter)).pipe(
                  Effect.tap(() =>
                    Effect.sync(() => {
                      acquired = true;
                    }),
                  ),
                  // Let the releasing fiber finish its synchronous turn before the next waiter runs.
                  Effect.andThen(Effect.yieldNow),
                );

          return wait.pipe(Effect.andThen(restore(effect)), Effect.ensuring(cleanup));
        }),
      ),
  };
}
