import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Layer } from "effect";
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
});
