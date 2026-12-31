import { afterEach, beforeEach, describe, expect, it } from "@effect/vitest";
import {
  Clock,
  Context,
  Deferred,
  Effect,
  Fiber,
  Layer,
  ManagedRuntime,
  Queue,
  Random,
  Ref,
  References,
  Stream,
} from "effect";
import type * as Socket from "effect/socket/Socket";
import { TestClock } from "effect/testing";
import { vi } from "vitest";
import { NotFound } from "../api/errors.ts";
import {
  FakeApi,
  meFixture,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
} from "../api/testing.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import {
  ACTIVITY_STASH_MS,
  noteLastInput,
  stashActivity,
  takeStashedActivity,
} from "../lib/auto-reload-activity.ts";
import type { Boot } from "../store/model.ts";
import { initialState } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { Cursor } from "./cursor.ts";
import { Engine } from "./engine.ts";
import { SyncServices } from "./layers.ts";
import { Lifecycle } from "./lifecycle.ts";
import { SyncLink } from "./link.ts";
import { HEARTBEAT_MS, type HelloActivity, IDLE_AFTER_MS, Presence } from "./presence.ts";
import { decodeFrames, type ServerFrame } from "./protocol.ts";
import * as session from "./session.ts";
import { type SyncConnection, SyncSocket, SyncSocketError } from "./socket.ts";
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
  const presence = yield* Presence;
  const sent: ClientFrame[] = [];

  let hold: {
    readonly match: (frame: ClientFrame) => boolean;
    readonly reached: Deferred.Deferred<ClientFrame>;
    readonly release: Deferred.Deferred<void>;
  } | null = null;

  const sendIf = (
    produce: () => ClientFrame | null,
    onSent?: (frame: ClientFrame) => void,
  ): Effect.Effect<boolean> =>
    Effect.suspend(() => {
      const candidate = produce();

      if (candidate === null) {
        return Effect.succeed(false);
      }

      if (hold?.match(candidate)) {
        const pending = hold;

        hold = null;

        return Effect.gen(function* () {
          yield* Deferred.succeed(pending.reached, candidate);
          yield* Deferred.await(pending.release);

          return yield* Effect.sync(() => {
            const frame = produce();

            if (frame === null) {
              return false;
            }

            sent.push(frame);
            onSent?.(frame);

            return true;
          });
        });
      }

      sent.push(candidate);
      onSent?.(candidate);

      return Effect.succeed(true);
    });

  const connection: SyncConnection = {
    incoming: Stream.never,
    send: (frame) => Effect.asVoid(sendIf(() => frame)),
    sendIf,
  };

  return {
    sent: Effect.sync(() => [...sent]),
    clearSent: Effect.sync(() => {
      sent.length = 0;
    }),
    holdNext: (match) =>
      Effect.gen(function* () {
        const reached = yield* Deferred.make<ClientFrame>();
        const release = yield* Deferred.make<void>();

        hold = { match, reached, release };

        return { reached, release };
      }),
    // Like the engine's greeting: the first `hello` from a shown tab counts as input.
    connect: Effect.flatMap(presence.helloActive, () => link.attach(connection, () => Effect.void)),
  } satisfies ControllableLink;
});

