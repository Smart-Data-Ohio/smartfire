import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Exit, Fiber } from "effect";
import { TestClock } from "effect/testing";
import { vi } from "vitest";
import {
  Conflict,
  Forbidden,
  NetworkError,
  NotFound,
  ServerError,
  Validation,
} from "../api/errors.ts";
import {
  FakeApi,
  messageFixture,
  sidebarFixture,
  sidebarRowFixture,
  userFixture,
} from "../api/testing.ts";
import type { ActivityEventType } from "../gen/ActivityEventType.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ActivityState } from "../gen/ActivityState.ts";
import type { SavedItem } from "../gen/SavedItem.ts";
import type { ScheduledMessage } from "../gen/ScheduledMessage.ts";
import { activityListOf, activityLoadStart, canMarkAllActivityRead } from "../store/activity.ts";
import { savedItemForMessage, savedListOf } from "../store/saved-list.ts";
import { roomScheduledKey, scheduledListOf } from "../store/scheduled.ts";
import { mutations, store } from "../store/store.ts";
import * as activity from "./activity-actions.ts";
import * as saved from "./saved-actions.ts";
import * as scheduled from "./scheduled-actions.ts";
import * as session from "./session.ts";

const ROOM = 12;

/** A time on the test day, `minute` minutes past 09:00. */
function at(minute: number): string {
  return new Date(Date.UTC(2026, 9, 6, 9, minute, 0)).toISOString();
}

function item(
  id: number,
  minute: number,
  state: ActivityState = "unread",
  eventType: ActivityEventType = "mention",
): ActivityItem {
  return {
    id,
    eventType,
    state,
    readAt: state === "unread" ? null : at(minute),
    handledAt: state === "handled" ? at(minute) : null,
    createdAt: at(minute),
    updatedAt: at(minute),
    source: {
      sourceType: "message",
      sourceId: id * 10,
      roomId: ROOM,
      threadId: null,
      messageId: id * 10,
      eventId: null,
      creatorId: 2,
      title: "general",
      body: `Item ${id}`,
      occurredAt: at(minute),
      approvalStatus: null,
      budgetCap: null,
      path: `/rooms/${ROOM}/@${id * 10}`,
    },
  };
}

function savedItem(id: number, messageId: number, minute: number, done = false): SavedItem {
  return {
    id,
    messageId,
    status: done ? "done" : "in_progress",
    remindAt: null,
    remindedAt: null,
    createdAt: at(minute),
  };
}

function scheduledMessage(
  id: number,
  minute: number,
  extra: Partial<ScheduledMessage> = {},
): ScheduledMessage {
  return {
    id,
    roomId: ROOM,
    threadId: null,
    replyToMessageId: null,
    replyTarget: null,
    attachments: [],
    markdownSource: `Later ${id}`,
    excerpt: `Later ${id}`,
    sendAt: at(minute),
    state: "pending",
    sendable: true,
    sentAt: null,
    sentMessageId: null,
    droppedAt: null,
    dropReason: null,
    createdAt: at(0),
    ...extra,
  };
}

/** Unread 3 and 2, Handled 1, in All; the badge at 5. */
function seedInbox(): void {
  mutations.reset();
  mutations.landActivityPage(
    "all",
    "unread",
    {
      items: [item(3, 30), item(2, 20)],
      users: [userFixture(2)],
      unreadCount: 5,
      unreadRevision: 1,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      nextCursor: null,
    },
    "replace",
    activityLoadStart(store.getState(), "all", "unread"),
  );
  mutations.landActivityPage(
    "all",
    "handled",
    {
      items: [item(1, 10, "handled")],
      users: [],
      unreadCount: 5,
      unreadRevision: 1,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      nextCursor: null,
    },
    "replace",
    activityLoadStart(store.getState(), "all", "handled"),
  );
}

/** Saved items 2 (newest) and 1, in progress, in All and In progress; Done loaded empty. */
function seedSaved(): void {
  const items = [savedItem(2, 102, 20), savedItem(1, 101, 10)];

  const page = {
    items,
    messages: [messageFixture(102, ROOM), messageFixture(101, ROOM)],
    users: [userFixture(2)],
    conversations: [],
    nextCursor: null,
  };

  mutations.reset();
  mutations.landSavedPage("all", page, "replace", savedListOf(store.getState(), "all").generation);
  mutations.landSavedPage(
    "in_progress",
    page,
    "replace",
    savedListOf(store.getState(), "in_progress").generation,
  );
  mutations.landSavedPage(
    "done",
    { ...page, items: [], messages: [] },
    "replace",
    savedListOf(store.getState(), "done").generation,
  );
}

/** Pending 1 and 2 in Pending and the room's list; Past holds 9. */
function seedScheduled(): void {
  const pending = {
    scheduledMessages: [scheduledMessage(1, 10), scheduledMessage(2, 20)],
    conversations: [],
    nextCursor: null,
  };

  mutations.reset();
  mutations.landScheduledPage(
    "pending",
    pending,
    "replace",
    scheduledListOf(store.getState(), "pending").generation,
  );
  mutations.landScheduledPage(
    roomScheduledKey(ROOM),
    pending,
    "replace",
    scheduledListOf(store.getState(), roomScheduledKey(ROOM)).generation,
  );
  mutations.landScheduledPage(
    "past",
    {
      scheduledMessages: [
        scheduledMessage(9, 5, {
          state: "sent",
          sendable: false,
          sentAt: at(5),
          sentMessageId: 900,
        }),
      ],
      conversations: [],
      nextCursor: null,
    },
    "replace",
    scheduledListOf(store.getState(), "past").generation,
  );
}

const refuse = () => Effect.fail(new Forbidden({ message: "Not allowed" }));

function inboxIds(status: ActivityState): readonly number[] {
  return activityListOf(store.getState(), "all", status).ids;
}

