import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Fiber, Layer, Random } from "effect";
import { TestClock } from "effect/testing";
import type { ApiClient } from "../api/client.ts";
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
  Layer.provideMerge(Layer.mergeAll(FakeApi.layerClient, MemorySocket.layer, TestLifecycle.layer)),
);

/** Lets forked fibers run and the 16 ms coalescing window close. */
const settleSync = TestClock.adjust("20 millis");

/**
 * Starts the engine on a welcomed socket for a viewer whose sidebar shows the room with
 * `unreadCount` unread; the room's own routes are the caller's. Answers the socket.
 */
const startEngine = (unreadCount: number) =>
  Effect.gen(function* () {
    const fake = yield* FakeApi;
    const socket = yield* MemorySocket;
    const engine = yield* Engine;

    mutations.setBoot(boot);
    yield* fake.reply("GET /boot", { ...boot, csrfToken: "token" });
    yield* fake.reply("GET /blocks", { viewerId: 7, people: [], revision: 0 });
    yield* fake.reply(
      "GET /sidebar",
      sidebarFixture([{ ...sidebarRowFixture(ROOM, "general"), unreadCount }]),
    );
    yield* fake.reply("GET /presence", { presences: [] });
    yield* fake.reply("GET /users", { users: [] });
    showRow(unreadCount);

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

    return socket;
  });

describe("a first page that loses its hold to a sync resync", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  type ResyncOutcome = "lands" | "fails" | "unavailable";

  /**
   * Opens the room at its unread divider under a running engine. While that page is on its
   * way a resync of the room replaces the window; the divider page settles with `divider`, and
   * then the resync ends as `outcome` says. Answers the cursors asked for.
   */
  const resyncEndsLast = (divider: Effect.Effect<Page, ServerError>, outcome: ResyncOutcome) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const dividerAsked = yield* Deferred.make<void>();
      const settle = yield* Deferred.make<void>();
      const resyncAsked = yield* Deferred.make<void>();
      const resyncGate = yield* Deferred.make<void>();

      const newest = pageFixture([messageFixture(9, ROOM), messageFixture(10, ROOM)], 8, null);

      let detailReads = 0;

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

      const socket = yield* startEngine(UNREAD.count);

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

describe("a cached window and a replacement that fails before the detail", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const replacements = {
    "a jump to the present": { run: () => session.jumpToPresent(ROOM), cursor: "present" },
    "a message lookup": { run: () => session.loadAround(ROOM, 7), cursor: "7" },
  };

  for (const [name, replacement] of Object.entries(replacements)) {
    it.effect(`opens at the focused message after ${name} fails`, () =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const earlyAsked = yield* Deferred.make<void>();
        const detailGate = yield* Deferred.make<void>();

        // The room shows message 8 from an earlier visit; this one opens at message 4.
        showRow(2);
        mutations.applyPage(ROOM, pageFixture([messageFixture(8, ROOM)], null, null), "replace");

        const pages = pagesByCursor({
          "4": [
            Deferred.succeed(earlyAsked, undefined).pipe(
              Effect.as(pageFixture([messageFixture(4, ROOM)], 3, 5)),
            ),
          ],
        });

        yield* fake.route(`GET /rooms/${ROOM}`, () =>
          Deferred.await(detailGate).pipe(Effect.as(roomDetailFixture(ROOM))),
        );
        yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

        const opening = yield* Effect.forkChild(session.openRoom(ROOM, 4));

        yield* Deferred.await(earlyAsked);
        yield* replacement.run();
        yield* Deferred.succeed(detailGate, undefined);
        yield* Fiber.await(opening);

        expect(pages.asked).toEqual(["4", replacement.cursor, "4"]);
        expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
        expect(store.getState().rooms[ROOM]?.error).toBeNull();
      }).pipe(Effect.provide(navigation)),
    );
  }
});

