import { beforeEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer, Queue, Ref, Stream } from "effect";
import {
  FakeApi,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
} from "../api/testing.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { initialState } from "../store/state.ts";
import { store } from "../store/store.ts";
import { Cursor } from "./cursor.ts";
import { SyncServices } from "./layers.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink } from "./link.ts";
import { Presence } from "./presence.ts";
import * as session from "./session.ts";
import { type SyncConnection, SyncSocket, type SyncSocketError } from "./socket.ts";
import { TestLifecycle } from "./testing.ts";
import { Topics } from "./topics.ts";
import { Typing } from "./typing.ts";

/**
 * A `SyncLink` connection whose `send` can pause on frames matching a predicate, letting tests
 * interleave room open, close and visibility changes deterministically without wall-clock sleeps.
 */
interface ControllableLink {
  readonly sent: Effect.Effect<readonly ClientFrame[]>;
  readonly clearSent: Effect.Effect<void>;
  readonly holdNext: (match: (frame: ClientFrame) => boolean) => Effect.Effect<{
    readonly reached: Deferred.Deferred<ClientFrame>;
    readonly release: Deferred.Deferred<void>;
  }>;
  readonly connect: Effect.Effect<void>;
}

const makeControllableLink = Effect.gen(function* () {
  const link = yield* SyncLink;
  const sent = yield* Ref.make<readonly ClientFrame[]>([]);

  const hold = yield* Ref.make<{
    readonly match: (frame: ClientFrame) => boolean;
    readonly reached: Deferred.Deferred<ClientFrame>;
    readonly release: Deferred.Deferred<void>;
  } | null>(null);

  const connection: SyncConnection = {
    incoming: Stream.never,
    send: (frame) =>
      Effect.gen(function* () {
        const pending = yield* Ref.modify(hold, (current) =>
          current?.match(frame) ? [current, null] : [null, current],
        );

        if (pending !== null) {
          yield* Deferred.succeed(pending.reached, frame);
          yield* Deferred.await(pending.release);
        }

        yield* Ref.update(sent, (frames) => [...frames, frame]);
      }),
  };

  return {
    sent: Ref.get(sent),
    clearSent: Ref.set(sent, []),
    holdNext: (match) =>
      Effect.gen(function* () {
        const reached = yield* Deferred.make<ClientFrame>();
        const release = yield* Deferred.make<void>();

        yield* Ref.set(hold, { match, reached, release });

        return { reached, release };
      }),
    connect: link.attach(connection, Effect.succeed([])),
  } satisfies ControllableLink;
});

/** Replays `present`/`absent` frames the way `crates/api/src/sync.rs` maintains `Session::present`. */
function serverPresentRooms(frames: readonly ClientFrame[]): readonly number[] {
  const present = new Set<number>();

  for (const frame of frames) {
    if (frame.t === "present") {
      present.add(frame.room);
    } else if (frame.t === "absent") {
      present.delete(frame.room);
    }
  }

  return [...present];
}

const DummySocket = Layer.succeed(
  SyncSocket,
  SyncSocket.of({
    connect: Effect.gen(function* () {
      const queue = yield* Queue.unbounded<string, SyncSocketError>();

      return {
        incoming: Stream.fromQueue(queue).pipe(Stream.flatMap(() => Stream.empty)),
        send: () => Effect.void,
      } satisfies SyncConnection;
    }),
  }),
);

const TestLayer = SyncServices.pipe(
  Layer.provideMerge(Layer.mergeAll(FakeApi.layerClient, DummySocket, TestLifecycle.layer)),
);

type Services = Layer.Success<typeof TestLayer>;

const withServices = <A, E>(body: Effect.Effect<A, E, Services>) =>
  body.pipe(Effect.provide(TestLayer));

const serveRoom = (roomId: number) =>
  Effect.gen(function* () {
    const api = yield* FakeApi;

    yield* api.reply(
      "GET /sidebar",
      sidebarFixture([sidebarRowFixture(roomId, "CNBS Leadership", "direct", [3, 4])]),
    );
    yield* api.reply(`GET /rooms/${roomId}`, roomDetailFixture(roomId));
    yield* api.reply(`GET /rooms/${roomId}/messages`, pageFixture([]));
  });

beforeEach(() => {
  store.setState(initialState, true);
  session.resetRoomVisits();
});

