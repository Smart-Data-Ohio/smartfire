import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer, Random } from "effect";
import { TestClock } from "effect/testing";
import { NotFound, ServerError } from "../api/errors.ts";
import {
  FakeApi,
  messageFixture,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
} from "../api/testing.ts";
import type { Boot } from "../store/model.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import { Engine } from "./engine.ts";
import { SyncServices } from "./layers.ts";
import { SyncLink } from "./link.ts";
import { Presence } from "./presence.ts";
import * as session from "./session.ts";
import { MemorySocket, TestLifecycle } from "./testing.ts";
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

type Page = ReturnType<typeof pageFixture>;

const down = () => new ServerError({ status: 500, message: "down" });

/**
 * Answers the room's page requests by cursor (`present`, or the message it is around): the nth
 * request at a cursor gets its nth reply, or the last one. `asked` records each cursor in order.
 */
function pagesByCursor(replies: Record<string, readonly Effect.Effect<Page, ServerError>[]>) {
  const asked: string[] = [];

  const handler = (request: { readonly query?: Record<string, string> | undefined }) => {
    const cursor = request.query?.around ?? "present";
    const earlier = asked.filter((each) => each === cursor).length;
    const list = replies[cursor] ?? [];

    asked.push(cursor);

    return list[Math.min(earlier, list.length - 1)] ?? Effect.fail(down());
  };

  return { asked, handler };
}

/** `reply` once `gate` opens, after saying it was asked (`asked`). */
const heldReply = <A, E>(
  asked: Deferred.Deferred<void>,
  gate: Deferred.Deferred<void>,
  reply: Effect.Effect<A, E>,
) =>
  Deferred.succeed(asked, undefined).pipe(
    Effect.andThen(Deferred.await(gate)),
    Effect.andThen(reply),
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

describe("a first page superseded before the detail came", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  it.effect("keeps the present a jump landed instead of asking at the corrected cursor", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const earlyAsked = yield* Deferred.make<void>();
      const detailGate = yield* Deferred.make<void>();

      // The row has few unread, so the early page goes out for the present; the detail, which
      // comes after the jump, says the room opens at its unread divider.
      showRow(2);
      mutations.applyPage(ROOM, pageFixture([messageFixture(8, ROOM)], null, null), "replace");

      const pages = pagesByCursor({
        present: [
          Deferred.succeed(earlyAsked, undefined).pipe(
            Effect.as(pageFixture([messageFixture(9, ROOM)], 8, null)),
          ),
          Effect.succeed(pageFixture([messageFixture(9, ROOM), messageFixture(10, ROOM)], 8, null)),
        ],
        "4": [Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5))],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Deferred.await(detailGate).pipe(Effect.as(roomDetailFixture(ROOM, UNREAD))),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(earlyAsked);
      yield* session.jumpToPresent(ROOM);
      yield* Deferred.succeed(detailGate, undefined);
      yield* Fiber.await(opening);

      expect(pages.asked).toEqual(["present", "present"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
      expect(store.getState().rooms[ROOM]?.error).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  /**
   * Opens the room with few unread on its row, so the early page goes out for the present; the
   * detail puts the page at the divider, whose request is held until `gate` opens.
   */
  const openAtCorrectedCursor = (gate: Deferred.Deferred<void>) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const earlyAsked = yield* Deferred.make<void>();
      const dividerAsked = yield* Deferred.make<void>();

      showRow(2);

      const pages = pagesByCursor({
        present: [
          Deferred.succeed(earlyAsked, undefined).pipe(
            Effect.as(pageFixture([messageFixture(9, ROOM)], 8, null)),
          ),
        ],
        "4": [heldReply(dividerAsked, gate, Effect.succeed(pageFixture([], null, 5)))],
      });

      // The detail holds until the early page is on its way.
      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Deferred.await(earlyAsked).pipe(Effect.as(roomDetailFixture(ROOM, UNREAD))),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(dividerAsked);
      expect(pages.asked).toEqual(["present", "4"]);
      expect(store.getState().timelines[ROOM]?.arrived).toEqual([]);

      return opening;
    });

  const expectNothingHeld = () => {
    expect(store.getState().timelines[ROOM]?.arrived).toBeNull();

    mutations.receiveMessage(messageFixture(10, ROOM));

    expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
  };

  it.effect("stops holding live messages when the room closes during the corrected page", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>();
      const opening = yield* openAtCorrectedCursor(gate);

      yield* session.closeRoom(ROOM);
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.await(opening);

      expectNothingHeld();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("stops holding live messages when the corrected page is interrupted", () =>
    Effect.gen(function* () {
      const gate = yield* Deferred.make<void>();
      const opening = yield* openAtCorrectedCursor(gate);

      yield* Fiber.interrupt(opening);

      expectNothingHeld();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("stops when another account answers before the detail lands", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const detailAsked = yield* Deferred.make<void>();
      const detailGate = yield* Deferred.make<void>();
      let requests = 0;

      showRow(UNREAD.count);
      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        heldReply(detailAsked, detailGate, Effect.succeed(roomDetailFixture(ROOM, UNREAD))),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, () => {
        requests += 1;

        // A loop that never stops ends here rather than hanging the test.
        return requests > 5
          ? Effect.interrupt
          : Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5));
      });

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(detailAsked);
      mutations.markAccountChanged();
      yield* Deferred.succeed(detailGate, undefined);
      yield* Fiber.await(opening);

      expect(requests).toBe(0);
    }).pipe(Effect.provide(navigation)),
  );
});