/** Collects the `present` frames a fresh reconnect greeting would write. */
const collectGreeting = Effect.gen(function* () {
  const presence = yield* Presence;
  const frames: ClientFrame[] = [];

  yield* presence.greet(
    {
      send: (frame) =>
        Effect.sync(() => {
          frames.push(frame);
        }),
      sendIf: (produce, onSent) =>
        Effect.sync(() => {
          const frame = produce();

          if (frame === null) {
            return false;
          }

          frames.push(frame);
          onSent?.(frame);

          return true;
        }),
    },
    true,
  );

  return frames;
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

/** Replays `sub`/`unsub` frames to compute the topics the server currently considers subscribed. */
function serverSubscribedTopics(frames: readonly ClientFrame[]): readonly string[] {
  const subscribed = new Set<string>();

  for (const frame of frames) {
    if (frame.t === "sub") {
      for (const topic of frame.topics) {
        subscribed.add(topic);
      }
    } else if (frame.t === "unsub") {
      for (const topic of frame.topics) {
        subscribed.delete(topic);
      }
    }
  }

  return [...subscribed];
}

const DummySocket = Layer.succeed(
  SyncSocket,
  SyncSocket.of({
    connect: Effect.gen(function* () {
      const queue = yield* Queue.unbounded<string, SyncSocketError>();

      return {
        incoming: Stream.fromQueue(queue).pipe(Stream.flatMap(() => Stream.empty)),
        send: () => Effect.void,
        sendIf: (produce, onSent) =>
          Effect.sync(() => {
            const frame = produce();

            if (frame === null) {
              return false;
            }

            onSent?.(frame);

            return true;
          }),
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

const noJitter: Random.Random = { nextIntUnsafe: () => 0, nextDoubleUnsafe: () => 0.5 };

const workspaceBoot: Boot = {
  user: { id: 7, name: "Ada", avatarUrl: "/avatar.svg" },
  account: {
    name: "Smart Data",
    logoUrl: null,
    logoStillUrl: null,
    bannerUrl: null,
    bannerStillUrl: null,
    uploadLimitBytes: 100 * 1024 * 1024,
  },
  customStyles: "",
  theme: "system",
  textSize: "default",
  cableUrl: "/cable",
  serviceWorkerUrl: null,
  version: "test",
  revision: null,
  appearancePreferences: null,
};

/**
 * In-memory `SyncSocket` whose `send` can pause on a matching frame (e.g. a reconnect `hello`),
 * driving the real `Engine` through reconnects without wall-clock sleeps.
 */
class ControllableSocket extends Context.Service<
  ControllableSocket,
  {
    readonly push: (frame: ServerFrame) => Effect.Effect<void>;
    readonly drop: Effect.Effect<void>;
    readonly sent: Effect.Effect<readonly ClientFrame[]>;
    readonly clearSent: Effect.Effect<void>;
    readonly holdNext: (match: (frame: ClientFrame) => boolean) => Effect.Effect<{
      readonly reached: Deferred.Deferred<ClientFrame>;
      readonly release: Deferred.Deferred<void>;
    }>;
  }
>()("smartfire/sync/test/ControllableSocket") {
  static readonly layer = Layer.effectContext(
    Effect.gen(function* () {
      const open = yield* Ref.make<Queue.Queue<string, SyncSocketError> | null>(null);
      const sent: ClientFrame[] = [];

      let hold: {
        readonly match: (frame: ClientFrame) => boolean;
        readonly reached: Deferred.Deferred<ClientFrame>;
        readonly release: Deferred.Deferred<void>;
      } | null = null;

      const sendIf = (
        produce: () => ClientFrame | null,
        onSent?: (frame: ClientFrame) => void,
      ): Effect.Effect<boolean> =>
        Effect.suspend(() => {
          const candidate = produce();

          if (candidate === null) {
            return Effect.succeed(false);
          }

          if (hold?.match(candidate)) {
            const pending = hold;

            hold = null;

            return Effect.gen(function* () {
              yield* Deferred.succeed(pending.reached, candidate);
              yield* Deferred.await(pending.release);

              return yield* Effect.sync(() => {
                const frame = produce();

                if (frame === null) {
                  return false;
                }

                sent.push(frame);
                onSent?.(frame);

                return true;
              });
            });
          }

          sent.push(candidate);
          onSent?.(candidate);

          return Effect.succeed(true);
        });

      const connect = Effect.gen(function* () {
        const queue = yield* Queue.unbounded<string, SyncSocketError>();

        yield* Ref.set(open, queue);
        yield* Effect.addFinalizer(() =>
          Ref.update(open, (current) => (current === queue ? null : current)),
        );

        const connection: SyncConnection = {
          incoming: decodeFrames(Stream.fromQueue(queue)),
          send: (frame) => Effect.asVoid(sendIf(() => frame)),
          sendIf,
        };

        return connection;
      });

      const control = ControllableSocket.of({
        push: (frame) =>
          Effect.flatMap(Ref.get(open), (queue) =>
            queue === null ? Effect.void : Effect.asVoid(Queue.offer(queue, JSON.stringify(frame))),
          ),
        drop: Effect.flatMap(Ref.getAndSet(open, null), (queue) =>
          queue === null
            ? Effect.void
            : Effect.asVoid(Queue.fail(queue, new SyncSocketError({ reason: "dropped" }))),
        ),
        sent: Effect.sync(() => [...sent]),
        clearSent: Effect.sync(() => {
          sent.length = 0;
        }),
        holdNext: (match) =>
          Effect.gen(function* () {
            const reached = yield* Deferred.make<ClientFrame>();
            const release = yield* Deferred.make<void>();

            hold = { match, reached, release };

            return { reached, release };
          }),
      });

      return Context.make(ControllableSocket, control).pipe(
        Context.add(SyncSocket, SyncSocket.of({ connect })),
      );
    }),
  );
}

const EngineTestLayer = SyncServices.pipe(
  Layer.provideMerge(
    Layer.mergeAll(FakeApi.layerClient, ControllableSocket.layer, TestLifecycle.layer),
  ),
);

type EngineServices = Layer.Success<typeof EngineTestLayer>;

const withEngine = <A, E>(body: Effect.Effect<A, E, EngineServices>) =>
  body.pipe(Effect.provide(EngineTestLayer), Effect.provideService(Random.Random, noJitter));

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
          expect(yield* collectGreeting).toEqual([]);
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
        expect(yield* collectGreeting).toEqual([]);
      }),
    ),
  );

  it.effect(
    "keeps presence when a room closes and reopens in the same turn (e.g. permalink clear)",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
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
          expect(yield* collectGreeting).toEqual([{ t: "present", room: 12 }]);
        }),
      ),
  );

  it.effect(
    "sends absent when leave runs after visibility flips hidden before the visibility stream catches up",
    () =>
      Effect.gen(function* () {
        let visible = true;
        const visibilityQueue = yield* Queue.unbounded<boolean>();

        const CustomLifecycle = Layer.succeed(
          Lifecycle,
          Lifecycle.of({
            wakeups: Stream.empty,
            visibility: Stream.fromQueue(visibilityQueue),
            isVisible: Effect.sync(() => visible),
            isVisibleNow: () => visible,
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
          visible = false;
          yield* presence.leave(12);
          yield* Queue.offer(visibilityQueue, false);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);

          // Switching back to the tab must not re-announce the closed room.
          visible = true;
          yield* Queue.offer(visibilityQueue, true);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);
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

  it.effect(
    "does not write a stale present when SyncLink is held by a heartbeat and the room closes first",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const link = yield* SyncLink;
          const topics = yield* Topics;

          yield* serveRoom(12);
          yield* wire.connect;

          // Keep room 12 hot so `openRoom` skips `sub` and queues `present` behind the heartbeat.
          yield* topics.acquire("room:12");
          yield* topics.release("room:12");
          yield* wire.clearSent;

          const heartbeatHold = yield* wire.holdNext((frame) => frame.t === "hb");
          const heartbeat = yield* Effect.forkChild(link.send({ t: "hb", active: false }));

          yield* Deferred.await(heartbeatHold.reached);

          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Effect.yieldNow;

          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Effect.yieldNow;
          expect(session.roomVisitToken(12)).toBeNull();

          yield* Deferred.succeed(heartbeatHold.release, undefined);
          yield* Fiber.join(heartbeat);
          yield* Fiber.join(opening);
          yield* Fiber.join(closing);

          const frames = yield* wire.sent;

          expect(frames.filter((frame) => frame.t === "present")).toEqual([]);
          expect(serverPresentRooms(frames)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);
        }),
      ),
  );

  it.effect(
    "does not write a stale present when SyncLink is held by a heartbeat and the tab hides first",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const link = yield* SyncLink;
          const presence = yield* Presence;
          const lifecycle = yield* TestLifecycle;

          yield* wire.connect;
          yield* Effect.forkChild(presence.run);
          yield* Effect.yieldNow;

          const heartbeatHold = yield* wire.holdNext((frame) => frame.t === "hb");
          const heartbeat = yield* Effect.forkChild(link.send({ t: "hb", active: false }));

          yield* Deferred.await(heartbeatHold.reached);

          const entering = yield* Effect.forkChild(presence.enter(12));

          yield* Effect.yieldNow;
          yield* lifecycle.fire("hidden");
          yield* Effect.yieldNow;

          yield* Deferred.succeed(heartbeatHold.release, undefined);
          yield* Fiber.join(heartbeat);
          yield* Fiber.join(entering);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          const frames = yield* wire.sent;

          expect(frames.filter((frame) => frame.t === "present")).toEqual([]);
          expect(serverPresentRooms(frames)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);
        }),
      ),
  );

  it.effect(
    "does not write a stale present after reconnect hello when the room closes while hello is in flight",
    () =>
      withEngine(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const socket = yield* ControllableSocket;
          const engine = yield* Engine;

          yield* api.reply("GET /boot", { ...workspaceBoot, csrfToken: "token" });
          yield* api.reply("GET /blocks", { viewerId: 7, people: [], revision: 0 });
          yield* api.reply("GET /users", { users: [] });
          yield* serveRoom(12);

          yield* Effect.forkChild(engine.run);
          yield* TestClock.adjust("20 millis");
          yield* socket.push({
            t: "welcome",
            epoch: "e1",
            seq: 1,
            resumed: false,
            replayThrough: 1,
            viewerId: meFixture.user.id,
          });
          yield* TestClock.adjust("20 millis");

          yield* session.openRoom(12, null);
          expect(serverPresentRooms(yield* socket.sent)).toEqual([12]);

          // Hold the reconnect `hello` and close the DM before `hello` finishes writing.
          const helloHold = yield* socket.holdNext((frame) => frame.t === "hello");

          yield* socket.clearSent;
          yield* socket.drop;
          yield* TestClock.adjust("250 millis");
          yield* Deferred.await(helloHold.reached);

          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Effect.yieldNow;
          expect(session.roomVisitToken(12)).toBeNull();

          yield* Deferred.succeed(helloHold.release, undefined);
          yield* Fiber.join(closing);
          yield* TestClock.adjust("20 millis");

          const frames = yield* socket.sent;

          expect(frames.filter((frame) => frame.t === "present")).toEqual([]);
          expect(serverPresentRooms(frames)).toEqual([]);
        }),
      ),
  );

  it("keeps strict FIFO order when a reopen starts from a superseded openRoom continuation", async () => {
    const testRuntime = ManagedRuntime.make(TestLayer);

    try {
      const wire = await testRuntime.runPromise(makeControllableLink);

      await testRuntime.runPromise(serveRoom(12));
      await testRuntime.runPromise(wire.connect);

      const sub = await testRuntime.runPromise(wire.holdNext((frame) => frame.t === "sub"));
      const firstOpen = testRuntime.runPromise(session.openRoom(12, null));

      await testRuntime.runPromise(Deferred.await(sub.reached));

      const closing = testRuntime.runPromise(session.closeRoom(12));
      // Trigger reopen directly from `firstOpen`'s promise continuation before `closing` runs.
      const reopening = firstOpen.then(() => testRuntime.runPromise(session.openRoom(12, null)));

      await testRuntime.runPromise(Deferred.succeed(sub.release, undefined));
      await Promise.all([firstOpen, closing, reopening]);

      const frames = await testRuntime.runPromise(wire.sent);
      const greeting = await testRuntime.runPromise(collectGreeting);

      expect(session.roomVisitToken(12)).not.toBeNull();
      expect(serverPresentRooms(frames)).toEqual([12]);
      expect(greeting).toEqual([{ t: "present", room: 12 }]);
    } finally {
      await testRuntime.dispose();
    }
  });

  it.effect(
    "does not double-release a topic held by another owner (e.g. a huddle) when closeRoom supersedes openRoom",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const topics = yield* Topics;

          yield* serveRoom(12);
          yield* wire.connect;

          const sub = yield* wire.holdNext((frame) => frame.t === "sub");
          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Deferred.await(sub.reached);

          // A huddle also holds `room:12` while the room view closes.
          const huddle = yield* Effect.forkChild(topics.acquire("room:12"));

          yield* Effect.yieldNow;

          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Effect.yieldNow;
          yield* Deferred.succeed(sub.release, undefined);
          yield* Fiber.join(huddle);
          yield* Fiber.join(opening);
          yield* Fiber.join(closing);

          // Cycling 8 other rooms must not evict `room:12` because the huddle still holds it.
          for (let roomId = 20; roomId < 28; roomId += 1) {
            yield* topics.acquire(`room:${roomId}`);
            yield* topics.release(`room:${roomId}`);
          }

          const frames = yield* wire.sent;

          expect(yield* topics.subscribed).toContain("room:12");
          expect(
            frames.filter((frame) => frame.t === "unsub" && frame.topics.includes("room:12")),
          ).toEqual([]);
        }),
      ),
  );

  it.effect(
    "keeps topic subscription and presence when reloadRoom runs while openRoom's sub is pending",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const topics = yield* Topics;

          yield* serveRoom(12);
          yield* wire.connect;
          mutations.setRoomError(12, "Network error", 1);

          const sub = yield* wire.holdNext((frame) => frame.t === "sub");
          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Deferred.await(sub.reached);

          // Viewer clicks "Try again" on the cached error while `openRoom`'s `sub` is still pending.
          yield* session.reloadRoom(12, null);
          expect(store.getState().rooms[12]?.status).toBe("ready");

          yield* Deferred.succeed(sub.release, undefined);
          yield* Fiber.join(opening);

          expect(store.getState().rooms[12]?.status).toBe("ready");
          expect(serverPresentRooms(yield* wire.sent)).toEqual([12]);
          expect(yield* collectGreeting).toEqual([{ t: "present", room: 12 }]);

          // The room view still holds `room:12`, so cycling 8 other rooms must not evict it.
          for (let roomId = 20; roomId < 28; roomId += 1) {
            yield* topics.acquire(`room:${roomId}`);
            yield* topics.release(`room:${roomId}`);
          }

          expect(yield* topics.subscribed).toContain("room:12");
        }),
      ),
  );

  it.effect(
    "completes topic and presence cleanup when closeRoom is interrupted while queued behind installJoined",
    () =>
      withServices(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const wire = yield* makeControllableLink;
          const topics = yield* Topics;
          let member = false;

          yield* api.reply("GET /sidebar", sidebarFixture([]));
          yield* api.reply("GET /rooms/90/preview", { id: 90, name: "campfire" });
          yield* api.route("GET /rooms/90", () =>
            member
              ? Effect.succeed(roomDetailFixture(90))
              : Effect.fail(new NotFound({ message: "Room not found" })),
          );
          yield* api.route("POST /rooms/90/join", () => {
            member = true;

            return Effect.succeed({
              detail: roomDetailFixture(90),
              row: sidebarRowFixture(90, "campfire"),
            });
          });
          yield* api.reply("GET /rooms/90/messages", pageFixture([]));
          yield* wire.connect;

          yield* session.openRoom(90, null);

          // Hold `installJoined`'s `present` frame so `closeRoom` queues behind it.
          const present = yield* wire.holdNext(
            (frame) => frame.t === "present" && frame.room === 90,
          );

          const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

          yield* Deferred.await(present.reached);

          const closing = yield* Effect.forkChild(session.closeRoom(90));

          yield* Effect.yieldNow;
          expect(session.roomVisitToken(90)).toBeNull();

          const interrupting = yield* Effect.forkChild(Fiber.interrupt(closing));

          yield* Effect.yieldNow;
          yield* Deferred.succeed(present.release, undefined);
          yield* Fiber.join(joining);
          yield* Fiber.join(interrupting);

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);

          // Topic `room:90` was released (not leaked): cycling 8 other rooms evicts it.
          for (let roomId = 20; roomId < 28; roomId += 1) {
            yield* topics.acquire(`room:${roomId}`);
            yield* topics.release(`room:${roomId}`);
          }

          expect(yield* topics.subscribed).not.toContain("room:90");
        }),
      ),
  );

  it("never writes present after close on the real WebSocket adapter under fiber preemption", async () => {
    interface RecordedSend {
      readonly frame: ClientFrame;
      readonly visitToken: number | null;
    }

    const sends: RecordedSend[] = [];

    class RecordingWebSocket {
      readyState = 1;
      private readonly listeners = new Map<string, Set<(event: Socket.WebSocketEvent) => void>>();

      addEventListener(type: string, listener: (event: Socket.WebSocketEvent) => void): void {
        const set = this.listeners.get(type) ?? new Set();

        set.add(listener);
        this.listeners.set(type, set);
      }

      removeEventListener(type: string, listener: (event: Socket.WebSocketEvent) => void): void {
        this.listeners.get(type)?.delete(listener);
      }

      send(data: string): void {
        sends.push({
          // SAFETY: the socket sends only encoded `ClientFrame`s.
          frame: JSON.parse(data) as ClientFrame,
          visitToken: session.roomVisitToken(12),
        });
      }

      close(): void {
        this.readyState = 3;

        for (const listener of this.listeners.get("close") ?? []) {
          listener({ code: 1006, reason: "" });
        }
      }
    }

    vi.stubGlobal("WebSocket", RecordingWebSocket);

    const LiveLayer = SyncServices.pipe(
      Layer.provideMerge(
        Layer.mergeAll(FakeApi.layerClient, SyncSocket.layerWebSocket, TestLifecycle.layer),
      ),
    );

    const testRuntime = ManagedRuntime.make(LiveLayer);

    try {
      await testRuntime.runPromise(
        Effect.scoped(
          Effect.gen(function* () {
            const socket = yield* SyncSocket;
            const link = yield* SyncLink;
            const presence = yield* Presence;
            const topics = yield* Topics;

            yield* serveRoom(12);

            const connection = yield* socket.connect;

            yield* link.attach(connection, () => Effect.void);

            // Warm room 12 so `openRoom` goes straight to `presence.enter`.
            yield* topics.acquire("room:12");
            yield* topics.release("room:12");

            // Live entry + close racing under 1-op fiber preemption.
            for (let step = 0; step < 30; step += 1) {
              const opening = yield* Effect.forkChild(
                session
                  .openRoom(12, null)
                  .pipe(Effect.provideService(References.MaxOpsBeforeYield, 4)),
              );

              for (let i = 0; i < step; i += 1) {
                yield* Effect.yieldNow;
              }

              const closing = yield* Effect.forkChild(session.closeRoom(12));

              yield* Fiber.join(opening);
              yield* Fiber.join(closing);
            }

            // Reconnect greeting + close racing under 1-op fiber preemption.
            for (let step = 0; step < 20; step += 1) {
              yield* session.openRoom(12, null);

              const nextConnection = yield* socket.connect;

              const attaching = yield* Effect.forkChild(
                link
                  .attach(nextConnection, (sender) =>
                    Effect.gen(function* () {
                      yield* sender.send({ t: "hello", v: 1, resume: null, topics: ["room:12"] });
                      yield* presence.greet(sender, true);
                    }),
                  )
                  .pipe(Effect.provideService(References.MaxOpsBeforeYield, 4)),
              );

              for (let i = 0; i < step; i += 1) {
                yield* Effect.yieldNow;
              }

              const closing = yield* Effect.forkChild(session.closeRoom(12));

              yield* Fiber.join(attaching);
              yield* Fiber.join(closing);
            }
          }),
        ),
      );

      const stalePresents = sends.filter(
        ({ frame, visitToken }) =>
          frame.t === "present" && frame.room === 12 && visitToken === null,
      );

      expect(sends.some(({ frame }) => frame.t === "present" && frame.room === 12)).toBe(true);
      expect(stalePresents).toEqual([]);
    } finally {
      await testRuntime.dispose();
      vi.unstubAllGlobals();
    }
  });

  it("keeps FIFO order when a store subscriber reopens a room during closeRoom's clearUnreadDivider", async () => {
    const testRuntime = ManagedRuntime.make(TestLayer);
    let reopened: Promise<void> | null = null;
    let unsubscribe: (() => void) | null = null;

    try {
      const wire = await testRuntime.runPromise(makeControllableLink);

      await testRuntime.runPromise(serveRoom(12));
      await testRuntime.runPromise(wire.connect);
      await testRuntime.runPromise(session.openRoom(12, null));

      store.setState((state) => {
        const timeline = state.timelines[12];

        if (timeline === undefined) {
          return state;
        }

        return {
          ...state,
          timelines: {
            ...state.timelines,
            12: { ...timeline, unreadFromId: 5, unreadCount: 1 },
          },
        };
      });

      await testRuntime.runPromise(wire.clearSent);

      unsubscribe = store.subscribe((next, prev) => {
        if (
          reopened === null &&
          prev.timelines[12]?.unreadFromId === 5 &&
          next.timelines[12]?.unreadFromId === null
        ) {
          reopened = testRuntime.runPromise(session.openRoom(12, null));
        }
      });

      await testRuntime.runPromise(session.closeRoom(12));
      expect(reopened).not.toBeNull();
      await reopened;

      const frames = await testRuntime.runPromise(wire.sent);
      const greeting = await testRuntime.runPromise(collectGreeting);

      expect(session.roomVisitToken(12)).not.toBeNull();
      expect(serverPresentRooms(frames)).toEqual([12]);
      expect(greeting).toEqual([{ t: "present", room: 12 }]);
    } finally {
      unsubscribe?.();
      await testRuntime.dispose();
    }
  });

  it.effect(
    "keeps topic holder count balanced when openRoom is interrupted during topic acquire",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const topics = yield* Topics;

          yield* serveRoom(12);
          yield* wire.connect;

          // Another owner (e.g. a huddle) holds `room:12`.
          yield* topics.acquire("room:12");

          // Interrupt `openRoom` at every op boundary up to 30 yields, closing after each attempt.
          for (let yields = 0; yields < 30; yields += 1) {
            const opening = yield* Effect.forkChild(
              session
                .openRoom(12, null)
                .pipe(Effect.provideService(References.MaxOpsBeforeYield, 4)),
            );

            for (let step = 0; step < yields; step += 1) {
              yield* Effect.yieldNow;
            }

            yield* Fiber.interrupt(opening);
            yield* session.closeRoom(12);
          }

          // Cycling 8 other rooms must not evict `room:12` because the huddle still holds it.
          for (let roomId = 20; roomId < 28; roomId += 1) {
            yield* topics.acquire(`room:${roomId}`);
            yield* topics.release(`room:${roomId}`);
          }

          expect(yield* topics.subscribed).toContain("room:12");
        }),
      ),
  );

  it.effect(
    "retries absent in closeRoom when a superseded openRoom is interrupted during absent cleanup",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;

          yield* serveRoom(12);
          yield* wire.connect;
          // Announce room 12 first so `opening`'s unwind must send `absent` when superseded.
          yield* session.openRoom(12, null);

          const present = yield* wire.holdNext(
            (frame) => frame.t === "present" && frame.room === 12,
          );

          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Deferred.await(present.reached);

          const closing = yield* Effect.forkChild(session.closeRoom(12));

          yield* Effect.yieldNow;

          // Hold `opening`'s unwind `absent` frame before it hits the wire, then interrupt `opening`.
          const absent = yield* wire.holdNext((frame) => frame.t === "absent" && frame.room === 12);

          yield* Deferred.succeed(present.release, undefined);
          yield* Deferred.await(absent.reached);

          yield* Fiber.interrupt(opening);
          yield* Deferred.succeed(absent.release, undefined);
          yield* Fiber.join(closing);

          expect(serverPresentRooms(yield* wire.sent)).toEqual([]);
          expect(yield* collectGreeting).toEqual([]);
        }),
      ),
  );

  it.effect("does not install a queued default-predicate enter after leave cancels it", () =>
    withServices(
      Effect.gen(function* () {
        const wire = yield* makeControllableLink;
        const presence = yield* Presence;

        yield* wire.connect;

        // Hold `Presence`'s serializer on room 11 so `enter(12)` queues behind it.
        const present11 = yield* wire.holdNext(
          (frame) => frame.t === "present" && frame.room === 11,
        );

        const entering11 = yield* Effect.forkChild(presence.enter(11));

        yield* Deferred.await(present11.reached);

        const entering12 = yield* Effect.forkChild(presence.enter(12));

        yield* Effect.yieldNow;

        const leaving12 = yield* Effect.forkChild(presence.leave(12));

        yield* Effect.yieldNow;
        yield* Deferred.succeed(present11.release, undefined);
        yield* Fiber.join(entering11);
        yield* Fiber.join(entering12);
        yield* Fiber.join(leaving12);

        const frames = yield* wire.sent;

        expect(frames.filter((frame) => frame.t === "present" && frame.room === 12)).toEqual([]);
        expect(serverPresentRooms(frames)).toEqual([11]);
        expect(yield* collectGreeting).toEqual([{ t: "present", room: 11 }]);
      }),
    ),
  );

  it.effect(
    "keeps an already-open room in reconnect greeting when a repeat enter (joinOpenRoom) is interrupted",
    () =>
      withServices(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const wire = yield* makeControllableLink;
          const presence = yield* Presence;
          let member = false;

          yield* api.reply("GET /sidebar", sidebarFixture([]));
          yield* api.reply("GET /rooms/90/preview", { id: 90, name: "campfire" });
          yield* api.route("GET /rooms/90", () =>
            member
              ? Effect.succeed(roomDetailFixture(90))
              : Effect.fail(new NotFound({ message: "Room not found" })),
          );
          yield* api.route("POST /rooms/90/join", () => {
            member = true;

            return Effect.succeed({
              detail: roomDetailFixture(90),
              row: sidebarRowFixture(90, "campfire"),
            });
          });
          yield* api.reply("GET /rooms/90/messages", pageFixture([]));
          yield* wire.connect;

          yield* session.openRoom(90, null);
          expect(yield* collectGreeting).toEqual([{ t: "present", room: 90 }]);

          // Pause `joinOpenRoom`'s `forgetRejected` (`sub room:90`) so `presence.enter(11)` grabs
          // `Presence`'s serializer before `installJoined` calls repeat `presence.enter(90)`.
          const sub90 = yield* wire.holdNext(
            (frame) => frame.t === "sub" && frame.topics.includes("room:90"),
          );

          const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

          yield* Deferred.await(sub90.reached);

          const present11 = yield* wire.holdNext(
            (frame) => frame.t === "present" && frame.room === 11,
          );

          const entering11 = yield* Effect.forkChild(presence.enter(11));

          yield* Effect.yieldNow;
          yield* Deferred.succeed(sub90.release, undefined);
          yield* Deferred.await(present11.reached);
          yield* Effect.yieldNow;
          yield* Effect.yieldNow;

          // Interrupt the queued repeat `enter(90)` while room 90 stays mounted.
          yield* Fiber.interrupt(joining);
          yield* Deferred.succeed(present11.release, undefined);
          yield* Fiber.join(entering11);

          expect(session.roomVisitToken(90)).not.toBeNull();
          expect(yield* collectGreeting).toContainEqual({ t: "present", room: 90 });
        }),
      ),
  );

  it.effect("always delivers sub on the wire across openRoom interruption offsets", () =>
    withServices(
      Effect.gen(function* () {
        const wire = yield* makeControllableLink;
        const topics = yield* Topics;

        yield* wire.connect;

        for (let yields = 0; yields < 30; yields += 1) {
          const roomId = 100 + yields;
          const topic = `room:${roomId}`;

          yield* serveRoom(roomId);
          yield* wire.clearSent;

          const opening = yield* Effect.forkChild(
            session
              .openRoom(roomId, null)
              .pipe(Effect.provideService(References.MaxOpsBeforeYield, 4)),
          );

          for (let step = 0; step < yields; step += 1) {
            yield* Effect.yieldNow;
          }

          yield* Fiber.interrupt(opening);
          yield* session.closeRoom(roomId);
          yield* session.openRoom(roomId, null);

          const frames = yield* wire.sent;

          expect(yield* topics.subscribed).toContain(topic);
          expect(frames.some((frame) => frame.t === "sub" && frame.topics.includes(topic))).toBe(
            true,
          );

          yield* session.closeRoom(roomId);
        }
      }),
    ),
  );

  it.effect(
    "serializes hot-room eviction against concurrent reopen so sub never precedes unsub",
    () =>
      withServices(
        Effect.gen(function* () {
          const wire = yield* makeControllableLink;
          const topics = yield* Topics;

          yield* wire.connect;

          for (let roomId = 171; roomId <= 179; roomId += 1) {
            yield* serveRoom(roomId);
          }

          for (let step = 0; step < 20; step += 1) {
            // Fill all 8 hot-room slots (`room:171`..`room:178`) with `room:171` oldest, and hold `room:179`.
            for (let roomId = 171; roomId <= 178; roomId += 1) {
              yield* topics.acquire(`room:${roomId}`);
              yield* topics.release(`room:${roomId}`);
            }

            yield* session.openRoom(179, null);

            // Race `closeRoom(179)` (which evicts `room:171`) against `openRoom(171)` under preemption.
            const closing179 = yield* Effect.forkChild(
              session.closeRoom(179).pipe(Effect.provideService(References.MaxOpsBeforeYield, 4)),
            );

            for (let i = 0; i < step; i += 1) {
              yield* Effect.yieldNow;
            }

            const opening171 = yield* Effect.forkChild(session.openRoom(171, null));

            yield* Fiber.join(closing179);
            yield* Fiber.join(opening171);

            const serverTopics = serverSubscribedTopics(yield* wire.sent);

            expect(yield* topics.subscribed).toContain("room:171");
            expect(serverTopics).toContain("room:171");

            yield* session.closeRoom(171);
          }
        }),
      ),
  );
});

