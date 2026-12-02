import { Clock, Context, Effect, Layer, Ref, Stream } from "effect";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink, type SyncSender } from "./link.ts";
import { keyedSerial } from "./serial.ts";

/** Workspace presence heartbeat, matching `WorkspacePresenceChannel`. */
export const HEARTBEAT_MS = 25_000;

/** `WorkspacePresenceLease::IDLE_AFTER`: input older than this no longer counts as active. */
export const IDLE_AFTER_MS = 10 * 60_000;

interface OpenRoom {
  readonly gen: number;
  readonly isCurrent: () => boolean;
}

interface PendingEnter {
  readonly gen: number;
  cancelled: boolean;
}

/**
 * This person's presence: `hb{active}` every `HEARTBEAT_MS` (active when there was input since
 * the last one, within `IDLE_AFTER_MS`), `present`/`absent` as rooms open and close and as the
 * tab is shown or hidden. Showing the tab counts as input.
 */
export class Presence extends Context.Service<
  Presence,
  {
    /**
     * A room view opened. Queued enters register a cancellable ticket before waiting on the
     * serializer so `leave`/`cancelNow` invalidates them without disturbing an already-installed
     * entry if a repeat `enter` is interrupted.
     */
    readonly enter: (roomId: number, isCurrent?: () => boolean) => Effect.Effect<void>;
    /**
     * Synchronously invalidates any pending or open `present` for `roomId` without waiting on
     * presence or link locks, so a closed room never writes a stale `present` onto the wire.
     */
    readonly cancelNow: (roomId: number) => void;
    /** A room view closed. */
    readonly leave: (roomId: number) => Effect.Effect<void>;
    /**
     * The person typed, clicked, scrolled or brought the tab back. After an idle reconnect it
     * also says `present` for the open rooms, which the greeting held back.
     */
    readonly noteActivity: Effect.Effect<void>;
    /**
     * Whether `hello` should report this tab as in use: never while hidden; on the first
     * connection whenever shown (which counts as input); on a reconnect only with input within
     * `IDLE_AFTER_MS`. A background tab that reconnects then opens an idle lease, which neither
     * shows the person online nor holds back their phone's pushes.
     */
    readonly helloActive: Effect.Effect<boolean>;
    /**
     * Writes `present` for each still-open room on a newly attached connection, when shown and
     * the `hello` reported the tab in use; an idle tab waits for input before it reads its rooms.
     * Runs inside `SyncLink.attach`'s permit, so it never waits on the presence serializer.
     */
    readonly greet: (sender: SyncSender) => Effect.Effect<void>;
    /**
     * Whether the person used this tab within `IDLE_AFTER_MS`. Only then does a message arriving
     * on screen count as read: an unattended window leaves it unread for their phone.
     */
    readonly isRecentlyActive: () => boolean;
    /** Calls `listener` each time the tab turns recently active again; returns the unsubscribe. */
    readonly onActive: (listener: () => void) => () => void;
    readonly run: Effect.Effect<void>;
  }