describe("overlapping replacements", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  /** The room shows message 8, and its page requests are answered by `replies`. */
  const showing = (replies: Record<string, readonly Effect.Effect<Page, ServerError>[]>) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const pages = pagesByCursor(replies);

      mutations.applyPage(ROOM, pageFixture([messageFixture(8, ROOM)], null, null), "replace");
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      return pages;
    });

  const present = pageFixture([messageFixture(10, ROOM)], 9, null);

  it.effect("keeps a jump's window when an earlier lookup lands late", () =>
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      yield* showing({
        "7": [heldReply(asked, gate, Effect.succeed(pageFixture([messageFixture(7, ROOM)], 6, 8)))],
        present: [Effect.succeed(present)],
      });

      const lookup = yield* Effect.forkChild(session.loadAround(ROOM, 7));

      yield* Deferred.await(asked);
      yield* session.jumpToPresent(ROOM);
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.await(lookup);

      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  it.effect("keeps the newer jump's window when an earlier jump lands late", () =>
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      yield* showing({
        present: [
          heldReply(asked, gate, Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null))),
          Effect.succeed(present),
        ],
      });

      const earlier = yield* Effect.forkChild(session.jumpToPresent(ROOM));

      yield* Deferred.await(asked);
      yield* session.jumpToPresent(ROOM);
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.await(earlier);

      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
    }).pipe(Effect.provide(navigation)),
  );

  const stale = {
    lookup: { run: () => session.loadAround(ROOM, 7), cursor: "7" },
    jump: { run: () => session.jumpToPresent(ROOM), cursor: "present" },
  };

  for (const [name, request] of Object.entries(stale)) {
    it.effect(`keeps the newer jump's held arrivals when an earlier ${name} fails`, () =>
      Effect.gen(function* () {
        const staleAsked = yield* Deferred.make<void>();
        const staleGate = yield* Deferred.make<void>();
        const newerAsked = yield* Deferred.make<void>();
        const newerGate = yield* Deferred.make<void>();

        const failing = heldReply(staleAsked, staleGate, Effect.fail(down()));
        const newer = heldReply(newerAsked, newerGate, Effect.succeed(present));

        yield* showing(
          request.cursor === "present"
            ? { present: [failing, newer] }
            : { [request.cursor]: [failing], present: [newer] },
        );

        const earlier = yield* Effect.forkChild(request.run());

        yield* Deferred.await(staleAsked);

        const jump = yield* Effect.forkChild(session.jumpToPresent(ROOM));

        yield* Deferred.await(newerAsked);
        mutations.receiveMessage(messageFixture(11, ROOM));
        yield* Deferred.succeed(staleGate, undefined);
        yield* Fiber.await(earlier);

        expect(store.getState().timelines[ROOM]?.arrived).toEqual([11]);

        yield* Deferred.succeed(newerGate, undefined);
        yield* Fiber.await(jump);

        expect(store.getState().timelines[ROOM]?.ids).toEqual([10, 11]);
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
      }).pipe(Effect.provide(navigation)),
    );
  }
});