describe("a first page that loses its hold to a replacement that fails", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  /**
   * Opens the room at its unread divider, whose page settles with `divider` once `settle` opens;
   * later requests around 4 get `retry`. A lookup around 7 replaces the window meanwhile and
   * fails once `lookupGate` opens.
   */
  const lookupFailsLast = (
    divider: Effect.Effect<Page, ServerError>,
    retry: Effect.Effect<Page, ServerError>,
  ) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const dividerAsked = yield* Deferred.make<void>();
      const settle = yield* Deferred.make<void>();
      const lookupAsked = yield* Deferred.make<void>();
      const lookupGate = yield* Deferred.make<void>();

      showRow(UNREAD.count);

      const pages = pagesByCursor({
        "4": [heldReply(dividerAsked, settle, divider), retry],
        "7": [heldReply(lookupAsked, lookupGate, Effect.fail(down()))],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Effect.succeed(roomDetailFixture(ROOM, UNREAD)),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(dividerAsked);

      const lookup = yield* Effect.forkChild(session.loadAround(ROOM, 7));

      yield* Deferred.await(lookupAsked);
      yield* Deferred.succeed(settle, undefined);
      yield* Effect.yieldNow;
      yield* Deferred.succeed(lookupGate, undefined);
      yield* Fiber.await(lookup);
      yield* Fiber.await(opening);

      return pages.asked;
    });

  const dividerOutcomes = {
    "a divider page that lands late": Effect.succeed(pageFixture([], null, 5)),
    "a divider page that fails": Effect.fail(down()),
  } satisfies Record<string, Effect.Effect<Page, ServerError>>;

  for (const [name, divider] of Object.entries(dividerOutcomes)) {
    it.effect(`asks for the first page again after ${name}`, () =>
      Effect.gen(function* () {
        const asked = yield* lookupFailsLast(
          divider,
          Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5)),
        );

        expect(asked).toEqual(["4", "7", "4"]);
        expect(store.getState().timelines[ROOM]?.status).toBe("ready");
        expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);
        expect(store.getState().rooms[ROOM]?.error).toBeNull();
      }).pipe(Effect.provide(navigation)),
    );

    it.effect(`shows the load error when the page keeps failing after ${name}`, () =>
      Effect.gen(function* () {
        yield* lookupFailsLast(divider, Effect.fail(down()));

        expect(store.getState().timelines[ROOM]?.status).not.toBe("ready");
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
        expect(store.getState().rooms[ROOM]?.error).toBe("down");
      }).pipe(Effect.provide(navigation)),
    );
  }
});

