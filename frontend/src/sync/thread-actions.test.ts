import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer } from "effect";
import { ServerError, ThreadAccess } from "../api/errors.ts";
import { FakeApi, messageFixture, pageFixture, userFixture } from "../api/testing.ts";
import { threadFixture } from "../features/threads/test-fixtures.ts";
import { threadDetailFixture } from "../features/work/test-fixtures.ts";
import { mutations, store } from "../store/store.ts";
import { SyncLink } from "./link.ts";
import * as threads from "./thread-actions.ts";
import { Topics } from "./topics.ts";
import { Typing } from "./typing.ts";

const THREAD = 70;

const OTHER = 71;

const ROOM = 4;

const reply = (id: number) => messageFixture(id, ROOM, { threadId: THREAD });

const timeline = () => store.getState().threadTimelines[THREAD];

const navigation = Layer.mergeAll(Topics.layer, Typing.layer).pipe(
  Layer.provideMerge(Layer.mergeAll(SyncLink.layer, FakeApi.layerClient)),
);

describe("thread reply paging", () => {
  afterEach(() => mutations.reset());

  it.effect("carries grouped files in a new thread's first reply", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply(`POST /rooms/${ROOM}/threads`, {
        detail: threadDetailFixture(THREAD, null, null),
        message: reply(90),
      });
      yield* threads.create(ROOM, 1, "", { attachmentSignedIds: ["one", "two", "three"] });
      expect((yield* fake.requests).at(-1)?.body).toMatchObject({
        message: { attachmentSignedId: null, attachmentSignedIds: ["one", "two", "three"] },
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("gives a new thread's GIF its own spoiler flag", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply(`POST /rooms/${ROOM}/threads`, {
        detail: threadDetailFixture(THREAD, null, null),
        message: reply(91),
      });
      // Flags covering only the (zero) uploads: the server counts the GIF as one more file
      // and refuses a short list, so the request must carry the GIF's flag too.
      yield* threads.create(ROOM, 1, "", { gifSlug: "hello-wave", attachmentSpoilers: [] });
      expect((yield* fake.requests).at(-1)?.body).toMatchObject({
        message: { gifSlug: "hello-wave", attachmentSpoilers: [false] },
      });
      yield* threads.create(ROOM, 2, "", { gifSlug: "hello-wave", attachmentSpoilers: [false] });
      expect((yield* fake.requests).at(-1)?.body).toMatchObject({
        message: { gifSlug: "hello-wave", attachmentSpoilers: [false] },
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("carries a sticker in a new thread's first reply, with or without text", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply(`POST /rooms/${ROOM}/threads`, {
        detail: threadDetailFixture(THREAD, null, null),
        message: reply(91),
      });
      yield* threads.create(ROOM, 1, "", { stickerId: 2 });
      expect((yield* fake.requests).at(-1)?.body).toMatchObject({
        message: { markdownSource: "", stickerId: 2 },
      });
      yield* threads.create(ROOM, 1, "hi all", { stickerId: 1 });
      expect((yield* fake.requests).at(-1)?.body).toMatchObject({
        message: { markdownSource: "hi all", stickerId: 1 },
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("pages forward after a window replaced around an older reply", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      let loadingWhileReplacing: boolean | undefined;

      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.around !== undefined) {
          loadingWhileReplacing = timeline()?.loadingNewer;

          return Effect.succeed(pageFixture([reply(5)], null, 5));
        }

        return Effect.succeed(pageFixture([reply(6)], 6, null));
      });

      yield* threads.reload(THREAD, 5);

      expect(loadingWhileReplacing).toBe(true);
      expect(timeline()?.loadingNewer).toBe(false);
      expect(timeline()?.ids).toEqual([5]);
      expect(timeline()?.after).toBe(5);

      yield* threads.loadNewer(THREAD);

      const requests = yield* fake.requests;

      expect(requests).toContainEqual(
        expect.objectContaining({
          path: `/threads/${THREAD}/messages`,
          query: { after: "5" },
        }),
      );
      expect(timeline()?.loadingNewer).toBe(false);
      expect(timeline()?.ids).toEqual([5, 6]);
      expect(timeline()?.after).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("clears the flag when the replaced window fails", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, () =>
        Effect.fail(new ServerError({ status: 500, message: "nope" })),
      );

      yield* threads.reload(THREAD, 5);

      expect(timeline()?.loadingNewer).toBe(false);
      expect(timeline()?.loadingOlder).toBe(false);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("clears the flag when a replace or a forward page is interrupted", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as(pageFixture([reply(5)], null, 5)),
        ),
      );

      const replacing = yield* Effect.forkChild(threads.reload(THREAD, 5));

      yield* Deferred.await(started);
      expect(timeline()?.loadingNewer).toBe(true);

      yield* Fiber.interrupt(replacing);
      expect(timeline()?.loadingNewer).toBe(false);

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], null, 5), "replace");

      const paging = yield* Deferred.make<void>();
      const hold = yield* Deferred.make<void>();

      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) =>
        Effect.gen(function* () {
          expect(request.query).toEqual({ after: "5" });
          yield* Deferred.succeed(paging, undefined);
          yield* Deferred.await(hold);

          return pageFixture([reply(6)], 6, null);
        }),
      );

      const forwarding = yield* Effect.forkChild(threads.loadNewer(THREAD));

      yield* Deferred.await(paging);
      expect(timeline()?.loadingNewer).toBe(true);

      yield* Fiber.interrupt(forwarding);
      expect(timeline()?.loadingNewer).toBe(false);
      expect(timeline()?.ids).toEqual([5]);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("clears the older flag when a prepend is interrupted", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");

      yield* fake.route(`GET /threads/${THREAD}/messages`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as(pageFixture([reply(4)], null, 5)),
        ),
      );

      const loading = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.loadingNewer).toBe(false);

      yield* Fiber.interrupt(loading);
      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.loadingNewer).toBe(false);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("a failure in one direction leaves the other request running", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const olderStarted = yield* Deferred.make<void>();
      const newerStarted = yield* Deferred.make<void>();
      const releaseOlder = yield* Deferred.make<void>();
      const releaseNewer = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, 5), "replace");

      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before !== undefined) {
          return Deferred.succeed(olderStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseOlder)),
            Effect.andThen(Effect.fail(new ServerError({ status: 500, message: "nope" }))),
          );
        }

        return Deferred.succeed(newerStarted, undefined).pipe(
          Effect.andThen(Deferred.await(releaseNewer)),
          Effect.as(pageFixture([reply(6)], 5, null)),
        );
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));
      const newer = yield* Effect.forkChild(threads.loadNewer(THREAD));

      yield* Deferred.await(olderStarted);
      yield* Deferred.await(newerStarted);
      yield* Deferred.succeed(releaseOlder, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.loadingNewer).toBe(true);
      expect(timeline()?.ids).toEqual([5]);

      const newerRequests = () =>
        fake.requests.pipe(
          Effect.map((requests) =>
            requests.filter((request) => request.query?.after !== undefined),
          ),
        );

      expect(yield* newerRequests()).toHaveLength(1);

      yield* threads.loadNewer(THREAD);

      expect(yield* newerRequests()).toHaveLength(1);

      yield* Deferred.succeed(releaseNewer, undefined);
      yield* Fiber.join(newer);

      expect(timeline()?.loadingNewer).toBe(false);
      expect(timeline()?.ids).toEqual([5, 6]);
      expect(timeline()?.after).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("drops an older page that lands after a replace", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before !== undefined) {
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as(pageFixture([reply(1)], null, 5)),
          );
        }

        return Effect.succeed(pageFixture([reply(9)], 8, null));
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      yield* threads.reload(THREAD, null);

      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);
      expect(timeline()?.loadingOlder).toBe(false);

      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);
      expect(timeline()?.loadingOlder).toBe(false);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("a page started before leaving does not clear the one issued on return", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();
      const returned = yield* Deferred.make<void>();
      const releaseReturn = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before === "4") {
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as(pageFixture([reply(1)], null, 5)),
          );
        }

        if (request.query?.before === "8") {
          return Deferred.succeed(returned, undefined).pipe(
            Effect.andThen(Deferred.await(releaseReturn)),
            Effect.as(pageFixture([reply(8)], null, 9)),
          );
        }

        return Effect.succeed(pageFixture([reply(9)], 8, null));
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      yield* threads.reload(THREAD, null);

      const again = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(returned);
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);

      yield* Deferred.succeed(releaseReturn, undefined);
      yield* Fiber.join(again);

      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.ids).toEqual([8, 9]);
      expect(timeline()?.before).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("interrupting a superseded older page leaves the later one loading", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();
      const returned = yield* Deferred.make<void>();
      const releaseReturn = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before === "4") {
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as(pageFixture([reply(1)], null, 5)),
          );
        }

        if (request.query?.before === "8") {
          return Deferred.succeed(returned, undefined).pipe(
            Effect.andThen(Deferred.await(releaseReturn)),
            Effect.as(pageFixture([reply(8)], null, 9)),
          );
        }

        return Effect.succeed(pageFixture([reply(9)], 8, null));
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      yield* threads.reload(THREAD, null);

      const again = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(returned);
      yield* Fiber.interrupt(older);

      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);

      yield* Deferred.succeed(releaseReturn, undefined);
      yield* Fiber.join(again);

      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.ids).toEqual([8, 9]);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("a page started before switching threads does not clear the one issued on return", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();
      const returned = yield* Deferred.make<void>();
      const releaseReturn = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.reply(`GET /threads/${OTHER}`, threadDetailFixture(OTHER, null, null));
      yield* fake.reply(
        `GET /threads/${OTHER}/messages`,
        pageFixture([messageFixture(30, ROOM, { threadId: OTHER })], null, null),
      );
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before === "4") {
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as(pageFixture([reply(1)], null, 5)),
          );
        }

        if (request.query?.before === "8") {
          return Deferred.succeed(returned, undefined).pipe(
            Effect.andThen(Deferred.await(releaseReturn)),
            Effect.as(pageFixture([reply(8)], null, 9)),
          );
        }

        return Effect.succeed(pageFixture([reply(9)], 8, null));
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      yield* threads.close(THREAD);
      yield* threads.open(OTHER);
      yield* threads.close(OTHER);
      yield* threads.open(THREAD);

      const again = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(returned);
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);

      yield* Deferred.succeed(releaseReturn, undefined);
      yield* Fiber.join(again);

      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.ids).toEqual([8, 9]);
      expect(timeline()?.before).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("a stale failure leaves the request that replaced it running", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();
      const returned = yield* Deferred.make<void>();
      const releaseReturn = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, null), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before === "4") {
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new ServerError({ status: 500, message: "nope" }))),
          );
        }

        if (request.query?.before === "8") {
          return Deferred.succeed(returned, undefined).pipe(
            Effect.andThen(Deferred.await(releaseReturn)),
            Effect.as(pageFixture([reply(8)], null, 9)),
          );
        }

        return Effect.succeed(pageFixture([reply(9)], 8, null));
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(started);
      yield* threads.reload(THREAD, null);

      const again = yield* Effect.forkChild(threads.loadOlder(THREAD));

      yield* Deferred.await(returned);
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);

      yield* Deferred.succeed(releaseReturn, undefined);
      yield* Fiber.join(again);

      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.ids).toEqual([8, 9]);
      expect(timeline()?.before).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("a page that arrives while a replacement is still pending is dropped", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const olderStarted = yield* Deferred.make<void>();
      const newerStarted = yield* Deferred.make<void>();
      const replacing = yield* Deferred.make<void>();
      const releaseOlder = yield* Deferred.make<void>();
      const releaseNewer = yield* Deferred.make<void>();
      const releaseReplace = yield* Deferred.make<void>();

      mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, 5), "replace");
      yield* fake.reply(`GET /threads/${THREAD}`, threadDetailFixture(THREAD, null, null));
      yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
        if (request.query?.before !== undefined) {
          return Deferred.succeed(olderStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseOlder)),
            Effect.as(pageFixture([reply(4)], null, 5)),
          );
        }

        if (request.query?.after !== undefined) {
          return Deferred.succeed(newerStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseNewer)),
            Effect.as(pageFixture([reply(6)], 5, null)),
          );
        }

        return Deferred.succeed(replacing, undefined).pipe(
          Effect.andThen(Deferred.await(releaseReplace)),
          Effect.as(pageFixture([reply(9)], 8, null)),
        );
      });

      const older = yield* Effect.forkChild(threads.loadOlder(THREAD));
      const newer = yield* Effect.forkChild(threads.loadNewer(THREAD));

      yield* Deferred.await(olderStarted);
      yield* Deferred.await(newerStarted);

      const replaced = yield* Effect.forkChild(threads.reload(THREAD, null));

      yield* Deferred.await(replacing);
      yield* Deferred.succeed(releaseNewer, undefined);
      yield* Fiber.join(newer);

      expect(timeline()?.loadingNewer).toBe(true);
      expect(timeline()?.loadingOlder).toBe(true);
      expect(timeline()?.ids).toEqual([5]);

      yield* Deferred.succeed(releaseReplace, undefined);
      yield* Fiber.join(replaced);

      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);
      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.loadingNewer).toBe(false);

      yield* Deferred.succeed(releaseOlder, undefined);
      yield* Fiber.join(older);

      expect(timeline()?.ids).toEqual([9]);
      expect(timeline()?.before).toBe(8);
      expect(timeline()?.loadingOlder).toBe(false);
      expect(timeline()?.loadingNewer).toBe(false);
    }).pipe(Effect.provide(navigation)),
  );

  for (const first of ["older", "newer"] as const) {
    it.effect(`both pages land when the ${first} one finishes first`, () =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const olderStarted = yield* Deferred.make<void>();
        const newerStarted = yield* Deferred.make<void>();
        const releaseOlder = yield* Deferred.make<void>();
        const releaseNewer = yield* Deferred.make<void>();

        mutations.applyThreadPage(THREAD, pageFixture([reply(5)], 4, 5), "replace");

        yield* fake.route(`GET /threads/${THREAD}/messages`, (request) => {
          if (request.query?.before !== undefined) {
            return Deferred.succeed(olderStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseOlder)),
              Effect.as(pageFixture([reply(4)], null, 5)),
            );
          }

          return Deferred.succeed(newerStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseNewer)),
            Effect.as(pageFixture([reply(6)], 5, null)),
          );
        });

        const older = yield* Effect.forkChild(threads.loadOlder(THREAD));
        const newer = yield* Effect.forkChild(threads.loadNewer(THREAD));

        yield* Deferred.await(olderStarted);
        yield* Deferred.await(newerStarted);

        if (first === "older") {
          yield* Deferred.succeed(releaseOlder, undefined);
          yield* Fiber.join(older);

          expect(timeline()?.loadingOlder).toBe(false);
          expect(timeline()?.loadingNewer).toBe(true);
          expect(timeline()?.ids).toEqual([4, 5]);

          yield* Deferred.succeed(releaseNewer, undefined);
          yield* Fiber.join(newer);
        } else {
          yield* Deferred.succeed(releaseNewer, undefined);
          yield* Fiber.join(newer);

          expect(timeline()?.loadingOlder).toBe(true);
          expect(timeline()?.loadingNewer).toBe(false);
          expect(timeline()?.ids).toEqual([5, 6]);

          yield* Deferred.succeed(releaseOlder, undefined);
          yield* Fiber.join(older);
        }

        expect(timeline()?.loadingOlder).toBe(false);
        expect(timeline()?.loadingNewer).toBe(false);
        expect(timeline()?.ids).toEqual([4, 5, 6]);
        expect(timeline()?.before).toBeNull();
        expect(timeline()?.after).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }
});