describe("a resync overtaken by a jump to the present", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const jumped = pageFixture([messageFixture(10, ROOM)], 9, null);

  /**
   * Waits for the jump's page to be asked for, then message 11 arrives live: the jump holds it.
   * Answers the jump's fiber.
   */
  const jumpWithArrival = (asked: Deferred.Deferred<void>) =>
    Effect.gen(function* () {
      const jump = yield* Effect.forkChild(session.jumpToPresent(ROOM));

      yield* Deferred.await(asked);
      mutations.receiveMessage(messageFixture(11, ROOM));
      expect(store.getState().timelines[ROOM]?.arrived).toEqual([11]);

      return jump;
    });

  const outcomes = {
    "lands late": Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
    fails: Effect.fail(down()),
  } satisfies Record<string, Effect.Effect<Page, ServerError>>;

  for (const [name, newest] of Object.entries(outcomes)) {
    it.effect(`keeps the jump's held arrivals when the resync ${name}`, () =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const resyncAsked = yield* Deferred.make<void>();
        const resyncGate = yield* Deferred.make<void>();
        const jumpAsked = yield* Deferred.make<void>();
        const jumpGate = yield* Deferred.make<void>();

        const pages = pagesByCursor({
          present: [
            Effect.succeed(pageFixture([messageFixture(8, ROOM)], 7, null)),
            heldReply(resyncAsked, resyncGate, newest),
            heldReply(jumpAsked, jumpGate, Effect.succeed(jumped)),
          ],
        });

        yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
        yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

        const socket = yield* startEngine(2);

        yield* session.openRoom(ROOM, null);
        expect(store.getState().timelines[ROOM]?.ids).toEqual([8]);

        yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
        yield* settleSync;
        yield* Deferred.await(resyncAsked);

        const jump = yield* jumpWithArrival(jumpAsked);

        yield* Deferred.succeed(resyncGate, undefined);
        yield* settleSync;

        expect(store.getState().timelines[ROOM]?.arrived).toEqual([11]);

        yield* Deferred.succeed(jumpGate, undefined);
        yield* Fiber.await(jump);
        yield* settleSync;

        expect(pages.asked).toEqual(["present", "present", "present"]);
        expect(store.getState().timelines[ROOM]?.ids).toEqual([10, 11]);
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
      }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
    );
  }

  const orders = {
    "before the jump lands": false,
    "after the jump lands": true,
  };

  for (const [name, jumpFirst] of Object.entries(orders)) {
    it.effect(`leaves the jump alone when the resync's history re-read returns ${name}`, () =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const refreshAsked = yield* Deferred.make<void>();
        const refreshGate = yield* Deferred.make<void>();
        const jumpAsked = yield* Deferred.make<void>();
        const jumpGate = yield* Deferred.make<void>();

        const history = pageFixture(
          [messageFixture(3, ROOM), messageFixture(4, ROOM), messageFixture(5, ROOM)],
          2,
          6,
        );

        // The visit opens around message 4, away from the present; the resync's newest page
        // leaves that window as it is and re-reads around its middle (4).
        const pages = pagesByCursor({
          "4": [
            Effect.succeed(history),
            heldReply(refreshAsked, refreshGate, Effect.succeed(history)),
          ],
          present: [
            Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
            heldReply(jumpAsked, jumpGate, Effect.succeed(jumped)),
          ],
        });

        yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
        yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

        const socket = yield* startEngine(2);

        yield* session.openRoom(ROOM, 4);
        expect(store.getState().timelines[ROOM]?.ids).toEqual([3, 4, 5]);

        yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
        yield* settleSync;
        yield* Deferred.await(refreshAsked);

        const jump = yield* jumpWithArrival(jumpAsked);

        if (jumpFirst) {
          yield* Deferred.succeed(jumpGate, undefined);
          yield* Fiber.await(jump);
          yield* Deferred.succeed(refreshGate, undefined);
          yield* settleSync;
        } else {
          yield* Deferred.succeed(refreshGate, undefined);
          yield* settleSync;

          expect(store.getState().timelines[ROOM]?.arrived).toEqual([11]);

          yield* Deferred.succeed(jumpGate, undefined);
          yield* Fiber.await(jump);
        }

        expect(pages.asked).toEqual(["4", "present", "4", "present"]);
        expect(store.getState().timelines[ROOM]?.ids).toEqual([10, 11]);
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
      }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
    );
  }
});

