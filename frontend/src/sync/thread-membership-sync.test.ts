import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Queue } from "effect";
import { NotFound, ServerError } from "../api/errors.ts";
import { FakeApi } from "../api/testing.ts";
import { membershipFixture, threadFixture } from "../features/threads/test-fixtures.ts";
import { threadDetailFixture } from "../features/work/test-fixtures.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import type { ThreadMembership } from "../gen/ThreadMembership.ts";
import { defaultBoardQuery } from "../store/boards.ts";
import type { SyncEvent } from "../store/model.ts";
import { mutations, store } from "../store/store.ts";
import { captureWorkRead } from "../store/work.ts";
import { BOARD, boardListing, boardThread } from "../test/board-fixtures.ts";
import { list, markRead } from "./thread-actions.ts";
import { beginThreadLoad, loadThreadHeader } from "./thread-loads.ts";
import { reconcileMembership, unreadsToReconcile } from "./thread-membership-sync.ts";
import { prefetchMemberships } from "./thread-prefetch.ts";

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
        nextCursor: null,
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
      expect(state.roomThreads[ROOM]).toEqual({
        filter: "active",
        ids: [THREAD],
        status: "ready",
        pages: 1,
        nextCursor: null,
        more: "idle",
      });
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

/**
 * Holds each `GET /threads/70` and `GET /rooms/4/threads` until the test answers it with a
 * membership, so replies can land in any order. `next*` waits for the next request (it has been
 * sent) and resolves to what answers it.
 */
const heldReplies = Effect.gen(function* () {
  const fake = yield* FakeApi;
  const details = yield* Queue.unbounded<Deferred.Deferred<ThreadMembership | null>>();

  const lists = yield* Queue.unbounded<{
    readonly filter: string | undefined;
    readonly answer: Deferred.Deferred<ThreadMembership | null>;
  }>();

  yield* fake.route(`GET /threads/${THREAD}`, () =>
    Effect.gen(function* () {
      const answer = yield* Deferred.make<ThreadMembership | null>();

      yield* Queue.offer(details, answer);

      return detail(yield* Deferred.await(answer));
    }),
  );

  yield* fake.route(`GET /rooms/${ROOM}/threads`, (request) =>
    Effect.gen(function* () {
      const answer = yield* Deferred.make<ThreadMembership | null>();
      yield* Queue.offer(lists, { filter: request.query?.state, answer });

      const page: ThreadList = {
        threads: [
          {
            thread: threadFixture(THREAD, { roomId: ROOM }),
            membership: yield* Deferred.await(answer),
          },
        ],
        users: [],
        nextCursor: null,
      };

      return page;
    }),
  );

  const requests = Effect.map(fake.requests, (all) =>
    all.filter(
      (request) =>
        request.method === "GET" &&
        (request.path === `/threads/${THREAD}` || request.path === `/rooms/${ROOM}/threads`),
    ),
  );

  return { nextDetail: Queue.take(details), nextList: Queue.take(lists), requests };
});

/** Opens the thread's pane: its header is asked for as a fresh load. */
const openPane = () => Effect.forkChild(loadThreadHeader(THREAD, beginThreadLoad(THREAD, null)));

const answerWith = (
  answer: Deferred.Deferred<ThreadMembership | null>,
  membership: ThreadMembership | null,
) => Deferred.succeed(answer, membership);

const following = member({ involvement: "everything", unreadAt: null });

const mentioned = member({ involvement: "mentions", unreadAt: null });

