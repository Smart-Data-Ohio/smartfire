import { Clock, Context, Effect, Layer, Ref, Stream } from "effect";
import { noteLastInput, takeStashedActivity } from "../lib/auto-reload-activity.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink, type SyncSender } from "./link.ts";
import { keyedSerial } from "./serial.ts";

/** Workspace presence heartbeat, matching `WorkspacePresenceChannel`. */
export const HEARTBEAT_MS = 25_000;

/** `WorkspacePresenceLease::IDLE_AFTER`: input older than this no longer counts as active. */
export const IDLE_AFTER_MS = 10 * 60_000;

const IDLE_AFTER_SECS = IDLE_AFTER_MS / 1000;

/**
 * What `hello` reports about this tab: whether it's in use and, when it is, how many seconds
 * ago the person last used it, so a reconnect near the idle cutoff doesn't restart the clock.
 */
export interface HelloActivity {
  readonly active: boolean;
  readonly activeAgeSecs?: number;
}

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
     * The person typed, clicked, scrolled or brought the tab back. Coming back from idle sends
     * `hb{active:true}` right away; after an idle reconnect it also says `present` for the open
     * rooms, which the greeting held back.
     */
    readonly noteActivity: Effect.Effect<void>;
    /**
     * Whether `hello` should report this tab as in use: never while hidden; on the first
     * connection whenever shown (which counts as input); on a reconnect only with input within
     * `IDLE_AFTER_MS`. A background tab that reconnects then opens an idle lease, which neither
     * shows the person online nor holds back their phone's pushes. Forgets which rooms were
     * announced: the new connection starts with none.
     */
    readonly helloActive: Effect.Effect<HelloActivity>;
    /**
     * Writes `present` for each still-open room on a newly attached connection, when shown and
     * the `hello` (`active`, as `helloActive` returned it) reported the tab in use; an idle tab
     * waits for input before it reads its rooms. Runs inside `SyncLink.attach`'s permit, so it
     * never waits on the presence serializer.
     */
    readonly greet: (sender: SyncSender, active: boolean) => Effect.Effect<void>;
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
      /**
       * Input since the last `hb`, not yet sent. A plain variable: `flushActive` reads and clears
       * it under the link permit, atomically with the write, so no `present` passes its `hb`.
       */
      let inputBuffered = false;
      /** Clock time of the latest input; `null` before any. */
      let lastInputAt: number | null = null;
      const activeListeners = new Set<() => void>();
      const greeted = yield* Ref.make(false);
      /**
       * The server would not read this tab's rooms yet (the last `hello` said idle, or a room
       * opened in an unattended tab), so `present` waits for input.
       */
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

                if (!lifecycle.isVisibleNow()) {
                  return;
                }

                if (presentDeferred || !isRecentlyActive()) {
                  // An unattended tab doesn't read the room; the person's next input does.
                  presentDeferred = true;

                  return;
                }

                // The lease must be active before the server reads the room.
                yield* flushActive;
                yield* sendPresent(roomId, ticket.gen);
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

      // Runs inside `SyncLink.attach`'s permit, so it must never wait on `transitions`. Input
      // landing between `hello` and here may clear `presentDeferred`, so only `active` decides.
      const greet = (sender: SyncSender, active: boolean) =>
        Effect.gen(function* () {
          if (!active) {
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

      /**
       * Records input now; tells listeners when the tab was idle (or never used) before it, and
       * returns whether it was. A throwing listener never stops the others or presence.
       */
      const recordInput = () => {
        const wasActive = isRecentlyActive();

        lastInputAt = clock.currentTimeMillisUnsafe();
        // An automatic reload carries this over to the page it loads.
        noteLastInput(lastInputAt);

        if (!wasActive) {
          for (const listener of Array.from(activeListeners)) {
            try {
              listener();
            } catch {
              // A listener's failure is its own.
            }
          }
        }

        return !wasActive;
      };

      /**
       * Whether a heartbeat may say active: input since the last one, recent, in a shown tab. A
       * hidden tab's lease stays idle whatever input it buffered before it was hidden.
       */
      const activeNow = () => inputBuffered && isRecentlyActive() && lifecycle.isVisibleNow();

      /** Sends the buffered input now, as `hb{active:true}`, instead of at the next heartbeat. */
      const flushActive = Effect.asVoid(
        link.sendIf(
          () => (activeNow() ? { t: "hb", active: true } : null),
          () => {
            inputBuffered = false;
          },
        ),
      );

      /** Buffers input and records it in one step; true when the tab was idle before it. */
      const bufferInput = () => {
        inputBuffered = true;

        return recordInput();
      };

      /** Input arrived: buffer it, and tell the server at once when the tab was idle. */
      const markActive = Effect.gen(function* () {
        if (bufferInput()) {
          yield* flushActive;
        }
      });

      // Input buffered before the machine slept hours ago is no longer "since the last one".
      const heartbeat = link
        .sendIf(
          () => ({ t: "hb", active: activeNow() }),
          () => {
            inputBuffered = false;
          },
        )
        .pipe(Effect.delay(HEARTBEAT_MS), Effect.forever);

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

        // Input set `active` just before; a heartbeat that took it already said so.
        yield* flushActive;

        for (const [room, entry] of pending) {
          yield* sendPresent(room, entry.gen);
        }
      });

      const noteActivity = Effect.gen(function* () {
        yield* markActive;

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
                // Switching to the tab is using it, which the server hears at once.
                bufferInput();
                yield* flushActive;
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

        // A page the app reloaded by itself wasn't opened by anyone. It carries on from when its
        // person last used the page before it, so a desktop left idle stays idle and the server
        // keeps sending its phone notifications.
        const carried = firstHello ? takeStashedActivity(clock.currentTimeMillisUnsafe()) : null;

        let result = lifecycle.isVisibleNow();

        // The new connection has no rooms present until this greeting or later input says so.
        announced.clear();
        // `hello` reports the input buffered so far (with its age); only input after it is news
        // for the next heartbeat, which would otherwise restart the server's idle clock.
        inputBuffered = false;

        // Input the new page already had, before it connected, is newer than what it carried.
        if (carried !== null && lastInputAt === null) {
          lastInputAt = carried.lastInputAt;
          noteLastInput(lastInputAt);
        }

        if (result && firstHello && carried === null) {
          // Opening the app is using it.
          recordInput();
        } else if (result) {
          result = isRecentlyActive();
        }

        presentDeferred = !result;

        if (!result || lastInputAt === null) {
          return { active: result };
        }

        const age = Math.floor((clock.currentTimeMillisUnsafe() - lastInputAt) / 1000);

        return {
          active: true,
          activeAgeSecs: Math.min(IDLE_AFTER_SECS, Math.max(0, age)),
        } satisfies HelloActivity;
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
