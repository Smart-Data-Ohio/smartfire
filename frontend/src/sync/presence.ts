import { Context, Effect, Layer, Ref, Stream } from "effect";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink, type SyncSender } from "./link.ts";
import { keyedSerial } from "./serial.ts";

/** Workspace presence heartbeat, matching `WorkspacePresenceChannel`. */
export const HEARTBEAT_MS = 25_000;

interface OpenRoom {
  readonly gen: number;
  readonly isCurrent: () => boolean;
}

/**
 * This person's presence: `hb{active}` every `HEARTBEAT_MS` (active when there was input since
 * the last one), `present`/`absent` as rooms open and close and as the tab is shown or hidden.
 */
export class Presence extends Context.Service<
  Presence,
  {
    /**
     * A room view opened. Generation is reserved synchronously before queueing so a later `leave`
     * or `cancelNow` invalidates pending enters even without a custom `isCurrent` predicate.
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
      /** Latest generation per room across `enter` and `cancelNow`/`leave`. */
      const roomGen = new Map<number, number>();
      const active = yield* Ref.make(false);
      /** Strict FIFO serializer for enter, leave and visibility transitions. */
      const transitions = keyedSerial<0>();
      let nextGen = 0;

      const cancelNow = (roomId: number) => {
        roomGen.set(roomId, ++nextGen);
        openRooms.delete(roomId);
      };

      const sendPresent = (roomId: number, gen: number) =>
        Effect.asVoid(
          link.sendIf(
            () => {
              if (!lifecycle.isVisibleNow() || roomGen.get(roomId) !== gen) {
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
          let gen = 0;

          return transitions.run(
            0,
            Effect.gen(function* () {
              if (roomGen.get(roomId) !== gen || !isCurrent()) {
                return;
              }

              openRooms.set(roomId, { gen, isCurrent });

              if (lifecycle.isVisibleNow()) {
                yield* sendPresent(roomId, gen);
              }
            }),
            () => {
              gen = ++nextGen;
              roomGen.set(roomId, gen);
            },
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
                if (!lifecycle.isVisibleNow() || roomGen.get(roomId) !== entry.gen) {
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

      const noteActivity = Ref.set(active, true);

      const input = lifecycle.input.pipe(Stream.runForEach(() => noteActivity));

      return Presence.of({
        enter,
        cancelNow,
        leave,
        noteActivity,
        greet,
        run: Effect.all([heartbeat, visibility, input], {
          concurrency: "unbounded",
          discard: true,
        }),
      });
    }),
  );
}
