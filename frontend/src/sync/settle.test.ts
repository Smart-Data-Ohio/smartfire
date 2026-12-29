import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer } from "effect";
import { NotFound } from "../api/errors.ts";
import type { Json } from "../api/json.ts";
import { FakeApi, pageFixture } from "../api/testing.ts";
import { threadDetailFixture } from "../features/threads/test-fixtures.ts";
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import { mutations, store } from "../store/store.ts";
import { MAX_REMOVED_THREADS, THREAD_DELETED } from "../store/threads.ts";

const THREAD_ROOM = 900;

function detailFixture() {
  const detail = threadDetailFixture(1);
  detail.thread.roomId = THREAD_ROOM;
  detail.thread.parentMessageId = null;
  detail.thread.replyCount = 0;

  return detail;
}

import { SyncLink } from "./link.ts";
import { MAX_SETTLE_ATTEMPTS, UNAVAILABLE } from "./settle.ts";
import * as threads from "./thread-actions.ts";
import { Topics } from "./topics.ts";

const apiLayer = Topics.layer.pipe(
  Layer.provideMerge(Layer.mergeAll(SyncLink.layer, FakeApi.layerClient)),
);

afterEach(() => mutations.reset());

let seq = 0;

/** Removes `threadIds` (by default, more unrelated threads than the store remembers). */
function remove(
  threadIds: readonly number[] = Array.from(
    { length: MAX_REMOVED_THREADS + 1 },
    (_, index) => 20_000 + seq + index,
  ),
) {
  mutations.applyEvents(
    threadIds.map((threadId) => {
      seq += 1;

      return {
        seq,
        topic: `room:${THREAD_ROOM}`,
        type: "thread.removed" as const,
        data: { threadId, roomId: THREAD_ROOM },
      };
    }),
    0,
  );
}

const listing = (): ThreadList => ({
  threads: [{ thread: detailFixture().thread, membership: null }],
  users: [],
  nextCursor: null,
});

/**
 * Routes `key`: the first request waits until the test answers it, and `during` runs while each
 * request is in flight. Later requests answer `reply` at once.
 */
const slowFirst = <A extends Json>(
  key: string,
  reply: () => A,
  during: (call: number) => void = () => {},
) =>
  Effect.gen(function* () {
    const fake = yield* FakeApi;
    const first = yield* Deferred.make<A>();
    const entered = yield* Deferred.make<void>();
    let calls = 0;

    yield* fake.route(key, () => {
      calls += 1;
      during(calls);

      return calls === 1
        ? Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(first))
        : Effect.succeed(reply());
    });

    return { first, entered, calls: () => calls };
  });