describe("a jump or lookup overtaken by a resync", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  /**
   * Opens the room at `focus` (the present when `null`), then runs `request` with its first page
   * held. A resync of the room takes the hold and lands meanwhile; then the held page answers.
   */
  const resyncDuring = (
    focus: number | null,
    replies: Record<string, readonly Effect.Effect<Page, ServerError>[]>,
    request: () => Effect.Effect<void, never, ApiClient>,
    asked: Deferred.Deferred<void>,
    gate: Deferred.Deferred<void>,
  ) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const pages = pagesByCursor(replies);

      yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const socket = yield* startEngine(2);

      yield* session.openRoom(ROOM, focus);

      const running = yield* Effect.forkChild(request());

      yield* Deferred.await(asked);
      yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
      yield* settleSync;
      yield* Deferred.succeed(gate, undefined);
      yield* settleSync;
      yield* Fiber.await(running);

      return pages.asked;
    });

  it.effect("looks the message up again once the resync's window lands without it", () =>
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();
      const around = pageFixture([messageFixture(7, ROOM)], 6, 8);

      const cursors = yield* resyncDuring(
        null,
        {
          present: [
            Effect.succeed(pageFixture([messageFixture(8, ROOM)], 7, null)),
            Effect.succeed(
              pageFixture([messageFixture(8, ROOM), messageFixture(9, ROOM)], 7, null),
            ),
          ],
          "7": [heldReply(asked, gate, Effect.succeed(around)), Effect.succeed(around)],
        },
        () => session.loadAround(ROOM, 7),
        asked,
        gate,
      );

      expect(cursors).toEqual(["present", "7", "present", "7"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([7]);
      expect(store.getState().messages[7]).toBeDefined();
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );

  it.effect("jumps again once the resync leaves the window away from the present", () =>
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();
      const jumped = pageFixture([messageFixture(10, ROOM)], 9, null);

      const history = pageFixture(
        [messageFixture(3, ROOM), messageFixture(4, ROOM), messageFixture(5, ROOM)],
        2,
        6,
      );

      const cursors = yield* resyncDuring(
        4,
        {
          "4": [Effect.succeed(history)],
          present: [
            heldReply(asked, gate, Effect.succeed(jumped)),
            Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
            Effect.succeed(jumped),
          ],
        },
        () => session.jumpToPresent(ROOM),
        asked,
        gate,
      );

      expect(cursors).toEqual(["4", "present", "present", "4", "present"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.after).toBeNull();
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );

  it.effect("drops a lookup waiting on the resync once a newer jump lands the present", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const lookupAsked = yield* Deferred.make<void>();
      const lookupGate = yield* Deferred.make<void>();
      const resyncAsked = yield* Deferred.make<void>();
      const resyncGate = yield* Deferred.make<void>();
      const around = pageFixture([messageFixture(7, ROOM)], 6, 8);

      const history = pageFixture(
        [messageFixture(3, ROOM), messageFixture(4, ROOM), messageFixture(5, ROOM)],
        2,
        6,
      );

      const pages = pagesByCursor({
        "4": [Effect.succeed(history), Effect.succeed(history)],
        "7": [heldReply(lookupAsked, lookupGate, Effect.succeed(around)), Effect.succeed(around)],
        present: [
          heldReply(
            resyncAsked,
            resyncGate,
            Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
          ),
          Effect.succeed(pageFixture([messageFixture(10, ROOM)], 9, null)),
        ],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const socket = yield* startEngine(2);

      yield* session.openRoom(ROOM, 4);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([3, 4, 5]);

      const lookup = yield* Effect.forkChild(session.loadAround(ROOM, 7));

      yield* Deferred.await(lookupAsked);
      yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
      yield* settleSync;
      yield* Deferred.await(resyncAsked);

      // The resync holds the arrivals, so the lookup's page waits for its window.
      yield* Deferred.succeed(lookupGate, undefined);
      yield* settleSync;

      yield* session.jumpToPresent(ROOM);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);

      yield* Deferred.succeed(resyncGate, undefined);
      yield* settleSync;
      yield* Fiber.await(lookup);
      yield* settleSync;

      expect(pages.asked.filter((cursor) => cursor === "7")).toEqual(["7"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.after).toBeNull();
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );
});

describe("a jump to the present before the detail, with no early page", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  /**
   * Opens a room with many unread (so no page goes out before the detail) over a window cached
   * from an earlier visit. Answers the opening fiber once the detail is asked for, the gate that
   * lets the detail come, and the cursors asked for.
   */
  const openManyUnread = (jump: Effect.Effect<Page, ServerError>) =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const detailAsked = yield* Deferred.make<void>();
      const detailGate = yield* Deferred.make<void>();

      showRow(UNREAD.count);
      mutations.applyPage(ROOM, pageFixture([messageFixture(2, ROOM)], 1, 3), "replace");

      const pages = pagesByCursor({
        present: [jump],
        "4": [Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5))],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        heldReply(detailAsked, detailGate, Effect.succeed(roomDetailFixture(ROOM, UNREAD))),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const opening = yield* Effect.forkChild(session.openRoom(ROOM, null));

      yield* Deferred.await(detailAsked);

      return { opening, detailGate, asked: pages.asked };
    });

  /** Lets the detail land and the visit reach its first page. */
  const detailLands = (gate: Deferred.Deferred<void>) =>
    Effect.gen(function* () {
      yield* Deferred.succeed(gate, undefined);

      while (store.getState().rooms[ROOM]?.detail == null) {
        yield* Effect.yieldNow;
      }

      yield* Effect.yieldNow;
    });

  it.effect("keeps the present a jump landed instead of asking at the divider", () =>
    Effect.gen(function* () {
      const { opening, detailGate, asked } = yield* openManyUnread(
        Effect.succeed(pageFixture([messageFixture(10, ROOM)], 9, null)),
      );

      yield* session.jumpToPresent(ROOM);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);

      yield* Deferred.succeed(detailGate, undefined);
      yield* Fiber.await(opening);

      expect(asked).toEqual(["present"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );

  const jumps = {
    lands: {
      reply: Effect.succeed(pageFixture([messageFixture(10, ROOM)], 9, null)),
      asked: ["present"],
      ids: [10],
    },
    fails: { reply: Effect.fail(down()), asked: ["present", "4"], ids: [4] },
  };

  for (const [name, jump] of Object.entries(jumps)) {
    it.effect(`waits for a jump still on its way, which then ${name}`, () =>
      Effect.gen(function* () {
        const jumpAsked = yield* Deferred.make<void>();
        const jumpGate = yield* Deferred.make<void>();

        const { opening, detailGate, asked } = yield* openManyUnread(
          heldReply(jumpAsked, jumpGate, jump.reply),
        );

        const jumping = yield* Effect.forkChild(session.jumpToPresent(ROOM));

        yield* Deferred.await(jumpAsked);
        yield* detailLands(detailGate);

        expect(asked).toEqual(["present"]);

        yield* Deferred.succeed(jumpGate, undefined);
        yield* Fiber.await(jumping);
        yield* Fiber.await(opening);

        expect(asked).toEqual(jump.asked);
        expect(store.getState().timelines[ROOM]?.ids).toEqual(jump.ids);
        expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
        expect(store.getState().rooms[ROOM]?.error).toBeNull();
      }).pipe(Effect.provide(navigation)),
    );
  }
});

describe("a first page asked for without the early one", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  it.effect("loads the page when membership pushes overtake every detail read", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const socket = yield* startEngine(2);
      const row = { ...sidebarRowFixture(ROOM, "general"), unreadCount: 2 };
      const held: Deferred.Deferred<void>[] = [];

      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Effect.gen(function* () {
          const gate = yield* Deferred.make<void>();

          held.push(gate);
          yield* Deferred.await(gate);

          return roomDetailFixture(ROOM);
        }),
      );
      yield* fake.route(`GET /rooms/${ROOM}/messages`, () =>
        Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
      );

      yield* Effect.forkChild(session.openRoom(ROOM, null));
      yield* settleSync;

      // Each read is overtaken by a membership push; the third lands its own detail.
      for (let seq = 1; seq <= 3; seq++) {
        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 5 + seq,
              topic: "user",
              type: "sidebar.row.upserted",
              data: {
                ...row,
                membership: {
                  ...row.membership,
                  involvement: seq % 2 === 1 ? "muted" : "mentions",
                },
              },
            },
          ],
        });
        yield* settleSync;

        const gate = held.shift();

        if (gate !== undefined) yield* Deferred.succeed(gate, undefined);

        yield* settleSync;
        yield* settleSync;
      }

      // The third read landed its own detail and first page.
      expect(store.getState().rooms[ROOM]?.status).toBe("ready");
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9]);

      // The last push's follow-up read lands as usual.
      for (let round = 0; round < 4 && held.length > 0; round++) {
        const gate = held.shift();

        if (gate !== undefined) yield* Deferred.succeed(gate, undefined);

        yield* settleSync;
        yield* settleSync;
      }

      yield* TestClock.adjust("5 seconds");

      expect(store.getState().rooms[ROOM]?.status).toBe("ready");
      expect(store.getState().timelines[ROOM]?.ids).toEqual([9]);
      expect(store.getState().timelines[ROOM]?.status).toBe("ready");
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );

  it.effect("loads the new focus when a 404 falls back to the current join's detail", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      const pages = pagesByCursor({
        "5": [Effect.succeed(pageFixture([messageFixture(5, ROOM)], 4, 6))],
        "6": [Effect.succeed(pageFixture([messageFixture(6, ROOM)], 5, 7))],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () =>
        Effect.fail(new NotFound({ message: "Room not found" })),
      );
      yield* fake.reply(`GET /rooms/${ROOM}/preview`, { id: ROOM, name: "general" });
      yield* fake.reply(`POST /rooms/${ROOM}/join`, {
        detail: roomDetailFixture(ROOM),
        row: sidebarRowFixture(ROOM, "general"),
      });
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      yield* session.openRoom(ROOM, 5);
      yield* session.joinOpenRoom(ROOM);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([5]);

      yield* session.closeRoom(ROOM);
      yield* session.openRoom(ROOM, 6);

      expect(store.getState().rooms[ROOM]?.detail).not.toBeNull();
      expect(store.getState().timelines[ROOM]?.ids).toEqual([6]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );
});