describe("activity actions", () => {
  afterEach(() => mutations.reset());

  it.effect("move a handled item at once, then take the server's item and count", () =>
    Effect.gen(function* () {
      seedInbox();
      yield* TestClock.setTime(Date.UTC(2026, 9, 6, 10, 0, 0));

      const fake = yield* FakeApi;
      let during: readonly (readonly number[] | number | null)[] = [];

      yield* fake.route("PATCH /activity/3", (request) => {
        during = [inboxIds("unread"), inboxIds("handled"), store.getState().activity.unreadCount];

        expect(request.body).toEqual({ action: "handled" });

        return Effect.succeed({
          item: item(3, 30, "handled"),
          unreadCount: 9,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
      });

      const answered = yield* activity.setState(3, "handled");

      expect(during).toEqual([[2], [3, 1], 4]);
      expect(answered.state).toBe("handled");
      expect(inboxIds("handled")).toEqual([3, 1]);
      expect(store.getState().activity.unreadCount).toBe(9);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("put the item and the badge back when the server refuses", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.route("PATCH /activity/2", refuse);

      const failure = yield* Effect.flip(activity.setState(2, "read"));

      expect(failure.message).toBe("Not allowed");
      expect(inboxIds("unread")).toEqual([3, 2]);
      expect(store.getState().activity.items[2]?.state).toBe("unread");
      expect(store.getState().activity.unreadCount).toBe(5);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("open an item through its open route, marking it read", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.reply("POST /activity/3/open", {
        item: item(3, 30, "read"),
        unreadCount: 4,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });

      const opened = yield* activity.open(3);

      expect(opened.state).toBe("read");
      expect(inboxIds("unread")).toEqual([2]);
      expect(store.getState().activity.unreadCount).toBe(4);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("load a tab's pages with the cursor, stop at the last, and land a failure", () =>
    Effect.gen(function* () {
      mutations.reset();

      const fake = yield* FakeApi;

      yield* fake.route("GET /activity", (request) =>
        Effect.succeed(
          request.query?.before === "page-2"
            ? {
                items: [item(1, 10)],
                users: [],
                unreadCount: 2,
                unreadRevision: 1,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                nextCursor: null,
              }
            : {
                items: [item(2, 20)],
                users: [],
                unreadCount: 2,
                unreadRevision: 1,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                nextCursor: "page-2",
              },
        ),
      );

      yield* activity.load("mentions", "unread");
      yield* activity.loadMore("mentions", "unread");
      yield* activity.loadMore("mentions", "unread");

      const queries = (yield* fake.requests).map((request) => request.query);

      expect(activityListOf(store.getState(), "mentions", "unread").ids).toEqual([2, 1]);
      expect(queries).toEqual([
        { status: "unread", type: "mentions" },
        { status: "unread", type: "mentions", before: "page-2" },
      ]);

      yield* fake.route("GET /activity", () =>
        Effect.fail(new ServerError({ status: 500, message: "Down" })),
      );
      yield* activity.load("huddles", "read");

      expect(activityListOf(store.getState(), "huddles", "read")).toMatchObject({
        status: "error",
        error: "Down",
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("roll two failing changes back to the server's count, not to a snapshot", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;
      const gate = yield* Deferred.make<void>();
      let during: number | null = null;

      for (const id of [3, 2]) {
        yield* fake.route(`PATCH /activity/${id}`, () => {
          during = store.getState().activity.unreadCount;

          return Deferred.await(gate).pipe(Effect.andThen(refuse));
        });
      }

      const both = yield* Effect.forkChild(
        Effect.all([activity.setState(3, "read"), activity.setState(2, "read")], {
          concurrency: "unbounded",
          mode: "result",
        }),
      );

      yield* Effect.yieldNow;
      yield* Effect.yieldNow;

      expect(during).toBe(3);

      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.await(both);

      expect(store.getState().activity.unreadCount).toBe(5);
      expect(inboxIds("unread")).toEqual([3, 2]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a newer event when a refused change ends", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.route("PATCH /activity/2", () => {
        // Someone handled it elsewhere meanwhile.
        mutations.applyActivityItem(item(2, 50, "handled"), {
          unreadCount: 3,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });

        return refuse();
      });

      yield* Effect.flip(activity.setState(2, "read"));

      expect(store.getState().activity.items[2]?.state).toBe("handled");
      expect(inboxIds("handled")).toEqual([2, 1]);
      expect(store.getState().activity.unreadCount).toBe(3);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("ignore an older page's copy, and its count once a newer count landed", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.route("GET /activity", () => {
        mutations.applyActivityItem(item(3, 50, "read"), {
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });

        return Effect.succeed({
          items: [item(3, 30), item(2, 20)],
          users: [],
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        });
      });

      yield* activity.load("all", "unread");

      expect(store.getState().activity.items[3]?.state).toBe("read");
      expect(inboxIds("unread")).toEqual([2]);
      expect(store.getState().activity.unreadCount).toBe(4);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("drop a next page that lands after the list reloaded", () =>
    Effect.gen(function* () {
      mutations.reset();

      const fake = yield* FakeApi;

      yield* fake.reply("GET /activity", {
        items: [item(3, 30)],
        users: [],
        unreadCount: 2,
        unreadRevision: 1,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: "page-2",
      });
      yield* activity.load("all", "unread");

      yield* fake.route("GET /activity", () => {
        // A reload starts while this next page is on its way.
        mutations.setActivityListLoading("all", "unread", false);
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(4, 40)],
            users: [],
            unreadCount: 2,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        return Effect.succeed({
          items: [item(1, 10)],
          users: [],
          unreadCount: 2,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: "page-3",
        });
      });
      yield* activity.loadMore("all", "unread");

      expect(inboxIds("unread")).toEqual([4]);
      expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("refresh the badge", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.reply("GET /activity/unread_count", {
        unreadCount: 12,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });

      expect(yield* activity.loadUnreadCount()).toBe(12);
      expect(store.getState().activity.unreadCount).toBe(12);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  for (const confirmation of [
    "websocket",
    "same-time websocket",
    "page",
    "count-only snapshot",
    "removal",
  ] as const) {
    it.effect(`counts an optimistic read only once when a ${confirmation} confirms it`, () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        const read = item(3, confirmation === "same-time websocket" ? 30 : 40, "read");

        const snapshot = {
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        };

        expect(store.getState().activity.unreadCount).toBe(5);
        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({ item: read, ...snapshot }),
          ),
        );
        const changing = yield* Effect.forkChild(activity.setState(3, "read"));

        yield* Deferred.await(started);
        expect(store.getState().activity.unreadCount).toBe(4);

        if (confirmation === "count-only snapshot") {
          yield* fake.reply("GET /activity/unread_count", snapshot);
          yield* activity.loadUnreadCount();
        } else if (confirmation === "page") {
          yield* fake.reply("GET /activity", {
            items: [read],
            users: [],
            ...snapshot,
            nextCursor: null,
          });
          yield* activity.load("all", "read");
        } else {
          mutations.applyEvents(
            confirmation === "removal"
              ? [{ seq: 1, topic: "user", type: "activity.removed", data: { id: 3, ...snapshot } }]
              : [
                  {
                    seq: 1,
                    topic: "user",
                    type: "activity.item",
                    data: { item: read, ...snapshot },
                  },
                ],
            0,
          );
        }

        expect(store.getState().activity.unreadCount).toBe(4);
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(changing);
        expect(store.getState().activity.unreadCount).toBe(4);

        if (confirmation === "removal") {
          expect(store.getState().activity.items[3]).toBeUndefined();
        }
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  for (const outcome of ["reply", "failure"] as const) {
    it.effect(`keeps the newest count-only increase after a pending read's ${outcome}`, () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        const counts = [store.getState().activity.unreadCount];

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(
              outcome === "failure"
                ? refuse()
                : Effect.succeed({
                    item: item(3, 40, "read"),
                    unreadCount: 4,
                    unreadRevision: 2,
                    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  }),
            ),
          ),
        );
        const changing = yield* Effect.forkChild(Effect.exit(activity.setState(3, "read")));

        yield* Deferred.await(started);
        counts.push(store.getState().activity.unreadCount);
        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 6,
          unreadRevision: 4,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* activity.loadUnreadCount();
        counts.push(store.getState().activity.unreadCount);
        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 3,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* activity.loadUnreadCount();
        counts.push(store.getState().activity.unreadCount);
        yield* Deferred.succeed(release, undefined);
        const result = yield* Fiber.join(changing);

        counts.push(store.getState().activity.unreadCount);
        expect(result._tag).toBe(outcome === "reply" ? "Success" : "Failure");
        expect(counts).toEqual([5, 4, 4, 4, 6]);
        expect(store.getState().activity.serverUnread?.unreadRevision).toBe(4);
        expect(store.getState().activity.deferredUnread).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  it.effect("reconciles an already-read confirmation at the same count revision", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;

      expect(store.getState().activity.unreadCount).toBe(5);
      yield* fake.route("PATCH /activity/3", () => {
        expect(store.getState().activity.unreadCount).toBe(4);

        const reply = {
          item: item(3, 30, "read"),
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        };

        mutations.applyActivityItem(reply.item, reply);
        expect(store.getState().activity.unreadCount).toBe(5);

        return Effect.succeed(reply);
      });
      yield* activity.setState(3, "read");
      expect(store.getState().activity.unreadCount).toBe(5);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("reconciles only the confirmed item while another optimistic read is pending", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const firstStarted = yield* Deferred.make<void>();
      const firstRelease = yield* Deferred.make<void>();
      const secondStarted = yield* Deferred.make<void>();
      const secondRelease = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(firstStarted, undefined).pipe(
          Effect.andThen(Deferred.await(firstRelease)),
          Effect.as({
            item: item(3, 40, "read"),
            unreadCount: 4,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      yield* fake.route("PATCH /activity/2", () =>
        Deferred.succeed(secondStarted, undefined).pipe(
          Effect.andThen(Deferred.await(secondRelease)),
          Effect.as({
            item: item(2, 50, "read"),
            unreadCount: 3,
            unreadRevision: 4,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );

      expect(store.getState().activity.unreadCount).toBe(5);
      const first = yield* Effect.forkChild(activity.setState(3, "read"));

      yield* Deferred.await(firstStarted);
      expect(store.getState().activity.unreadCount).toBe(4);
      const second = yield* Effect.forkChild(activity.setState(2, "read"));

      yield* Deferred.await(secondStarted);
      expect(store.getState().activity.unreadCount).toBe(3);
      yield* fake.reply("GET /activity/unread_count", {
        unreadCount: 3,
        unreadRevision: 4,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* activity.loadUnreadCount();
      expect(store.getState().activity.unreadCount).toBe(3);
      // This page's item predates the pending read, although its count is newer.
      yield* fake.reply("GET /activity", {
        items: [item(3, 20, "read")],
        users: [],
        unreadCount: 5,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      });
      yield* activity.load("all", "read");
      expect(store.getState().activity.unreadCount).toBe(3);
      mutations.applyActivityItem(item(3, 40, "read"), {
        unreadCount: 4,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      expect(store.getState().activity.unreadCount).toBe(3);
      expect(store.getState().activity.deferredUnread?.unreadRevision).toBe(4);
      yield* Deferred.succeed(firstRelease, undefined);
      yield* Fiber.join(first);
      expect(store.getState().activity.unreadCount).toBe(3);
      yield* Deferred.succeed(secondRelease, undefined);
      yield* Fiber.join(second);
      expect(store.getState().activity.unreadCount).toBe(3);
      expect(store.getState().activity.deferredUnread).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("never subtracts a read twice when replies settle in reverse order", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const firstStarted = yield* Deferred.make<void>();
      const firstRelease = yield* Deferred.make<void>();
      const secondStarted = yield* Deferred.make<void>();
      const secondRelease = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(firstStarted, undefined).pipe(
          Effect.andThen(Deferred.await(firstRelease)),
          Effect.as({
            item: item(3, 40, "read"),
            unreadCount: 4,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      yield* fake.route("PATCH /activity/2", () =>
        Deferred.succeed(secondStarted, undefined).pipe(
          Effect.andThen(Deferred.await(secondRelease)),
          Effect.as({
            item: item(2, 50, "read"),
            unreadCount: 3,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );

      expect(store.getState().activity.unreadCount).toBe(5);
      const first = yield* Effect.forkChild(activity.setState(3, "read"));

      yield* Deferred.await(firstStarted);
      expect(store.getState().activity.unreadCount).toBe(4);
      const second = yield* Effect.forkChild(activity.setState(2, "read"));

      yield* Deferred.await(secondStarted);
      expect(store.getState().activity.unreadCount).toBe(3);
      yield* fake.reply("GET /activity/unread_count", {
        unreadCount: 3,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* activity.loadUnreadCount();
      expect(store.getState().activity.unreadCount).toBe(3);
      yield* Deferred.succeed(secondRelease, undefined);
      yield* Fiber.join(second);
      expect(store.getState().activity.unreadCount).toBe(3);
      yield* Deferred.succeed(firstRelease, undefined);
      yield* Fiber.join(first);
      expect(store.getState().activity.unreadCount).toBe(3);
      expect(store.getState().activity.pendingUnread).toEqual({});
      expect(store.getState().activity.deferredUnread).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  for (const outcome of ["failure", "interruption"] as const) {
    for (const sameTime of [false, true]) {
      it.effect(`retains a confirmed read after HTTP ${outcome} (same timestamp=${sameTime})`, () =>
        Effect.gen(function* () {
          seedInbox();
          const fake = yield* FakeApi;
          const firstStarted = yield* Deferred.make<void>();
          const firstRelease = yield* Deferred.make<void>();
          const secondStarted = yield* Deferred.make<void>();
          const secondRelease = yield* Deferred.make<void>();
          const read = item(3, sameTime ? 30 : 40, "read");

          yield* fake.route("PATCH /activity/3", () =>
            Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(firstRelease)),
              Effect.andThen(refuse()),
            ),
          );
          yield* fake.route("PATCH /activity/2", () =>
            Deferred.succeed(secondStarted, undefined).pipe(
              Effect.andThen(Deferred.await(secondRelease)),
              Effect.andThen(refuse()),
            ),
          );

          expect(store.getState().activity.unreadCount).toBe(5);
          const first = yield* Effect.forkChild(Effect.exit(activity.setState(3, "read")));

          yield* Deferred.await(firstStarted);
          expect(store.getState().activity.unreadCount).toBe(4);
          const second = yield* Effect.forkChild(Effect.exit(activity.setState(2, "read")));

          yield* Deferred.await(secondStarted);
          expect(store.getState().activity.unreadCount).toBe(3);
          mutations.applyActivityItem(read, {
            unreadCount: 4,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          expect(store.getState().activity.unreadCount).toBe(3);
          expect(store.getState().activity.serverUnread?.unreadRevision).toBe(1);
          expect(store.getState().activity.deferredUnread?.unreadRevision).toBe(2);

          if (outcome === "failure") {
            yield* Deferred.succeed(firstRelease, undefined);
            expect((yield* Fiber.join(first))._tag).toBe("Failure");
          } else {
            yield* Fiber.interrupt(first);
          }

          expect(store.getState().activity.unreadCount).toBe(3);
          expect(store.getState().activity.items[3]).toEqual(read);
          expect(Object.values(store.getState().activity.pendingUnread)).toContainEqual(
            expect.objectContaining({ itemId: 3, delta: -1, coveredAtRevision: 2, settled: true }),
          );
          yield* fake.route("PATCH /activity/3", () => {
            expect(store.getState().activity.unreadCount).toBe(3);

            return Effect.succeed({
              item: read,
              unreadCount: 4,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            });
          });
          yield* activity.setState(3, "read");
          expect(store.getState().activity.unreadCount).toBe(3);
          expect(store.getState().activity.items[3]).toEqual(read);
          expect(
            Object.values(store.getState().activity.pendingUnread).filter(
              (change) => change.itemId === 3,
            ),
          ).toHaveLength(1);
          yield* Deferred.succeed(secondRelease, undefined);
          expect((yield* Fiber.join(second))._tag).toBe("Failure");
          expect(store.getState().activity.unreadCount).toBe(4);
          expect(store.getState().activity.items[2]?.state).toBe("unread");
          expect(store.getState().activity.pendingUnread).toEqual({});
          expect(store.getState().activity.deferredUnread).toBeNull();
        }).pipe(Effect.provide(FakeApi.layerClient)),
      );
    }
  }

  it.effect("does not count a retry of an equal-timestamp confirmed read twice", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const firstStarted = yield* Deferred.make<void>();
      const firstRelease = yield* Deferred.make<void>();
      const secondStarted = yield* Deferred.make<void>();
      const secondRelease = yield* Deferred.make<void>();
      const read = item(3, 30, "read");

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(firstStarted, undefined).pipe(
          Effect.andThen(Deferred.await(firstRelease)),
          Effect.andThen(refuse()),
        ),
      );
      yield* fake.route("PATCH /activity/2", () =>
        Deferred.succeed(secondStarted, undefined).pipe(
          Effect.andThen(Deferred.await(secondRelease)),
          Effect.andThen(refuse()),
        ),
      );
      const first = yield* Effect.forkChild(Effect.exit(activity.setState(3, "read")));

      yield* Deferred.await(firstStarted);
      const second = yield* Effect.forkChild(Effect.exit(activity.setState(2, "read")));

      yield* Deferred.await(secondStarted);
      mutations.applyActivityItem(read, {
        unreadCount: 4,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* Deferred.succeed(firstRelease, undefined);
      yield* Fiber.join(first);
      const counts = [store.getState().activity.unreadCount];

      yield* fake.route("PATCH /activity/3", () => {
        counts.push(store.getState().activity.unreadCount);

        return Effect.succeed({
          item: read,
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
      });
      yield* activity.setState(3, "read");
      counts.push(store.getState().activity.unreadCount);
      expect(counts).toEqual([3, 3, 3]);
      expect(
        Object.values(store.getState().activity.pendingUnread).filter(
          (change) => change.itemId === 3,
        ),
      ).toHaveLength(1);
      yield* Deferred.succeed(secondRelease, undefined);
      yield* Fiber.join(second);
      expect(store.getState().activity.unreadCount).toBe(4);
      expect(store.getState().activity.pendingUnread).toEqual({});
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "composes a confirmed read with a subsequent local unread while another read is pending",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const firstRelease = yield* Deferred.make<void>();
        const secondStarted = yield* Deferred.make<void>();
        const secondRelease = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(firstStarted, undefined).pipe(
            Effect.andThen(Deferred.await(firstRelease)),
            Effect.andThen(refuse()),
          ),
        );
        yield* fake.route("PATCH /activity/2", () =>
          Deferred.succeed(secondStarted, undefined).pipe(
            Effect.andThen(Deferred.await(secondRelease)),
            Effect.andThen(refuse()),
          ),
        );
        const first = yield* Effect.forkChild(Effect.exit(activity.setState(3, "read")));

        yield* Deferred.await(firstStarted);
        const second = yield* Effect.forkChild(Effect.exit(activity.setState(2, "read")));

        yield* Deferred.await(secondStarted);
        mutations.applyActivityItem(item(3, 30, "read"), {
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* Deferred.succeed(firstRelease, undefined);
        yield* Fiber.join(first);
        const counts = [store.getState().activity.unreadCount];

        yield* fake.route("PATCH /activity/3", () => {
          counts.push(store.getState().activity.unreadCount);

          const reply = {
            item: item(3, 30),
            unreadCount: 5,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          };

          mutations.applyActivityItem(reply.item, reply);
          counts.push(store.getState().activity.unreadCount);

          return Effect.succeed(reply);
        });
        yield* activity.setState(3, "unread");
        counts.push(store.getState().activity.unreadCount);
        expect(counts).toEqual([3, 4, 4, 4]);
        expect(store.getState().activity.items[3]?.state).toBe("unread");
        yield* Deferred.succeed(secondRelease, undefined);
        yield* Fiber.join(second);
        expect(store.getState().activity.unreadCount).toBe(5);
        expect(store.getState().activity.pendingUnread).toEqual({});
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("absorbs an already-counted no-op read while another read is unresolved", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            item: item(3, 40, "read"),
            unreadCount: 4,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      expect(store.getState().activity.unreadCount).toBe(5);
      const first = yield* Effect.forkChild(activity.setState(3, "read"));

      yield* Deferred.await(started);
      expect(store.getState().activity.unreadCount).toBe(4);
      yield* fake.route("PATCH /activity/2", () => {
        expect(store.getState().activity.unreadCount).toBe(3);

        // This item's read already belongs to the installed revision; the PATCH is a no-op.
        return Effect.succeed({
          item: item(2, 20, "read"),
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
      });
      yield* activity.setState(2, "read");
      expect(store.getState().activity.unreadCount).toBe(4);
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(first);
      expect(store.getState().activity.unreadCount).toBe(4);
      expect(store.getState().activity.pendingUnread).toEqual({});
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("releases the newest held count after a read stalls for 15 seconds", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
      );
      const changing = yield* Effect.forkChild(Effect.exit(activity.setState(3, "read")));

      yield* Deferred.await(started);
      expect(store.getState().activity.unreadCount).toBe(4);
      yield* fake.reply("GET /activity/unread_count", {
        unreadCount: 6,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* activity.loadUnreadCount();
      expect(store.getState().activity.unreadCount).toBe(4);
      const refreshStarted = yield* Deferred.make<void>();
      const refreshRelease = yield* Deferred.make<void>();

      yield* fake.route("GET /activity/unread_count", () =>
        Deferred.succeed(refreshStarted, undefined).pipe(
          Effect.andThen(Deferred.await(refreshRelease)),
          Effect.as({
            unreadCount: 5,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      yield* TestClock.adjust("14999 millis");
      expect(store.getState().activity.unreadCount).toBe(4);
      yield* TestClock.adjust("1 millis");
      expect(store.getState().activity.unreadCount).toBe(6);
      expect((yield* Fiber.join(changing))._tag).toBe("Failure");
      expect(store.getState().activity.pendingUnread).toEqual({});
      expect(store.getState().activity.items[3]?.state).toBe("unread");
      yield* Deferred.await(refreshStarted);
      yield* Deferred.succeed(refreshRelease, undefined);
      yield* TestClock.adjust("20 millis");
      expect(store.getState().activity.unreadCount).toBe(6);
      yield* fake.reply("PATCH /activity/3", {
        item: item(3, 40, "read"),
        unreadCount: 5,
        unreadRevision: 4,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* activity.setState(3, "read");
      expect(store.getState().activity.unreadCount).toBe(5);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "clears 40 items without double subtraction as every reply arrives in reverse order",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        const fake = yield* FakeApi;
        const items = Array.from({ length: 40 }, (_, index) => item(index + 1, index));
        // Three other unread items keep a zero clamp from hiding incorrect intermediate counts.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items,
            users: [],
            unreadCount: 43,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );
        const changes = [];

        for (const [index, current] of items.entries()) {
          const started = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();

          yield* fake.route(`PATCH /activity/${current.id}`, () =>
            Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as({
                item: item(current.id, 60 + index, "handled"),
                unreadCount: 42 - index,
                unreadRevision: 2 + index,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              }),
            ),
          );
          const changing = yield* Effect.forkChild(activity.setState(current.id, "handled"));

          yield* Deferred.await(started);
          expect(store.getState().activity.unreadCount).toBe(42 - index);
          changes.push({ release, changing });
        }

        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 3,
          unreadRevision: 41,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* activity.loadUnreadCount();
        expect(store.getState().activity.unreadCount).toBe(3);

        for (const { release, changing } of changes.reverse()) {
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(changing);
          expect(store.getState().activity.unreadCount).toBe(3);
        }

        expect(inboxIds("unread")).toEqual([]);
        expect(store.getState().activity.pendingUnread).toEqual({});
        expect(store.getState().activity.deferredUnread).toBeNull();
        expect((yield* fake.requests).filter((request) => request.method === "PATCH")).toHaveLength(
          40,
        );
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("rejects a stale matching item when a newer opposite state is already held", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            item: item(3, 60, "read"),
            unreadCount: 4,
            unreadRevision: 4,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      expect(store.getState().activity.unreadCount).toBe(5);
      const changing = yield* Effect.forkChild(activity.setState(3, "read"));

      yield* Deferred.await(started);
      expect(store.getState().activity.unreadCount).toBe(4);
      mutations.applyActivityItem(item(3, 50), {
        unreadCount: 5,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      expect(store.getState().activity.unreadCount).toBe(4);
      mutations.applyActivityItem(item(3, 40, "read"), {
        unreadCount: 5,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      expect(store.getState().activity.items[3]?.state).toBe("unread");
      expect(store.getState().activity.unreadCount).toBe(4);
      mutations.applyActivityItem(item(3, 60, "read"), {
        unreadCount: 4,
        unreadRevision: 4,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      expect(store.getState().activity.unreadCount).toBe(4);
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(changing);
      expect(store.getState().activity.unreadCount).toBe(4);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "keeps a removed item absent when a delayed reply carries an unrelated newer count",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              item: item(3, 40, "read"),
              unreadCount: 5,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        expect(store.getState().activity.unreadCount).toBe(5);
        const changing = yield* Effect.forkChild(activity.setState(3, "read"));

        yield* Deferred.await(started);
        expect(store.getState().activity.unreadCount).toBe(4);
        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.removed",
              data: {
                id: 3,
                unreadCount: 4,
                unreadRevision: 2,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          ],
          0,
        );
        expect(store.getState().activity.unreadCount).toBe(4);
        mutations.setActivityUnreadCount({
          unreadCount: 5,
          unreadRevision: 3,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        expect(store.getState().activity.unreadCount).toBe(5);
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(changing);
        expect(store.getState().activity.unreadCount).toBe(5);
        expect(store.getState().activity.items[3]).toBeUndefined();
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a cleared inbox at zero when the boot count arrives late", () =>
    Effect.gen(function* () {
      mutations.reset();

      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      yield* fake.route("GET /activity/unread_count", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            unreadCount: 10,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );

      const boot = yield* Effect.forkChild(activity.loadUnreadCount());

      yield* Deferred.await(started);
      mutations.landActivityPage(
        "all",
        "unread",
        {
          items: [item(2, 20)],
          users: [],
          unreadCount: 1,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        },
        "replace",
        activityLoadStart(store.getState(), "all", "unread"),
      );
      yield* fake.reply("PATCH /activity/2", {
        item: item(2, 30, "handled"),
        unreadCount: 0,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });
      yield* activity.setState(2, "handled");

      expect(store.getState().activity.unreadCount).toBe(0);

      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(boot);

      expect(inboxIds("unread")).toEqual([]);
      expect(store.getState().activity.unreadCount).toBe(0);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a newer count when an older state reply arrives after an event", () =>
    Effect.gen(function* () {
      seedInbox();

      const fake = yield* FakeApi;

      yield* fake.route("PATCH /activity/2", () => {
        mutations.applyActivityItem(item(2, 50, "handled"), {
          unreadCount: 0,
          unreadRevision: 3,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });

        return Effect.succeed({
          item: item(2, 40, "read"),
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
      });
      yield* activity.setState(2, "read");

      expect(store.getState().activity.items[2]?.state).toBe("handled");
      expect(store.getState().activity.unreadCount).toBe(0);
      expect(store.getState().activity.pendingUnread).toEqual({});
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("reconcile concurrent clears whose replies arrive in reverse order", () =>
    Effect.gen(function* () {
      mutations.reset();
      mutations.landActivityPage(
        "all",
        "unread",
        {
          items: [item(3, 30), item(2, 20)],
          users: [],
          unreadCount: 2,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        },
        "replace",
        activityLoadStart(store.getState(), "all", "unread"),
      );

      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            item: item(3, 40, "handled"),
            unreadCount: 1,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        ),
      );
      yield* fake.reply("PATCH /activity/2", {
        item: item(2, 50, "read"),
        unreadCount: 0,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      });

      const first = yield* Effect.forkChild(activity.setState(3, "handled"));

      yield* Deferred.await(started);
      yield* activity.setState(2, "read");
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(first);

      expect(inboxIds("unread")).toEqual([]);
      expect(store.getState().activity.unreadCount).toBe(0);
      expect(store.getState().activity.pendingUnread).toEqual({});
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  for (const freshFirst of [true, false]) {
    it.effect(
      `keeps the fresh count when overlapping GETs return ${freshFirst ? "fresh" : "old"} first`,
      () =>
        Effect.gen(function* () {
          seedInbox();

          const fake = yield* FakeApi;
          const started = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();

          yield* fake.route("GET /activity/unread_count", () =>
            Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as({
                unreadCount: 10,
                unreadRevision: 2,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              }),
            ),
          );

          const older = yield* Effect.forkChild(activity.loadUnreadCount());

          yield* Deferred.await(started);
          const newerStarted = yield* Deferred.make<void>();
          const newerRelease = yield* Deferred.make<void>();

          yield* fake.route("GET /activity/unread_count", () =>
            Deferred.succeed(newerStarted, undefined).pipe(
              Effect.andThen(Deferred.await(newerRelease)),
              Effect.as({
                unreadCount: 7,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              }),
            ),
          );
          const newer = yield* Effect.forkChild(activity.loadUnreadCount());

          yield* Deferred.await(newerStarted);

          if (freshFirst) {
            yield* Deferred.succeed(newerRelease, undefined);
            yield* Fiber.join(newer);
            expect(store.getState().activity.unreadCount).toBe(7);
          }

          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(older);

          if (!freshFirst) {
            yield* Deferred.succeed(newerRelease, undefined);
            yield* Fiber.join(newer);
          }

          expect(store.getState().activity.serverUnread).toEqual({
            unreadCount: 7,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          expect(
            (yield* fake.requests).filter((request) => request.path === "/activity/unread_count"),
          ).toHaveLength(2);
        }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  for (const newerKind of ["badge", "page", "write"]) {
    it.effect(`orders newer server counts from a ${newerKind} before an older refresh`, () =>
      Effect.gen(function* () {
        mutations.setActivityUnreadCount({
          unreadCount: 0,
          unreadRevision: 7,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        yield* fake.route("GET /activity/unread_count", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 7,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        const older = yield* Effect.forkChild(activity.loadUnreadCount());
        yield* Deferred.await(started);

        if (newerKind === "badge") {
          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 1,
            unreadRevision: 8,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* activity.loadUnreadCount();
        } else if (newerKind === "page") {
          yield* fake.reply("GET /activity", {
            items: [item(3, 30)],
            users: [],
            nextCursor: null,
            unreadCount: 1,
            unreadRevision: 8,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* activity.load("all", "unread");
        } else {
          yield* fake.reply("PATCH /activity/3", {
            item: item(3, 30),
            unreadCount: 1,
            unreadRevision: 8,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* activity.setState(3, "unread");
        }

        expect(store.getState().activity.unreadCount).toBe(1);
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(older);
        expect(store.getState().activity.unreadCount).toBe(1);
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  it.effect(
    "accepts a legitimate increase from a blocked count GET after an older page lands",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("GET /activity/unread_count", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 6,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        const count = yield* Effect.forkChild(activity.loadUnreadCount());

        yield* Deferred.await(started);
        mutations.applyActivityItem(item(3, 50, "read"), {
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* fake.reply("GET /activity", {
          items: [item(3, 30), item(2, 20)],
          users: [],
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        });
        yield* activity.load("all", "unread");
        expect(store.getState().activity.unreadCount).toBe(4);

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(count);
        expect(store.getState().activity.unreadCount).toBe(6);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  for (const concurrent of ["arrival", "other-tab item", "other-tab removal"]) {
    it.effect(`keeps a ${concurrent} count that races a delayed clear reply`, () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              item: item(3, 40, "read"),
              unreadCount: 4,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        const clearing = yield* Effect.forkChild(activity.setState(3, "read"));

        yield* Deferred.await(started);
        const unreadCount = concurrent === "arrival" ? 5 : 3;

        mutations.applyEvents(
          concurrent === "other-tab removal"
            ? [
                {
                  seq: 1,
                  topic: "user",
                  type: "activity.removed",
                  data: {
                    id: 2,
                    unreadCount,
                    unreadRevision: 3,
                    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  },
                },
              ]
            : [
                {
                  seq: 1,
                  topic: "user",
                  type: "activity.item",
                  data: {
                    item: concurrent === "arrival" ? item(4, 50) : item(2, 50, "handled"),
                    unreadCount,
                    unreadRevision: 3,
                    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  },
                },
              ],
          Date.parse(at(50)),
        );
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(clearing);

        expect(store.getState().activity.unreadCount).toBe(unreadCount);
        expect(store.getState().activity.pendingUnread).toEqual({});
        expect((yield* fake.requests).map((request) => request.path)).toEqual(["/activity/3"]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  it.effect(
    "markAllRead clears the badge and loaded unread items at once, and settles on reply",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);
        expect(store.getState().activity.unreadCount).toBe(0);
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
        expect(store.getState().activity.items[3]?.state).toBe("read");
        expect(store.getState().activity.items[2]?.state).toBe("read");

        yield* Deferred.succeed(release, undefined);
        const count = yield* Fiber.join(running);

        expect(count).toBe(0);
        expect(store.getState().activity.unreadCount).toBe(0);
        expect(store.getState().activity.pendingAllRead).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("markAllRead rolls back untouched items and badge on server failure", () =>
    Effect.gen(function* () {
      seedInbox();
      const fake = yield* FakeApi;

      yield* fake.route("POST /activity/read", () =>
        Effect.fail(new NetworkError({ message: "offline" })),
      );

      const exit = yield* Effect.exit(activity.markAllRead());

      expect(Exit.isFailure(exit)).toBe(true);
      expect(store.getState().activity.unreadCount).toBe(5);
      expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([3, 2]);
      expect(store.getState().activity.items[3]?.state).toBe("unread");
      expect(store.getState().activity.items[2]?.state).toBe("unread");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("activity.read sync event clears specific items or all items across tabs", () => {
    seedInbox();

    mutations.applyEvents(
      [
        {
          seq: 1,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: [3],
            readAt: at(45),
            readRevision: 2,
            unreadCount: 4,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(45)),
    );

    expect(store.getState().activity.unreadCount).toBe(4);
    expect(store.getState().activity.items[3]?.state).toBe("read");
    expect(store.getState().activity.items[2]?.state).toBe("unread");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([2]);

    mutations.applyEvents(
      [
        {
          seq: 2,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: null,
            readAt: at(50),
            readRevision: 3,
            unreadCount: 0,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(50)),
    );

    expect(store.getState().activity.unreadCount).toBe(0);
    expect(store.getState().activity.items[2]?.state).toBe("read");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
  });

  it("older Inbox page and older activity.item never restore rows cleared by inbox-wide or room-targeted reads", () => {
    mutations.reset();
    const inboxStart = activityLoadStart(store.getState(), "all", "unread");

    // Inbox-wide read commits at revision 6 before an older revision-5 page arrives.
    mutations.applyEvents(
      [
        {
          seq: 1,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: null,
            readAt: at(55),
            readRevision: 6,
            unreadCount: 0,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(55)),
    );

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(99, 50)],
        users: [userFixture(2)],
        unreadCount: 1,
        unreadRevision: 5,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: "older-cursor",
      },
      "replace",
      inboxStart,
    );

    expect(store.getState().activity.unreadCount).toBe(0);
    expect(store.getState().activity.items[99]?.state).toBe("read");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
    expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();

    // Now test room/thread-targeted read (itemIds: [98]) at revision 10 followed by an older rev-9 page and event.
    mutations.reset();
    const targetedStart = activityLoadStart(store.getState(), "all", "unread");

    mutations.applyEvents(
      [
        {
          seq: 2,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: [98],
            readAt: at(56),
            readRevision: 10,
            unreadCount: 1,
            unreadRevision: 10,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(56)),
    );

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(98, 52), item(97, 51)],
        users: [userFixture(2)],
        unreadCount: 2,
        unreadRevision: 9,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      targetedStart,
    );

    expect(store.getState().activity.items[98]?.state).toBe("read");
    expect(store.getState().activity.items[97]?.state).toBe("unread");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([97]);

    // An older activity.item for 98 (rev 9) also cannot restore it to unread.
    mutations.applyEvents(
      [
        {
          seq: 3,
          topic: "user",
          type: "activity.item",
          data: {
            item: item(98, 52),
            unreadCount: 2,
            unreadRevision: 9,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(57)),
    );

    expect(store.getState().activity.items[98]?.state).toBe("read");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([97]);
  });

  it("same-millisecond newer mention is not clobbered by an older bulk read carrying a later count snapshot", () => {
    mutations.reset();
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 9,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    // Newer mention commits at revision 11 at the exact same timestamp as the older bulk read.
    mutations.applyEvents(
      [
        {
          seq: 1,
          topic: "user",
          type: "activity.item",
          data: {
            item: item(77, 60),
            unreadCount: 1,
            unreadRevision: 11,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
        {
          seq: 2,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: null,
            readAt: at(60),
            readRevision: 10,
            unreadCount: 1,
            unreadRevision: 11,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        },
      ],
      Date.parse(at(60)),
    );

    expect(store.getState().activity.unreadCount).toBe(1);
    expect(store.getState().activity.items[77]?.state).toBe("unread");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([77]);
  });

  it.effect(
    "markAllRead settles using server evaluatedAt rather than a skewed browser clock so subsequent server unread applies",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const serverNow = Date.UTC(2026, 9, 10, 12, 0, 0);
        const nowSpy = vi.spyOn(Date, "now").mockReturnValue(serverNow + 30_000);

        try {
          yield* fake.route("POST /activity/read", () =>
            Effect.succeed({
              unreadCount: 0,
              unreadRevision: 5,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          );

          yield* activity.markAllRead();
        } finally {
          nowSpy.mockRestore();
        }

        expect(store.getState().activity.items[3]?.state).toBe("read");

        // Two seconds later on the server (still 28s behind the browser clock), item 3 is marked unread.
        const serverUnreadAt = new Date(serverNow + 2_000).toISOString();

        mutations.applyEvents(
          [
            {
              seq: 10,
              topic: "user",
              type: "activity.item",
              data: {
                item: {
                  ...item(3, 30, "unread"),
                  updatedAt: serverUnreadAt,
                },
                unreadCount: 1,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:02.000000000Z",
              },
            },
          ],
          serverNow + 2_000,
        );

        expect(store.getState().activity.items[3]?.state).toBe("unread");
        expect(store.getState().activity.unreadCount).toBe(1);
        expect(activityListOf(store.getState(), "all", "unread").ids).toContain(3);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "cross-tab activity.read updates a pending single-item read baseline so a later PATCH failure does not revert to unread",
    () =>
      Effect.gen(function* () {
        seedInbox();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.setState(3, "read"));

        yield* Deferred.await(started);
        expect(store.getState().activity.items[3]?.state).toBe("read");

        // Another tab commits bulk read for item 3 before our PATCH fails.
        mutations.applyEvents(
          [
            {
              seq: 20,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: [3],
                readAt: at(45),
                readRevision: 4,
                unreadCount: 4,
                unreadRevision: 4,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          ],
          Date.parse(at(45)),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[3]?.state).toBe("read");
        expect(store.getState().activity.unreadCount).toBe(4);
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([2]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "session.markRoomsRead reconciles optimistic state against server-confirmed roomIds and chunks >1000 rooms",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        const baseA = sidebarRowFixture(101, "Alpha");
        const baseB = sidebarRowFixture(102, "Beta");

        const unreadA = {
          ...baseA,
          unreadCount: 2,
          notificationCount: 2,
          membership: { ...baseA.membership, unreadAt: at(10) },
        };

        const unreadB = {
          ...baseB,
          unreadCount: 3,
          notificationCount: 3,
          membership: { ...baseB.membership, unreadAt: at(11) },
        };

        mutations.loadSidebar(sidebarFixture([unreadA, unreadB]), 0);

        const fake = yield* FakeApi;

        // Server confirms only room 101 and skips room 102 (e.g. membership revoked).
        yield* fake.route("POST /rooms/read", () => Effect.succeed({ roomIds: [101] }));

        yield* session.markRoomsRead([101, 102]);

        expect(store.getState().sidebar.rows[101]?.membership.unreadAt).toBeNull();
        expect(store.getState().sidebar.rows[101]?.unreadCount).toBe(0);
        // Unconfirmed room 102 is rolled back to its prior unread state.
        expect(store.getState().sidebar.rows[102]?.membership.unreadAt).toBe(at(11));
        expect(store.getState().sidebar.rows[102]?.unreadCount).toBe(3);

        // Requests larger than 1000 rooms are chunked into sequential <=1000 batches.
        const chunkSizes: number[] = [];

        yield* fake.route("POST /rooms/read", (request) => {
          const parsed = JSON.parse(JSON.stringify(request.body ?? {}));
          const ids = Array.isArray(parsed.roomIds) ? parsed.roomIds : [];

          chunkSizes.push(ids.length);

          return Effect.succeed({ roomIds: ids });
        });

        const manyIds = Array.from({ length: 1005 }, (_, index) => 2000 + index);

        yield* session.markRoomsRead(manyIds);
        expect(chunkSizes).toEqual([1000, 5]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "markAllRead settles unread rows and cursors from pages that land while the POST is in flight",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 6,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );

        // Start bulk read on a cold Inbox cache (zero loaded rows).
        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // An older unread page (rev 5, with nextCursor) lands while POST /activity/read is in flight.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(41, 40), item(42, 41)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: "mid-flight-cursor",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        expect(store.getState().activity.unreadCount).toBe(0);
        expect(store.getState().activity.items[41]?.state).toBe("read");
        expect(store.getState().activity.items[42]?.state).toBe("read");
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "list window revisions protect newer cursors, live items, and failed bulk-read rollback",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        // (a) A delayed older bulk read (rev 5) must NOT clear nextCursor on a newer page (rev 7).
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(51, 50)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 7,
            evaluatedAt: "2026-10-10T12:00:02.000000000Z",
            nextCursor: "page-2-rev-7",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(45),
                readRevision: 5,
                unreadCount: 0,
                unreadRevision: 5,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          ],
          Date.parse(at(45)),
        );

        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("page-2-rev-7");

        // (b) An older rev-5 replace page covered by a rev-6 bulk clear must NOT erase a rev-7 live mention.
        mutations.reset();
        const olderStart = activityLoadStart(store.getState(), "all", "unread");

        mutations.applyEvents(
          [
            {
              seq: 2,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(50),
                readRevision: 6,
                unreadCount: 0,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
            {
              seq: 3,
              topic: "user",
              type: "activity.item",
              data: {
                item: item(77, 55),
                unreadCount: 1,
                unreadRevision: 7,
                evaluatedAt: "2026-10-10T12:00:01.000000000Z",
              },
            },
          ],
          Date.parse(at(55)),
        );

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(70, 40)],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: "stale-cursor",
          },
          "replace",
          olderStart,
        );

        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([77]);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();

        // (c) A failed local markAllRead must NOT restore a cursor already superseded by another tab's clear.
        mutations.reset();
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(81, 50)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "old-cursor-rev-5",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        mutations.applyEvents(
          [
            {
              seq: 4,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(56),
                readRevision: 6,
                unreadCount: 0,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:01.000000000Z",
              },
            },
          ],
          Date.parse(at(56)),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
        expect(store.getState().activity.items[81]?.state).toBe("read");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("landing a newer status page reconciles updated items out of other loaded status lists", () => {
    mutations.reset();

    // Load item 3 into both all:unread and mentions:unread at revision 1.
    const unreadPage = {
      items: [item(3, 30, "unread", "mention")],
      users: [userFixture(2)],
      unreadCount: 1,
      unreadRevision: 1,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
      nextCursor: null,
    };

    mutations.landActivityPage(
      "all",
      "unread",
      unreadPage,
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );
    mutations.landActivityPage(
      "mentions",
      "unread",
      unreadPage,
      "replace",
      activityLoadStart(store.getState(), "mentions", "unread"),
    );

    // Load all:handled with item 3 now handled at the exact same millisecond (minute 30) and rev 2.
    mutations.landActivityPage(
      "all",
      "handled",
      {
        items: [item(3, 30, "handled", "mention")],
        users: [userFixture(2)],
        unreadCount: 0,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "handled"),
    );

    expect(store.getState().activity.items[3]?.state).toBe("handled");
    expect(activityListOf(store.getState(), "all", "handled").ids).toEqual([3]);
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
    expect(activityListOf(store.getState(), "mentions", "unread").ids).toEqual([]);
  });

  it.effect(
    "activity.read records row confirmation by readRevision independently of deferred or unrelated count snapshots",
    () =>
      Effect.gen(function* () {
        // (a) A rev-2 read carrying a deferred count rev 4 must NOT inflate pending.serverItem.revision
        // to 4 and beat a pending rev-3 Handle PATCH at the same millisecond.
        seedInbox();
        const fake = yield* FakeApi;
        const handleStarted = yield* Deferred.make<void>();
        const handleRelease = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(handleStarted, undefined).pipe(
            Effect.andThen(Deferred.await(handleRelease)),
            Effect.as({
              item: item(3, 30, "handled"),
              unreadCount: 4,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.500000000Z",
            }),
          ),
        );

        const handling = yield* Effect.forkChild(activity.setState(3, "handled"));

        yield* Deferred.await(handleStarted);

        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: [3],
                readAt: at(30),
                readRevision: 2,
                unreadCount: 4,
                unreadRevision: 4,
                evaluatedAt: "2026-10-10T12:00:01.000000000Z",
              },
            },
          ],
          Date.parse(at(30)),
        );

        yield* Deferred.succeed(handleRelease, undefined);
        yield* Fiber.join(handling);

        expect(store.getState().activity.items[3]?.state).toBe("handled");
        expect(activityListOf(store.getState(), "all", "handled").ids).toContain(3);

        // (b) An unrelated newer count (rev 5) must NOT drop a rev-4 cross-tab read baseline on a
        // pending Handle PATCH that subsequently fails (it must fall back to "read", not "unread").
        seedInbox();
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.setState(3, "handled"));

        yield* Deferred.await(started);

        // Unrelated newer count snapshot (rev 5) arrives before the cross-tab rev-4 read for item 3.
        mutations.setActivityUnreadCount({
          unreadCount: 4,
          unreadRevision: 5,
          evaluatedAt: "2026-10-10T12:00:05.000000000Z",
        });

        mutations.applyEvents(
          [
            {
              seq: 3,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: [3],
                readAt: at(40),
                readRevision: 4,
                unreadCount: 4,
                unreadRevision: 4,
                evaluatedAt: "2026-10-10T12:00:04.000000000Z",
              },
            },
          ],
          Date.parse(at(40)),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[3]?.state).toBe("read");
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([2]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("delayed mark-unread PATCH cannot overwrite a newer targeted cross-tab read", () =>
    Effect.gen(function* () {
      mutations.reset();
      mutations.landActivityPage(
        "all",
        "read",
        {
          items: [item(3, 30, "read")],
          users: [userFixture(2)],
          unreadCount: 0,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        },
        "replace",
        activityLoadStart(store.getState(), "all", "read"),
      );

      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      // Tab A's PATCH commits at rev 2, but its HTTP response is delayed behind Tab B's rev-3 read.
      yield* fake.route("PATCH /activity/3", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            item: item(3, 35, "unread"),
            unreadCount: 1,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:01.000000000Z",
          }),
        ),
      );

      const running = yield* Effect.forkChild(activity.setState(3, "unread"));

      yield* Deferred.await(started);
      expect(store.getState().activity.items[3]?.state).toBe("unread");

      // Tab B's targeted room/thread read commits at rev 3 and arrives before Tab A's rev-2 PATCH reply.
      mutations.applyEvents(
        [
          {
            seq: 10,
            topic: "user",
            type: "activity.read",
            data: {
              itemIds: [3],
              readAt: at(36),
              readRevision: 3,
              unreadCount: 0,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:02.000000000Z",
            },
          },
        ],
        Date.parse(at(36)),
      );

      expect(store.getState().activity.items[3]?.state).toBe("read");

      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(running);

      expect(store.getState().activity.items[3]?.state).toBe("read");
      expect(store.getState().activity.unreadCount).toBe(0);
      expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "bulk mark-all-read leaves ignored-author SavedItem reminders unread across optimistic, event, and watermark paths",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const visibleMention: ActivityItem = {
          ...item(10, 30, "unread", "mention"),
          source: { ...item(10, 30, "unread", "mention").source, creatorId: 9 },
        };

        const ignoredReminder: ActivityItem = {
          ...item(11, 31, "unread", "message_reminder"),
          source: {
            ...item(11, 31, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
            ignored: true,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [ignoredReminder, visibleMention],
            users: [userFixture(2), userFixture(9)],
            unreadCount: 1,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Optimistic phase: visible mention marks read, ignored-author SavedItem reminder stays unread.
        expect(store.getState().activity.items[10]?.state).toBe("read");
        expect(store.getState().activity.items[11]?.state).toBe("unread");

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        // Settled phase + bulk activity.read event + older page reconciliation: reminder stays unread.
        expect(store.getState().activity.items[10]?.state).toBe("read");
        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(canMarkAllActivityRead(store.getState())).toBe(false);

        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(35),
                readRevision: 3,
                unreadCount: 0,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:01.000000000Z",
              },
            },
          ],
          Date.parse(at(35)),
        );

        expect(store.getState().activity.items[11]?.state).toBe("unread");

        const ignoredReminderPage2: ActivityItem = {
          ...ignoredReminder,
          id: 12,
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [ignoredReminderPage2, visibleMention],
            users: [userFixture(2), userFixture(9)],
            unreadCount: 1,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(store.getState().activity.items[10]?.state).toBe("read");
        expect(store.getState().activity.items[12]?.state).toBe("unread");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "session.markRoomsRead treats chunk-level 404 as 0 confirmed rooms and only fails when every chunk returns 404",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        const chunk1Row = sidebarRowFixture(2000, "Stale Room");
        const chunk2Row = sidebarRowFixture(3000, "Live Room");

        const unreadChunk1 = {
          ...chunk1Row,
          unreadCount: 1,
          notificationCount: 1,
          membership: { ...chunk1Row.membership, unreadAt: at(10) },
        };

        const unreadChunk2 = {
          ...chunk2Row,
          unreadCount: 2,
          notificationCount: 2,
          membership: { ...chunk2Row.membership, unreadAt: at(11) },
        };

        mutations.loadSidebar(sidebarFixture([unreadChunk1, unreadChunk2]), 0);

        const fake = yield* FakeApi;
        let call = 0;

        // First chunk (1000 stale IDs) returns 404; second chunk (5 IDs including 3000) succeeds.
        yield* fake.route("POST /rooms/read", (request) => {
          call++;
          const parsed = JSON.parse(JSON.stringify(request.body ?? {}));
          const ids: number[] = Array.isArray(parsed.roomIds) ? parsed.roomIds : [];

          return call === 1
            ? Effect.fail(new NotFound({ message: "Rooms not found" }))
            : Effect.succeed({ roomIds: ids });
        });

        const manyIds = Array.from({ length: 1005 }, (_, index) => 2000 + index);

        yield* session.markRoomsRead(manyIds);

        expect(call).toBe(2);
        // Chunk 2's confirmed room stays read; chunk 1's unconfirmed room rolls back.
        expect(store.getState().sidebar.rows[3000]?.membership.unreadAt).toBeNull();
        expect(store.getState().sidebar.rows[3000]?.unreadCount).toBe(0);
        expect(store.getState().sidebar.rows[2000]?.membership.unreadAt).toBe(at(10));
        expect(store.getState().sidebar.rows[2000]?.unreadCount).toBe(1);

        // When EVERY chunk returns 404, fail with NotFound and roll back all rooms.
        yield* fake.route("POST /rooms/read", () =>
          Effect.fail(new NotFound({ message: "Rooms not found" })),
        );

        const exit = yield* Effect.exit(session.markRoomsRead([2000]));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().sidebar.rows[2000]?.membership.unreadAt).toBe(at(10));
        expect(store.getState().sidebar.rows[2000]?.unreadCount).toBe(1);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("refreshing Mentions does not drop an unchanged tail item from a 101-item All unread window", () => {
    mutations.reset();

    const allItems = Array.from({ length: 101 }, (_, index) => {
      const id = 101 - index;
      const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();

      return {
        ...item(id, 1, "unread", "mention"),
        createdAt: timestamp,
        updatedAt: timestamp,
      };
    });

    const page1 = allItems.slice(0, 100);
    const page2 = allItems.slice(100);

    // Load page 1 of all:unread (IDs 101..2, with nextCursor pointing after ID 2).
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: page1,
        users: [userFixture(2)],
        unreadCount: 101,
        unreadRevision: 1,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: "after-2",
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    // Refresh mentions:unread at a higher revision (rev 2) containing the unchanged tail item ID 2.
    mutations.landActivityPage(
      "mentions",
      "unread",
      {
        items: page1,
        users: [userFixture(2)],
        unreadCount: 101,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:01.000000000Z",
        nextCursor: "after-2",
      },
      "replace",
      activityLoadStart(store.getState(), "mentions", "unread"),
    );

    // ID 2 must stay in all:unread rather than being dropped by tail window re-insertion.
    expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
    expect(activityListOf(store.getState(), "all", "unread").ids.at(-1)).toBe(2);

    // Loading page 2 completes all 101 rows intact.
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: page2,
        users: [userFixture(2)],
        unreadCount: 101,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:01.000000000Z",
        nextCursor: null,
      },
      "more",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual(
      allItems.map((entry) => entry.id),
    );
  });

  it.effect(
    "confirmed cross-tab read at rev 4 with rev-5 count updates pending Handle baseline even when badge started at rev 5",
    () =>
      Effect.gen(function* () {
        seedInbox();

        // Advance the shared badge count to rev 5 while item 3 was last seen at rev 1.
        mutations.setActivityUnreadCount({
          unreadCount: 5,
          unreadRevision: 5,
          evaluatedAt: "2026-10-10T12:00:05.000000000Z",
        });

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "timeout" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.setState(3, "handled"));

        yield* Deferred.await(started);

        // Cross-tab read committed at rev 4 (newer than item 3's rev 1) with count rev 5.
        mutations.applyEvents(
          [
            {
              seq: 10,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: [3],
                readAt: at(40),
                readRevision: 4,
                unreadCount: 4,
                unreadRevision: 5,
                evaluatedAt: "2026-10-10T12:00:05.000000000Z",
              },
            },
          ],
          Date.parse(at(40)),
        );

        // On reconnect/timeout (`beginActivityGeneration(false)`), abandoning optimism must
        // settle to the confirmed rev-4 "read" baseline rather than rolling back to "unread".
        mutations.beginActivityGeneration(false);

        expect(store.getState().activity.items[3]?.state).toBe("read");
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([2]);

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[3]?.state).toBe("read");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "failing Handle on a same-millisecond re-unread item keeps it unread past an older bulk read",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        // Bulk read at rev 2 and subsequent mark-unread at rev 3 share the exact same millisecond.
        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(30),
                readRevision: 2,
                unreadCount: 0,
                unreadRevision: 2,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
            {
              seq: 2,
              topic: "user",
              type: "activity.item",
              data: {
                item: item(3, 30, "unread"),
                unreadCount: 1,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          ],
          Date.parse(at(30)),
        );

        const fake = yield* FakeApi;

        yield* fake.route("PATCH /activity/3", () =>
          Effect.fail(new NetworkError({ message: "offline" })),
        );

        const exit = yield* Effect.exit(activity.setState(3, "handled"));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.unreadCount).toBe(1);
        expect(store.getState().activity.items[3]?.state).toBe("unread");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "targeted read superseding a mark-unread from handled clears handledAt so a later Handle click is immediately optimistic",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.landActivityPage(
          "all",
          "handled",
          {
            items: [item(3, 30, "handled")],
            users: [userFixture(2)],
            unreadCount: 0,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "handled"),
        );

        const fake = yield* FakeApi;
        const unreadStarted = yield* Deferred.make<void>();
        const unreadRelease = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(unreadStarted, undefined).pipe(
            Effect.andThen(Deferred.await(unreadRelease)),
            Effect.as({
              item: item(3, 35, "unread"),
              unreadCount: 1,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            }),
          ),
        );

        const markingUnread = yield* Effect.forkChild(activity.setState(3, "unread"));

        yield* Deferred.await(unreadStarted);

        // Newer targeted read commits at rev 3 before the older rev-2 mark-unread reply arrives.
        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: [3],
                readAt: at(36),
                readRevision: 3,
                unreadCount: 0,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:02.000000000Z",
              },
            },
          ],
          Date.parse(at(36)),
        );

        yield* Deferred.succeed(unreadRelease, undefined);
        yield* Fiber.join(markingUnread);

        expect(store.getState().activity.items[3]?.state).toBe("read");
        expect(store.getState().activity.items[3]?.handledAt).toBeNull();

        // Next Handle click must transition optimistically to "handled" immediately before reply.
        const handleStarted = yield* Deferred.make<void>();
        const handleRelease = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/3", () =>
          Deferred.succeed(handleStarted, undefined).pipe(
            Effect.andThen(Deferred.await(handleRelease)),
            Effect.as({
              item: item(3, 40, "handled"),
              unreadCount: 0,
              unreadRevision: 4,
              evaluatedAt: "2026-10-10T12:00:03.000000000Z",
            }),
          ),
        );

        const handling = yield* Effect.forkChild(activity.setState(3, "handled"));

        yield* Deferred.await(handleStarted);
        expect(store.getState().activity.items[3]?.state).toBe("handled");

        yield* Deferred.succeed(handleRelease, undefined);
        yield* Fiber.join(handling);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "fresh unread page at bulk-clear revision preserves nextCursor for 101 ignored-author saved reminders so loadMore fetches page 2",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const reminders = Array.from({ length: 101 }, (_, index) => {
          const id = 201 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "message_reminder");

          return {
            ...base,
            createdAt: timestamp,
            updatedAt: timestamp,
            source: {
              ...base.source,
              sourceType: "saved_item" as const,
              creatorId: 2,
              ignored: true,
            },
          };
        });

        const fake = yield* FakeApi;
        const pageCalls: (string | undefined)[] = [];

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        );

        yield* fake.route("GET /activity", (request) => {
          const before = request.query?.before;

          pageCalls.push(before);

          return before === "after-102"
            ? Effect.succeed({
                items: reminders.slice(100),
                users: [userFixture(2)],
                unreadCount: 0,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                nextCursor: null,
              })
            : Effect.succeed({
                items: reminders.slice(0, 100),
                users: [userFixture(2)],
                unreadCount: 0,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                nextCursor: "after-102",
              });
        });

        yield* activity.markAllRead();
        yield* activity.load("all", "unread");

        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-102");

        yield* activity.loadMore("all", "unread");

        expect(pageCalls).toEqual([undefined, "after-102"]);
        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(101);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "ignore-list races restore mid-flight ignored reminders on bulk clear and protect unignored reminders from stale bulk reads",
    () =>
      Effect.gen(function* () {
        // (a) Ignoring a reminder's author while POST /activity/read is in flight restores its
        // pre-optimistic unread row when the POST settles rather than leaving optimistic "read".
        mutations.reset();

        const reminder: ActivityItem = {
          ...item(11, 31, "unread", "message_reminder"),
          source: {
            ...item(11, 31, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 4,
              evaluatedAt: "2026-10-10T12:00:02.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Author 2 is ignored at rev 3 before the server's rev-4 bulk clear runs.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 3 });

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(store.getState().activity.items[11]?.updatedAt).toBe(reminder.updatedAt);
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11]);

        // (b) A delayed bulk-read event from rev 2 arriving AFTER an unignore at rev 3 must NOT
        // mark a previously ignored saved reminder read; a later rev-4 bulk read still clears it.
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const ignoredReminder: ActivityItem = {
          ...reminder,
          source: { ...reminder.source, ignored: true },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [ignoredReminder],
            users: [userFixture(2)],
            unreadCount: 0,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 3 });
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);

        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(35),
                readRevision: 2,
                unreadCount: 0,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:01.000000000Z",
              },
            },
          ],
          Date.parse(at(35)),
        );

        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11]);

        // A newer bulk read committed AFTER the unignore (rev 4 >= 3) clears the reminder normally.
        mutations.applyEvents(
          [
            {
              seq: 2,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(36),
                readRevision: 4,
                unreadCount: 0,
                unreadRevision: 4,
                evaluatedAt: "2026-10-10T12:00:02.000000000Z",
              },
            },
          ],
          Date.parse(at(36)),
        );

        expect(store.getState().activity.items[11]?.state).toBe("read");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "failed markAllRead does not restore a pre-request cursor after a same-revision final page landed mid-flight",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(3, 30)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Final page lands at the exact same server revision (rev 6) while POST is pending.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(2, 20)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "more",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "out-of-order ignore and bulk-clear races trust authoritative post-unignore rows and preserve pre-ignore clears",
    () =>
      Effect.gen(function* () {
        // Case A: server ignores author at 201 and runs bulk clear at 202 (leaving reminder 11
        // untouched with older updatedAt = at(30)). Client receives the rev-202 clear first
        // (stamping readAt = at(50)), then unignores at 203, then loads authoritative rev-203 GET.
        mutations.reset();

        const reminderA: ActivityItem = {
          ...item(11, 30, "unread", "message_reminder"),
          source: {
            ...item(11, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminderA],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
          }),
        );

        yield* activity.markAllRead();
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Unignore arrives at rev 203, followed by authoritative GET at rev 203 with untouched at(30).
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 203 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminderA],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 203,
            evaluatedAt: "2026-10-06T09:51:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(store.getState().activity.unreadCount).toBe(1);
        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(store.getState().activity.items[11]?.updatedAt).toBe(at(30));
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11]);

        // Case B: bulk clear commits at rev 202 BEFORE author is ignored at rev 203, and the
        // rev-203 ignore reaches the client before the rev-202 clear reply settles.
        mutations.reset();

        const reminderB: ActivityItem = {
          ...item(12, 30, "unread", "message_reminder"),
          source: {
            ...item(12, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminderB],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 202,
              evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Ignore commits strictly AFTER the rev-202 bulk clear (at rev 203) and arrives first.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 203 });

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        expect(store.getState().activity.items[12]?.state).toBe("read");
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "bulk clear never strands page-2 ignored reminders on pre-clear pages or before the first blocks snapshot loads",
    () =>
      Effect.gen(function* () {
        // (a) Pre-clear unread GET (rev 5 < clear rev 6) lands with 100 surviving ignored reminders
        // and nextCursor: must preserve nextCursor and mark the list stale instead of stranding page 2.
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const reminders = Array.from({ length: 100 }, (_, index) => {
          const id = 200 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "message_reminder");

          return {
            ...base,
            createdAt: timestamp,
            updatedAt: timestamp,
            source: {
              ...base.source,
              sourceType: "saved_item" as const,
              creatorId: 2,
              ignored: true,
            },
          };
        });

        const preClearStart = activityLoadStart(store.getState(), "all", "unread");

        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(50),
                readRevision: 6,
                unreadCount: 0,
                unreadRevision: 6,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          ],
          Date.parse(at(50)),
        );

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: reminders,
            users: [userFixture(2)],
            unreadCount: 0,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: "after-101",
          },
          "replace",
          preClearStart,
        );

        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-101");
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);

        // (b) When the blocks snapshot has not loaded yet and page 2 holds an ignored reminder,
        // completing a bulk clear marks all:unread stale (and so does the first non-empty blocks snapshot).
        mutations.reset();
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(50, 30, "unread", "mention")],
            users: [userFixture(9)],
            unreadCount: 1,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: "after-50",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        );

        yield* activity.markAllRead();
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);

        // Even if the list was fresh when the first blocks snapshot arrives with an ignored user,
        // all:unread is marked stale so page-2 ignored reminders are reloaded.
        mutations.setActivityListLoading("all", "unread", false);
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [],
            users: [],
            unreadCount: 0,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(false);

        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 6,
        });

        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "failed bulk clear restores an eligible tail row in a 99-ignored-reminder window so loading page 2 yields all 101 rows",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const ignoredReminders = Array.from({ length: 99 }, (_, index) => {
          const id = 101 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "message_reminder");

          return {
            ...base,
            createdAt: timestamp,
            updatedAt: timestamp,
            source: {
              ...base.source,
              sourceType: "saved_item" as const,
              creatorId: 2,
              ignored: true,
            },
          };
        });

        const tailTime = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + 2_000).toISOString();

        const eligibleTail: ActivityItem = {
          ...item(2, 1, "unread", "mention"),
          createdAt: tailTime,
          updatedAt: tailTime,
          source: { ...item(2, 1, "unread", "mention").source, creatorId: 9 },
        };

        const page2Time = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + 1_000).toISOString();

        const page2Item: ActivityItem = {
          ...item(1, 1, "unread", "mention"),
          createdAt: page2Time,
          updatedAt: page2Time,
          source: { ...item(1, 1, "unread", "mention").source, creatorId: 9 },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [...ignoredReminders, eligibleTail],
            users: [userFixture(2), userFixture(9)],
            unreadCount: 2,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.fail(new NetworkError({ message: "offline" })),
        );

        const exit = yield* Effect.exit(activity.markAllRead());

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[2]?.state).toBe("unread");
        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
        expect(activityListOf(store.getState(), "all", "unread").ids.at(-1)).toBe(2);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-2");

        // Loading page 2 produces all 101 rows intact.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [page2Item],
            users: [userFixture(9)],
            unreadCount: 2,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "more",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(101);
        expect(activityListOf(store.getState(), "all", "unread").ids.slice(-2)).toEqual([2, 1]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "ignoring an ordinary mention's author while bulk clear is pending never reinserts the hidden mention after an authoritative empty page",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        const mention = item(7, 30, "unread", "mention");

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [mention],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 4,
              evaluatedAt: "2026-10-10T12:00:02.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Ignore author 2 at rev 3; server's authoritative unread page is now empty because
        // access_sql only keeps SavedItem visible when ignored, not ordinary mentions.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 3 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [],
            users: [],
            unreadCount: 0,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("unignoring a user while an unread tab is loading its first page keeps the older empty response stale for reload", () => {
    mutations.reset();
    mutations.setBlocks({
      viewerId: 1,
      people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
      revision: 1,
    });

    mutations.setActivityListLoading("mentions", "unread", false);
    const firstLoad = activityLoadStart(store.getState(), "mentions", "unread");

    expect(activityListOf(store.getState(), "mentions", "unread").status).toBe("loading");

    // Unignore arrives while mentions:unread is still loading its first page.
    mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 3 });

    // Older rev-2 empty response lands: must remain stale so the tab reloads post-unignore.
    mutations.landActivityPage(
      "mentions",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      firstLoad,
    );

    expect(activityListOf(store.getState(), "mentions", "unread").status).toBe("ready");
    expect(activityListOf(store.getState(), "mentions", "unread").stale).toBe(true);
  });

  it.effect(
    "delayed obsolete reload during a pending bulk clear does not block rollback from restoring the newer cursor",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(3, 30), item(2, 20)],
            users: [userFixture(2)],
            unreadCount: 3,
            unreadRevision: 201,
            evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const obsoleteReloadStart = activityLoadStart(store.getState(), "all", "unread");
        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();

        // Delayed obsolete reload at rev 200 lands while POST is pending (keeps hidden null).
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(3, 30)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 200,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "obsolete-cursor",
          },
          "replace",
          obsoleteReloadStart,
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-2");

        // Confirm loadMore actually fetches using the restored "after-2" cursor.
        const cursors: (string | undefined)[] = [];

        yield* fake.route("GET /activity", (request) => {
          cursors.push(request.query?.before);

          return Effect.succeed({
            items: [item(1, 10)],
            users: [userFixture(2)],
            unreadCount: 3,
            unreadRevision: 201,
            evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            nextCursor: null,
          });
        });

        yield* activity.loadMore("all", "unread");
        expect(cursors).toEqual(["after-2"]);
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([3, 2, 1]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "delayed older page reconciled by bulk watermark preserves bulkInferred override for later authoritative post-unignore rows",
    () =>
      Effect.gen(function* () {
        // Delayed older page (rev 200) reconciled by rev-202 allReadWatermark must NOT clear
        // bulkInferredReadRevisions or promote itemRevisions so a later authoritative rev-203
        // post-unignore page returning untouched reminders unread still wins.
        mutations.reset();

        const reminder11: ActivityItem = {
          ...item(11, 30, "unread", "message_reminder"),
          source: {
            ...item(11, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        const reminder13: ActivityItem = {
          ...item(13, 25, "unread", "message_reminder"),
          source: {
            ...item(13, 25, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder11],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const delayedOldPageStart = activityLoadStart(store.getState(), "all", "unread");
        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
          }),
        );

        yield* activity.markAllRead();
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Delayed older page (rev 200 < watermark rev 202) arrives carrying reminder11 (already
        // held) and reminder13 (not previously held). Both reconcile to bulk-inferred "read".
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder11, reminder13],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          delayedOldPageStart,
        );

        expect(store.getState().activity.items[11]?.state).toBe("read");
        expect(store.getState().activity.items[13]?.state).toBe("read");

        // Unignore at rev 203, then authoritative rev-203 page returns both reminders unread with
        // their original untouched timestamps.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 203 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder11, reminder13],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 203,
            evaluatedAt: "2026-10-06T09:51:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(store.getState().activity.items[11]?.updatedAt).toBe(at(30));
        expect(store.getState().activity.items[13]?.state).toBe("unread");
        expect(store.getState().activity.items[13]?.updatedAt).toBe(at(25));
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11, 13]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "rev-203 blocks snapshot beating ignore event never lets late rev-202 clear reinsert into an authoritative empty list, and marks older lists stale",
    () =>
      Effect.gen(function* () {
        // Part B1: rev-203 blocks snapshot beats its ignore event AND an authoritative empty
        // rev-203 unread page lands before the late rev-202 bulk-clear reply settles.
        mutations.reset();

        const fake = yield* FakeApi;

        const reminder12: ActivityItem = {
          ...item(12, 30, "unread", "message_reminder"),
          source: {
            ...item(12, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder12],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const startedB1 = yield* Deferred.make<void>();
        const releaseB1 = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(startedB1, undefined).pipe(
            Effect.andThen(Deferred.await(releaseB1)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 202,
              evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            }),
          ),
        );

        const runningB1 = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(startedB1);

        // Rev-203 blocks snapshot beats the rev-203 ignore event, then authoritative empty rev-203 page lands.
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(51) }],
          revision: 203,
        });
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 203 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [],
            users: [],
            unreadCount: 0,
            unreadRevision: 203,
            evaluatedAt: "2026-10-06T09:51:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(releaseB1, undefined);
        yield* Fiber.join(runningB1);

        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(false);

        // Part B2: when rev-203 blocks snapshot arrives without a rev-203 page yet, settling the
        // late rev-202 clear marks affected older unread lists stale so server state wins.
        mutations.reset();

        const reminder14: ActivityItem = {
          ...item(14, 30, "unread", "message_reminder"),
          source: {
            ...item(14, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder14],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const startedB2 = yield* Deferred.make<void>();
        const releaseB2 = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(startedB2, undefined).pipe(
            Effect.andThen(Deferred.await(releaseB2)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 202,
              evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            }),
          ),
        );

        const runningB2 = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(startedB2);

        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(51) }],
          revision: 203,
        });

        yield* Deferred.succeed(releaseB2, undefined);
        yield* Fiber.join(runningB2);

        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "revealing a newly ignored user after an earlier empty blocks snapshot marks unread all and reminders lists stale post-bulk-clear",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({ viewerId: 1, people: [], revision: 1 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(50, 30, "unread", "mention")],
            users: [userFixture(9)],
            unreadCount: 1,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: "after-100",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        mutations.landActivityPage(
          "reminders",
          "unread",
          {
            items: [],
            users: [],
            unreadCount: 1,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T11:59:59.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "reminders", "unread"),
        );

        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 6,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          }),
        );

        yield* activity.markAllRead();
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(false);

        // Later blocks snapshot reveals a newly ignored user whose saved reminder was on page 2.
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(40) }],
          revision: 6,
        });

        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
        expect(activityListOf(store.getState(), "reminders", "unread").stale).toBe(true);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "failed bulk clear after an intervening same-revision refresh marks all:unread stale instead of dropping a rolled-back tail row",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
          revision: 1,
        });

        const ignoredReminders = Array.from({ length: 99 }, (_, index) => {
          const id = 101 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "message_reminder");

          return {
            ...base,
            createdAt: timestamp,
            updatedAt: timestamp,
            source: {
              ...base.source,
              sourceType: "saved_item" as const,
              creatorId: 2,
              ignored: true,
            },
          };
        });

        const tailTime = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + 2_000).toISOString();

        const eligibleTail: ActivityItem = {
          ...item(2, 1, "unread", "mention"),
          createdAt: tailTime,
          updatedAt: tailTime,
          source: { ...item(2, 1, "unread", "mention").source, creatorId: 9 },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [...ignoredReminders, eligibleTail],
            users: [userFixture(2), userFixture(9)],
            unreadCount: 2,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Same-revision refresh lands while POST is pending (advancing listPageSeq while optimism
        // hides eligible tail row 2).
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [...ignoredReminders, eligibleTail],
            users: [userFixture(2), userFixture(9)],
            unreadCount: 2,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[2]?.state).toBe("unread");
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("unignoring a user invalidates loaded handled and read lists, and board_sla_nudge rows respect creatorId ignore filtering", () => {
    mutations.reset();
    mutations.setBlocks({
      viewerId: 1,
      people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(1) }],
      revision: 1,
    });

    mutations.landActivityPage(
      "all",
      "handled",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "handled"),
    );

    mutations.landActivityPage(
      "all",
      "read",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "read"),
    );

    mutations.setActivityListLoading("mentions", "handled", false);
    const inFlightHandled = activityLoadStart(store.getState(), "mentions", "handled");

    expect(activityListOf(store.getState(), "all", "handled").stale).toBe(false);
    expect(activityListOf(store.getState(), "all", "read").stale).toBe(false);

    // Unignoring user 2 invalidates loaded handled and read lists as well as unread lists.
    mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 3 });

    expect(activityListOf(store.getState(), "all", "handled").stale).toBe(true);
    expect(activityListOf(store.getState(), "all", "read").stale).toBe(true);

    // An older rev-2 handled page arriving after unignore also stays stale for reload.
    mutations.landActivityPage(
      "mentions",
      "handled",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 2,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      inFlightHandled,
    );

    expect(activityListOf(store.getState(), "mentions", "handled").stale).toBe(true);

    // A board_sla_nudge item carrying the thread's creatorId is stripped on ignore and triggers
    // reload on unignore.
    const slaNudge: ActivityItem = {
      ...item(88, 30, "unread", "work_sla"),
      source: {
        ...item(88, 30, "unread", "work_sla").source,
        sourceType: "board_sla_nudge",
        creatorId: 2,
      },
    };

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [slaNudge],
        users: [userFixture(2)],
        unreadCount: 1,
        unreadRevision: 3,
        evaluatedAt: "2026-10-10T12:00:01.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([88]);

    mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 4 });
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);

    mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 5 });
    expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
  });

  it.effect(
    "older in-flight loadMore continuation does not clobber a refreshed window's newer cursor during a failed bulk clear",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(4, 40), item(3, 30)],
            users: [userFixture(2)],
            unreadCount: 4,
            unreadRevision: 203,
            evaluatedAt: "2026-10-10T12:00:03.000000000Z",
            nextCursor: "after-203",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        mutations.setActivityListLoading("all", "unread", true);
        const staleMoreStart = activityLoadStart(store.getState(), "all", "unread");

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();

        // Older rev-200 continuation lands while POST is pending: must NOT install "after-2".
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(2, 20)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 200,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "more",
          staleMoreStart,
        );

        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBeNull();

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-203");

        // Even outside a pending clear, an older rev-200 continuation never overwrites "after-203".
        mutations.setActivityListLoading("all", "unread", true);

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(2, 20)],
            users: [userFixture(2)],
            unreadCount: 2,
            unreadRevision: 200,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "more",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-203");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "pending Handle rollback after a bulk read preserves bulkInferred override for later authoritative unread pages",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        const reminder: ActivityItem = {
          ...item(11, 30, "unread", "message_reminder"),
          source: {
            ...item(11, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("PATCH /activity/11", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.setState(11, "handled"));

        yield* Deferred.await(started);

        // Bulk read at rev 202 arrives while Handle PATCH is in flight.
        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(50),
                readRevision: 202,
                unreadCount: 0,
                unreadRevision: 202,
                evaluatedAt: "2026-10-06T09:50:00.000000000Z",
              },
            },
          ],
          Date.parse(at(50)),
        );

        // Handle PATCH fails: rollback lands the bulk-inferred read baseline while keeping its
        // bulk-inferred marker intact.
        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Unignore at rev 203 + authoritative rev-203 GET returning untouched reminder unread wins.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 203 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 203,
            evaluatedAt: "2026-10-06T09:51:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(store.getState().activity.items[11]?.updatedAt).toBe(at(30));
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("delayed older page never overwrites a confirmed newer handled row via bulk watermark timestamp", () => {
    // Confirmed rev-201 handled row must survive a rev-202 bulk read + delayed rev-200 unread page.
    mutations.reset();

    const unreadAt200 = item(11, 30, "unread", "mention");
    const handledAt201 = item(11, 40, "handled", "mention");

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [unreadAt200],
        users: [userFixture(2)],
        unreadCount: 1,
        unreadRevision: 200,
        evaluatedAt: "2026-10-06T09:30:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    const delayedUnreadStart = activityLoadStart(store.getState(), "all", "unread");

    mutations.landActivityPage(
      "all",
      "handled",
      {
        items: [handledAt201],
        users: [userFixture(2)],
        unreadCount: 0,
        unreadRevision: 201,
        evaluatedAt: "2026-10-06T09:40:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "handled"),
    );

    mutations.applyEvents(
      [
        {
          seq: 1,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: null,
            readAt: at(50),
            readRevision: 202,
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
          },
        },
      ],
      Date.parse(at(50)),
    );

    // Delayed rev-200 unread page arrives after rev-202 bulk read: must NOT replace rev-201 handled row.
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [unreadAt200],
        users: [userFixture(2)],
        unreadCount: 1,
        unreadRevision: 200,
        evaluatedAt: "2026-10-06T09:30:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      delayedUnreadStart,
    );

    expect(store.getState().activity.items[11]?.state).toBe("handled");
    expect(activityListOf(store.getState(), "all", "handled").ids).toEqual([11]);
  });

  it("same-revision authoritative unread page at bulk clear revision keeps unread reminders even with an older blocks snapshot", () => {
    mutations.reset();
    mutations.setBlocks({ viewerId: 1, people: [], revision: 1 });

    const reminder15: ActivityItem = {
      ...item(15, 30, "unread", "message_reminder"),
      source: {
        ...item(15, 30, "unread", "message_reminder").source,
        sourceType: "saved_item",
        creatorId: 2,
      },
    };

    mutations.applyEvents(
      [
        {
          seq: 1,
          topic: "user",
          type: "activity.read",
          data: {
            itemIds: null,
            readAt: at(50),
            readRevision: 202,
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
          },
        },
      ],
      Date.parse(at(50)),
    );

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [reminder15],
        users: [userFixture(2)],
        unreadCount: 0,
        unreadRevision: 202,
        evaluatedAt: "2026-10-06T09:50:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    expect(store.getState().activity.items[15]?.state).toBe("unread");
    expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([15]);
  });

  it.effect(
    "unignoring retires old ignoredRevisions so a later re-ignore via setBlocks is treated as an unknown transition",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        // First ignore at rev 195, then unignore at rev 196.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: true, revision: 195 });
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 196 });

        const reminder16: ActivityItem = {
          ...item(16, 30, "unread", "message_reminder"),
          source: {
            ...item(16, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder16],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 0,
              unreadRevision: 202,
              evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            }),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Second ignore at rev 203 arrives via setBlocks snapshot (unknown exact transition rev).
        mutations.setBlocks({
          viewerId: 1,
          people: [{ user: userFixture(2), ignoredByMe: true, createdAt: at(51) }],
          revision: 203,
        });

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(running);

        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "failed bulk clear does not reinsert rows into an unread list after a newer authoritative empty page landed mid-flight",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [item(11, 30, "unread", "mention")],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Complete authoritative rev-202 unread GET returns empty while POST is in flight.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [],
            users: [],
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.unreadCount).toBe(0);
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([]);
        expect(activityListOf(store.getState(), "all", "unread").stale).toBe(false);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("overlapping load and loadMore at equal revision cannot skip page 2", () =>
    Effect.gen(function* () {
      // loadMore is blocked while a first-page load (replace) is in flight, and a continuation
      // started before a same-revision replace is rejected on land.
      mutations.reset();

      const fake = yield* FakeApi;
      const requestedCursors: (string | undefined)[] = [];
      const reloadStarted = yield* Deferred.make<void>();
      const releaseReload = yield* Deferred.make<void>();
      let pageOneLoads = 0;

      yield* fake.route("GET /activity", (request) => {
        const before = request.query?.before;

        requestedCursors.push(before);

        if (before === "after-page-1") {
          return Effect.succeed({
            items: [item(100, 20), item(99, 19)],
            users: [userFixture(2)],
            unreadCount: 201,
            unreadRevision: 5,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-page-2",
          });
        }

        pageOneLoads += 1;

        if (pageOneLoads === 2) {
          return Deferred.succeed(reloadStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseReload)),
            Effect.as({
              items: [item(200, 40), item(199, 39)],
              users: [userFixture(2)],
              unreadCount: 201,
              unreadRevision: 5,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              nextCursor: "after-page-1",
            }),
          );
        }

        return Effect.succeed({
          items: [item(200, 40), item(199, 39)],
          users: [userFixture(2)],
          unreadCount: 201,
          unreadRevision: 5,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: "after-page-1",
        });
      });

      yield* activity.load("all", "unread");
      yield* activity.loadMore("all", "unread");
      expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-page-2");

      // Start a first-page reload; while it is in flight, loadMore must be a no-op.
      const reloading = yield* Effect.forkChild(activity.load("all", "unread"));

      yield* Deferred.await(reloadStarted);
      const stalePage3Start = activityLoadStart(store.getState(), "all", "unread");

      yield* activity.loadMore("all", "unread");
      expect(requestedCursors).toEqual([undefined, "after-page-1", undefined]);

      yield* Deferred.succeed(releaseReload, undefined);
      yield* Fiber.join(reloading);

      expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([200, 199]);
      expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-page-1");

      // Even if a same-generation, same-revision page-3 continuation captured before replace
      // finishes afterward, listReplaceSeq rejects it so page 2 is never skipped.
      mutations.landActivityPage(
        "all",
        "unread",
        {
          items: [item(1, 1)],
          users: [userFixture(2)],
          unreadCount: 201,
          unreadRevision: 5,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          nextCursor: null,
        },
        "more",
        stalePage3Start,
      );

      expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([200, 199]);
      expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-page-1");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("obsolete older loadMore continuation returns early without polluting a confirmed-empty Mentions list", () => {
    mutations.reset();

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(4, 40, "unread", "message_reminder")],
        users: [userFixture(2)],
        unreadCount: 1,
        unreadRevision: 203,
        evaluatedAt: "2026-10-10T12:00:03.000000000Z",
        nextCursor: "after-203",
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    mutations.landActivityPage(
      "mentions",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 1,
        unreadRevision: 203,
        evaluatedAt: "2026-10-10T12:00:03.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "mentions", "unread"),
    );

    mutations.setActivityListLoading("all", "unread", true);

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(2, 20, "unread", "mention")],
        users: [userFixture(2)],
        unreadCount: 2,
        unreadRevision: 200,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: "after-2",
      },
      "more",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    expect(activityListOf(store.getState(), "mentions", "unread").ids).toEqual([]);
    expect(store.getState().activity.items[2]).toBeUndefined();
    expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-203");
    expect(activityListOf(store.getState(), "all", "unread").loadingMore).toBe(false);
  });

  it.effect(
    "rev-202 activity.read event and failed rollback never wipe a rev-202 authoritative GET of 100 unread reminders or its cursor",
    () =>
      Effect.gen(function* () {
        mutations.reset();
        mutations.setBlocks({ viewerId: 1, people: [], revision: 1 });

        const reminders = Array.from({ length: 100 }, (_, index) => {
          const id = 200 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "message_reminder");

          return {
            ...base,
            createdAt: timestamp,
            updatedAt: timestamp,
            source: {
              ...base.source,
              sourceType: "saved_item" as const,
              creatorId: 2,
            },
          };
        });

        // Authoritative rev-202 unread GET lands 100 surviving reminders + cursor.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: reminders,
            users: [userFixture(2)],
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            nextCursor: "after-101",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        // Rev-202 activity.read event arrives afterward: strict `<` leaves rev-202 rows & cursor intact.
        mutations.applyEvents(
          [
            {
              seq: 1,
              topic: "user",
              type: "activity.read",
              data: {
                itemIds: null,
                readAt: at(50),
                readRevision: 202,
                unreadCount: 0,
                unreadRevision: 202,
                evaluatedAt: "2026-10-06T09:50:00.000000000Z",
              },
            },
          ],
          Date.parse(at(50)),
        );

        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-101");
        expect(store.getState().activity.items[200]?.state).toBe("unread");

        // A failed markAllRead also rolls back all 100 rev-202 reminders and restores "after-101".
        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.fail(new NetworkError({ message: "offline" })),
        );

        const exit = yield* Effect.exit(activity.markAllRead());

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(100);
        expect(activityListOf(store.getState(), "all", "unread").nextCursor).toBe("after-101");
        expect(store.getState().activity.items[200]?.state).toBe("unread");
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "starting Handle after a bulk clear and failing preserves bulkInferred override for later authoritative unread pages",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        const reminder: ActivityItem = {
          ...item(11, 30, "unread", "message_reminder"),
          source: {
            ...item(11, 30, "unread", "message_reminder").source,
            sourceType: "saved_item",
            creatorId: 2,
          },
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 200,
            evaluatedAt: "2026-10-06T09:30:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;

        yield* fake.route("POST /activity/read", () =>
          Effect.succeed({
            unreadCount: 0,
            unreadRevision: 202,
            evaluatedAt: "2026-10-06T09:50:00.000000000Z",
          }),
        );

        yield* activity.markAllRead();
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Handle starts AFTER the bulk clear and fails: rollback must retain bulkInferredReadRevisions[11].
        yield* fake.route("PATCH /activity/11", () =>
          Effect.fail(new NetworkError({ message: "offline" })),
        );

        const exit = yield* Effect.exit(activity.setState(11, "handled"));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(store.getState().activity.items[11]?.state).toBe("read");

        // Unignore at rev 203 + authoritative rev-203 GET returning untouched reminder unread still wins.
        mutations.applyBlockState({ viewerId: 1, userId: 2, ignoredByMe: false, revision: 203 });

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [reminder],
            users: [userFixture(2)],
            unreadCount: 1,
            unreadRevision: 203,
            evaluatedAt: "2026-10-06T09:51:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        expect(store.getState().activity.items[11]?.state).toBe("unread");
        expect(store.getState().activity.items[11]?.updatedAt).toBe(at(30));
        expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([11]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("server-confirmed rev-201 Handle reply beats a later rev-202 bulk-inferred read", () =>
    Effect.gen(function* () {
      mutations.reset();

      const mention11 = item(11, 30, "unread", "mention");
      const mention12 = item(12, 30, "unread", "mention");

      mutations.landActivityPage(
        "all",
        "unread",
        {
          items: [mention11, mention12],
          users: [userFixture(2)],
          unreadCount: 2,
          unreadRevision: 200,
          evaluatedAt: "2026-10-06T09:30:00.000000000Z",
          nextCursor: null,
        },
        "replace",
        activityLoadStart(store.getState(), "all", "unread"),
      );

      mutations.landActivityPage(
        "all",
        "handled",
        {
          items: [],
          users: [],
          unreadCount: 2,
          unreadRevision: 200,
          evaluatedAt: "2026-10-06T09:30:00.000000000Z",
          nextCursor: null,
        },
        "replace",
        activityLoadStart(store.getState(), "all", "handled"),
      );

      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const release = yield* Deferred.make<void>();

      yield* fake.route("PATCH /activity/11", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(release)),
          Effect.as({
            item: item(11, 40, "handled", "mention"),
            unreadCount: 1,
            unreadRevision: 201,
            evaluatedAt: "2026-10-06T09:40:00.000000000Z",
          }),
        ),
      );

      const running = yield* Effect.forkChild(activity.setState(11, "handled"));

      yield* Deferred.await(started);

      // Rev-202 bulk read arrives before the rev-201 Handle reply.
      mutations.applyEvents(
        [
          {
            seq: 1,
            topic: "user",
            type: "activity.read",
            data: {
              itemIds: null,
              readAt: at(50),
              readRevision: 202,
              unreadCount: 0,
              unreadRevision: 202,
              evaluatedAt: "2026-10-06T09:50:00.000000000Z",
            },
          },
        ],
        Date.parse(at(50)),
      );

      // Rev-201 confirmed Handle reply lands: must beat the rev-202 bulk-inferred read.
      yield* Deferred.succeed(release, undefined);
      yield* Fiber.join(running);

      expect(store.getState().activity.items[11]?.state).toBe("handled");
      expect(store.getState().activity.items[11]?.updatedAt).toBe(at(40));
      expect(activityListOf(store.getState(), "all", "handled").ids).toEqual([11]);

      // Non-pending path: a delayed rev-201 confirmed handled event for item 12 also beats the
      // rev-202 bulk-inferred read.
      mutations.applyActivityItem(item(12, 40, "handled", "mention"), {
        unreadCount: 1,
        unreadRevision: 201,
        evaluatedAt: "2026-10-06T09:40:00.000000000Z",
      });

      expect(store.getState().activity.items[12]?.state).toBe("handled");
      expect(activityListOf(store.getState(), "all", "handled").ids).toEqual([12, 11]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "landing page 2 at a newer revision during a failing markAllRead restores all 100 page-1 rows plus page 2",
    () =>
      Effect.gen(function* () {
        mutations.reset();

        const page1Items = Array.from({ length: 100 }, (_, index) => {
          const id = 101 - index;
          const timestamp = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + id * 1_000).toISOString();
          const base = item(id, 1, "unread", "mention");

          return { ...base, createdAt: timestamp, updatedAt: timestamp };
        });

        const page2Time = new Date(Date.UTC(2026, 9, 6, 9, 0, 0) + 1_000).toISOString();

        const page2Item: ActivityItem = {
          ...item(1, 1, "unread", "mention"),
          createdAt: page2Time,
          updatedAt: page2Time,
        };

        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: page1Items,
            users: [userFixture(2)],
            unreadCount: 101,
            unreadRevision: 200,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: "after-2",
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        const fake = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.route("POST /activity/read", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "offline" }))),
          ),
        );

        const running = yield* Effect.forkChild(activity.markAllRead());

        yield* Deferred.await(started);

        // Page 2 (mode: "more") lands at a newer revision (201) while POST is pending.
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [page2Item],
            users: [userFixture(2)],
            unreadCount: 101,
            unreadRevision: 201,
            evaluatedAt: "2026-10-10T12:00:01.000000000Z",
            nextCursor: null,
          },
          "more",
          activityLoadStart(store.getState(), "all", "unread"),
        );

        // Failing markAllRead must restore all 100 page-1 rows alongside page 2 (101 total).
        yield* Deferred.succeed(release, undefined);
        const exit = yield* Effect.exit(Fiber.join(running));

        expect(Exit.isFailure(exit)).toBe(true);
        expect(activityListOf(store.getState(), "all", "unread").ids).toHaveLength(101);
        expect(activityListOf(store.getState(), "all", "unread").ids[0]).toBe(101);
        expect(activityListOf(store.getState(), "all", "unread").ids.at(-1)).toBe(1);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it("delayed rev-200 All continuation does not insert rows into a newer rev-203 Mentions list", () => {
    mutations.reset();

    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(4, 40, "unread", "message_reminder")],
        users: [userFixture(2)],
        unreadCount: 2,
        unreadRevision: 200,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: "after-4",
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    // Mentions refreshes with a newer authoritative rev-203 first-page replace returning empty.
    mutations.landActivityPage(
      "mentions",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 1,
        unreadRevision: 203,
        evaluatedAt: "2026-10-10T12:00:03.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "mentions", "unread"),
    );

    // Delayed rev-200 continuation for All (valid for rev-200 All) carries an old mention: must
    // NOT cross-place into rev-203 Mentions.
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [item(2, 20, "unread", "mention")],
        users: [userFixture(2)],
        unreadCount: 2,
        unreadRevision: 200,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "more",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    expect(activityListOf(store.getState(), "mentions", "unread").ids).toEqual([]);
  });
});

describe("saved actions", () => {
  afterEach(() => mutations.reset());

  it.effect("move an item marked done at once, and back when the server refuses", () =>
    Effect.gen(function* () {
      seedSaved();

      const fake = yield* FakeApi;
      let during: readonly number[] = [];

      yield* fake.route("PATCH /saved/2", () => {
        during = savedListOf(store.getState(), "done").ids;

        return Effect.succeed(savedItem(2, 102, 20, true));
      });

      yield* saved.setStatus(2, "done");

      expect(during).toEqual([2]);
      expect(savedListOf(store.getState(), "in_progress").ids).toEqual([1]);

      yield* fake.route("PATCH /saved/1", refuse);
      yield* Effect.flip(saved.setStatus(1, "done"));

      expect(savedListOf(store.getState(), "in_progress").ids).toEqual([1]);
      expect(savedListOf(store.getState(), "done").ids).toEqual([2]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("remove an item and its mark at once, and bring both back when refused", () =>
    Effect.gen(function* () {
      seedSaved();

      const fake = yield* FakeApi;
      let markDuring: number | undefined = -1;

      yield* fake.route("DELETE /saved/2", () => {
        markDuring = store.getState().saved[102];

        return refuse();
      });

      yield* Effect.flip(saved.remove(2));

      expect(markDuring).toBeUndefined();
      expect(store.getState().saved[102]).toBe(2);
      expect(savedListOf(store.getState(), "all").ids).toEqual([2, 1]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep an event's copy when a refused change ends, and reload on 404", () =>
    Effect.gen(function* () {
      seedSaved();

      const fake = yield* FakeApi;

      yield* fake.route("PATCH /saved/2", () => {
        mutations.applySavedChange(102, { ...savedItem(2, 102, 20), remindAt: at(59) });

        return refuse();
      });
      yield* Effect.flip(saved.setStatus(2, "done"));

      expect(store.getState().savedList.items[2]?.remindAt).toBe(at(59));
      expect(savedListOf(store.getState(), "in_progress").ids).toEqual([2, 1]);

      yield* fake.route("DELETE /saved/1", () => Effect.fail(new NotFound({ message: "Gone" })));
      yield* Effect.flip(saved.remove(1));

      expect(store.getState().saved[101]).toBeUndefined();
      expect(savedListOf(store.getState(), "all")).toMatchObject({ ids: [2], stale: true });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("set a reminder by saving again, landing the server's item", () =>
    Effect.gen(function* () {
      seedSaved();

      const fake = yield* FakeApi;
      const reminded = { ...savedItem(1, 101, 10), remindAt: at(59) };

      yield* fake.route("POST /saved", (request) => {
        expect(request.body).toMatchObject({ messageId: 101, remindAt: at(59) });

        return Effect.succeed(reminded);
      });

      yield* saved.setReminder(101, at(59));

      expect(savedItemForMessage(store.getState(), 101)?.remindAt).toBe(at(59));
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("saved restore (Undo)", () => {
  afterEach(() => mutations.reset());

  it.effect("saves a done item again and marks the new item done", () =>
    Effect.gen(function* () {
      seedSaved();
      yield* TestClock.setTime(Date.parse(at(30)));

      // Item 1, done with a reminder still to come, was just removed.
      const removed = { ...savedItem(1, 101, 10, true), remindAt: at(50) };

      mutations.applySavedChange(101, null);

      const fake = yield* FakeApi;
      const posted: unknown[] = [];

      yield* fake.route("POST /saved", (request) => {
        posted.push(request.body);

        return Effect.succeed({ ...savedItem(7, 101, 30), remindAt: at(50) });
      });
      yield* fake.reply("PATCH /saved/7", { ...savedItem(7, 101, 30, true), remindAt: at(50) });

      const restored = yield* saved.restore(removed);

      expect(posted).toEqual([{ messageId: 101, remindAt: at(50) }]);
      expect(restored.status).toBe("done");
      expect(savedItemForMessage(store.getState(), 101)?.status).toBe("done");
      expect(savedListOf(store.getState(), "done").ids).toEqual([7]);
      expect(savedListOf(store.getState(), "in_progress").ids).toEqual([2]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("leaves out a reminder that already went out or is now past, and skips the PATCH", () =>
    Effect.gen(function* () {
      seedSaved();
      yield* TestClock.setTime(Date.parse(at(30)));

      const fake = yield* FakeApi;
      const posted: unknown[] = [];

      yield* fake.route("POST /saved", (request) => {
        posted.push(request.body);

        return Effect.succeed(savedItem(8, 104, 30));
      });

      yield* saved.restore({ ...savedItem(4, 104, 5), remindAt: at(20) });
      yield* saved.restore({ ...savedItem(4, 104, 5), remindAt: at(50), remindedAt: at(25) });

      expect(posted).toEqual([
        { messageId: 104, remindAt: null },
        { messageId: 104, remindAt: null },
      ]);
      expect((yield* fake.requests).filter((request) => request.method === "PATCH")).toEqual([]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("scheduled actions", () => {
  afterEach(() => mutations.reset());

  it.effect("send one now: sent moves it to Past", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.reply(
        "POST /scheduled_messages/1/send_now",
        scheduledMessage(1, 10, {
          state: "sent",
          sendable: false,
          sentAt: at(11),
          sentMessageId: 901,
        }),
      );

      expect(yield* scheduled.sendNow(1)).toBe("sent");
      expect(scheduledListOf(store.getState(), "pending").ids).toEqual([2]);
      expect(scheduledListOf(store.getState(), roomScheduledKey(ROOM)).ids).toEqual([2]);
      expect(scheduledListOf(store.getState(), "past").ids).toEqual([1, 9]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("send one now: held keeps it pending", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.reply(
        "POST /scheduled_messages/2/send_now",
        scheduledMessage(2, 20, { state: "sending" }),
      );

      expect(yield* scheduled.sendNow(2)).toBe("held");
      expect(scheduledListOf(store.getState(), "pending").ids).toEqual([1, 2]);
      expect(store.getState().scheduled.items[2]?.state).toBe("sending");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("send one now: a drop rejects with the reason and marks the lists for a reload", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.route("POST /scheduled_messages/1/send_now", () =>
        Effect.fail(new Validation({ message: "its thread was deleted", fields: {} })),
      );

      const failure = yield* Effect.flip(scheduled.sendNow(1));

      expect(failure).toBeInstanceOf(scheduled.ScheduledDropped);
      expect(failure.message).toBe("its thread was deleted");
      expect(scheduledListOf(store.getState(), "pending").stale).toBe(true);
      expect(scheduledListOf(store.getState(), "past").stale).toBe(true);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("send one now: another failure stays itself and leaves the lists alone", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.route("POST /scheduled_messages/1/send_now", () =>
        Effect.fail(new ServerError({ status: 500, message: "Something went wrong" })),
      );

      const failure = yield* Effect.flip(scheduled.sendNow(1));

      expect(failure).toBeInstanceOf(ServerError);
      expect(scheduledListOf(store.getState(), "pending").stale).toBe(false);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("cancel at once, and bring it back when it's sending (409)", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;
      let during: readonly number[] = [];

      yield* fake.route("DELETE /scheduled_messages/1", () => {
        during = scheduledListOf(store.getState(), "pending").ids;

        return Effect.fail(new Conflict({ message: "That message is sending right now" }));
      });

      yield* Effect.flip(scheduled.cancel(1));

      expect(during).toEqual([2]);
      expect(scheduledListOf(store.getState(), "pending").ids).toEqual([1, 2]);
      expect(scheduledListOf(store.getState(), roomScheduledKey(ROOM)).ids).toEqual([1, 2]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("cancel: a 404 leaves it gone and reloads; a sent copy meanwhile stays sent", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.route("DELETE /scheduled_messages/1", () =>
        Effect.fail(new NotFound({ message: "Not found" })),
      );
      yield* Effect.flip(scheduled.cancel(1));

      expect(scheduledListOf(store.getState(), "pending")).toMatchObject({
        ids: [2],
        stale: true,
      });

      const sent = scheduledMessage(2, 20, {
        state: "sent",
        sendable: false,
        sentAt: at(21),
        sentMessageId: 902,
      });

      yield* fake.route("DELETE /scheduled_messages/2", () => {
        mutations.applyScheduled(sent);

        return Effect.fail(new Conflict({ message: "That message is sending right now" }));
      });
      yield* Effect.flip(scheduled.cancel(2));

      expect(store.getState().scheduled.items[2]?.state).toBe("sent");
      expect(scheduledListOf(store.getState(), "pending").ids).toEqual([]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("create and reschedule land in order, and a room list asks for its room", () =>
    Effect.gen(function* () {
      seedScheduled();

      const fake = yield* FakeApi;

      yield* fake.reply(`POST /rooms/${ROOM}/scheduled_messages`, scheduledMessage(3, 15));
      yield* fake.reply("PATCH /scheduled_messages/1", scheduledMessage(1, 40));

      yield* scheduled.create(ROOM, {
        markdownSource: "Later 3",
        sendAt: at(15),
        threadId: null,
        replyToMessageId: null,
      });

      expect(scheduledListOf(store.getState(), "pending").ids).toEqual([1, 3, 2]);

      yield* scheduled.update(1, { sendAt: at(40) });

      expect(scheduledListOf(store.getState(), roomScheduledKey(ROOM)).ids).toEqual([3, 2, 1]);

      yield* fake.reply("GET /scheduled_messages", {
        scheduledMessages: [],
        conversations: [],
        nextCursor: null,
      });
      yield* scheduled.load(roomScheduledKey(ROOM));

      const last = (yield* fake.requests).at(-1);

      expect(last?.query).toEqual({ status: "pending", roomId: String(ROOM) });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("a scheduled list reloaded while its next page is on its way", () => {
  afterEach(() => mutations.reset());

  it.effect("records a failed reload as the first page's, and lets no older page land", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const moreStarted = yield* Deferred.make<void>();
      const moreGate = yield* Deferred.make<void>();
      let firstPage: "ok" | "down" = "ok";

      yield* fake.route("GET /scheduled_messages", (request) => {
        if ((request.query?.before ?? null) !== null) {
          return Deferred.succeed(moreStarted, undefined).pipe(
            Effect.andThen(Deferred.await(moreGate)),
            Effect.as({
              scheduledMessages: [scheduledMessage(3, 30)],
              conversations: [],
              nextCursor: null,
            }),
          );
        }

        return firstPage === "down"
          ? Effect.fail(new ServerError({ status: 503, message: "Service unavailable" }))
          : Effect.succeed({
              scheduledMessages: [scheduledMessage(1, 10)],
              conversations: [],
              nextCursor: "c",
            });
      });

      yield* scheduled.load("pending");

      const paging = yield* Effect.forkChild(scheduled.loadMore("pending"));

      yield* Deferred.await(moreStarted);

      // Access comes back (or anything else makes the list stale), and its reload fails.
      mutations.markScheduledStale();
      firstPage = "down";
      yield* scheduled.load("pending");

      const failed = scheduledListOf(store.getState(), "pending");

      expect(failed).toMatchObject({ firstPageFailed: true, stale: true, ids: [1] });

      // The next page asked for before the reload lands nowhere and changes nothing.
      yield* Deferred.succeed(moreGate, undefined);
      yield* Fiber.join(paging);
      expect(scheduledListOf(store.getState(), "pending")).toBe(failed);

      // Try again reloads the first page (see `retry`), and that clears it.
      firstPage = "ok";
      yield* scheduled.load("pending");
      expect(scheduledListOf(store.getState(), "pending")).toMatchObject({
        firstPageFailed: false,
        stale: false,
        ids: [1],
        error: null,
      });
      expect((yield* fake.requests).map((request) => request.query?.before ?? null)).toEqual([
        null,
        "c",
        null,
        null,
      ]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