describe("hello activity", () => {
  const withVisibility = <A, E>(
    body: (setVisible: (shown: boolean) => void) => Effect.Effect<A, E, Presence>,
  ) =>
    Effect.suspend(() => {
      let visible = true;

      const lifecycle = Layer.succeed(
        Lifecycle,
        Lifecycle.of({
          wakeups: Stream.empty,
          visibility: Stream.never,
          isVisible: Effect.sync(() => visible),
          isVisibleNow: () => visible,
          input: Stream.never,
        }),
      );

      return body((shown) => {
        visible = shown;
      }).pipe(
        Effect.provide(
          Presence.layer.pipe(Layer.provideMerge(Layer.mergeAll(SyncLink.layer, lifecycle))),
        ),
      );
    });

  it.effect("reports a shown tab active on its first hello", () =>
    withVisibility(() =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        expect((yield* presence.helloActive).active).toBe(true);
      }),
    ),
  );

  it.effect("never reports a hidden tab active, even with input", () =>
    withVisibility((setVisible) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        setVisible(false);
        expect((yield* presence.helloActive).active).toBe(false);
        yield* presence.noteActivity;
        expect((yield* presence.helloActive).active).toBe(false);
      }),
    ),
  );

  it.effect("reports a reconnect active only with input within IDLE_AFTER", () =>
    withVisibility(() =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        // The first hello counts as input: the app was just opened.
        expect((yield* presence.helloActive).active).toBe(true);
        expect(presence.isRecentlyActive()).toBe(true);
        yield* TestClock.adjust(IDLE_AFTER_MS + 1);
        expect((yield* presence.helloActive).active).toBe(false);
        expect(presence.isRecentlyActive()).toBe(false);

        yield* presence.noteActivity;
        yield* TestClock.adjust(IDLE_AFTER_MS);
        expect((yield* presence.helloActive).active).toBe(true);
        yield* TestClock.adjust(1);
        // Still buffered for the next heartbeat, but the laptop slept past IDLE_AFTER since.
        expect((yield* presence.helloActive).active).toBe(false);
      }),
    ),
  );

  it.effect("reports how long ago the person used a tab that reconnects active", () =>
    withVisibility((setVisible) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 0 });
        // Last input at 12:00; the reconnect at 12:09:59 keeps that time, not 12:09:59's.
        yield* TestClock.adjust(599_999);
        expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 599 });
        yield* TestClock.adjust(1);
        expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 600 });
        yield* TestClock.adjust(1);
        expect(yield* presence.helloActive).toEqual({ active: false });
        setVisible(false);
        yield* presence.noteActivity;
        expect(yield* presence.helloActive).toEqual({ active: false });
      }),
    ),
  );

  it.effect("seeds no input from a hidden first hello", () =>
    withVisibility((setVisible) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        setVisible(false);
        expect((yield* presence.helloActive).active).toBe(false);
        expect(presence.isRecentlyActive()).toBe(false);
        setVisible(true);
        expect((yield* presence.helloActive).active).toBe(false);
      }),
    ),
  );

  describe("after an automatic reload", () => {
    afterEach(() => {
      sessionStorage.clear();
      noteLastInput(null);
    });

    it.effect(
      "keeps a tab that sat idle before the reload idle, so its phone still gets pushes",
      () =>
        withVisibility(() =>
          Effect.gen(function* () {
            const presence = yield* Presence;
            const now = yield* Clock.currentTimeMillis;

            // The page before the reload: last used over ten minutes ago, reloaded just now.
            noteLastInput(now - IDLE_AFTER_MS - 1);
            stashActivity(now);

            expect(yield* presence.helloActive).toEqual({ active: false });
            expect(presence.isRecentlyActive()).toBe(false);
            expect(takeStashedActivity(now)).toBeNull();
          }),
        ),
    );

    it.effect("keeps a tab nobody had used idle", () =>
      withVisibility(() =>
        Effect.gen(function* () {
          const presence = yield* Presence;

          stashActivity(yield* Clock.currentTimeMillis);

          expect(yield* presence.helloActive).toEqual({ active: false });
        }),
      ),
    );

    it.effect("keeps a tab used shortly before the reload active, as long ago as it was", () =>
      withVisibility(() =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const now = yield* Clock.currentTimeMillis;

          noteLastInput(now - 120_000);
          stashActivity(now);

          expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 120 });
        }),
      ),
    );

    it.effect("counts use of the new page before it connected over what the reload carried", () =>
      withVisibility(() =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const now = yield* Clock.currentTimeMillis;

          // Idle before the reload. Its person came back and used the new page as it connected.
          noteLastInput(now - IDLE_AFTER_MS - 1);
          stashActivity(now);
          yield* presence.noteActivity;
          yield* TestClock.adjust(2_000);

          expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 2 });
          expect(presence.isRecentlyActive()).toBe(true);
          expect(takeStashedActivity(now + 2_000)).toBeNull();

          stashActivity(now + 2_000);

          expect(takeStashedActivity(now + 2_000)).toEqual({ lastInputAt: now });
        }),
      ),
    );

    it.effect("restores the last input of a tab reloaded while hidden", () =>
      withVisibility((setVisible) =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const now = yield* Clock.currentTimeMillis;

          noteLastInput(now - 1_000);
          stashActivity(now);
          setVisible(false);

          expect(yield* presence.helloActive).toEqual({ active: false });

          setVisible(true);

          expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 1 });
        }),
      ),
    );

    it.effect("counts a later load, such as a reload by hand, as opening the app", () =>
      withVisibility(() =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const now = yield* Clock.currentTimeMillis;

          noteLastInput(now - IDLE_AFTER_MS - 1);
          stashActivity(now - ACTIVITY_STASH_MS - 1);

          expect(yield* presence.helloActive).toEqual({ active: true, activeAgeSecs: 0 });
        }),
      ),
    );

    it.effect("leaves what it knows for the next automatic reload", () =>
      withVisibility(() =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const now = yield* Clock.currentTimeMillis;

          noteLastInput(now - IDLE_AFTER_MS - 1);
          stashActivity(now);
          yield* presence.helloActive;
          stashActivity(now);

          expect(takeStashedActivity(now)).toEqual({ lastInputAt: now - IDLE_AFTER_MS - 1 });

          yield* presence.noteActivity;
          stashActivity(now);

          expect(takeStashedActivity(now)).toEqual({ lastInputAt: now });
        }),
      ),
    );
  });

  it.effect("tells listeners when an idle tab is used again, once", () =>
    withVisibility(() =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        let calls = 0;

        const stop = presence.onActive(() => {
          calls += 1;
        });

        yield* presence.helloActive;
        expect(calls).toBe(1);
        yield* presence.noteActivity;
        expect(calls).toBe(1);
        yield* TestClock.adjust(IDLE_AFTER_MS + 1);
        yield* presence.noteActivity;
        expect(calls).toBe(2);
        stop();
        yield* TestClock.adjust(IDLE_AFTER_MS + 1);
        yield* presence.noteActivity;
        expect(calls).toBe(2);
      }),
    ),
  );

  it.effect("stops reporting a reconnect active once the buffered input was sent and aged", () =>
    withVisibility(() =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const run = yield* Effect.forkChild(presence.run);

        yield* presence.helloActive;
        yield* presence.noteActivity;
        // The heartbeat consumes the buffered input.
        yield* Effect.yieldNow;
        yield* TestClock.adjust(IDLE_AFTER_MS);
        expect((yield* presence.helloActive).active).toBe(true);
        yield* TestClock.adjust(1);
        expect((yield* presence.helloActive).active).toBe(false);
        yield* Fiber.interrupt(run);
      }),
    ),
  );
});

