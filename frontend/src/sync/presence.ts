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
 * the last one), `present`/`absent` as rooms open and close and as the tab is shown or hidden.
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
    /** The person typed, clicked or scrolled. */
    readonly noteActivity: Effect.Effect<void>;
    /**
     * Whether `hello` should report this tab as in use: never while hidden; on the first
     * connection whenever shown; on a reconnect only with input buffered for the next heartbeat
     * or within `IDLE_AFTER_MS`. A background tab that reconnects then opens an idle lease, which
     * neither shows the person online nor holds back their phone's pushes.
     */
    readonly helloActive: Effect.Effect<boolean>;
    /**
     * Writes `present` for each still-open room on a newly attached connection, when shown.
     * Runs inside `SyncLink.attach`'s permit, so it never waits on the presence serializer.
     */
    readonly greet: (sender: SyncSender) => Effect.Effect<void>;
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
      const active = yield* Ref.make(false);
      /** Clock time of the latest input; `null` before any. */
      const lastInputAt = yield* Ref.make<number | null>(null);
      const greeted = yield* Ref.make(false);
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

      const heartbeat = Ref.getAndSet(active, false).pipe(
        Effect.flatMap((wasActive) => link.send({ t: "hb", active: wasActive })),
        Effect.delay(HEARTBEAT_MS),
        Effect.forever,
      );

      const visibility = lifecycle.visibility.pipe(
        Stream.runForEach(() =>
          transitions.run(
            0,
            Effect.gen(function* () {
              if (lifecycle.isVisibleNow()) {
                for (const [room, entry] of Array.from(openRooms.entries())) {
                  if (!announced.has(room) && entry.isCurrent()) {
                    yield* sendPresent(room, entry.gen);
                  }
                }

                return;
              }

              for (const room of Array.from(announced)) {
                yield* sendAbsent(room);
              }
            }),
          ),
        ),
      );

      const noteActivity = Effect.gen(function* () {
        yield* Ref.set(active, true);
        yield* Ref.set(lastInputAt, yield* Clock.currentTimeMillis);
      });

      const helloActive = Effect.gen(function* () {
        const firstHello = !(yield* Ref.getAndSet(greeted, true));

        if (!lifecycle.isVisibleNow()) {
          return false;
        }

        if (firstHello || (yield* Ref.get(active))) {
          return true;
        }

        const inputAt = yield* Ref.get(lastInputAt);

        return inputAt !== null && (yield* Clock.currentTimeMillis) - inputAt <= IDLE_AFTER_MS;
      });

      const input = lifecycle.input.pipe(Stream.runForEach(() => noteActivity));

      return Presence.of({
        enter,
        cancelNow,
        leave,
        noteActivity,
        helloActive,
        greet,
        run: Effect.all([heartbeat, visibility, input], {
          concurrency: "unbounded",
          discard: true,
        }),
      });
    }),
  );
}