>()("smartfire/sync/Presence") {
  static readonly layer = Layer.effect(
    Presence,
    Effect.gen(function* () {
      const link = yield* SyncLink;
      const lifecycle = yield* Lifecycle;
      const openRooms = new Map<number, OpenRoom>();
      /** Rooms the server may currently treat as present on this connection. */
      const announced = new Set<number>();
      /** Queued/in-flight `enter` tickets per room; removed on settle or cancel. */
      const pendingEnters = new Map<number, Set<PendingEnter>>();
      const clock = yield* Clock.Clock;
      const active = yield* Ref.make(false);
      /** Clock time of the latest input; `null` before any. */
      let lastInputAt: number | null = null;
      const activeListeners = new Set<() => void>();
      const greeted = yield* Ref.make(false);
      /** The last `hello` said idle, so the greeting held back `present` until input. */
      let presentDeferred = false;
      /** Strict FIFO serializer for enter, leave and visibility transitions. */
      const transitions = keyedSerial<0>();
      let nextGen = 0;

      const dropPending = (roomId: number, ticket: PendingEnter) => {
        const set = pendingEnters.get(roomId);

        if (set === undefined) {
          return;
        }

        set.delete(ticket);

        if (set.size === 0) {
          pendingEnters.delete(roomId);
        }
      };

      const cancelNow = (roomId: number) => {
        openRooms.delete(roomId);

        const set = pendingEnters.get(roomId);

        if (set === undefined) {
          return;
        }

        for (const ticket of set) {
          ticket.cancelled = true;
        }

        pendingEnters.delete(roomId);
      };

      const sendPresent = (roomId: number, gen: number) =>
        Effect.asVoid(
          link.sendIf(
            () => {
              if (!lifecycle.isVisibleNow()) {
                return null;
              }

              const entry = openRooms.get(roomId);

              if (entry === undefined || entry.gen !== gen || !entry.isCurrent()) {
                return null;
              }

              return { t: "present", room: roomId };
            },
            () => {
              announced.add(roomId);
            },
          ),
        );

      const sendAbsent = (roomId: number) =>
        Effect.asVoid(
          link.sendIf(
            () => (announced.has(roomId) ? { t: "absent", room: roomId } : null),
            () => {
              announced.delete(roomId);
            },
          ),
        );

      const enter = (roomId: number, isCurrent: () => boolean = () => true) =>
        Effect.suspend(() => {
          let ticket: PendingEnter | undefined;

          return transitions
            .run(
              0,
              Effect.gen(function* () {
                if (ticket === undefined || ticket.cancelled || !isCurrent()) {
                  return;
                }

                openRooms.set(roomId, { gen: ticket.gen, isCurrent });

                if (lifecycle.isVisibleNow()) {
                  yield* sendPresent(roomId, ticket.gen);
                }
              }),
              () => {
                ticket = { gen: ++nextGen, cancelled: false };

                const set = pendingEnters.get(roomId) ?? new Set<PendingEnter>();

                set.add(ticket);
                pendingEnters.set(roomId, set);
              },
            )
            .pipe(
              Effect.ensuring(
                Effect.sync(() => {
                  if (ticket !== undefined) {
                    dropPending(roomId, ticket);
                  }
                }),
              ),
            );
        });

      const leave = (roomId: number) =>
        transitions.run(0, sendAbsent(roomId), () => {
          cancelNow(roomId);
        });

      // Runs inside `SyncLink.attach`'s permit, so it must never wait on `transitions`.
      const greet = (sender: SyncSender) =>
        Effect.gen(function* () {
          announced.clear();

          if (presentDeferred) {
            return;
          }

          const candidates = Array.from(openRooms.entries());

          for (const [roomId, entry] of candidates) {
            if (!lifecycle.isVisibleNow()) {
              return;
            }

            yield* sender.sendIf(
              () => {
                if (!lifecycle.isVisibleNow()) {
                  return null;
                }

                if (openRooms.get(roomId) !== entry || !entry.isCurrent()) {
                  return null;
                }

                return { t: "present", room: roomId };
              },
              () => {
                announced.add(roomId);
              },
            );
          }
        });

      const isRecentlyActive = () =>
        lastInputAt !== null && clock.currentTimeMillisUnsafe() - lastInputAt <= IDLE_AFTER_MS;

      const onActive = (listener: () => void) => {
        activeListeners.add(listener);

        return () => {
          activeListeners.delete(listener);
        };
      };

      /** Records input now; tells listeners when the tab was idle (or never used) before it. */
      const recordInput = () => {
        const wasActive = isRecentlyActive();

        lastInputAt = clock.currentTimeMillisUnsafe();

        if (!wasActive) {
          for (const listener of Array.from(activeListeners)) {
            listener();
          }
        }
      };

      // Input buffered before the machine slept hours ago is no longer "since the last one".
      const heartbeat = Ref.getAndSet(active, false).pipe(
        Effect.flatMap((wasActive) =>
          link.send({ t: "hb", active: wasActive && isRecentlyActive() }),
        ),
        Effect.delay(HEARTBEAT_MS),
        Effect.forever,
      );

      /**
       * Marks the lease active before the rooms are read: the server connects a room only for a
       * tab in use, so `hb` goes first, then `present` for each open room not yet announced.
       */
      const announceOpenRooms = Effect.gen(function* () {
        presentDeferred = false;

        const pending = Array.from(openRooms.entries()).filter(
          ([room, entry]) => !announced.has(room) && entry.isCurrent(),
        );

        if (pending.length === 0) {
          return;
        }

        yield* link.send({ t: "hb", active: true });

        for (const [room, entry] of pending) {
          yield* sendPresent(room, entry.gen);
        }
      });

      const noteActivity = Effect.gen(function* () {
        yield* Ref.set(active, true);
        recordInput();

        if (presentDeferred && lifecycle.isVisibleNow()) {
          yield* transitions.run(0, announceOpenRooms);
        }
      });

      const visibility = lifecycle.visibility.pipe(
        Stream.runForEach(() =>
          transitions.run(
            0,
            Effect.gen(function* () {
              if (lifecycle.isVisibleNow()) {
                // Switching to the tab is using it.
                yield* Ref.set(active, true);
                recordInput();
                yield* announceOpenRooms;

                return;
              }

              for (const room of Array.from(announced)) {
                yield* sendAbsent(room);
              }
            }),
          ),
        ),
      );

      const helloActive = Effect.gen(function* () {
        const firstHello = !(yield* Ref.getAndSet(greeted, true));
        let result = lifecycle.isVisibleNow();

        if (result && firstHello) {
          // Opening the app is using it.
          recordInput();
        } else if (result) {
          result = isRecentlyActive();
        }

        presentDeferred = !result;

        return result;
      });

      const input = lifecycle.input.pipe(Stream.runForEach(() => noteActivity));

      return Presence.of({
        enter,
        cancelNow,
        leave,
        noteActivity,
        helloActive,
        greet,
        isRecentlyActive,
        onActive,
        run: Effect.all([heartbeat, visibility, input], {
          concurrency: "unbounded",
          discard: true,
        }),
      });
    }),
  );
}