describe("replies that can't tell whether a thread was removed", () => {
  it.effect("still loads a thread pane after 501 unrelated removals while its detail was out", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /threads/1/messages", pageFixture([]));
      const detail = yield* slowFirst<ThreadDetail>("GET /threads/1", () => detailFixture());

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(detail.entered);
      remove();
      yield* Deferred.succeed(detail.first, detailFixture());
      yield* Fiber.join(load);

      expect(store.getState().threadPanes[1]?.status).toBe("ready");
      expect(store.getState().threads[1]?.name).toBe("Thread 1");
      expect(detail.calls()).toBe(2);
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("installs the pane's header as it lands, before removals during the replies", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const entered = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();
      let details = 0;

      yield* fake.route("GET /threads/1", () => {
        details += 1;

        return Effect.succeed(detailFixture());
      });
      yield* fake.route("GET /threads/1/messages", () =>
        Effect.andThen(
          Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
          Effect.succeed(pageFixture([])),
        ),
      );

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(entered);

      // The header answers while the replies are still out.
      for (let turn = 0; turn < 50; turn += 1) {
        yield* Effect.yieldNow;
      }

      remove();
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(load);

      expect(store.getState().threadPanes[1]?.status).toBe("ready");
      expect(store.getState().threads[1]?.name).toBe("Thread 1");
      expect(details).toBe(1);
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("keeps a 404 on asking again retryable: it may be lost access, not a deletion", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /threads/1/messages", pageFixture([]));
      const first = yield* Deferred.make<ThreadDetail>();
      const entered = yield* Deferred.make<void>();
      let details = 0;

      yield* fake.route("GET /threads/1", () => {
        details += 1;

        return details === 1
          ? Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(first))
          : Effect.fail(new NotFound({ message: "Not found" }));
      });

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(entered);
      // Its own removal, then enough others that it's no longer remembered.
      remove([1]);
      remove(Array.from({ length: MAX_REMOVED_THREADS }, (_, index) => 30_000 + seq + index));
      expect(store.getState().removedThreads[1]).toBeUndefined();
      yield* Deferred.succeed(first, detailFixture());
      yield* Fiber.join(load);

      expect(details).toBe(2);
      expect(store.getState().threads[1]).toBeUndefined();
      expect(store.getState().threadPanes[1]).toMatchObject({
        status: "error",
        error: UNAVAILABLE,
      });

      // Access is back: Try again loads it.
      yield* fake.reply("GET /threads/1", detailFixture());
      yield* threads.reload(1);
      expect(store.getState().threadPanes[1]?.status).toBe("ready");
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("keeps a deletion that lands while asking again over the 404 that follows it", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /threads/1/messages", pageFixture([]));
      const first = yield* Deferred.make<ThreadDetail>();
      const again = yield* Deferred.make<void>();
      const entered = yield* Deferred.make<void>();
      const askedAgain = yield* Deferred.make<void>();
      let details = 0;

      yield* fake.route("GET /threads/1", () => {
        details += 1;

        return details === 1
          ? Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(first))
          : Effect.andThen(
              Effect.andThen(Deferred.succeed(askedAgain, undefined), Deferred.await(again)),
              Effect.fail(new NotFound({ message: "Not found" })),
            );
      });

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(entered);
      remove();
      yield* Deferred.succeed(first, detailFixture());
      yield* Deferred.await(askedAgain);
      remove([1]);
      yield* Deferred.succeed(again, undefined);
      yield* Fiber.join(load);

      expect(store.getState().threadPanes[1]).toMatchObject({
        status: "error",
        error: THREAD_DELETED,
      });
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("keeps a deletion that lands while the replies load over an earlier 404", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const first = yield* Deferred.make<ThreadDetail>();
      const entered = yield* Deferred.make<void>();
      const replies = yield* Deferred.make<void>();
      let details = 0;

      yield* fake.route("GET /threads/1/messages", () =>
        Effect.andThen(Deferred.await(replies), Effect.succeed(pageFixture([]))),
      );
      yield* fake.route("GET /threads/1", () => {
        details += 1;

        return details === 1
          ? Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(first))
          : Effect.fail(new NotFound({ message: "Not found" }));
      });

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(entered);
      remove();
      yield* Deferred.succeed(first, detailFixture());

      // Asking again has answered 404; the replies are still out.
      while (details < 2) {
        yield* Effect.yieldNow;
      }

      remove([1]);
      yield* Deferred.succeed(replies, undefined);
      yield* Fiber.join(load);

      expect(store.getState().threadPanes[1]).toMatchObject({
        status: "error",
        error: THREAD_DELETED,
      });
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("still lists a thread after 501 unrelated removals while the listing was out", () =>
    Effect.gen(function* () {
      const list = yield* slowFirst<ThreadList>(`GET /rooms/${THREAD_ROOM}/threads`, listing);

      const load = yield* Effect.forkChild(threads.list(THREAD_ROOM, "all"));

      yield* Deferred.await(list.entered);
      remove();
      yield* Deferred.succeed(list.first, listing());
      yield* Fiber.join(load);

      expect(store.getState().roomThreads[THREAD_ROOM]).toEqual({
        filter: "all",
        ids: [1],
        status: "ready",
        pages: 1,
        nextCursor: null,
        more: "idle",
      });
      expect(list.calls()).toBe(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("doesn't ask again for a thread whose removal is remembered", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /threads/1/messages", pageFixture([]));
      const detail = yield* slowFirst<ThreadDetail>("GET /threads/1", () => detailFixture());

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(detail.entered);
      remove([1]);
      yield* Deferred.succeed(detail.first, detailFixture());
      yield* Fiber.join(load);

      expect(store.getState().threads[1]).toBeUndefined();
      expect(store.getState().threadPanes[1]?.error).toBe("This thread was deleted.");
      expect(detail.calls()).toBe(1);
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("gives up on the pane, with an error, when removals outrun every attempt", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply("GET /threads/1/messages", pageFixture([]));

      const detail = yield* slowFirst<ThreadDetail>(
        "GET /threads/1",
        () => detailFixture(),
        (call) => {
          if (call > 1) remove();
        },
      );

      const load = yield* Effect.forkChild(threads.reload(1));

      yield* Deferred.await(detail.entered);
      remove();
      yield* Deferred.succeed(detail.first, detailFixture());
      yield* Fiber.join(load);

      expect(detail.calls()).toBe(MAX_SETTLE_ATTEMPTS);
      expect(store.getState().threadPanes[1]).toMatchObject({
        status: "error",
        error: threads.UNSETTLED,
      });
      expect(store.getState().threads[1]).toBeUndefined();
    }).pipe(Effect.provide(apiLayer)),
  );

  it.effect("gives up on the listing, as failed, when removals outrun every attempt", () =>
    Effect.gen(function* () {
      const list = yield* slowFirst<ThreadList>(
        `GET /rooms/${THREAD_ROOM}/threads`,
        listing,
        (call) => {
          if (call > 1) remove();
        },
      );

      const load = yield* Effect.forkChild(threads.list(THREAD_ROOM, "all"));

      yield* Deferred.await(list.entered);
      remove();
      yield* Deferred.succeed(list.first, listing());
      yield* Fiber.join(load);

      expect(list.calls()).toBe(MAX_SETTLE_ATTEMPTS);
      expect(store.getState().roomThreads[THREAD_ROOM]?.status).toBe("error");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
