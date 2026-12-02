import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Queue } from "effect";
import { FakeApi } from "../api/testing.ts";
import { membershipFixture, threadFixture } from "../features/threads/test-fixtures.ts";
import { threadDetailFixture } from "../features/work/test-fixtures.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import type { ThreadMembership } from "../gen/ThreadMembership.ts";
import type { SyncEvent } from "../store/model.ts";
import { mutations, store } from "../store/store.ts";
import { list, markRead } from "./thread-actions.ts";
import { beginThreadLoad, loadThreadHeader } from "./thread-loads.ts";
import { reconcileMembership, unreadsToReconcile } from "./thread-membership-sync.ts";

const THREAD = 70;

const ROOM = 4;

const NOW = Date.UTC(2026, 9, 6, 11);

const unread: SyncEvent = {
  seq: 1,
  topic: "user",
  type: "thread.unread",
  data: { threadId: THREAD, roomId: ROOM, refreshOnly: false },
};

const member = (extra: Partial<ThreadMembership> = {}) =>
  membershipFixture(THREAD, {
    involvement: "everything",
    unreadAt: "2026-10-06T10:59:00.000Z",
    joinedAt: "2026-10-06T10:00:00.000Z",
    ...extra,
  });

const detail = (membership: ThreadMembership | null) => ({
  ...threadDetailFixture(THREAD, null, null),
  membership,
});

const held = () => store.getState().threadMemberships[THREAD];

/**
 * `GET /threads/70` answers each request with the next membership the test offers. `asked`
 * resolves once per request, so the test can act while one is on its way.
 */
const serverMemberships = Effect.gen(function* () {
  const fake = yield* FakeApi;
  const answers = yield* Queue.unbounded<ThreadMembership | null>();
  const asked = yield* Queue.unbounded<void>();

  yield* fake.route(`GET /threads/${THREAD}`, () =>
    Queue.offer(asked, undefined).pipe(
      Effect.andThen(Queue.take(answers)),
      Effect.map((membership) => detail(membership)),
    ),
  );

  const requests = Effect.map(fake.requests, (all) =>
    all.filter((request) => request.method === "GET" && request.path === `/threads/${THREAD}`),
  );

  return {
    answer: (membership: ThreadMembership | null) => Queue.offer(answers, membership),
    asked: Queue.take(asked),
    requests,
  };
});

/** As the engine does: the batch lands, then each unplaced unread is asked about. */
const receive = (events: readonly SyncEvent[]) =>
  Effect.gen(function* () {
    const before = store.getState();

    mutations.applyEvents(events, NOW);

    return yield* Effect.forkChild(
      Effect.forEach(unreadsToReconcile(before, store.getState(), events), reconcileMembership, {
        discard: true,
      }),
    );
  });