describe("room presence lifecycle", () => {
  it.effect(
    "does not leak presence when closeRoom runs while openRoom is acquiring its topic",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const presence = yield* Presence;
          const topics = yield* Topics;

          yield* serveRoom(12);
          yield* wire.connect;

          // Pause `openRoom` on `topics.acquire("room:12")` (`sub`), before `presence.enter(12)`.
          const sub = yield* wire.holdNext((frame) => frame.t === "sub");
          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Deferred.await(sub.reached);

          // The viewer navigates away before `sub` completes.
          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Effect.yieldNow;
          yield* Deferred.succeed(sub.release, undefined);
          yield* Fiber.join(opening);
          yield* Fiber.join(closing);

          const frames = yield* wire.sent;

          expect(serverPresentRooms(frames)).toEqual([]);
          expect(yield* presence.greeting).toEqual([]);
          expect(frames.filter((frame) => frame.t === "present")).toEqual([]);

          // The topic was released to hot (not leaked as held): 8 other rooms evict it.
          for (let roomId = 20; roomId < 28; roomId += 1) {
            yield* topics.acquire(`room:${roomId}`);
            yield* topics.release(`room:${roomId}`);
          }

          expect(yield* topics.subscribed).not.toContain("room:12");
        }),
      ),
  );

  it.effect("does not leak presence when closeRoom runs while presence.enter is in flight", () =>
    withServices(
      Effect.gen(function* () {
        const wire = yield* makeControllableLink;
        const presence = yield* Presence;

        yield* serveRoom(12);
        yield* wire.connect;

        const present = yield* wire.holdNext((frame) => frame.t === "present" && frame.room === 12);
        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(present.reached);

        const closing = yield* Effect.forkChild(session.closeRoom(12));

        yield* Effect.yieldNow;
        yield* Deferred.succeed(present.release, undefined);
        yield* Fiber.join(opening);
        yield* Fiber.join(closing);

        expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
        expect(yield* presence.greeting).toEqual([]);
      }),
    ),
  );

  it.effect(
    "keeps presence when a room closes and reopens in the same turn (e.g. permalink clear)",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const presence = yield* Presence;
          const typing = yield* Typing;

          yield* serveRoom(12);
          yield* wire.connect;
          yield* session.openRoom(12, 5);
          yield* typing.set("room:12", true);
          yield* wire.clearSent;

          // Hold `closeRoom`'s `typing off` frame so `openRoom` starts while `closeRoom` is in flight.
          const typingOff = yield* wire.holdNext(
            (frame) => frame.t === "typing" && frame.conv === "room:12" && !frame.on,
          );

          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Deferred.await(typingOff.reached);

          const reopening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Effect.yieldNow;
          yield* Deferred.succeed(typingOff.release, undefined);
          yield* Fiber.join(closing);
          yield* Fiber.join(reopening);

          expect(serverPresentRooms(yield* wire.sent)).toEqual([12]);
          expect(yield* presence.greeting).toEqual([{ t: "present", room: 12 }]);
        }),
      ),
  );

  it.effect(
    "sends absent when leave runs after visibility flips hidden before the visibility stream catches up",
    () =>
      Effect.gen(function* () {
        const visible = yield* Ref.make(true);
        const visibilityQueue = yield* Queue.unbounded<boolean>();

        const CustomLifecycle = Layer.succeed(
          Lifecycle,
          Lifecycle.of({
            wakeups: Stream.empty,
            visibility: Stream.fromQueue(visibilityQueue),
            isVisible: Ref.get(visible),
            input: Stream.never,
          }),
        );

        const CustomLayer = Layer.mergeAll(Presence.layer, SyncLink.layer).pipe(
          Layer.provideMerge(Layer.mergeAll(SyncLink.layer, CustomLifecycle, Cursor.layer)),
        );

        yield* Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const presence = yield* Presence;

          yield* wire.connect;
          yield* Effect.forkChild(presence.run);
          yield* Effect.yieldNow;

          yield* presence.enter(12);
          expect(serverPresentRooms(yield* wire.sent)).toEqual([12]);

          // Browser flips `document.visibilityState = "hidden"` synchronously; `leave(12)` runs
          // before the async `visibilitychange` stream handler executes.
          yield* Ref.set(visible, false);
          yield* presence.leave(12);
          yield* Queue.offer(visibilityQueue, false);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* presence.greeting).toEqual([]);

          // Switching back to the tab must not re-announce the closed room.
          yield* Ref.set(visible, true);
          yield* Queue.offer(visibilityQueue, true);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* presence.greeting).toEqual([]);
        }).pipe(Effect.provide(CustomLayer));
      }),
  );

  it.effect(
    "serializes concurrent enter and visibility hide so present never lands after absent",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const presence = yield* Presence;
          const lifecycle = yield* TestLifecycle;

          yield* wire.connect;
          yield* Effect.forkChild(presence.run);
          yield* Effect.yieldNow;

          const present = yield* wire.holdNext(
            (frame) => frame.t === "present" && frame.room === 12,
          );

          const entering = yield* Effect.forkChild(presence.enter(12));

          yield* Deferred.await(present.reached);
          yield* lifecycle.fire("hidden");
          yield* Effect.yieldNow;

          yield* Deferred.succeed(present.release, undefined);
          yield* Fiber.join(entering);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
        }),
      ),
  );

  it.effect("re-sends present when enter is called again for an open room (e.g. after join)", () =>
    withServices(
      Effect.gen(function* () {
        const wire = yield* makeControllableLink;
        const presence = yield* Presence;

        yield* wire.connect;
        yield* presence.enter(90);
        yield* wire.clearSent;
        yield* presence.enter(90);

        expect(yield* wire.sent).toEqual([{ t: "present", room: 90 }]);
      }),
    ),
  );
});
