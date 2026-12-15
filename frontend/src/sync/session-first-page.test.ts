import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Layer } from "effect";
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
