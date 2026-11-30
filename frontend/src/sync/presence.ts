import { Context, Effect, Layer, Ref, Semaphore, Stream } from "effect";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink } from "./link.ts";

/** Workspace presence heartbeat, matching `WorkspacePresenceChannel`. */
export const HEARTBEAT_MS = 25_000;

/**
 * This person's presence: `hb{active}` every `HEARTBEAT_MS` (active when there was input since
 * the last one), `present`/`absent` as rooms open and close and as the tab is shown or hidden.
 */
export class Presence extends Context.Service<
  Presence,
  {
    /** A room view opened. */
    readonly enter: (roomId: number) => Effect.Effect<void>;
    /** A room view closed. */
    readonly leave: (roomId: number) => Effect.Effect<void>;
    /** The person typed, clicked or scrolled. */
    readonly noteActivity: Effect.Effect<void>;
    /** What a new connection needs after `hello`: `present` for each open room, when shown. */
    readonly greeting: Effect.Effect<readonly ClientFrame[]>;
    readonly run: Effect.Effect<void>;
  }
>()("smartfire/sync/Presence") {
  static readonly layer = Layer.effect(
    Presence,
    Effect.gen(function* () {
      const link = yield* SyncLink;
      const lifecycle = yield* Lifecycle;
      const openRooms = yield* Ref.make<ReadonlySet<number>>(new Set());
      /** Rooms the server may currently treat as present on this connection. */
      const announced = yield* Ref.make<ReadonlySet<number>>(new Set());
      const active = yield* Ref.make(false);
      /** Serializes enter, leave and visibility transitions so `present` never overtakes `absent`. */
      const lock = yield* Semaphore.make(1);

      const framesFor = (rooms: ReadonlySet<number>, t: "present" | "absent"): ClientFrame[] =>
        Array.from(rooms, (room) => ({ t, room }));

      const markAnnounced = (roomId: number) =>
        Ref.update(announced, (rooms) => new Set(rooms).add(roomId));

      const sendPresent = (roomId: number) =>
        Effect.gen(function* () {
          yield* markAnnounced(roomId);
          yield* link
            .send({ t: "present", room: roomId })
            .pipe(Effect.ensuring(markAnnounced(roomId)));
        });

      const sendAbsent = (roomId: number) =>
        Effect.gen(function* () {
          yield* link.send({ t: "absent", room: roomId });
          yield* Ref.update(announced, (rooms) => {
            const next = new Set(rooms);

            next.delete(roomId);

            return next;
          });
        });

      const enter = (roomId: number) =>
        lock.withPermit(
          Effect.gen(function* () {
            yield* Ref.update(openRooms, (rooms) => new Set(rooms).add(roomId));

            if (yield* lifecycle.isVisible) {
              yield* sendPresent(roomId);
            }
          }),
        );

      const leave = (roomId: number) =>
        lock.withPermit(
          Effect.gen(function* () {
            const wasOpen = yield* Ref.modify(openRooms, (rooms) => {
              const next = new Set(rooms);

              return [next.delete(roomId), next] as const;
            });

            const wasAnnounced = (yield* Ref.get(announced)).has(roomId);

            if (wasAnnounced || (wasOpen && (yield* lifecycle.isVisible))) {
              yield* sendAbsent(roomId);
            }
          }),
        );

      // Runs inside `SyncLink.attach`'s semaphore, so it must never wait on `lock`.
      const greeting = Effect.gen(function* () {
        const visible = yield* lifecycle.isVisible;
        const rooms = yield* Ref.get(openRooms);

        if (!visible) {
          yield* Ref.set(announced, new Set());

          return [];
        }

        yield* Ref.set(announced, new Set(rooms));

        return framesFor(rooms, "present");
      });

      const heartbeat = Ref.getAndSet(active, false).pipe(
        Effect.flatMap((wasActive) => link.send({ t: "hb", active: wasActive })),
        Effect.delay(HEARTBEAT_MS),
        Effect.forever,
      );

      const visibility = lifecycle.visibility.pipe(
        Stream.runForEach(() =>
          lock.withPermit(
            Effect.gen(function* () {
              if (yield* lifecycle.isVisible) {
                const rooms = yield* Ref.get(openRooms);
                const already = yield* Ref.get(announced);

                for (const room of rooms) {
                  if (!already.has(room)) {
                    yield* sendPresent(room);
                  }
                }

                return;
              }

              for (const room of yield* Ref.get(announced)) {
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
        leave,
        noteActivity,
        greeting,
        run: Effect.all([heartbeat, visibility, input], {
          concurrency: "unbounded",
          discard: true,
        }),
      });
    }),
  );
}
