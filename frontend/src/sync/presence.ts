import { Context, Effect, Layer, Ref, Stream } from "effect";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink } from "./link.ts";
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
     * A room view opened. When `isCurrent` is given, every queued or greeting `present` rechecks
     * it under the link permit right before writing so a closed room is never marked read.
     */
    readonly enter: (roomId: number, isCurrent?: () => boolean) => Effect.Effect<void>;
    /**
     * Invalidates any pending `present` for `roomId` immediately without waiting on presence or
     * link locks, so a closed room never writes a stale `present` onto the wire.
     */
    readonly cancel: (roomId: number) => Effect.Effect<void>;
    /** A room view closed. */
    readonly leave: (roomId: number) => Effect.Effect<void>;
    /** The person typed, clicked or scrolled. */
    readonly noteActivity: Effect.Effect<void>;
    /**
     * Writes `present` for each still-open room on a newly attached connection, when shown.
     * Runs inside `SyncLink.attach`'s permit, so it never waits on the presence serializer.
     */
    readonly greet: (send: (frame: ClientFrame) => Effect.Effect<void>) => Effect.Effect<void>;
    readonly run: Effect.Effect<void>;
  }
>()("smartfire/sync/Presence") {
  static readonly layer = Layer.effect(
    Presence,
    Effect.gen(function* () {
      const link = yield* SyncLink;
      const lifecycle = yield* Lifecycle;
      const openRooms = yield* Ref.make<ReadonlyMap<number, OpenRoom>>(new Map());
      /** Rooms the server may currently treat as present on this connection. */
      const announced = yield* Ref.make<ReadonlySet<number>>(new Set());
      const active = yield* Ref.make(false);
      /** Strict FIFO serializer for enter, leave and visibility transitions. */
      const transitions = keyedSerial<0>();
      let nextGen = 0;

      const markAnnounced = (roomId: number) =>
        Ref.update(announced, (rooms) => new Set(rooms).add(roomId));

      const sendPresent = (roomId: number, gen: number) =>
        link.sendIf(
          Effect.gen(function* () {
            if (!(yield* lifecycle.isVisible)) {
              return null;
            }

            const entry = (yield* Ref.get(openRooms)).get(roomId);

            if (entry === undefined || entry.gen !== gen || !entry.isCurrent()) {
              return null;
            }

            yield* markAnnounced(roomId);

            return { t: "present", room: roomId } satisfies ClientFrame;
          }),
        );

      const sendAbsent = (roomId: number) =>
        link.sendIf(
          Effect.gen(function* () {
            const removed = yield* Ref.modify(announced, (rooms) => {
              if (!rooms.has(roomId)) {
                return [false, rooms] as const;
              }

              const next = new Set(rooms);

              next.delete(roomId);

              return [true, next] as const;
            });

            return removed ? ({ t: "absent", room: roomId } satisfies ClientFrame) : null;
          }),
        );

      const cancel = (roomId: number) =>
        Ref.update(openRooms, (rooms) => {
          if (!rooms.has(roomId)) {
            return rooms;
          }

          const next = new Map(rooms);

          next.delete(roomId);

          return next;
        });

      const enter = (roomId: number, isCurrent: () => boolean = () => true) =>
        transitions.run(
          0,
          Effect.gen(function* () {
            if (!isCurrent()) {
              return;
            }

            const gen = ++nextGen;

            yield* Ref.update(openRooms, (rooms) => new Map(rooms).set(roomId, { gen, isCurrent }));

            if (yield* lifecycle.isVisible) {
              yield* sendPresent(roomId, gen);
            }
          }),
        );

      const leave = (roomId: number) =>
        Effect.gen(function* () {
          yield* cancel(roomId);
          yield* transitions.run(0, sendAbsent(roomId));
        });

      // Runs inside `SyncLink.attach`'s permit, so it must never wait on `transitions`.
      const greet = (send: (frame: ClientFrame) => Effect.Effect<void>) =>
        Effect.gen(function* () {
          yield* Ref.set(announced, new Set());

          const candidates = Array.from((yield* Ref.get(openRooms)).entries());

          for (const [roomId, entry] of candidates) {
            if (!(yield* lifecycle.isVisible)) {
              return;
            }

            const current = (yield* Ref.get(openRooms)).get(roomId);

            if (current !== entry || !entry.isCurrent()) {
              continue;
            }

            yield* markAnnounced(roomId);
            yield* send({ t: "present", room: roomId });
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
              if (yield* lifecycle.isVisible) {
                const rooms = yield* Ref.get(openRooms);
                const already = yield* Ref.get(announced);

                for (const [room, entry] of rooms) {
                  if (!already.has(room) && entry.isCurrent()) {
                    yield* sendPresent(room, entry.gen);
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
        cancel,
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