describe("a replacement started on an earlier visit", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  const UNREAD = { firstUnreadMessageId: 4, count: session.OPEN_AT_UNREAD_ABOVE + 5 };

  const replacements = {
    "a jump to the present": {
      run: () => session.jumpToPresent(ROOM),
      cursor: "present",
      page: pageFixture([messageFixture(10, ROOM)], 9, null),
    },
    "a message lookup": {
      run: () => session.loadAround(ROOM, 7),
      cursor: "7",
      page: pageFixture([messageFixture(7, ROOM)], 6, 8),
    },
  };

  const orders = {
    "lands before the new visit's detail": true,
    "is still on its way when the new visit's detail comes": false,
  };

  for (const [name, replacement] of Object.entries(replacements)) {
    for (const [order, landsFirst] of Object.entries(orders)) {
      it.effect(`opens the new visit at the divider when ${name} ${order}`, () =>
        Effect.gen(function* () {
          const fake = yield* FakeApi;
          const staleAsked = yield* Deferred.make<void>();
          const staleGate = yield* Deferred.make<void>();
          const detailAsked = yield* Deferred.make<void>();
          const detailGate = yield* Deferred.make<void>();
          let reads = 0;

          showRow(UNREAD.count);

          const pages = pagesByCursor({
            "4": [
              Effect.succeed(pageFixture([messageFixture(4, ROOM)], null, 5)),
              Effect.succeed(
                pageFixture([messageFixture(4, ROOM), messageFixture(5, ROOM)], null, 6),
              ),
            ],
            [replacement.cursor]: [
              heldReply(staleAsked, staleGate, Effect.succeed(replacement.page)),
            ],
          });

          // The first visit's detail comes at once; the second visit's waits for `detailGate`.
          yield* fake.route(`GET /rooms/${ROOM}`, () => {
            reads += 1;

            const detail = Effect.succeed(roomDetailFixture(ROOM, UNREAD));

            return reads === 1 ? detail : heldReply(detailAsked, detailGate, detail);
          });
          yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

          yield* session.openRoom(ROOM, null);
          expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);

          const stale = yield* Effect.forkChild(replacement.run());

          yield* Deferred.await(staleAsked);
          yield* session.closeRoom(ROOM);

          // The closed visit's replacement no longer holds the room's arrivals.
          expect(store.getState().timelines[ROOM]?.arrived).toBeNull();

          const reopening = yield* Effect.forkChild(session.openRoom(ROOM, null));

          yield* Deferred.await(detailAsked);

          if (landsFirst) {
            yield* Deferred.succeed(staleGate, undefined);
            yield* Fiber.await(stale);
            expect(store.getState().timelines[ROOM]?.ids).toEqual([4]);
          }

          yield* Deferred.succeed(detailGate, undefined);
          yield* Fiber.await(reopening);

          if (!landsFirst) {
            yield* Deferred.succeed(staleGate, undefined);
            yield* Fiber.await(stale);
          }

          expect(pages.asked).toEqual(["4", replacement.cursor, "4"]);
          expect(store.getState().timelines[ROOM]?.ids).toEqual([4, 5]);
          expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
        }).pipe(Effect.provide(navigation)),
      );
    }
  }

  it.effect("lands a jump made during the new visit", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      showRow(2);

      const pages = pagesByCursor({
        present: [
          Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
          Effect.succeed(pageFixture([messageFixture(9, ROOM)], 8, null)),
          Effect.succeed(pageFixture([messageFixture(10, ROOM)], 9, null)),
        ],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      yield* session.openRoom(ROOM, null);
      yield* session.closeRoom(ROOM);
      yield* session.openRoom(ROOM, null);
      yield* session.jumpToPresent(ROOM);

      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(navigation)),
  );
});

