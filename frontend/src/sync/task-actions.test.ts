import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber } from "effect";
import { Conflict, NetworkError } from "../api/errors.ts";
import { FakeApi, taskFixture } from "../api/testing.ts";
import type { ActOnTask } from "../gen/ActOnTask.ts";
import { mutations, store } from "../store/store.ts";
import { taskListOf, type TaskQuery } from "../store/tasks.ts";
import * as tasks from "./task-actions.ts";

const OPEN: TaskQuery = { archived: false, sort: "manual", direction: "asc" };

const NONE = { unread: 0, open: 0, pendingApprovals: 0 };

/** The open list loaded with items 1, 2 and 3. */
const withList = Effect.gen(function* () {
  const fake = yield* FakeApi;

  yield* fake.reply("GET /tasks", {
    items: [taskFixture(1), taskFixture(2), taskFixture(3)],
    approvals: [],
    counts: { open: 3, archived: 0, pendingApprovals: 0 },
    orderVersion: 4,
    users: [],
  });
  yield* tasks.load(OPEN);

  return fake;
});

const shown = () => taskListOf(store.getState(), OPEN).items.map((item) => item.id);

const keysSent = (fake: FakeApi["Service"]) =>
  fake.requests.pipe(
    Effect.map((requests) => requests.flatMap((request) => request.idempotencyKey ?? [])),
  );

const answer: ActOnTask = { action: "answer", version: 1, optionIds: ["low"], body: "" };

const answered = {
  item: taskFixture(1, { state: "closed", closureReason: "answered", version: 2 }),
  message: { id: 900, roomId: 3, threadId: null },
};

describe("task actions", () => {
  afterEach(() => mutations.reset());

  it.effect("a list that can't be read says why", () =>
    Effect.gen(function* () {
      yield* tasks.load(OPEN);

      expect(taskListOf(store.getState(), OPEN)).toMatchObject({
        status: "error",
        error: "No route for GET /tasks",
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("an answer takes the item off the list", () =>
    Effect.gen(function* () {
      const fake = yield* withList;

      yield* fake.reply("POST /tasks/1/actions", answered);

      const result = yield* tasks.act(1, answer);

      expect(result.message?.id).toBe(900);
      expect(shown()).toEqual([2, 3]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("sent again after no reply, it carries the same key; changed, a new one", () =>
    Effect.gen(function* () {
      const fake = yield* withList;

      yield* fake.route("POST /tasks/1/actions", () =>
        Effect.fail(new NetworkError({ message: "Offline" })),
      );
      yield* Effect.flip(tasks.act(1, answer));
      yield* Effect.flip(tasks.act(1, answer));
      yield* Effect.flip(tasks.act(1, { ...answer, optionIds: ["high"] }));

      const [first, second, third] = yield* keysSent(fake);

      expect(first).toBeTruthy();
      expect(second).toBe(first);
      expect(third).not.toBe(first);
      expect(shown()).toEqual([1, 2, 3]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("a refusal is final: the next try has its own key, and the list is read again", () =>
    Effect.gen(function* () {
      const fake = yield* withList;
      const mark = store.getState().tasks.mark;

      yield* fake.route("POST /tasks/2/actions", () =>
        Effect.fail(new Conflict({ message: "This task has changed" })),
      );

      const error = yield* Effect.flip(tasks.act(2, answer));

      yield* Effect.flip(tasks.act(2, answer));

      const [first, second] = yield* keysSent(fake);

      expect(error.message).toBe("This task has changed");
      expect(second).not.toBe(first);
      expect(store.getState().tasks.mark).toBeGreaterThan(mark);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("moves show at once and each names the version the last one made", () =>
    Effect.gen(function* () {
      const fake = yield* withList;
      const gate = yield* Deferred.make<void>();

      const last = yield* Deferred.make<void>();
      const mark = store.getState().tasks.mark;
      let version = 4;

      yield* fake.route("POST /tasks/3/move", () =>
        Deferred.await(version === 4 ? gate : last).pipe(
          Effect.map(() => {
            version += 1;

            return { orderVersion: version };
          }),
        ),
      );

      const up = yield* Effect.forkChild(tasks.move(OPEN, 3, "before", 2));

      yield* Effect.yieldNow;

      const top = yield* Effect.forkChild(tasks.move(OPEN, 3, "before", 1));

      yield* Effect.yieldNow;
      expect(shown()).toEqual([3, 1, 2]);

      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(up);
      expect(store.getState().tasks.mark).toBe(mark);
      yield* tasks.load(OPEN);
      expect(shown()).toEqual([3, 1, 2]);
      yield* Deferred.succeed(last, undefined);
      yield* Fiber.join(top);
      expect(store.getState().tasks.mark).toBe(mark + 1);

      const bodies = (yield* fake.requests).flatMap((request) =>
        request.path === "/tasks/3/move" ? [request.body] : [],
      );

      expect(bodies).toEqual([
        { orderVersion: 4, beforeId: 2 },
        { orderVersion: 5, beforeId: 1 },
      ]);
      expect(taskListOf(store.getState(), OPEN).orderVersion).toBe(6);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("many items seen go in requests of 200", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.reply("POST /tasks/read", NONE);
      yield* tasks.markRead(Array.from({ length: 450 }, (_, index) => index + 1));

      const sizes = (yield* fake.requests).map((request) => {
        // SAFETY: markRead builds this body.
        const { ids } = request.body as { ids: number[] };

        return ids.length;
      });

      expect(sizes).toEqual([200, 200, 50]);
      expect(store.getState().tasks.unread).toEqual(NONE);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