describe("idle tabs", () => {
  /**
   * Presence over a connection that records its frames. Its wall clock can jump ahead without
   * firing the heartbeat's timer, as when a laptop sleeps.
   */
  const withWire = <A, E>(
    body: (wire: {
      readonly frames: () => readonly ClientFrame[];
      /** What each `hello` reported, oldest first; `clear` empties it too. */
      readonly hellos: () => readonly HelloActivity[];
      readonly clear: () => void;
      readonly reconnect: Effect.Effect<void, never, Presence | SyncLink>;
      /** Reconnects with `during` starting after `hello` went out and before the greeting. */
      readonly reconnectDuring: (
        during: Effect.Effect<void, never, Presence>,
      ) => Effect.Effect<void, never, Presence | SyncLink>;
      readonly sleep: (ms: number) => void;
    }) => Effect.Effect<A, E, Presence | SyncLink | TestLifecycle>,
  ) =>
    Effect.gen(function* () {
      const base = yield* Clock.Clock;
      let slept = 0;
      const wall = () => base.currentTimeMillisUnsafe() + slept;

      const laptop: Clock.Clock = {
        currentTimeMillisUnsafe: wall,
        currentTimeMillis: Effect.sync(wall),
        currentTimeNanosUnsafe: () => BigInt(wall()) * 1_000_000n,
        currentTimeNanos: Effect.sync(() => BigInt(wall()) * 1_000_000n),
        monotonicTimeNanosUnsafe: () => base.monotonicTimeNanosUnsafe(),
        monotonicTimeNanos: base.monotonicTimeNanos,
        sleep: (duration) => base.sleep(duration),
      };

      const sent: ClientFrame[] = [];
      const hellos: HelloActivity[] = [];

      const sendIf = (produce: () => ClientFrame | null, onSent?: (frame: ClientFrame) => void) =>
        Effect.sync(() => {
          const frame = produce();

          if (frame === null) {
            return false;
          }

          sent.push(frame);
          onSent?.(frame);

          return true;
        });

      const connection: SyncConnection = {
        incoming: Stream.never,
        send: (frame) => Effect.asVoid(sendIf(() => frame)),
        sendIf,
      };

      const reconnect = Effect.gen(function* () {
        const presence = yield* Presence;
        const link = yield* SyncLink;

        yield* link.detach;
        const activity = yield* presence.helloActive;
        const { active } = activity;

        hellos.push(activity);
        sent.push({ t: "hello", v: 1, resume: null, topics: [], active });
        yield* link.attach(connection, (sender) => presence.greet(sender, active));
      });

      const reconnectDuring = (during: Effect.Effect<void, never, Presence>) =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const link = yield* SyncLink;
          const helloSent = yield* Deferred.make<void>();
          const greetNow = yield* Deferred.make<void>();

          yield* link.detach;

          // As in the engine, `hello` and the greeting go out under the link permit.
          const attaching = yield* Effect.forkChild(
            link.attach(connection, (sender) =>
              Effect.gen(function* () {
                const { active } = yield* presence.helloActive;

                sent.push({ t: "hello", v: 1, resume: null, topics: [], active });
                yield* Deferred.succeed(helloSent, undefined);
                yield* Deferred.await(greetNow);
                yield* presence.greet(sender, active);
              }),
            ),
          );

          yield* Deferred.await(helloSent);

          const racing = yield* Effect.forkChild(during);

          for (let turn = 0; turn < 10; turn += 1) {
            yield* Effect.yieldNow;
          }

          yield* Deferred.succeed(greetNow, undefined);
          yield* Fiber.join(attaching);
          yield* Fiber.join(racing);
        });

      return yield* body({
        frames: () => [...sent],
        hellos: () => [...hellos],
        clear: () => {
          sent.length = 0;
          hellos.length = 0;
        },
        reconnect,
        reconnectDuring,
        sleep: (ms) => {
          slept += ms;
        },
      }).pipe(
        Effect.provide(
          Presence.layer.pipe(
            Layer.provide(Layer.succeed(Clock.Clock, laptop)),
            Layer.provideMerge(Layer.mergeAll(SyncLink.layer, TestLifecycle.layer)),
          ),
        ),
      );
    });

  const settle = Effect.gen(function* () {
    for (let turn = 0; turn < 10; turn += 1) {
      yield* Effect.yieldNow;
    }
  });

  it.effect("holds back present after an idle hello until the person is back", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;
        yield* presence.enter(12);
        expect(serverPresentRooms(wire.frames())).toEqual([12]);

        wire.sleep(IDLE_AFTER_MS + 1);
        wire.clear();
        yield* wire.reconnect;
        expect(wire.frames()).toEqual([
          { t: "hello", v: 1, resume: null, topics: [], active: false },
        ]);
        expect(presence.isRecentlyActive()).toBe(false);

        wire.clear();
        yield* presence.noteActivity;
        expect(wire.frames()).toEqual([
          { t: "hb", active: true },
          { t: "present", room: 12 },
        ]);

        // Once announced, further input sends nothing of its own.
        wire.clear();
        yield* presence.noteActivity;
        expect(wire.frames()).toEqual([]);
      }),
    ),
  );

  it.effect("greets with present after an active hello", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;
        yield* presence.enter(12);
        wire.clear();
        yield* wire.reconnect;
        expect(wire.frames()).toEqual([
          { t: "hello", v: 1, resume: null, topics: [], active: true },
          { t: "present", room: 12 },
        ]);
      }),
    ),
  );

  it.effect("counts showing the tab as input and marks the lease active before present", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const lifecycle = yield* TestLifecycle;
        const run = yield* Effect.forkChild(presence.run);

        yield* settle;
        yield* wire.reconnect;
        yield* presence.enter(12);
        yield* lifecycle.fire("hidden");
        yield* settle;
        expect(serverPresentRooms(wire.frames())).toEqual([]);

        wire.sleep(IDLE_AFTER_MS + 1);
        expect(presence.isRecentlyActive()).toBe(false);
        let resumed = 0;

        const stop = presence.onActive(() => {
          resumed += 1;
        });

        wire.clear();
        yield* lifecycle.fire("visible");
        yield* settle;
        expect(presence.isRecentlyActive()).toBe(true);
        expect(resumed).toBe(1);
        expect(wire.frames()).toEqual([
          { t: "hb", active: true },
          { t: "present", room: 12 },
        ]);
        stop();
        yield* Fiber.interrupt(run);
      }),
    ),
  );

  it.effect("wakes a shown tab that idled without a reconnect, then reads the room it opens", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;
        yield* presence.enter(12);
        expect(serverPresentRooms(wire.frames())).toEqual([12]);

        // The window sat unattended; heartbeats told the server it went idle.
        wire.sleep(IDLE_AFTER_MS + 1);
        wire.clear();
        yield* presence.noteActivity;
        // Coming back is said at once, even with nothing held back.
        expect(wire.frames()).toEqual([{ t: "hb", active: true }]);

        wire.clear();
        yield* presence.enter(14);
        expect(wire.frames()).toEqual([{ t: "present", room: 14 }]);
      }),
    ),
  );

  it.effect(
    "holds back a room opened in an unattended tab until input, then hb before present",
    () =>
      withWire((wire) =>
        Effect.gen(function* () {
          const presence = yield* Presence;

          yield* wire.reconnect;
          wire.sleep(IDLE_AFTER_MS + 1);
          wire.clear();
          yield* presence.enter(14);
          expect(wire.frames()).toEqual([]);

          yield* presence.noteActivity;
          expect(wire.frames()).toEqual([
            { t: "hb", active: true },
            { t: "present", room: 14 },
          ]);
        }),
      ),
  );

  it.effect("flushes buffered input before present when a room opens", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;
        yield* presence.noteActivity;
        wire.clear();
        yield* presence.enter(12);
        expect(wire.frames()).toEqual([
          { t: "hb", active: true },
          { t: "present", room: 12 },
        ]);
      }),
    ),
  );

  it.effect("marks the lease active when shown on a screen with no room, then reads a room", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const lifecycle = yield* TestLifecycle;
        const run = yield* Effect.forkChild(presence.run);

        yield* settle;
        yield* wire.reconnect;
        yield* lifecycle.fire("hidden");
        yield* settle;
        wire.sleep(IDLE_AFTER_MS + 1);
        wire.clear();
        yield* lifecycle.fire("visible");
        yield* settle;
        expect(wire.frames()).toEqual([{ t: "hb", active: true }]);

        wire.clear();
        yield* presence.enter(12);
        expect(wire.frames()).toEqual([{ t: "present", room: 12 }]);
        yield* Fiber.interrupt(run);
      }),
    ),
  );

  it.effect("never greets with present after an idle hello, even with input racing it", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;
        yield* presence.enter(12);
        wire.sleep(IDLE_AFTER_MS + 1);
        wire.clear();
        yield* wire.reconnectDuring(presence.noteActivity);
        expect(wire.frames()).toEqual([
          { t: "hello", v: 1, resume: null, topics: [], active: false },
          { t: "hb", active: true },
          { t: "present", room: 12 },
        ]);
      }),
    ),
  );

  it.effect(
    "never greets with present after a hidden hello when the tab is shown mid-greeting",
    () =>
      withWire((wire) =>
        Effect.gen(function* () {
          const presence = yield* Presence;
          const lifecycle = yield* TestLifecycle;

          yield* wire.reconnect;
          yield* presence.enter(12);
          yield* presence.noteActivity;
          yield* lifecycle.fire("hidden");
          wire.clear();
          // Recent input, but hidden: the hello says idle. Then the person clicks into the tab.
          yield* wire.reconnectDuring(
            Effect.gen(function* () {
              yield* lifecycle.fire("visible");
              yield* presence.noteActivity;
            }),
          );
          expect(wire.frames()).toEqual([
            { t: "hello", v: 1, resume: null, topics: [], active: false },
            { t: "hb", active: true },
            { t: "present", room: 12 },
          ]);
        }),
      ),
  );

  it.effect("keeps presence running when an onActive listener throws", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        let reached = 0;

        presence.onActive(() => {
          throw new Error("listener failed");
        });
        presence.onActive(() => {
          reached += 1;
        });
        yield* wire.reconnect;
        wire.clear();
        wire.sleep(IDLE_AFTER_MS + 1);
        yield* presence.noteActivity;
        expect(reached).toBe(2);
        expect(wire.frames()).toEqual([{ t: "hb", active: true }]);
      }),
    ),
  );

  it.effect("sends input from before the machine slept as idle", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;

        yield* wire.reconnect;

        const run = yield* Effect.forkChild(presence.run);

        const heartbeats = () =>
          wire.frames().flatMap((frame) => (frame.t === "hb" ? [frame.active] : []));

        yield* settle;
        yield* presence.noteActivity;
        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([true]);

        yield* presence.noteActivity;
        wire.sleep(IDLE_AFTER_MS + 1);
        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([true, false]);
        yield* Fiber.interrupt(run);
      }),
    ),
  );

  it.effect("reports input from while disconnected in hello once, keeping its age", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const link = yield* SyncLink;

        yield* wire.reconnect;

        const run = yield* Effect.forkChild(presence.run);

        const heartbeats = () =>
          wire.frames().flatMap((frame) => (frame.t === "hb" ? [frame.active] : []));

        yield* settle;
        // The socket drops; the person keeps typing, then the laptop sleeps nine minutes.
        yield* link.detach;
        yield* presence.noteActivity;
        wire.sleep(9 * 60_000);
        wire.clear();
        yield* wire.reconnect;
        expect(wire.hellos()).toEqual([{ active: true, activeAgeSecs: 540 }]);

        // The hello carried that input: the next heartbeat must not make it new again.
        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([false]);

        // Input after the reconnect is news.
        yield* presence.noteActivity;
        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([false, true]);
        yield* Fiber.interrupt(run);
      }),
    ),
  );

  it.effect("keeps a tab that reconnected hidden idle at its next heartbeat", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const lifecycle = yield* TestLifecycle;

        yield* wire.reconnect;

        const run = yield* Effect.forkChild(presence.run);

        const heartbeats = () =>
          wire.frames().flatMap((frame) => (frame.t === "hb" ? [frame.active] : []));

        yield* settle;
        yield* presence.noteActivity;
        yield* lifecycle.fire("hidden");
        yield* settle;
        wire.clear();
        yield* wire.reconnect;
        expect(wire.hellos()).toEqual([{ active: false }]);

        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([false]);
        yield* Fiber.interrupt(run);
      }),
    ),
  );

  it.effect("never sends an active heartbeat from a hidden tab", () =>
    withWire((wire) =>
      Effect.gen(function* () {
        const presence = yield* Presence;
        const lifecycle = yield* TestLifecycle;

        yield* wire.reconnect;

        const run = yield* Effect.forkChild(presence.run);

        const heartbeats = () =>
          wire.frames().flatMap((frame) => (frame.t === "hb" ? [frame.active] : []));

        yield* settle;
        // Input just before the tab was hidden, still within IDLE_AFTER at the heartbeat.
        yield* presence.noteActivity;
        yield* lifecycle.fire("hidden");
        yield* settle;
        wire.clear();
        yield* TestClock.adjust(HEARTBEAT_MS);
        expect(heartbeats()).toEqual([false]);

        // Shown again: that is input, said at once.
        yield* lifecycle.fire("visible");
        yield* settle;
        expect(heartbeats()).toEqual([false, true]);
        yield* Fiber.interrupt(run);
      }),
    ),
  );
});