describe("thread.unread the store can't place", () => {
  afterEach(() => mutations.reset());

  it("is asked about only when the membership is unknown or null, and not removed", () => {
    const before = store.getState();

    expect(unreadsToReconcile(before, before, [unread])).toEqual([THREAD]);
    expect(
      unreadsToReconcile(before, before, [
        { ...unread, data: { ...unread.data, refreshOnly: true } },
      ]),
    ).toEqual([]);

    mutations.setThreadMembership(THREAD, member());
    expect(unreadsToReconcile(store.getState(), store.getState(), [unread])).toEqual([]);

    mutations.setThreadMembership(THREAD, null);
    expect(unreadsToReconcile(store.getState(), store.getState(), [unread])).toEqual([THREAD]);

    mutations.applyEvents(
      [
        {
          seq: 2,
          topic: "room:4",
          type: "thread.removed",
          data: { threadId: THREAD, roomId: ROOM },
        },
      ],
      NOW,
    );
    expect(unreadsToReconcile(before, store.getState(), [unread])).toEqual([]);
  });

  it.effect("keeps a left thread left when the unread was sent before the leave", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;

      mutations.setThreadMembership(THREAD, null);
      const check = yield* receive([unread]);

      yield* server.asked;
      // Nothing shows while the server is asked: the leave isn't undone, even for a moment.
      expect(held()).toBeNull();

      yield* server.answer(null);
      yield* Fiber.join(check);

      expect(held()).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("takes the membership back after a rejoin in another tab", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;

      mutations.setThreadMembership(THREAD, null);
      const check = yield* receive([unread]);

      yield* server.asked;
      yield* server.answer(member());
      yield* Fiber.join(check);

      expect(held()).toEqual(member());
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("shows a never-loaded thread unread at once, then takes the server's involvement", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;
      const check = yield* receive([unread]);

      yield* server.asked;
      expect(held()?.unreadAt).toBe("2026-10-06T11:00:00.000Z");
      expect(held()?.involvement).toBe("mentions");

      yield* server.answer(member({ involvement: "everything" }));
      yield* Fiber.join(check);

      expect(held()?.involvement).toBe("everything");
      expect(held()?.joinedAt).toBe("2026-10-06T10:00:00.000Z");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("doesn't undo a leave here while the answer was on its way", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;
      const check = yield* receive([unread]);

      yield* server.asked;
      // The leave's reply lands: the server has dropped the membership.
      mutations.setThreadMembership(THREAD, null);
      yield* server.answer(member());
      // The stale answer is dropped and the server asked again, which knows of the leave.
      yield* server.asked;
      yield* server.answer(null);
      yield* Fiber.join(check);

      expect(held()).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("doesn't bring back an unread mark read here while the answer was on its way", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;
      const check = yield* receive([unread]);

      yield* server.asked;
      // Marked read at once; its request (unanswered here) could still be behind a new GET.
      yield* markRead(THREAD);
      expect(held()?.unreadAt).toBeNull();

      yield* server.answer(member());
      yield* Fiber.join(check);

      expect(held()?.unreadAt).toBeNull();
      expect(yield* server.requests).toHaveLength(1);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("doesn't bring back a thread removed while the answer was on its way", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;
      const check = yield* receive([unread]);

      yield* server.asked;
      mutations.applyEvents(
        [
          {
            seq: 2,
            topic: "user",
            type: "thread.removed",
            data: { threadId: THREAD, roomId: ROOM },
          },
        ],
        NOW,
      );
      yield* server.answer(member());
      yield* Fiber.join(check);

      expect(THREAD in store.getState().threadMemberships).toBe(false);
      expect(store.getState().removedThreads[THREAD]).toBeDefined();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "asks again when a newer unread lands on a left thread while the answer is on its way",
    () =>
      Effect.gen(function* () {
        const server = yield* serverMemberships;

        mutations.setThreadMembership(THREAD, null);
        // An unread sent before the leave: the server still says "not a member" when asked.
        const check = yield* receive([unread]);

        yield* server.asked;
        // A rejoin in another tab, then a new reply there. The held `null` stays until asked.
        yield* receive([{ ...unread, seq: 2 }]);
        expect(held()).toBeNull();

        yield* server.answer(null);
        yield* server.asked;
        yield* server.answer(member({ unreadAt: "2026-10-06T11:00:00.000Z" }));
        yield* Fiber.join(check);

        expect(held()).toEqual(member({ unreadAt: "2026-10-06T11:00:00.000Z" }));
        expect(yield* server.requests).toHaveLength(2);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("asks again when a newer unread overtook the answer", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;
      const check = yield* receive([unread]);

      yield* server.asked;
      // Another reply: the held membership exists now, so this one isn't asked about itself.
      yield* receive([{ ...unread, seq: 2 }]);
      yield* server.answer(member());
      yield* server.asked;
      yield* server.answer(member({ unreadAt: "2026-10-06T11:00:00.000Z" }));
      yield* Fiber.join(check);

      expect(held()).toEqual(member({ unreadAt: "2026-10-06T11:00:00.000Z" }));
      expect(yield* server.requests).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

const threadRead: SyncEvent = {
  seq: 3,
  topic: "user",
  type: "thread.read",
  data: { threadId: THREAD, roomId: ROOM },
};

describe("a list or detail asked for before a thread.read", () => {
  afterEach(() => mutations.reset());

  it.effect("keeps the Threads pane's list from bringing back the unread mark", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const asked = yield* Deferred.make<void>();
      const answer = yield* Deferred.make<void>();

      const page: ThreadList = {
        threads: [{ thread: threadFixture(THREAD, { roomId: ROOM }), membership: member() }],
        users: [],
      };

      yield* fake.route(`GET /rooms/${ROOM}/threads`, () =>
        Deferred.succeed(asked, undefined).pipe(
          Effect.andThen(Deferred.await(answer)),
          Effect.as(page),
        ),
      );

      mutations.setThreadMembership(THREAD, member());
      const loading = yield* Effect.forkChild(list(ROOM, "active"));

      yield* Deferred.await(asked);
      // Read in another tab while the list, which still has it unread, is on its way.
      mutations.applyEvents([threadRead], NOW);
      yield* Deferred.succeed(answer, undefined);
      yield* Fiber.join(loading);

      const state = store.getState();

      expect(held()).toEqual(member({ unreadAt: null }));
      expect(state.roomThreads[ROOM]).toEqual({ filter: "active", ids: [THREAD], status: "ready" });
      expect(state.threads[THREAD]?.name).toBe(`Thread ${THREAD}`);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keeps a thread's detail from bringing back the unread mark", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;

      mutations.setThreadMembership(THREAD, member());

      const loading = yield* Effect.forkChild(
        loadThreadHeader(THREAD, beginThreadLoad(THREAD, null)),
      );

      yield* server.asked;
      mutations.applyEvents([threadRead], NOW);
      yield* server.answer(member());
      yield* Fiber.join(loading);

      const state = store.getState();

      expect(held()).toEqual(member({ unreadAt: null }));
      expect(state.threadPanes[THREAD]?.status).toBe("ready");
      expect(state.threads[THREAD]).toBeDefined();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("installs the detail's membership when nothing changed while it was on its way", () =>
    Effect.gen(function* () {
      const server = yield* serverMemberships;

      mutations.setThreadMembership(THREAD, null);

      const loading = yield* Effect.forkChild(
        loadThreadHeader(THREAD, beginThreadLoad(THREAD, null)),
      );

      yield* server.asked;
      yield* server.answer(member());
      yield* Fiber.join(loading);

      expect(held()).toEqual(member());
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