describe("the Threads pane's list", () => {
  afterEach(() => mutations.reset());

  const page = (id: number, nextCursor: string | null) => ({
    threads: [{ thread: threadFixture(id, { roomId: ROOM }), membership: null }],
    users: [],
    nextCursor,
  });

  const listed = () => store.getState().roomThreads[ROOM];

  it.effect("loads page by page, and reads as many pages again", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.route(`GET /rooms/${ROOM}/threads`, (request) =>
        Effect.succeed(request.query?.before === "c1" ? page(OTHER, null) : page(THREAD, "c1")),
      );
      yield* threads.list(ROOM, "active");

      expect(listed()).toMatchObject({ ids: [THREAD], pages: 1, nextCursor: "c1" });

      yield* threads.loadMoreThreads(ROOM);

      expect(listed()?.ids.toSorted()).toEqual([THREAD, OTHER]);
      expect(listed()).toMatchObject({ pages: 2, nextCursor: null, more: "idle" });

      yield* threads.loadMoreThreads(ROOM);
      yield* threads.list(ROOM, "active");

      expect(listed()?.ids.toSorted()).toEqual([THREAD, OTHER]);
      expect((yield* fake.requests).map((request) => request.query)).toEqual([
        { state: "active" },
        { state: "active", before: "c1" },
        { state: "active" },
        { state: "active", before: "c1" },
      ]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keeps the list when the next page fails", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.route(`GET /rooms/${ROOM}/threads`, (request) =>
        request.query?.before === undefined
          ? Effect.succeed(page(THREAD, "c1"))
          : Effect.fail(new ServerError({ status: 500, message: "Down" })),
      );
      yield* threads.list(ROOM, "active");
      yield* threads.loadMoreThreads(ROOM);

      expect(listed()).toMatchObject({ ids: [THREAD], status: "ready", more: "failed" });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("private threads", () => {
  afterEach(() => mutations.reset());

  it.effect("asks for a private thread only when one is chosen", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply(`POST /rooms/${ROOM}/threads`, {
        detail: threadDetailFixture(THREAD, null, null),
        message: reply(90),
      });
      yield* threads.create(ROOM, 1, "Just us", { visibility: "private" });
      yield* threads.create(ROOM, 2, "Everyone", { visibility: "public" });

      const [first, second] = (yield* fake.requests).map((request) => request.body);

      expect(first).toMatchObject({ visibility: "private" });
      expect(second).not.toHaveProperty("visibility");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("adds a member and keeps the people the answer names", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.reply(`POST /threads/${THREAD}/members`, {
        members: [{ userId: 3, addedById: 7, createdAt: "2026-10-06T08:00:00.000Z" }],
        users: [userFixture(3, "Katherine Johnson")],
      });

      const list = yield* threads.invite(THREAD, 3);

      expect(list.members.map((member) => member.userId)).toEqual([3]);
      expect((yield* fake.requests).at(-1)?.body).toEqual({ userId: 3 });
      expect(store.getState().users[3]?.name).toBe("Katherine Johnson");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("words a refusal for the person who tried", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      yield* fake.route(`DELETE /threads/${THREAD}/members/3`, () =>
        Effect.fail(
          new ThreadAccess({
            reason: "removeForbidden",
            message: "Only the creator and administrators can remove others",
          }),
        ),
      );

      const failure = yield* Effect.flip(threads.removeMember(THREAD, 3));

      expect(failure).toBeInstanceOf(ThreadAccess);
      expect(failure.message).toBe(threads.THREAD_ACCESS_REFUSALS.removeForbidden);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