describe("a resync's history re-read overtaken by a message lookup", () => {
  afterEach(() => {
    mutations.reset();
    session.resetRoomVisits();
  });

  it.effect("keeps the lookup's window, itself away from the present", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const refreshAsked = yield* Deferred.make<void>();
      const refreshGate = yield* Deferred.make<void>();

      const history = pageFixture(
        [messageFixture(3, ROOM), messageFixture(4, ROOM), messageFixture(5, ROOM)],
        2,
        6,
      );

      // The visit opens around message 4, away from the present; the resync's newest page leaves
      // that window as it is and re-reads around its middle (4). The lookup lands message 10,
      // still away from the present, so only the count of landed windows tells them apart.
      const pages = pagesByCursor({
        "4": [
          Effect.succeed(history),
          heldReply(refreshAsked, refreshGate, Effect.succeed(history)),
        ],
        "10": [Effect.succeed(pageFixture([messageFixture(10, ROOM)], 9, 11))],
        present: [Effect.succeed(pageFixture([messageFixture(20, ROOM)], 19, null))],
      });

      yield* fake.route(`GET /rooms/${ROOM}`, () => Effect.succeed(roomDetailFixture(ROOM)));
      yield* fake.route(`GET /rooms/${ROOM}/messages`, pages.handler);

      const socket = yield* startEngine(2);

      yield* session.openRoom(ROOM, 4);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([3, 4, 5]);

      yield* socket.push({ t: "resync", topics: [`room:${ROOM}`], reason: "skipped" });
      yield* settleSync;
      yield* Deferred.await(refreshAsked);

      yield* session.loadAround(ROOM, 10);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.after).not.toBeNull();

      yield* Deferred.succeed(refreshGate, undefined);
      yield* settleSync;

      expect(pages.asked).toEqual(["4", "present", "4", "10"]);
      expect(store.getState().timelines[ROOM]?.ids).toEqual([10]);
      expect(store.getState().timelines[ROOM]?.arrived).toBeNull();
    }).pipe(Effect.provide(syncing), Effect.provideService(Random.Random, noJitter)),
  );
});

/** Jitter's random draw at 0.5 scales every delay by exactly 1. */
const noJitter: Random.Random = { nextIntUnsafe: () => 0, nextDoubleUnsafe: () => 0.5 };
