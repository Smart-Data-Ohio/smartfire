import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber } from "effect";
import { FakeApi } from "../api/testing.ts";
import { membershipFixture, threadFixture } from "../features/threads/test-fixtures.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import { captureThreadRead } from "../store/membership-changes.ts";
import type { SyncEvent } from "../store/model.ts";
import { applyEvents } from "../store/reducers.ts";
import { initialState, type State } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { mergeThreadSummaries, prefetchMemberships } from "./thread-prefetch.ts";

/** The list landing on `state` with nothing in between since it was asked for. */
const merge = (state: State, list: ThreadList) =>
  mergeThreadSummaries(
    state,
    list,
    state.removalCount,
    captureThreadRead(state),
    state.threadMemberships,
  );

describe("mergeThreadSummaries", () => {
  const list: ThreadList = {
    threads: [
      {
        thread: threadFixture(1),
        membership: membershipFixture(1, { unreadAt: "2026-10-06T09:00:00.000Z" }),
      },
      { thread: threadFixture(2), membership: null },
    ],
    users: [],
    nextCursor: null,
  };

  it("adds unknown threads and memberships, null meaning not a member", () => {
    const next = merge(initialState, list);

    expect(Object.keys(next.threads)).toEqual(["1", "2"]);
    expect(next.threadMemberships[1]?.unreadAt).toBe("2026-10-06T09:00:00.000Z");
    expect(next.threadMemberships[2]).toBeNull();
    expect(next.roomThreads).toBe(initialState.roomThreads);
  });

  it("keeps what the store already holds, which is fresher", () => {
    const held: State = {
      ...initialState,
      threads: { 1: threadFixture(1, { name: "Renamed" }) },
      threadMemberships: { 1: membershipFixture(1, { involvement: "everything" }) },
    };

    const next = merge(held, list);

    expect(next.threads[1]?.name).toBe("Renamed");
    expect(next.threadMemberships[1]?.involvement).toBe("everything");
    expect(next.threadMemberships[2]).toBeNull();
  });

  it("returns the same state when there's nothing new", () => {
    const once = merge(initialState, list);

    expect(merge(once, list)).toBe(once);
  });

  it("keeps the membership a live thread.unread made before the list landed", () => {
    const unread = applyEvents(
      initialState,
      [
        {
          seq: 1,
          topic: "user",
          type: "thread.unread",
          data: { threadId: 2, roomId: threadFixture(2).roomId, refreshOnly: false },
        },
      ],
      Date.UTC(2026, 9, 6, 11),
    );

    const next = merge(unread, list);

    expect(next.threadMemberships[2]?.unreadAt).toBe("2026-10-06T11:00:00.000Z");
  });

  it("leaves out a thread removed after the list was asked for, and its membership", () => {
    const read = captureThreadRead(initialState);

    const removed = applyEvents(
      initialState,
      [
        {
          seq: 1,
          topic: "room:4",
          type: "thread.removed",
          data: { threadId: 1, roomId: 4 },
        },
      ],
      Date.UTC(2026, 9, 6, 11),
    );

    const next = mergeThreadSummaries(
      removed,
      list,
      read.since,
      read,
      initialState.threadMemberships,
    );

    expect(next.threads[1]).toBeUndefined();
    expect(1 in next.threadMemberships).toBe(false);
    expect(next.threads[2]).toBeDefined();
  });

  it("doesn't bring back an unread mark a thread.read cleared after the list was asked for", () => {
    const asked = captureThreadRead(initialState);

    const read = applyEvents(
      initialState,
      [
        {
          seq: 1,
          topic: "user",
          type: "thread.read",
          data: { threadId: 1, roomId: 4 },
        },
      ],
      Date.UTC(2026, 9, 6, 11),
    );

    const next = mergeThreadSummaries(
      read,
      list,
      asked.since,
      asked,
      initialState.threadMemberships,
    );

    expect(next.threadMemberships[1]?.unreadAt ?? null).toBeNull();
    expect(next.threadMemberships[2]).toBeNull();
  });
});

describe("prefetchMemberships", () => {
  afterEach(() => mutations.reset());

  const list: ThreadList = {
    threads: [
      {
        thread: threadFixture(1),
        membership: membershipFixture(1, { unreadAt: "2026-10-06T09:00:00.000Z" }),
      },
    ],
    users: [],
    nextCursor: null,
  };

  /** Starts the prefetch, applies `events` while its request is on its way, then answers. */
  const prefetchAround = (events: readonly SyncEvent[]) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const asked = yield* Deferred.make<void>();
      const answer = yield* Deferred.make<void>();

      yield* fake.route("GET /rooms/4/threads", () =>
        Deferred.succeed(asked, undefined).pipe(
          Effect.andThen(Deferred.await(answer)),
          Effect.as(list),
        ),
      );

      const prefetch = yield* Effect.forkChild(prefetchMemberships(4));

      yield* Deferred.await(asked);
      mutations.applyEvents(events, Date.UTC(2026, 9, 6, 11));
      yield* Deferred.succeed(answer, undefined);
      yield* Fiber.join(prefetch);
    });

  it.effect("doesn't resurrect a thread removed while the list was on its way", () =>
    Effect.gen(function* () {
      yield* prefetchAround([
        { seq: 1, topic: "room:4", type: "thread.removed", data: { threadId: 1, roomId: 4 } },
      ]);

      expect(store.getState().threads[1]).toBeUndefined();
      expect(1 in store.getState().threadMemberships).toBe(false);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("doesn't re-add an unread mark a thread.read cleared while it was on its way", () =>
    Effect.gen(function* () {
      yield* prefetchAround([
        { seq: 1, topic: "user", type: "thread.read", data: { threadId: 1, roomId: 4 } },
      ]);

      expect(store.getState().threads[1]).toBeDefined();
      expect(store.getState().threadMemberships[1]?.unreadAt ?? null).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("merges the memberships when nothing changed meanwhile", () =>
    Effect.gen(function* () {
      yield* prefetchAround([]);

      expect(store.getState().threadMemberships[1]?.unreadAt).toBe("2026-10-06T09:00:00.000Z");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("reads every page of the room's active threads", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.route("GET /rooms/4/threads", (request) =>
        Effect.succeed(
          request.query?.before === "c1"
            ? {
                threads: [{ thread: threadFixture(2), membership: membershipFixture(2) }],
                users: [],
                nextCursor: null,
              }
            : { ...list, nextCursor: "c1" },
        ),
      );
      yield* prefetchMemberships(4);

      expect(Object.keys(store.getState().threadMemberships)).toEqual(["1", "2"]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