describe("a first page that loses its hold to a sync resync", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  const boot: Boot = {
    user: { id: 7, name: "Ada", avatarUrl: "/avatar.svg" },
    account: {
      name: "Smart Data",
      logoUrl: null,
      logoStillUrl: null,
      bannerUrl: null,
      bannerStillUrl: null,
      uploadLimitBytes: 100 * 1024 * 1024,
    },
    customStyles: null,
    theme: "system",
    textSize: "default",
    cableUrl: "/cable",
    serviceWorkerUrl: null,
    version: "test",
    revision: null,
    appearancePreferences: null,
  };

  const syncing = SyncServices.pipe(
    Layer.provideMerge(
      Layer.mergeAll(FakeApi.layerClient, MemorySocket.layer, TestLifecycle.layer),
    ),
  );

  /** Lets forked fibers run and the 16 ms coalescing window close. */
  const settleSync = TestClock.adjust("20 millis");

  type ResyncOutcome = "lands" | "fails" | "unavailable";

  /**
   * Opens the room at its unread divider under a running engine. While that page is on its
   * way a resync of the room replaces the window; the divider page settles with `divider`, and
   * then the resync ends as `outcome` says. Answers the cursors asked for.
   */
  const resyncEndsLast = (divider: Effect.Effect<Page, ServerError>, outcome: ResyncOutcome) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const socket = yield* MemorySocket;
      const engine = yield* Engine;
      const dividerAsked = yield* Deferred.make<void>();
      const settle = yield* Deferred.make<void>();
      const resyncAsked = yield* Deferred.make<void>();
      const resyncGate = yield* Deferred.make<void>();

      const newest = pageFixture([messageFixture(9, ROOM), messageFixture(10, ROOM)], 8, null);

      const sidebar = sidebarFixture([
        { ...sidebarRowFixture(ROOM, "general"), unreadCount: UNREAD.count },
      ]);

      let detailReads = 0;

      mutations.setBoot(boot);
      yield* fake.reply("GET /boot", { ...boot, csrfToken: "token" });
      yield* fake.reply("GET /blocks", { viewerId: 7, people: [], revision: 0 });
      yield* fake.reply("GET /sidebar", sidebar);
      yield* fake.reply("GET /presence", { presences: [] });
      yield* fake.reply("GET /users", { users: [] });
      yield* fake.route(`GET /rooms/${ROOM}`, () => {
        detailReads += 1;

        return outcome === "unavailable" && detailReads > 1
          ? Effect.fail(new NotFound({ message: "gone" }))
          : Effect.succeed(roomDetailFixture(ROOM, UNREAD));
      });
      yield* fake.route(`GET /rooms/${ROOM}/preview`, () =>
        Effect.fail(new NotFound({ message: "gone" })),
      );

      const pages = pagesByCursor({
        "4": [
          heldReply(dividerAsked, settle, divider),
          Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5)),
        ],
        present: [
          heldReply(
            resyncAsked,
            resyncGate,
            outcome === "fails" ? Effect.fail(down()) : Effect.succeed(newest),
          ),
        ],
      });

      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);
      showRow(UNREAD.count);

      yield* Effect.forkChild(engine.run);
      yield* settleSync;
      yield* socket.push({
        t: "welcome",
        epoch: "e1",
        seq: 5,
        resumed: false,
        replayThrough: 5,
        viewerId: 7,
      });
      yield* settleSync;

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(dividerAsked);
      yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
      yield* settleSync;
      yield* Deferred.await(resyncAsked);
      yield* Deferred.succeed(settle, undefined);
      yield* settleSync;
      yield* Deferred.succeed(resyncGate, undefined);
      yield* settleSync;
      yield* Fiber.await(opening);

      return pages.asked;
    });

  const dividerOutcomes = {
    "a divider page that lands late": Effect.succeed(pageFixture([], null, 5)),
    "a divider page that fails": Effect.fail(down()),
  } satisfies Record<string, Effect.Effect<Page, ServerError>>;

  for (const [name, divider] of Object.entries(dividerOutcomes)) {
    it.effect(`asks for the first page again when the resync fails after ${name}`, () =>
      Effect.gen(function* () {
        const asked = yield* resyncEndsLast(divider, "fails");

        expect(asked).toEqual(["4", "present", "4"]);
        expect(store.getState().timelines[ROOM]?.status).toBe("ready");
        expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);
        expect(store.getState().rooms[ROOM]?.error).toBeNull();
      }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
    );
  }

  it.effect("keeps the window a resync landed, with no page asked again", () =>
    Effect.gen(function* () {
      const asked = yield* resyncEndsLast(dividerOutcomes["a divider page that fails"], "lands");

      expect(asked).toEqual(["4", "present"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9, 10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
      expect(store.getState().rooms[ROOM]?.error).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );

  it.effect("asks for no page again when the resync finds the room unavailable", () =>
    Effect.gen(function* () {
      const asked = yield* resyncEndsLast(
        dividerOutcomes["a divider page that fails"],
        "unavailable",
      );

      expect(asked).toEqual(["4", "present"]);
      expect(store.getState().rooms[ROOM]?.detail).toBeNull();
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );
});

/** Jitter's random draw at 0.5 scales every delay by exactly 1. */
const noJitter: Random.Random = { nextIntUnsafe: () => 0, nextDoubleUnsafe: () => 0.5 };