describe("overlapping replies, nothing changed here between them", () => {
  afterEach(() => mutations.reset());

  it.effect.each(["list first", "detail first"])(
    "keep a newer detail's membership over an older room list landing %s",
    (order) =>
      Effect.gen(function* () {
        const server = yield* heldReplies;
        const listing = yield* Effect.forkChild(list(ROOM, "active"));
        const older = yield* server.nextList;
        const loading = yield* openPane();
        const newer = yield* server.nextDetail;

        if (order === "list first") {
          yield* answerWith(older.answer, mentioned);
          yield* Fiber.join(listing);
          yield* answerWith(newer, following);
          yield* Fiber.join(loading);
        } else {
          yield* answerWith(newer, following);
          yield* Fiber.join(loading);
          yield* answerWith(older.answer, mentioned);
          yield* Fiber.join(listing);
        }

        expect(held()).toEqual(following);
        expect(store.getState().threadPanes[THREAD]?.status).toBe("ready");
        expect(store.getState().roomThreads[ROOM]?.ids).toEqual([THREAD]);
        expect(yield* server.requests).toHaveLength(2);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep the current tab's membership over a stale tab's landing first", () =>
    Effect.gen(function* () {
      const server = yield* heldReplies;
      const active = yield* Effect.forkChild(list(ROOM, "active"));
      const stale = yield* server.nextList;
      const all = yield* Effect.forkChild(list(ROOM, "all"));
      const current = yield* server.nextList;

      expect([stale.filter, current.filter]).toEqual(["active", "all"]);

      yield* answerWith(stale.answer, mentioned);
      yield* Fiber.join(active);
      yield* answerWith(current.answer, following);
      yield* Fiber.join(all);

      expect(held()).toEqual(following);
      expect(store.getState().roomThreads[ROOM]).toEqual({
        filter: "all",
        ids: [THREAD],
        status: "ready",
        pages: 1,
        nextCursor: null,
        more: "idle",
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect.each(["prefetch first", "detail first"])(
    "keep a newer detail's membership over an older room prefetch landing %s",
    (order) =>
      Effect.gen(function* () {
        const server = yield* heldReplies;
        const prefetch = yield* Effect.forkChild(prefetchMemberships(ROOM));
        const older = yield* server.nextList;
        const loading = yield* openPane();
        const newer = yield* server.nextDetail;

        if (order === "prefetch first") {
          yield* answerWith(older.answer, mentioned);
          yield* Fiber.join(prefetch);
          expect(held()).toEqual(mentioned);
          yield* answerWith(newer, following);
          yield* Fiber.join(loading);
        } else {
          yield* answerWith(newer, following);
          yield* Fiber.join(loading);
          yield* answerWith(older.answer, mentioned);
          yield* Fiber.join(prefetch);
        }

        expect(held()).toEqual(following);
        expect(yield* server.requests).toHaveLength(2);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  // The prefetch fills in only what the store didn't hold when it was asked for; a detail asked
  // for earlier that lands first doesn't count as held, or the arrival order would decide.
  it.effect.each(["prefetch first", "detail first"])(
    "take a newer room prefetch's membership over an older detail landing %s",
    (order) =>
      Effect.gen(function* () {
        const server = yield* heldReplies;
        const loading = yield* openPane();
        const older = yield* server.nextDetail;
        const prefetch = yield* Effect.forkChild(prefetchMemberships(ROOM));
        const newer = yield* server.nextList;

        if (order === "prefetch first") {
          yield* answerWith(newer.answer, following);
          yield* Fiber.join(prefetch);
          yield* answerWith(older, mentioned);
          yield* Fiber.join(loading);
        } else {
          yield* answerWith(older, mentioned);
          yield* Fiber.join(loading);
          expect(held()).toEqual(mentioned);
          yield* answerWith(newer.answer, following);
          yield* Fiber.join(prefetch);
        }

        expect(held()).toEqual(following);
        expect(store.getState().threadPanes[THREAD]?.status).toBe("ready");
        expect(yield* server.requests).toHaveLength(2);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("don't make a membership check ask again when the pane's detail lands first", () =>
    Effect.gen(function* () {
      const server = yield* heldReplies;
      const check = yield* receive([unread]);
      const asked = yield* server.nextDetail;
      const loading = yield* openPane();
      const newer = yield* server.nextDetail;
      const unreadFollowing = member({ unreadAt: "2026-10-06T11:00:00.000Z" });

      yield* answerWith(newer, unreadFollowing);
      yield* Fiber.join(loading);
      yield* answerWith(asked, member({ involvement: "mentions" }));
      yield* Fiber.join(check);

      expect(held()).toEqual(unreadFollowing);
      expect(yield* server.requests).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("let a newer detail replace the null a membership check installed first", () =>
    Effect.gen(function* () {
      const server = yield* heldReplies;

      mutations.setThreadMembership(THREAD, null);
      const check = yield* receive([unread]);
      const asked = yield* server.nextDetail;
      const loading = yield* openPane();
      const newer = yield* server.nextDetail;

      yield* answerWith(asked, null);
      yield* Fiber.join(check);
      expect(held()).toBeNull();

      yield* answerWith(newer, following);
      yield* Fiber.join(loading);

      expect(held()).toEqual(following);
      expect(yield* server.requests).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("a thread.read during the first load of a thread's detail", () => {
  afterEach(() => mutations.reset());

  it.effect("asks for the membership again instead of leaving it unknown", () =>
    Effect.gen(function* () {
      const server = yield* heldReplies;
      const loading = yield* openPane();
      const first = yield* server.nextDetail;

      mutations.applyEvents([threadRead], NOW);
      yield* answerWith(first, member());

      const again = yield* server.nextDetail;

      expect(store.getState().threadPanes[THREAD]?.status).toBe("ready");
      expect(THREAD in store.getState().threadMemberships).toBe(false);

      yield* answerWith(again, member({ unreadAt: null }));
      yield* Fiber.join(loading);

      expect(held()).toEqual(member({ unreadAt: null }));
      expect(yield* server.requests).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect.each(["a server error", "a 404"])(
    "leaves the pane ready and the membership unknown when asking again meets %s",
    (failure) =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const server = yield* heldReplies;
        const loading = yield* openPane();
        const first = yield* server.nextDetail;

        yield* fake.route(`GET /threads/${THREAD}`, () =>
          failure === "a 404"
            ? Effect.fail(new NotFound({ message: "Not found" }))
            : Effect.fail(new ServerError({ status: 503, message: "Unavailable" })),
        );
        mutations.applyEvents([threadRead], NOW);
        yield* answerWith(first, member());
        yield* Fiber.join(loading);

        expect(store.getState().threadPanes[THREAD]?.status).toBe("ready");
        expect(THREAD in store.getState().threadMemberships).toBe(false);
        expect(yield* server.requests).toHaveLength(2);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("stops at a not-a-member answer", () =>
    Effect.gen(function* () {
      const server = yield* heldReplies;
      const loading = yield* openPane();
      const first = yield* server.nextDetail;

      mutations.applyEvents([threadRead], NOW);
      yield* answerWith(first, member());
      yield* answerWith(yield* server.nextDetail, null);
      yield* Fiber.join(loading);

      expect(held()).toBeNull();
      expect(yield* server.requests).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("losing access to a private thread", () => {
  afterEach(() => mutations.reset());

  it("forgets its membership and which reply installed it", () => {
    const read = captureWorkRead(store.getState());

    mutations.loadThreadDetail(detail(member()), read.since, read);
    expect(store.getState().membershipReadAt[THREAD]).toBe(read.at);

    mutations.applyEvents(
      [{ seq: 4, topic: "user", type: "thread.removed", data: { threadId: THREAD, roomId: ROOM } }],
      NOW,
    );

    const state = store.getState();

    expect(THREAD in state.threadMemberships).toBe(false);
    expect(THREAD in state.membershipReadAt).toBe(false);
    expect(state.membershipChanges[THREAD]).toBeGreaterThan(read.mark);
  });
});

describe("replies installed without a pane", () => {
  afterEach(() => mutations.reset());

  it("keep a thread.read that landed while a regained thread's detail was on its way", () => {
    mutations.setThreadMembership(THREAD, member());
    const read = captureWorkRead(store.getState());

    mutations.applyEvents([threadRead], NOW);
    mutations.regainedThread(detail(member()), read);

    expect(held()).toEqual(member({ unreadAt: null }));
    expect(store.getState().threads[THREAD]).toBeDefined();
    expect(store.getState().threadPanes[THREAD]).toBeUndefined();
  });

  it.each(["a thread.read landed", "a newer detail landed"])(
    "keep the store's membership when %s while a board listing was on its way",
    (overtaken) => {
      const post = boardThread(THREAD);

      mutations.setThreadMembership(THREAD, member());
      mutations.setBoardLoading(BOARD, defaultBoardQuery);
      const generation = store.getState().boards[BOARD]?.generation ?? -1;
      const read = captureWorkRead(store.getState());

      if (overtaken === "a thread.read landed") {
        mutations.applyEvents([threadRead], NOW);
      } else {
        const newer = captureWorkRead(store.getState());

        mutations.loadThreadDetail(
          { ...detail(member({ unreadAt: null })), thread: post },
          newer.since,
          newer,
        );
      }

      mutations.loadBoardListing(
        { ...boardListing([post]), posts: [{ thread: post, membership: member() }] },
        generation,
        read,
      );

      expect(held()).toEqual(member({ unreadAt: null }));
      expect(store.getState().boards[BOARD]?.status).toBe("ready");
    },
  );
});
