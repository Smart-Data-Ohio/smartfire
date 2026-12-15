import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer } from "effect";
import { ServerError } from "../api/errors.ts";
import {
  FakeApi,
  messageFixture,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
} from "../api/testing.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import { SyncLink } from "./link.ts";
import { Presence } from "./presence.ts";
import * as session from "./session.ts";
import { TestLifecycle } from "./testing.ts";
import { Topics } from "./topics.ts";
import { Typing } from "./typing.ts";

const ROOM = 12;

const navigation = Layer.mergeAll(Topics.layer, Typing.layer, Presence.layer).pipe(
  Layer.provideMerge(Layer.mergeAll(SyncLink.layer, TestLifecycle.layer, FakeApi.layerClient)),
);

const showRow = (unreadCount: number) =>
  mutations.loadSidebar(
    sidebarFixture([{ ...sidebarRowFixture(ROOM, "general"), unreadCount }]),
    sidebarRowClock(),
  );

describe("opening a room", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  it.effect("asks for the first page beside the detail when the row says where it is", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const pageAsked = yield* Deferred.make<void>();
      const cursors: (string | undefined)[] = [];

      showRow(2);
      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        // The detail holds until the page is on its way, so a page asked after it never comes.
        Deferred.await(pageAsked).pipe(Effect.as(roomDetailFixture(ROOM))),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, (request) => {
        cursors.push(request.query?.around);

        return Deferred.succeed(pageAsked, undefined).pipe(
          Effect.as(pageFixture([messageFixture(9, ROOM)], 8, null)),
        );
      });

      yield* session.openRoom(ROOM, null);

      expect(cursors).toEqual([undefined]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9]);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("waits for the detail when the page opens at the unread divider", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const asked: string[] = [];

      showRow(session.OPEN_AT_UNREAD_ABOVE + 5);
      yield* fake.route(`GET /rooms/${ROOM}`, () => {
        asked.push("detail");

        return Effect.succeed(
          roomDetailFixture(ROOM, {
            firstUnreadMessageId: 4,
            count: session.OPEN_AT_UNREAD_ABOVE + 5,
          }),
        );
      });
      yield* fake.route(`GET /rooms/${ROOM}/messages`, (request) => {
        asked.push(`page around ${request.query?.around}`);

        return Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5));
      });

      yield* session.openRoom(ROOM, null);

      expect(asked).toEqual(["detail", "page around 4"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);
    }).pipe(Effect.provide(navigation)),
  );

  /**
   * The early page (holding message 9) has come back, and message 10 arrives live before the
   * detail does: the window the page opens must still hold 10.
   */
  const openWithLateArrival = Effect.gen(function* () {
    const fake = yield* FakeApi;
    const pageReturned = yield* Deferred.make<void>();

    yield* fake.route(`GET /rooms/${ROOM}`, () =>
      Deferred.await(pageReturned).pipe(
        Effect.andThen(Effect.sync(() => mutations.receiveMessage(messageFixture(10, ROOM)))),
        Effect.as(roomDetailFixture(ROOM)),
      ),
    );
    yield* fake.route(`GET /rooms/${ROOM}/messages`, () =>
      Deferred.succeed(pageReturned, undefined).pipe(
        Effect.as(pageFixture([messageFixture(9, ROOM)], 8, null)),
      ),
    );

    yield* session.openRoom(ROOM, null);
  });

  it.effect("keeps a message that arrives after the early page and before the detail", () =>
    Effect.gen(function* () {
      showRow(2);
      yield* openWithLateArrival;

      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("keeps that message when the room was open before", () =>
    Effect.gen(function* () {
      showRow(2);
      mutations.applyPage(ROOM, pageFixture([messageFixture(8, ROOM)], null, null), "replace");
      yield* openWithLateArrival;

      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("stops holding live messages when the room read fails", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      showRow(2);
      mutations.applyPage(ROOM, pageFixture([messageFixture(8, ROOM)], null, null), "replace");
      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Effect.fail(new ServerError({ status: 500, message: "down" })),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, () =>
        Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
      );

      yield* session.openRoom(ROOM, null);

      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );
});

describe("a first page that loses its hold", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  /**
   * Opens the room at its unread divider (a page asked for after the detail, with a hold of its
   * own) and returns once that page is on its way; it settles with `divider` when `settle` does.
   */
  const openAtDividerHeld = (
    divider: Effect.Effect<ReturnType<typeof pageFixture>, ServerError>,
    settle: Deferred.Deferred<void>,
  ) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const asked = yield* Deferred.make<void>();

      showRow(UNREAD.count);
      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Effect.succeed(roomDetailFixture(ROOM, UNREAD)),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, (request) =>
        request.query?.around === undefined
          ? Effect.succeed(
              pageFixture([messageFixture(9, ROOM), messageFixture(10, ROOM)], 8, null),
            )
          : Deferred.succeed(asked, undefined).pipe(
              Effect.andThen(Deferred.await(settle)),
              Effect.andThen(divider),
            ),
      );

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(asked);

      return opening;
    });

  it.effect("keeps the present a jump landed when the delayed first page settles", () =>
    Effect.gen(function* () {
      const settle = yield* Deferred.make<void>();

      const opening = yield* openAtDividerHeld(
        Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, 10)),
        settle,
      );

      yield* session.jumpToPresent(ROOM);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);

      yield* Deferred.succeed(settle, undefined);
      yield* Fiber.await(opening);

      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("keeps the room ready when the delayed first page fails after a jump", () =>
    Effect.gen(function* () {
      const settle = yield* Deferred.make<void>();

      const opening = yield* openAtDividerHeld(
        Effect.fail(new ServerError({ status: 500, message: "down" })),
        settle,
      );

      yield* session.jumpToPresent(ROOM);
      yield* Deferred.succeed(settle, undefined);
      yield* Fiber.await(opening);

      expect(store.getState().rooms[ROOM]?.status).toBe("ready");
      expect(store.getState().rooms[ROOM]?.error).toBeNull();
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("stops holding live messages when the room closes during the divider page", () =>
    Effect.gen(function* () {
      const settle = yield* Deferred.make<void>();

      const opening = yield* openAtDividerHeld(
        Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5)),
        settle,
      );

      expect(store.getState().timelines[ROOM]?.arrived).toEqual([]);

      yield* session.closeRoom(ROOM);
      yield* Deferred.succeed(settle, undefined);
      yield* Fiber.await(opening);

      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();

      mutations.receiveMessage(messageFixture(10, ROOM));

      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );
});
