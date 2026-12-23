import { beforeEach, describe, expect, it } from "@effect/vitest";
import { Clock, Deferred, Effect, Fiber, Layer, Random, Ref } from "effect";
import { TestClock } from "effect/testing";
import { vi } from "vitest";
import { sidebarDirectLabel } from "../../mock/direct-label.ts";
import type { ApiRequest } from "../api/client.ts";
import { NetworkError, NotFound, ServerError, Validation } from "../api/errors.ts";
import type { Json } from "../api/json.ts";
import {
  FakeApi,
  meFixture,
  messageFixture,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
  userFixture,
} from "../api/testing.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import type { CreateMessage } from "../gen/CreateMessage.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { Settings } from "../gen/Settings.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import { followWorkspaceStyles } from "../lib/workspace-styles.ts";
import { activityListOf, activityLoadStart } from "../store/activity.ts";
import { emptyIgnores, ignoresStale } from "../store/ignores.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import type { Boot } from "../store/model.ts";
import { roomMuted } from "../store/notification-preferences.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import { MAX_REMOVED_THREADS } from "../store/threads.ts";
import { BOARD, boardDetail, boardListing, boardThread } from "../test/board-fixtures.ts";
import { notificationPreferencesFixture } from "../test/notification-fixtures.ts";
import * as activity from "./activity-actions.ts";
import * as boardActions from "./board-actions.ts";
import { listenForChatSounds } from "./chat-sounds.ts";
import { CURSOR_STORAGE_KEY } from "./cursor.ts";
import { Engine } from "./engine.ts";
import { SyncServices } from "./layers.ts";
import { Outbox } from "./outbox.ts";
import * as roomActions from "./room-actions.ts";
import { invalidateRoom, markSidebarSnapshot, onRoomRefresh } from "./room-refresh.ts";
import * as session from "./session.ts";
import { applySettingsSnapshot, beginSettingsEpoch } from "./settings-snapshot.ts";
import { settings } from "./settings.ts";
import { answeredForThisPage, pageReload } from "./sign-in-change.ts";
import { onResync, onSyncEvents } from "./signals.ts";
import { MemorySocket, TestLifecycle } from "./testing.ts";
import * as threadActions from "./thread-actions.ts";
import { Typing } from "./typing.ts";

/** A posted message's body, as the engine sends it. */
function postedMessage(request: ApiRequest): CreateMessage {
  // SAFETY: the engine sends a `CreateMessage` to the message endpoints.
  return request.body as CreateMessage;
}

const TestLayer = SyncServices.pipe(
  Layer.provideMerge(Layer.mergeAll(FakeApi.layerClient, MemorySocket.layer, TestLifecycle.layer)),
);

/** Jitter's random draw at 0.5 scales every delay by exactly 1. */
const noJitter: Random.Random = { nextIntUnsafe: () => 0, nextDoubleUnsafe: () => 0.5 };

type Services = Layer.Success<typeof TestLayer>;

/** Runs `body` against fresh sync services, an in-memory socket and API, and no jitter. */
const withSync = <A, E>(body: Effect.Effect<A, E, Services>) =>
  body.pipe(Effect.provide(TestLayer), Effect.provideService(Random.Random, noJitter));

/** Replies in board post 1's thread. */
const threadReplies = (ids: readonly number[]) =>
  pageFixture(ids.map((id) => messageFixture(id, BOARD, { threadId: 1 })));

/** Lets forked fibers run and the 16 ms coalescing window close. */
const settle = TestClock.adjust("20 millis");

/** Serves the routes the engine and room views fetch. */
const serve = (roomMessages: readonly MessageDTO[]) =>
  Effect.gen(function* () {
    const api = yield* FakeApi;

    yield* api.reply("GET /boot", { ...workspaceBoot, csrfToken: "token" });
    yield* api.reply("GET /blocks", { viewerId: 7, people: [], revision: 0 });
    yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
    yield* api.reply("GET /presence", { presences: [] });
    yield* api.reply("GET /rooms/12", roomDetailFixture(12));
    yield* api.reply("GET /rooms/12/messages", pageFixture(roomMessages));
    yield* api.reply("GET /users", { users: [] });
  });

/** Starts the engine in the background (the test's end interrupts it) and lets it connect. */
const startEngine = Effect.gen(function* () {
  const engine = yield* Engine;

  yield* Effect.forkChild(engine.run);
  yield* settle;
});

const pushEvents = (...events: readonly SyncEvent[]) =>
  Effect.gen(function* () {
    const socket = yield* MemorySocket;

    yield* socket.push({ t: "batch", events: [...events] });
    yield* settle;
  });

const welcome = (
  seq: number,
  resumed: boolean,
  epoch = "e1",
  replayThrough = seq,
  viewerId = meFixture.user.id,
) =>
  Effect.gen(function* () {
    const socket = yield* MemorySocket;

    yield* socket.push({ t: "welcome", epoch, seq, resumed, replayThrough, viewerId });
    yield* settle;
  });

function unreadEvent(seq: number, roomId = 12): SyncEvent {
  return {
    seq,
    topic: "user",
    type: "room.unread",
    data: { roomId, messageId: 100 + seq, mentioned: false },
  };
}

/** Milliseconds between successive dials. */
function gaps(dials: readonly number[]): readonly number[] {
  const result: number[] = [];

  for (let index = 1; index < dials.length; index++) {
    result.push((dials[index] ?? 0) - (dials[index - 1] ?? 0));
  }

  return result;
}

function hellos(sent: readonly ClientFrame[]) {
  return sent.filter((frame): frame is Extract<ClientFrame, { t: "hello" }> => frame.t === "hello");
}

function typingFrames(sent: readonly ClientFrame[]) {
  return sent.filter(
    (frame): frame is Extract<ClientFrame, { t: "typing" }> => frame.t === "typing",
  );
}

const activityItem: ActivityItem = {
  id: 40,
  eventType: "mention",
  state: "unread",
  readAt: null,
  handledAt: null,
  createdAt: "2026-10-06T09:00:00Z",
  updatedAt: "2026-10-06T09:00:00Z",
  source: {
    sourceType: "message",
    sourceId: 900,
    roomId: 12,
    threadId: null,
    messageId: 900,
    eventId: null,
    creatorId: 8,
    title: "general",
    body: "@you have a look?",
    occurredAt: "2026-10-06T09:00:00Z",
    approvalStatus: null,
    budgetCap: null,
    path: "/rooms/12/@900",
  },
};

const unreadCount = (roomId: number) => store.getState().sidebar.rows[roomId]?.unreadCount;

const workspaceBoot: Boot = {
  user: { id: 7, name: "Ada", avatarUrl: "/avatar.svg" },
  account: {
    name: "Smart Data",
    logoUrl: null,
    logoStillUrl: null,
    bannerUrl: null,
    bannerStillUrl: null,
    uploadLimitBytes: 100 * 1024 * 1024,
  },
  customStyles: "body { color: red; }",
  theme: "system",
  textSize: "default",
  cableUrl: "/cable",
  serviceWorkerUrl: null,
  version: "test",
  revision: null,
  appearancePreferences: null,
};

const timelineIds = (roomId: number) => store.getState().timelines[roomId]?.ids;

beforeEach(() => {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (X11; Linux x86_64)");
  beginSettingsEpoch();
  mutations.reset();
  session.resetRoomVisits();
  mutations.setMe(meFixture);
  sessionStorage.clear();
});

const appearanceSettings: Settings = {
  revision: 1,
  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
  profile: {
    userId: 7,
    name: "Ada",
    emailAddress: "ada@example.com",
    bio: null,
    avatarUrl: "/avatar.svg",
    avatarAttached: false,
    hasPassword: true,
    githubLogin: null,
    githubVerified: false,
    bot: false,
    pronouns: null,
    bannerUrl: null,
    bannerStillUrl: null,
    nickname: null,
  },
  appearance: {
    theme: "system",
    textSize: "default",
    timeZone: "UTC",
    timeZones: [],
    appearancePreferences: null,
  },
  notifications: {
    ...notificationPreferencesFixture,
    roomNotificationLevels: {},
    roomMuteUntil: { "12": "2026-10-10T12:15:00Z" },
  },
  status: {
    presenceSetting: "auto",
    customStatusEmoji: null,
    customStatusText: null,
    customStatusExpiresAt: null,
    meetingStatusEnabled: false,
    oooCalendarEnabled: false,
    oooUntil: null,
    oooManual: false,
    oooNote: null,
    calendarError: null,
  },
  calls: { voiceMode: "voice_activity", pushToTalkKey: null },
  integrations: {
    google: {
      signInConfigured: false,
      identityEmail: null,
      calendarConfigured: false,
      connected: false,
      calendar: false,
      drive: false,
      email: null,
    },
    github: { state: "missing" },
    githubAppConfigured: false,
    fizzy: { state: "missing" },
    managePath: "/users/me/profile",
    slackImportPath: "/slack/imports",
  },
};

const realFetch = globalThis.fetch;

/** Answers fetches with `intercept`; the default passes through to the real `fetch`. */
let intercept: typeof fetch = realFetch;

vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => intercept(input, init));

/**
 * Holds `GET /settings` until `release`; every other fetch gets a 404. Call `restore` when done.
 * The spy stays installed for the whole file, since the API client keeps the fetch it first saw.
 */
function gateSettingsFetch(settingsBody: Settings) {
  let markRequested: () => void = () => undefined;

  const requested = new Promise<void>((resolve) => {
    markRequested = resolve;
  });

  let release: () => void = () => undefined;

  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });

  intercept = async (input) => {
    if (!String(input).endsWith("/settings")) {
      return new Response("{}", { status: 404 });
    }

    markRequested();
    await gate;

    return new Response(JSON.stringify(settingsBody));
  };

  return {
    requested,
    release,
    restore: () => {
      release();
      intercept = realFetch;
    },
  };
}

describe("appearance epoch ordering", () => {
  it.effect("accepts a settings load that finishes after the first welcome of a page", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        yield* startEngine;

        const { requested, release, restore } = gateSettingsFetch({
          ...appearanceSettings,
          revision: 1,
        });

        try {
          const load = settings.load();

          yield* Effect.promise(() => requested);
          yield* welcome(10, false);
          release();

          const loaded = yield* Effect.promise(() => load);

          expect(loaded.revision).toBe(1);
        } finally {
          release();
          restore();
        }
      }),
    ),
  );

  it.effect("rejects a settings load that finishes after a real server restart", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(10, false, "e1");

        const { requested, release, restore } = gateSettingsFetch({
          ...appearanceSettings,
          revision: 1,
        });

        try {
          const load = settings.load();
          const rejected = expect(load).rejects.toThrow("The server restarted");

          yield* Effect.promise(() => requested);
          yield* socket.drop;
          yield* TestClock.adjust(250);
          yield* welcome(0, false, "e2");
          release();

          yield* Effect.promise(() => rejected);
        } finally {
          release();
          restore();
        }
      }),
    ),
  );

  it.effect("preserves appearance ordering when reconnecting to the same server epoch", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        yield* serve([]);
        yield* startEngine;
        yield* welcome(10, false);
        yield* pushEvents({
          seq: 11,
          topic: "user",
          type: "settings.updated",
          data: {
            ...appearanceSettings,
            revision: 100,
            appearance: { ...appearanceSettings.appearance, theme: "dark" },
          },
        });
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(11, true);
        yield* pushEvents({
          seq: 12,
          topic: "user",
          type: "settings.updated",
          data: {
            ...appearanceSettings,
            revision: 1,
            appearance: { ...appearanceSettings.appearance, theme: "light" },
          },
        });
        expect(store.getState().me?.preferences).toMatchObject({
          settingsRevision: 100,
          theme: "dark",
        });
      }),
    ),
  );

  it.effect("accepts lower appearance revisions after a server restore", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(10, false);
        yield* pushEvents({
          seq: 11,
          topic: "user",
          type: "settings.updated",
          data: {
            ...appearanceSettings,
            revision: 100,
            appearance: {
              ...appearanceSettings.appearance,
              theme: "dark",
              appearancePreferences: { version: 1, palette: "forest" },
            },
          },
        });
        expect(store.getState().me?.preferences.settingsRevision).toBe(100);

        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(0, false, "restored");
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "settings.updated",
          data: {
            ...appearanceSettings,
            revision: 1,
            appearance: {
              ...appearanceSettings.appearance,
              theme: "light",
              appearancePreferences: { version: 1, palette: "ocean" },
            },
          },
        });

        expect(store.getState().me?.preferences).toMatchObject({
          settingsRevision: 1,
          theme: "light",
          appearancePreferences: { version: 1, palette: "ocean" },
        });
      }),
    ),
  );
});

describe("notification settings sync", () => {
  it.effect("receives another session's mute before playing a live sound in the visible room", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        yield* startEngine;
        yield* welcome(0, true);
        yield* session.openRoom(12, null);
        yield* settle;

        const snapshot = appearanceSettings;

        const before = {
          ...snapshot,
          revision: 0,
          notifications: { ...snapshot.notifications, roomMuteUntil: {} },
        };

        applySettingsSnapshot(before);
        const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue(undefined);
        const stop = listenForChatSounds(12, () => true);

        try {
          const sound = {
            name: "bell",
            url: "/assets/bell.mp3",
            presentation: { kind: "text", text: "bell" },
          } satisfies NonNullable<MessageDTO["sound"]>;

          yield* pushEvents(
            { seq: 1, topic: "user", type: "settings.updated", data: snapshot },
            {
              seq: 2,
              topic: "room:12",
              type: "message.created",
              data: messageFixture(100, 12, { sound }),
            },
          );
          expect(play).not.toHaveBeenCalled();
          expect(
            roomMuted(
              store.getState().sidebar.notificationPreferences,
              12,
              Date.parse(snapshot.evaluatedAt),
            ),
          ).toBe(true);
          expect(applySettingsSnapshot(before).revision).toBe(1);

          const expired = {
            ...snapshot,
            evaluatedAt: "2026-10-10T12:15:00.000000000Z",
            notifications: { ...snapshot.notifications, roomMuteUntil: {} },
          };

          yield* pushEvents(
            { seq: 3, topic: "user", type: "settings.updated", data: expired },
            { seq: 4, topic: "user", type: "settings.updated", data: snapshot },
            { seq: 5, topic: "user", type: "settings.updated", data: before },
          );
          expect(store.getState().sidebar.notificationPreferences?.roomMuteUntil).toEqual({});
          expect(applySettingsSnapshot(snapshot).evaluatedAt).toBe(expired.evaluatedAt);
          yield* pushEvents({
            seq: 6,
            topic: "room:12",
            type: "message.created",
            data: messageFixture(101, 12, { sound }),
          });
          expect(play).toHaveBeenCalledOnce();
        } finally {
          stop();
          play.mockRestore();
        }
      }),
    ),
  );
});

describe("reconnecting", () => {
  it.effect("retains a confirmed read interrupted while the socket reconnects", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        const fake = yield* FakeApi;
        const socket = yield* MemorySocket;
        const firstStarted = yield* Deferred.make<void>();
        const secondStarted = yield* Deferred.make<void>();
        const secondRelease = yield* Deferred.make<void>();
        const secondItem = { ...activityItem, id: 41 };

        const read: ActivityItem = {
          ...activityItem,
          state: "read",
          readAt: "2026-10-06T09:01:00Z",
          updatedAt: "2026-10-06T09:01:00Z",
        };

        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* startEngine;
        yield* welcome(10, false);
        mutations.landActivityPage(
          "all",
          "unread",
          {
            items: [activityItem, secondItem],
            users: [],
            unreadCount: 5,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            nextCursor: null,
          },
          "replace",
          activityLoadStart(store.getState(), "all", "unread"),
        );
        yield* fake.route("PATCH /activity/40", () =>
          Deferred.succeed(firstStarted, undefined).pipe(Effect.andThen(Effect.never)),
        );
        yield* fake.route("PATCH /activity/41", () =>
          Deferred.succeed(secondStarted, undefined).pipe(
            Effect.andThen(Deferred.await(secondRelease)),
            Effect.andThen(Effect.fail(new NetworkError({ message: "Connection lost" }))),
          ),
        );
        const first = yield* Effect.forkChild(activity.setState(40, "read"));

        yield* Deferred.await(firstStarted);
        expect(store.getState().activity.unreadCount).toBe(4);
        const second = yield* Effect.forkChild(Effect.exit(activity.setState(41, "read")));

        yield* Deferred.await(secondStarted);
        expect(store.getState().activity.unreadCount).toBe(3);
        yield* pushEvents({
          seq: 11,
          topic: "user",
          type: "activity.item",
          data: {
            item: read,
            unreadCount: 4,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        });
        expect(store.getState().activity.unreadCount).toBe(3);
        yield* socket.drop;
        yield* Fiber.interrupt(first);
        expect(store.getState().activity.unreadCount).toBe(3);
        expect(store.getState().activity.items[40]).toEqual(read);

        // The welcome abandons B's unconfirmed optimism and installs A's authoritative count.
        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 4,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* TestClock.adjust("250 millis");
        yield* welcome(11, true);
        expect(store.getState().activity.unreadCount).toBe(4);
        expect(store.getState().activity.pendingUnread).toEqual({});
        expect(store.getState().activity.items[40]).toEqual(read);
        expect(store.getState().activity.items[41]).toBe(secondItem);
        yield* Deferred.succeed(secondRelease, undefined);
        expect((yield* Fiber.join(second))._tag).toBe("Failure");
        expect(store.getState().activity.unreadCount).toBe(4);
        expect(store.getState().activity.items[40]).toEqual(read);
      }),
    ),
  );

  it.effect("processes replay and live events after a reconnect count refresh times out", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        const fake = yield* FakeApi;
        const socket = yield* MemorySocket;
        const started = yield* Deferred.make<void>();
        const cancelled = yield* Deferred.make<void>();

        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* startEngine;
        yield* welcome(10, false);
        yield* fake.route("GET /activity/unread_count", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Effect.never),
            Effect.ensuring(Deferred.succeed(cancelled, undefined)),
          ),
        );
        yield* socket.drop;
        yield* TestClock.adjust("250 millis");
        yield* welcome(11, true);
        yield* Deferred.await(started);
        yield* pushEvents(
          {
            seq: 11,
            topic: "user",
            type: "activity.item",
            data: {
              item: activityItem,
              unreadCount: 6,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            },
          },
          unreadEvent(12),
        );
        expect(store.getState().activity.unreadCount).toBe(6);
        yield* TestClock.adjust("15 seconds");
        yield* settle;
        expect(store.getState().activity.unreadCount).toBe(6);
        expect(store.getState().activity.items[40]).toEqual(activityItem);
        expect(unreadCount(12)).toBe(1);
        expect(yield* Deferred.isDone(cancelled)).toBe(true);
        yield* pushEvents({
          seq: 13,
          topic: "user",
          type: "activity.item",
          data: {
            item: { ...activityItem, id: 41 },
            unreadCount: 7,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        });
        expect(store.getState().activity.unreadCount).toBe(7);
        expect(store.getState().activity.items[41]).toBeDefined();
      }),
    ),
  );

  for (const resumed of [true, false]) {
    it.effect(
      `processes frames while the reconnect count refresh is pending (resumed=${resumed})`,
      () =>
        withSync(
          Effect.gen(function* () {
            yield* serve([]);
            const fake = yield* FakeApi;
            const socket = yield* MemorySocket;
            const started = yield* Deferred.make<void>();
            const release = yield* Deferred.make<void>();

            yield* fake.reply("GET /activity/unread_count", {
              unreadCount: 5,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            });
            yield* startEngine;
            yield* welcome(10, false);
            yield* fake.route("GET /activity/unread_count", () =>
              Deferred.succeed(started, undefined).pipe(
                Effect.andThen(Deferred.await(release)),
                Effect.as({
                  unreadCount: 6,
                  unreadRevision: 2,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                }),
              ),
            );
            yield* socket.drop;
            yield* TestClock.adjust("250 millis");
            yield* welcome(11, resumed);
            yield* Deferred.await(started);
            yield* pushEvents(
              {
                seq: 12,
                topic: "user",
                type: "activity.item",
                data: {
                  item: activityItem,
                  unreadCount: 6,
                  unreadRevision: 2,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                },
              },
              unreadEvent(13),
            );
            expect(store.getState().activity.unreadCount).toBe(6);
            expect(store.getState().activity.items[40]).toEqual(activityItem);
            expect(unreadCount(12)).toBe(1);
            yield* pushEvents({
              seq: 14,
              topic: "user",
              type: "activity.item",
              data: {
                item: { ...activityItem, id: 41 },
                unreadCount: 7,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            });
            expect(store.getState().activity.unreadCount).toBe(7);
            expect(yield* Deferred.isDone(release)).toBe(false);
            yield* Deferred.succeed(release, undefined);
            yield* settle;
            expect(store.getState().activity.unreadCount).toBe(7);
          }),
        ),
    );
  }

  it.effect("ignores replay coverage from a count refresh in an old generation", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        const fake = yield* FakeApi;
        const socket = yield* MemorySocket;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* startEngine;
        yield* welcome(10, false);
        yield* fake.route("GET /activity/unread_count", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 9,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        yield* socket.drop;
        yield* TestClock.adjust("250 millis");
        yield* welcome(100, true);
        yield* Deferred.await(started);
        yield* socket.drop;
        yield* TestClock.adjust("500 millis");
        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 2,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* welcome(10, false, "e2");
        expect(store.getState().activity.unreadCount).toBe(2);
        yield* Deferred.succeed(release, undefined);
        yield* settle;
        expect(store.getState().activity.unreadCount).toBe(2);
        yield* pushEvents({
          seq: 11,
          topic: "user",
          type: "activity.item",
          data: {
            item: activityItem,
            unreadCount: 3,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          },
        });
        expect(store.getState().activity.unreadCount).toBe(3);
        expect(store.getState().activity.items[40]).toEqual(activityItem);
      }),
    ),
  );

  for (const resumed of [true, false]) {
    it.effect(`reconciles a stalled read on a same-epoch reconnect (resumed=${resumed})`, () =>
      withSync(
        Effect.gen(function* () {
          yield* serve([]);
          const fake = yield* FakeApi;
          const socket = yield* MemorySocket;
          const started = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();

          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 5,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* startEngine;
          yield* welcome(10, false);
          mutations.landActivityPage(
            "all",
            "unread",
            {
              items: [activityItem],
              users: [],
              unreadCount: 5,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              nextCursor: null,
            },
            "replace",
            activityLoadStart(store.getState(), "all", "unread"),
          );
          yield* fake.route("PATCH /activity/40", () =>
            Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as({
                item: {
                  ...activityItem,
                  state: "read",
                  readAt: "2026-10-06T09:01:00Z",
                  updatedAt: "2026-10-06T09:01:00Z",
                },
                unreadCount: 4,
                unreadRevision: 2,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              }),
            ),
          );
          const changing = yield* Effect.forkChild(activity.setState(40, "read"));

          yield* Deferred.await(started);
          expect(store.getState().activity.unreadCount).toBe(4);
          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 6,
            unreadRevision: 3,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* activity.loadUnreadCount();
          expect(store.getState().activity.unreadCount).toBe(4);
          yield* socket.drop;
          yield* TestClock.adjust("250 millis");
          yield* welcome(11, resumed);
          expect(store.getState().activity.unreadCount).toBe(6);
          expect(store.getState().activity.pendingUnread).toEqual({});
          expect(store.getState().activity.items[40]).toBe(activityItem);
          expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
          const versions = store.getState().activity.versions;

          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 5,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* activity.loadUnreadCount();
          expect(store.getState().activity.unreadCount).toBe(6);
          expect(store.getState().activity.versions).toBe(versions);
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(changing);
          expect(store.getState().activity.unreadCount).toBe(6);
          expect(store.getState().activity.items[40]).toBe(activityItem);
        }),
      ),
    );
  }

  for (const kind of ["page", "tokenless mutation"] as const) {
    it.effect(`fences an old ${kind} on reconnect without pending reads`, () =>
      withSync(
        Effect.gen(function* () {
          yield* serve([]);
          const fake = yield* FakeApi;
          const socket = yield* MemorySocket;
          const started = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();

          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 5,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* startEngine;
          yield* welcome(10, false);
          mutations.landActivityPage(
            "all",
            "unread",
            {
              items: [activityItem],
              users: [],
              unreadCount: 5,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              nextCursor: null,
            },
            "replace",
            activityLoadStart(store.getState(), "all", "unread"),
          );

          const oldItem = { ...activityItem, updatedAt: "2026-10-06T09:01:00Z" };

          const hold = Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
          );

          if (kind === "page") {
            yield* fake.route("GET /activity", () =>
              hold.pipe(
                Effect.as({
                  items: [oldItem],
                  users: [],
                  unreadCount: 5,
                  unreadRevision: 2,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  nextCursor: null,
                }),
              ),
            );
          } else {
            yield* fake.route("PATCH /activity/40", () =>
              hold.pipe(
                Effect.as({
                  item: oldItem,
                  unreadCount: 5,
                  unreadRevision: 2,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                }),
              ),
            );
          }

          const oldRequest = yield* Effect.forkChild(
            kind === "page"
              ? activity.load("all", "unread")
              : activity.setState(40, "unhandled").pipe(Effect.asVoid),
          );

          yield* Deferred.await(started);
          expect(store.getState().activity.pendingUnread).toEqual({});
          yield* fake.reply("GET /activity/unread_count", {
            unreadCount: 5,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* socket.drop;
          yield* TestClock.adjust("250 millis");
          yield* welcome(11, true);
          yield* pushEvents({
            seq: 12,
            topic: "user",
            type: "activity.item",
            data: {
              item: { ...activityItem, id: 41, updatedAt: "2026-10-06T09:02:00Z" },
              unreadCount: 6,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            },
          });
          expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([41, 40]);
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(oldRequest);
          expect(activityListOf(store.getState(), "all", "unread").ids).toEqual([41, 40]);
          expect(store.getState().activity.items[40]).toBe(activityItem);
          expect(store.getState().activity.unreadCount).toBe(6);
          expect(activityListOf(store.getState(), "all", "unread").stale).toBe(true);
        }),
      ),
    );
  }

  it.effect("replaces a fenced count request on a resumed reconnect without pending reads", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        const fake = yield* FakeApi;
        const socket = yield* MemorySocket;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();

        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* startEngine;
        yield* welcome(10, false);
        yield* fake.route("GET /activity/unread_count", () =>
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(release)),
            Effect.as({
              unreadCount: 6,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            }),
          ),
        );
        const oldRequest = yield* Effect.forkChild(activity.loadUnreadCount());

        yield* Deferred.await(started);
        yield* fake.reply("GET /activity/unread_count", {
          unreadCount: 7,
          unreadRevision: 3,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* socket.drop;
        yield* TestClock.adjust("250 millis");
        yield* welcome(10, true);
        expect(store.getState().activity.pendingUnread).toEqual({});
        expect(store.getState().activity.unreadCount).toBe(7);
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(oldRequest);
        expect(store.getState().activity.unreadCount).toBe(7);
      }),
    ),
  );

  it.effect("waits 250 ms, doubling to a 30 s cap; a minute online resets the backoff", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* socket.setReachable(false);
        yield* startEngine;

        for (const delay of [250, 500, 1000, 2000, 4000, 8000, 16_000, 30_000, 30_000]) {
          yield* TestClock.adjust(delay);
        }

        expect(gaps(yield* socket.dials)).toEqual([
          250, 500, 1000, 2000, 4000, 8000, 16_000, 30_000, 30_000,
        ]);
        expect(store.getState().connection).toBe("reconnecting");

        yield* socket.setReachable(true);
        yield* TestClock.adjust(30_000);

        expect(yield* socket.isOpen).toBe(true);
        expect(store.getState().connection).toBe("online");

        // Pings keep a quiet connection alive past the 30 s silence limit.
        for (let ping = 0; ping < 3; ping++) {
          yield* TestClock.adjust(20_000);
          yield* socket.push({ t: "ping" });
        }

        yield* settle;

        expect(yield* socket.isOpen).toBe(true);

        const droppedAt = yield* Clock.currentTimeMillis;

        yield* socket.drop;
        yield* TestClock.adjust(250);

        expect((yield* socket.dials).at(-1)).toBe(droppedAt + 250);

        // A short-lived connection doesn't reset it: the next wait doubles.
        const droppedAgainAt = yield* Clock.currentTimeMillis;

        yield* socket.drop;
        yield* TestClock.adjust(500);

        expect((yield* socket.dials).at(-1)).toBe(droppedAgainAt + 500);
      }),
    ),
  );

  it.effect("dials at once when the browser comes back online or the tab is shown", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const lifecycle = yield* TestLifecycle;

        yield* socket.setReachable(false);
        yield* startEngine;

        for (const delay of [250, 500, 1000, 2000]) {
          yield* TestClock.adjust(delay);
        }

        const before = (yield* socket.dials).length;
        const onlineAt = yield* Clock.currentTimeMillis;

        yield* lifecycle.fire("online");
        yield* Effect.yieldNow;

        expect((yield* socket.dials).length).toBe(before + 1);
        expect((yield* socket.dials).at(-1)).toBe(onlineAt);

        yield* lifecycle.fire("hidden");
        yield* Effect.yieldNow;

        expect((yield* socket.dials).length).toBe(before + 1);

        yield* lifecycle.fire("visible");
        yield* Effect.yieldNow;

        expect((yield* socket.dials).length).toBe(before + 2);
      }),
    ),
  );

  it.effect("treats 30 s without a frame as a dead socket", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* startEngine;
        yield* TestClock.adjust(29_000);

        expect(yield* socket.isOpen).toBe(true);
        expect(yield* socket.dials).toEqual([0]);

        yield* TestClock.adjust(1_000);

        expect(store.getState().connection).toBe("reconnecting");

        yield* TestClock.adjust(250);

        expect(yield* socket.dials).toEqual([0, 30_250]);
        expect(yield* socket.isOpen).toBe(true);
      }),
    ),
  );

  it.effect("stops for good on bye{reconnect:false}", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* startEngine;
        yield* socket.push({ t: "bye", reconnect: false, reason: "signed out" });
        yield* TestClock.adjust(60_000);

        expect(store.getState().connection).toBe("offline");
        expect(yield* socket.dials).toEqual([0]);
      }),
    ),
  );
});

describe("resuming", () => {
  it.effect("marks reconnect replay as historical for sound playback", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const observed: [number, number][] = [];

        const stop = onSyncEvents((events, liveAfter) => {
          observed.push(...events.map((event): [number, number] => [event.seq, liveAfter]));
        });

        try {
          yield* serve([]);
          yield* startEngine;
          yield* welcome(10, false);
          yield* pushEvents(unreadEvent(11));
          yield* socket.drop;
          yield* TestClock.adjust(250);
          // The real resumed welcome keeps the old cursor; the replay boundary is separate.
          yield* welcome(11, true, "e1", 13);
          yield* pushEvents(unreadEvent(12), unreadEvent(13), unreadEvent(14));
          expect(observed).toEqual([
            [11, 10],
            [12, 13],
            [13, 13],
            [14, 13],
          ]);
        } finally {
          stop();
        }
      }),
    ),
  );
  it.effect("says hello with the cursor and applies a replayed event only once", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(10, false);
        yield* pushEvents(unreadEvent(11), unreadEvent(12));

        expect(unreadCount(12)).toBe(2);
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
          JSON.stringify({ epoch: "e1", seq: 12 }),
        );

        yield* socket.clearSent;
        yield* socket.drop;
        yield* TestClock.adjust(250);

        expect(hellos(yield* socket.sent)).toEqual([
          {
            t: "hello",
            v: 1,
            resume: { epoch: "e1", seq: 12 },
            topics: [],
            deviceClass: "desktop",
            // Opening the app moments ago counts as using it.
            active: true,
            activeAgeSecs: 0,
          },
        ]);

        yield* welcome(12, true);
        yield* pushEvents(unreadEvent(11), unreadEvent(12), unreadEvent(13), unreadEvent(13));

        expect(unreadCount(12)).toBe(3);
      }),
    ),
  );

  it.effect("starts from the stored cursor after a reload", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;

          yield* startEngine;

          expect(hellos(yield* socket.sent)[0]?.resume).toEqual({ epoch: "e1", seq: 40 });
        }),
      );
    }),
  );
  it.effect("keeps a visibility-filtered layout when reconnect replay predates its snapshot", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          const layout = {
            categories: [{ id: 9, name: "Team", position: 0 }],
            rooms: [{ roomId: 12, workspaceCategoryId: 9, position: 0 }],
          };

          yield* serve([]);
          mutations.loadSidebar(
            { ...sidebarFixture([sidebarRowFixture(12, "general")]), workspaceLayout: layout },
            sidebarRowClock(),
          );
          yield* api.reply("GET /sidebar", sidebarFixture([]));
          yield* startEngine;
          yield* welcome(40, true, "e1", 42);
          expect(store.getState().sidebar.workspaceLayout).toEqual({ categories: [], rooms: [] });

          yield* pushEvents(
            { seq: 41, topic: "user", type: "workspace.layout.updated", data: layout },
            { seq: 42, topic: "user", type: "sidebar.row.removed", data: { roomId: 12 } },
          );

          expect(store.getState().sidebar.rows[12]).toBeUndefined();
          expect(store.getState().sidebar.workspaceLayout).toEqual({ categories: [], rooms: [] });
          expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
            JSON.stringify({ epoch: "e1", seq: 42 }),
          );

          yield* pushEvents({
            seq: 43,
            topic: "user",
            type: "workspace.layout.updated",
            data: { ...layout, rooms: [] },
          });
          expect(store.getState().sidebar.workspaceLayout).toEqual({ ...layout, rooms: [] });
        }),
      );
    }),
  );

  it.effect("applies replayed layout events when the covering sidebar refresh fails", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          const layoutA = {
            categories: [{ id: 9, name: "Team", position: 0 }],
            rooms: [{ roomId: 12, workspaceCategoryId: 9, position: 0 }],
          };

          const layoutB = {
            categories: [{ id: 9, name: "Team", position: 0 }],
            rooms: [],
          };

          yield* serve([]);
          mutations.loadSidebar(
            { ...sidebarFixture([sidebarRowFixture(12, "general")]), workspaceLayout: layoutA },
            sidebarRowClock(),
          );
          // The covering snapshot never installs, so replayed layout events must still apply.
          yield* api.route("GET /sidebar", () =>
            Effect.fail(new ServerError({ status: 503, message: "Try again later" })),
          );
          yield* startEngine;
          yield* welcome(40, true, "e1", 41);

          yield* pushEvents({
            seq: 41,
            topic: "user",
            type: "workspace.layout.updated",
            data: layoutB,
          });

          expect(store.getState().sidebar.workspaceLayout).toEqual(layoutB);
          expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
            JSON.stringify({ epoch: "e1", seq: 41 }),
          );
        }),
      );
    }),
  );

  it.effect("doesn't count replayed unreads twice on a sidebar loaded after a reload", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          const counted = (unread: number) =>
            sidebarFixture([{ ...sidebarRowFixture(12, "general"), unreadCount: unread }]);

          // The page loaded the sidebar with 41 and 42 already counted.
          yield* serve([]);
          mutations.loadSidebar(counted(2), sidebarRowClock());
          // By the time the socket says welcome, 43 has happened too.
          yield* api.reply("GET /sidebar", counted(3));
          yield* startEngine;
          yield* welcome(40, true, "e1", 43);

          expect(unreadCount(12)).toBe(3);

          yield* pushEvents(unreadEvent(41), unreadEvent(42), unreadEvent(43));

          expect(unreadCount(12)).toBe(3);
          expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
            JSON.stringify({ epoch: "e1", seq: 43 }),
          );

          yield* pushEvents(unreadEvent(44));

          expect(unreadCount(12)).toBe(4);
        }),
      );
    }),
  );

  it.effect(
    "refetches through the replay head while keeping the resumed cursor until replay arrives",
    () =>
      Effect.gen(function* () {
        sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

        yield* withSync(
          Effect.gen(function* () {
            const api = yield* FakeApi;

            yield* serve([]);
            yield* api.reply(
              "GET /sidebar",
              sidebarFixture([{ ...sidebarRowFixture(12, "general"), unreadCount: 3 }]),
            );
            yield* api.reply("GET /activity/unread_count", {
              unreadCount: 3,
              unreadRevision: 3,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            });
            yield* startEngine;
            yield* welcome(40, true, "e1", 43);

            expect((yield* api.requests).filter((request) => request.path === "/sidebar")).toEqual([
              { method: "GET", path: "/sidebar" },
            ]);
            expect(unreadCount(12)).toBe(3);
            expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
              JSON.stringify({ epoch: "e1", seq: 40 }),
            );

            yield* pushEvents(unreadEvent(41), unreadEvent(42), unreadEvent(43), unreadEvent(44));

            expect(unreadCount(12)).toBe(4);
            expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
              JSON.stringify({ epoch: "e1", seq: 44 }),
            );
          }),
        );
      }),
  );

  it.effect("excludes activity items and removals already covered by the initial snapshot", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          yield* serve([]);
          mutations.landActivityPage(
            "all",
            "unread",
            {
              items: [activityItem],
              users: [],
              unreadCount: 2,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              nextCursor: null,
            },
            "replace",
            activityLoadStart(store.getState(), "all", "unread"),
          );
          yield* api.reply("GET /activity/unread_count", {
            unreadCount: 2,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
          yield* startEngine;
          yield* welcome(40, true, "e1", 43);
          yield* pushEvents(
            {
              seq: 41,
              topic: "user",
              type: "activity.item",
              data: {
                item: { ...activityItem, id: 41 },
                unreadCount: 3,
                unreadRevision: 0,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
            {
              seq: 42,
              topic: "user",
              type: "activity.removed",
              data: {
                id: 40,
                unreadCount: 1,
                unreadRevision: 1,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          );

          expect(store.getState().activity.items[40]).toBeDefined();
          expect(store.getState().activity.items[41]).toBeUndefined();
          expect(store.getState().activity.unreadCount).toBe(2);

          yield* pushEvents(
            {
              seq: 44,
              topic: "user",
              type: "activity.item",
              data: {
                item: { ...activityItem, id: 41 },
                unreadCount: 3,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
            {
              seq: 45,
              topic: "user",
              type: "activity.removed",
              data: {
                id: 40,
                unreadCount: 2,
                unreadRevision: 4,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            },
          );

          expect(store.getState().activity.items[40]).toBeUndefined();
          expect(store.getState().activity.items[41]).toBeDefined();
          expect(store.getState().activity.serverUnread).toEqual({
            unreadCount: 2,
            unreadRevision: 4,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
        }),
      );
    }),
  );

  it.effect("applies activity replay counts when the initial count refresh fails", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          yield* serve([]);
          mutations.landActivityPage(
            "all",
            "unread",
            {
              items: [activityItem],
              users: [],
              unreadCount: 1,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              nextCursor: null,
            },
            "replace",
            activityLoadStart(store.getState(), "all", "unread"),
          );
          yield* api.route("GET /activity/unread_count", () =>
            Effect.fail(new ServerError({ status: 500, message: "Count unavailable" })),
          );
          yield* startEngine;
          yield* welcome(40, true, "e1", 41);
          yield* pushEvents({
            seq: 41,
            topic: "user",
            type: "activity.item",
            data: {
              item: {
                ...activityItem,
                state: "read",
                readAt: "2026-10-06T10:00:00Z",
                updatedAt: "2026-10-06T10:00:00Z",
              },
              unreadCount: 0,
              unreadRevision: 2,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            },
          });

          expect(store.getState().activity.items[40]?.state).toBe("read");
          expect(store.getState().activity.serverUnread).toEqual({
            unreadCount: 0,
            unreadRevision: 2,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
          });
        }),
      );
    }),
  );

  for (const refreshFails of [false, true]) {
    it.effect(
      `accepts a LOWER activity revision after a restore when refresh ${refreshFails ? "fails" : "succeeds"}`,
      () =>
        withSync(
          Effect.gen(function* () {
            const api = yield* FakeApi;
            const socket = yield* MemorySocket;

            yield* serve([]);
            yield* api.reply("GET /activity/unread_count", {
              unreadCount: 8,
              unreadRevision: 100,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            });
            yield* startEngine;
            yield* welcome(10, false);
            expect(store.getState().activity.unreadCount).toBe(8);

            yield* socket.drop;
            yield* TestClock.adjust(250);

            if (refreshFails) {
              yield* api.route("GET /activity/unread_count", () =>
                Effect.fail(new ServerError({ status: 500, message: "Count unavailable" })),
              );
            } else {
              yield* api.reply("GET /activity/unread_count", {
                unreadCount: 2,
                unreadRevision: 50,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              });
            }

            yield* welcome(0, false, "restored");
            expect(store.getState().activity.unreadCount).toBe(refreshFails ? 8 : 2);
            yield* pushEvents({
              seq: 1,
              topic: "user",
              type: "activity.item",
              data: {
                item: activityItem,
                unreadCount: 3,
                unreadRevision: 51,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              },
            });

            expect(store.getState().activity.serverUnread).toEqual({
              unreadCount: 3,
              unreadRevision: 51,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            });
          }),
        ),
    );

    it.effect(
      `accepts activity events after an epoch restart when refresh ${refreshFails ? "fails" : "succeeds"}`,
      () =>
        Effect.gen(function* () {
          sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

          yield* withSync(
            Effect.gen(function* () {
              const api = yield* FakeApi;
              const socket = yield* MemorySocket;

              yield* serve([]);
              yield* api.reply("GET /activity/unread_count", {
                unreadCount: 2,
                unreadRevision: 2,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              });
              yield* startEngine;
              yield* welcome(40, true, "e1", 43);
              yield* socket.drop;
              yield* TestClock.adjust(250);

              if (refreshFails) {
                yield* api.route("GET /activity/unread_count", () =>
                  Effect.fail(new ServerError({ status: 500, message: "Count unavailable" })),
                );
              }

              yield* welcome(0, false, "e2");
              yield* pushEvents({
                seq: 1,
                topic: "user",
                type: "activity.item",
                data: {
                  item: activityItem,
                  unreadCount: 3,
                  unreadRevision: 3,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                },
              });

              expect(store.getState().activity.items[40]).toBeDefined();
              expect(store.getState().activity.serverUnread).toEqual({
                unreadCount: 3,
                unreadRevision: 3,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              });
            }),
          );
        }),
    );
  }

  for (const kind of ["count GET", "page", "mutation"] as const) {
    for (const beforeSnapshot of [true, false]) {
      it.effect(
        `fences an old ${kind} ${beforeSnapshot ? "before" : "after"} the restored count snapshot`,
        () =>
          withSync(
            Effect.gen(function* () {
              const api = yield* FakeApi;
              const socket = yield* MemorySocket;
              const oldStarted = yield* Deferred.make<void>();
              const oldRelease = yield* Deferred.make<void>();
              const freshStarted = yield* Deferred.make<void>();
              const freshRelease = yield* Deferred.make<void>();

              yield* serve([]);
              yield* api.reply("GET /activity/unread_count", {
                unreadCount: 8,
                unreadRevision: 100,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              });
              yield* startEngine;
              yield* welcome(10, false);
              mutations.landActivityPage(
                "all",
                "unread",
                {
                  items: [activityItem],
                  users: [],
                  unreadCount: 8,
                  unreadRevision: 100,
                  evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  nextCursor: null,
                },
                "replace",
                activityLoadStart(store.getState(), "all", "unread"),
              );

              const oldCount = {
                unreadCount: 9,
                unreadRevision: 101,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              };

              const oldItem: ActivityItem = {
                ...activityItem,
                state: "read",
                readAt: "2026-10-06T10:00:00Z",
                updatedAt: "2026-10-06T10:00:00Z",
              };

              const hold = Deferred.succeed(oldStarted, undefined).pipe(
                Effect.andThen(Deferred.await(oldRelease)),
              );

              if (kind === "count GET") {
                yield* api.route("GET /activity/unread_count", () =>
                  hold.pipe(Effect.as(oldCount)),
                );
              } else if (kind === "page") {
                yield* api.route("GET /activity", () =>
                  hold.pipe(
                    Effect.as({ ...oldCount, items: [oldItem], users: [], nextCursor: null }),
                  ),
                );
              } else {
                yield* api.route("PATCH /activity/40", () =>
                  hold.pipe(Effect.as({ ...oldCount, item: oldItem })),
                );
              }

              const requests = {
                "count GET": activity.loadUnreadCount().pipe(Effect.asVoid),
                page: activity.load("all", "unread"),
                mutation: activity.setState(40, "read").pipe(Effect.asVoid),
              };

              const oldRequest = yield* Effect.forkChild(requests[kind]);

              yield* Deferred.await(oldStarted);
              yield* api.route("GET /activity/unread_count", () =>
                Deferred.succeed(freshStarted, undefined).pipe(
                  Effect.andThen(Deferred.await(freshRelease)),
                  Effect.as({
                    unreadCount: 2,
                    unreadRevision: 50,
                    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                  }),
                ),
              );
              yield* socket.drop;
              yield* TestClock.adjust(250);
              yield* welcome(0, false, "restored");
              yield* Deferred.await(freshStarted);

              if (beforeSnapshot) {
                yield* Deferred.succeed(oldRelease, undefined);
                yield* Fiber.join(oldRequest);
                expect(store.getState().activity.unreadCount).toBe(8);
              }

              yield* Deferred.succeed(freshRelease, undefined);
              yield* settle;
              expect(store.getState().activity.unreadCount).toBe(2);
              yield* api.reply("GET /activity", {
                items: [activityItem],
                users: [],
                unreadCount: 2,
                unreadRevision: 50,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
                nextCursor: null,
              });
              yield* activity.load("all", "unread");

              if (!beforeSnapshot) {
                yield* Deferred.succeed(oldRelease, undefined);
                yield* Fiber.join(oldRequest);
              }

              expect(store.getState().activity.items[40]?.state).toBe("unread");
              expect(store.getState().activity.serverUnread).toEqual({
                unreadCount: 2,
                unreadRevision: 50,
                evaluatedAt: "2026-10-10T12:00:00.000000000Z",
              });
            }),
          ),
      );
    }
  }

  it.effect("applies replays normally on a later reconnect", () =>
    Effect.gen(function* () {
      sessionStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify({ epoch: "e1", seq: 40 }));

      yield* withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const socket = yield* MemorySocket;

          yield* serve([]);
          mutations.loadSidebar(
            sidebarFixture([sidebarRowFixture(12, "general")]),
            sidebarRowClock(),
          );
          yield* startEngine;
          yield* welcome(40, true);
          yield* socket.drop;
          yield* TestClock.adjust(250);

          const before = (yield* api.requests).length;

          yield* welcome(40, true, "e1", 42);
          yield* pushEvents(unreadEvent(41), unreadEvent(42));

          expect((yield* api.requests).slice(before)).toEqual([
            { method: "GET", path: "/activity/unread_count" },
            { method: "GET", path: "/presence", query: { ids: "7" } },
          ]);
          expect(unreadCount(12)).toBe(2);
        }),
      );
    }),
  );
});

/** Thread 88's header in room 12. */
const threadDetail = (status: "active" | "closed", canClose: boolean): ThreadDetail => ({
  thread: {
    id: 88,
    roomId: 12,
    parentMessageId: 1,
    creatorId: 7,
    name: "Plans",
    status,
    replyCount: 2,
    lastActivityAt: "2026-10-06T00:00:10.000Z",
    autoArchiveAfterMinutes: 4320,
    visibility: "public",
    createdAt: "2026-10-06T00:00:01.000Z",
    work: null,
  },
  membership: null,
  parentMessage: null,
  permissions: {
    canRename: true,
    canClose,
    canReopen: !canClose,
    canLock: true,
    canUnlock: false,
    canDelete: true,
    canConvertWork: false,
    canManageWork: false,
    canUpdateWorkStatus: false,
    canAssignWork: false,
    canRemoveWork: false,
  },
  work: null,
  users: [],
});

describe("resync", () => {
  it.effect("refreshes workspace CSS after a missed save and a server restart", () =>
    withSync(
      Effect.gen(function* () {
        yield* serve([]);
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;

        mutations.setBoot(workspaceBoot);
        const stop = followWorkspaceStyles();

        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            stop();
            document.head.querySelector("style#workspace-styles")?.remove();
          }),
        );
        yield* api.reply("GET /boot", {
          ...workspaceBoot,
          customStyles: "body { color: green; }",
          csrfToken: "token",
        });
        yield* startEngine;
        yield* welcome(5, false);
        expect(document.head.querySelector("style#workspace-styles")?.textContent).toBe(
          "body { color: green; }",
        );

        yield* socket.drop;
        yield* api.reply("GET /boot", {
          ...workspaceBoot,
          customStyles: "body { color: blue; }",
          csrfToken: "token",
        });
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        expect(document.head.querySelector("style#workspace-styles")?.textContent).toBe(
          "body { color: blue; }",
        );
        yield* api.reply("GET /boot", { ...workspaceBoot, customStyles: null, csrfToken: "token" });
        yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
        yield* settle;
        expect(document.head.querySelector("style#workspace-styles")).toBeNull();
      }).pipe(Effect.scoped),
    ),
  );

  it.effect("refetches the sidebar and subscribed rooms when the server can't resume", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([messageFixture(1, 12), messageFixture(2, 12)]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);

        expect(timelineIds(12)).toEqual([1, 2]);
        expect(yield* socket.sent).toContainEqual({ t: "sub", topics: ["room:12"] });

        yield* api.reply(
          "GET /rooms/12/messages",
          pageFixture([1, 2, 3].map((id) => messageFixture(id, 12))),
        );
        yield* socket.drop;
        yield* TestClock.adjust(250);

        expect(hellos(yield* socket.sent).at(-1)?.topics).toEqual(["room:12"]);

        const before = (yield* api.requests).length;

        yield* welcome(1, false, "e2");

        const requests = (yield* api.requests).slice(before);

        expect(requests).toHaveLength(7);
        expect(requests).toEqual(
          expect.arrayContaining([
            { method: "GET", path: "/blocks" },
            { method: "GET", path: "/sidebar" },
            { method: "GET", path: "/boot" },
            { method: "GET", path: "/activity/unread_count" },
            { method: "GET", path: "/presence", query: { ids: "7" } },
            { method: "GET", path: "/rooms/12" },
            { method: "GET", path: "/rooms/12/messages" },
          ]),
        );
        expect(timelineIds(12)).toEqual([1, 2, 3]);
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(
          JSON.stringify({ epoch: "e2", seq: 1 }),
        );
      }),
    ),
  );

  it.effect(
    "refreshes self presence after welcome when initial boot read offline before the socket connected",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const viewerId = workspaceBoot.user.id;

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
          // Simulates `session.start()` fetching `/presence` before `/api/v1/sync` establishes its lease.
          mutations.setPresence([{ userId: viewerId, presence: "offline", statusText: null }]);
          yield* api.reply("GET /presence", {
            presences: [{ userId: viewerId, presence: "online", statusText: null }],
          });

          yield* startEngine;
          yield* welcome(5, false);

          expect(store.getState().presence[viewerId]).toEqual({
            userId: viewerId,
            presence: "online",
            statusText: null,
          });
        }),
      ),
  );

  it.effect(
    "keeps a newer live presence event over a resync presence snapshot that was in flight",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const viewerId = workspaceBoot.user.id;
          const gate = yield* Deferred.make<void>();

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
          mutations.setPresence([{ userId: viewerId, presence: "offline", statusText: null }]);
          yield* api.route("GET /presence", () =>
            Effect.andThen(
              Deferred.await(gate),
              Effect.succeed({
                presences: [{ userId: viewerId, presence: "online", statusText: null }],
              }),
            ),
          );

          yield* startEngine;
          yield* welcome(5, false);
          yield* pushEvents({
            seq: 6,
            topic: "user",
            type: "presence",
            data: { userId: viewerId, presence: "dnd", statusText: "In a meeting" },
          });
          yield* Deferred.succeed(gate, undefined);
          yield* settle;

          expect(store.getState().presence[viewerId]).toEqual({
            userId: viewerId,
            presence: "dnd",
            statusText: "In a meeting",
          });
        }),
      ),
  );

  it.effect(
    "completes the presence refresh forked by a background user resync after blocks.updated",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const viewerId = workspaceBoot.user.id;

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
          yield* api.reply("GET /presence", {
            presences: [{ userId: viewerId, presence: "online", statusText: null }],
          });

          yield* startEngine;
          yield* welcome(5, false);

          const before = (yield* api.requests).filter((r) => r.path === "/presence").length;

          yield* api.reply("GET /presence", {
            presences: [{ userId: viewerId, presence: "idle", statusText: "Stepped out" }],
          });
          yield* api.reply("GET /blocks", { viewerId, people: [], revision: 1 });

          yield* pushEvents({
            seq: 6,
            topic: "user",
            type: "blocks.updated",
            data: { viewerId, userId: 3, ignoredByMe: true, revision: 1 },
          });
          yield* settle;

          const after = (yield* api.requests).filter((r) => r.path === "/presence").length;

          expect(after).toBeGreaterThan(before);
          expect(store.getState().presence[viewerId]).toEqual({
            userId: viewerId,
            presence: "idle",
            statusText: "Stepped out",
          });
        }),
      ),
  );

  it.effect(
    "updates me.presenceSetting when another tab's settings.updated snapshot changes invisible to auto",
    () =>
      withSync(
        Effect.gen(function* () {
          const viewerId = workspaceBoot.user.id;

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({
            ...meFixture,
            user: userFixture(viewerId, workspaceBoot.user.name),
            presenceSetting: "invisible",
            preferences: { ...meFixture.preferences, settingsRevision: 1 },
          });

          yield* startEngine;
          yield* welcome(0, true);
          yield* pushEvents({
            seq: 1,
            topic: "user",
            type: "settings.updated",
            data: {
              ...appearanceSettings,
              revision: 2,
              profile: { ...appearanceSettings.profile, userId: viewerId },
              status: { ...appearanceSettings.status, presenceSetting: "auto" },
            },
          });

          expect(store.getState().me?.presenceSetting).toBe("auto");
        }),
      ),
  );

  it.effect("clears self presence to unknown while disconnected and restores it on reconnect", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const viewerId = workspaceBoot.user.id;

        yield* serve([]);
        mutations.setBoot(workspaceBoot);
        mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
        yield* api.reply("GET /presence", {
          presences: [{ userId: viewerId, presence: "online", statusText: null }],
        });

        yield* startEngine;
        yield* welcome(5, false);
        expect(store.getState().presence[viewerId]?.presence).toBe("online");

        yield* socket.drop;
        yield* settle;
        expect(store.getState().presence[viewerId]).toBeUndefined();

        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        expect(store.getState().presence[viewerId]?.presence).toBe("online");
      }),
    ),
  );

  it.effect(
    "restores missing self presence on a same-epoch resumed welcome when no replay presence event arrives",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;
          const viewerId = workspaceBoot.user.id;

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
          yield* api.reply("GET /presence", {
            presences: [{ userId: viewerId, presence: "online", statusText: null }],
          });

          yield* startEngine;
          yield* welcome(5, false, "e1");
          expect(store.getState().presence[viewerId]?.presence).toBe("online");

          yield* socket.drop;
          yield* settle;
          expect(store.getState().presence[viewerId]).toBeUndefined();

          yield* TestClock.adjust(250);
          yield* welcome(5, true, "e1");
          yield* settle;
          expect(store.getState().presence[viewerId]?.presence).toBe("online");
        }),
      ),
  );

  it.effect(
    "refreshes self presence on resume even if an offline HTTP snapshot landed before welcome",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;
          const viewerId = workspaceBoot.user.id;

          yield* serve([]);
          mutations.setBoot(workspaceBoot);
          mutations.setMe({ ...meFixture, user: userFixture(viewerId, workspaceBoot.user.name) });
          yield* api.reply("GET /presence", {
            presences: [{ userId: viewerId, presence: "online", statusText: null }],
          });

          yield* startEngine;
          yield* welcome(5, false, "e1");
          expect(store.getState().presence[viewerId]?.presence).toBe("online");

          yield* socket.drop;
          yield* settle;
          expect(store.getState().presence[viewerId]).toBeUndefined();

          // Reconnect flips connection to "online" before welcome arrives; simulate a stale HTTP
          // snapshot landing in that pre-welcome gap reporting the viewer offline.
          yield* TestClock.adjust(250);
          expect(store.getState().connection).toBe("online");
          mutations.setPresence(
            [{ userId: viewerId, presence: "offline", statusText: null }],
            mutations.beginPresenceRead(),
          );
          expect(store.getState().presence[viewerId]?.presence).toBe("offline");

          yield* welcome(5, true, "e1");
          yield* settle;
          expect(store.getState().presence[viewerId]?.presence).toBe("online");
        }),
      ),
  );

  it.effect("tells features the topics it resyncs, on a fresh welcome and a resync frame", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const told: (readonly string[])[] = [];
        const stop = onResync((topics) => told.push(topics));

        yield* serve([messageFixture(1, 12)]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;
        stop();

        expect(told).toEqual([["user"], ["user", "room:12"], ["room:12"]]);
      }),
    ),
  );

  it.effect("refetches only the topics a resync frame names", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([messageFixture(1, 12)]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);
        yield* api.reply(
          "GET /rooms/12/messages",
          pageFixture([1, 2].map((id) => messageFixture(id, 12))),
        );

        const before = (yield* api.requests).length;

        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;

        expect((yield* api.requests).slice(before)).toEqual([
          { method: "GET", path: "/rooms/12" },
          { method: "GET", path: "/rooms/12/messages" },
        ]);
        expect(timelineIds(12)).toEqual([1, 2]);
      }),
    ),
  );

  it.effect("refetches the sidebar on every user resync, one after another", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);

        for (const name of ["First", "Second"]) {
          yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, name)]));
          const before = (yield* api.requests).length;

          yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
          yield* settle;

          expect(
            (yield* api.requests).slice(before).filter((request) => request.path === "/sidebar"),
          ).toEqual([{ method: "GET", path: "/sidebar" }]);
          expect(store.getState().sidebar.rows[12]?.displayName).toBe(name);
        }
      }),
    ),
  );

  it.effect("reads a room shown unavailable again once a user resync gives it back", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const gone = new NotFound({ message: "gone" });

        yield* serve([messageFixture(1, 12)]);
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        yield* api.route("GET /rooms/12", () => Effect.fail(gone));
        yield* api.route("GET /rooms/12/preview", () => Effect.fail(gone));
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);

        expect(store.getState().rooms[12]?.status).toBe("error");

        // The viewer is added back while the socket lags; only the user topic resyncs.
        yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
        yield* api.reply("GET /rooms/12", roomDetailFixture(12));
        yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
        yield* settle;
        yield* settle;
        yield* settle;

        expect(store.getState().sidebar.rows[12]).toBeDefined();
        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail).not.toBeNull();
        expect(timelineIds(12)).toEqual([1]);

        // Nothing more is read once it's back.
        const before = (yield* api.requests).length;

        yield* settle;
        yield* TestClock.adjust("2 seconds");

        expect((yield* api.requests).slice(before)).toEqual([]);
      }),
    ),
  );

  it.effect("loads both DM labels from the sidebar over stale room detail", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        const row = {
          ...sidebarRowFixture(12, "Ada", "direct", [3]),
          sidebarDisplayName: "Ada Lovelace",
        };

        yield* serve([]);
        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12", {
          ...roomDetailFixture(12),
          room: row.room,
          displayName: "Ada",
          sidebarDisplayName: "Ada Byron",
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);

        expect(store.getState().rooms[12]?.detail).toMatchObject({
          displayName: "Ada",
          sidebarDisplayName: "Ada Lovelace",
        });
      }),
    ),
  );

  it.effect("updates both cached DM labels after a user-only resync missed a profile rename", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        const row = {
          ...sidebarRowFixture(12, "Ada", "direct", [3]),
          sidebarDisplayName: sidebarDirectLabel(null, ["Ada Byron"]),
        };

        yield* serve([]);
        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12", {
          ...roomDetailFixture(12),
          room: row.room,
          displayName: "Ada",
          sidebarDisplayName: "Ada Byron",
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, null);
        expect(store.getState().rooms[12]?.detail).toMatchObject({
          displayName: "Ada",
          sidebarDisplayName: "Ada Byron",
        });

        yield* api.reply(
          "GET /sidebar",
          sidebarFixture([
            { ...row, sidebarDisplayName: sidebarDirectLabel(null, ["Ada Lovelace"]) },
          ]),
        );
        yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
        yield* settle;
        yield* settle;

        expect(store.getState().sidebar.rows[12]).toMatchObject({
          displayName: "Ada",
          sidebarDisplayName: "Ada Lovelace",
        });
        expect(store.getState().rooms[12]?.detail).toMatchObject({
          displayName: "Ada",
          sidebarDisplayName: "Ada Lovelace",
        });
      }),
    ),
  );

  it.effect("drops a room's 404 that started before a user resync gave the room back", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const gone = new NotFound({ message: "gone" });
        const release = yield* Deferred.make<void>();
        let reads = 0;

        yield* serve([messageFixture(1, 12)]);
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        yield* api.route("GET /rooms/12/preview", () => Effect.fail(gone));
        // The first read finds no membership but is held; later ones find the room again.
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          return reads === 1
            ? Deferred.await(release).pipe(Effect.andThen(Effect.fail(gone)))
            : Effect.succeed(roomDetailFixture(12));
        });
        yield* startEngine;
        yield* welcome(5, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* settle;
        yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
        yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
        yield* settle;
        yield* settle;
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");

        // The old 404 arrives last: the resync's membership outranks it.
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail).not.toBeNull();
        expect(store.getState().sidebar.rows[12]).toBeDefined();
        expect(reads).toBe(2);
      }),
    ),
  );

  it.effect("keeps a recovered room when the older first read then fails", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const release = yield* Deferred.make<void>();
        let reads = 0;

        yield* serve([messageFixture(1, 12)]);
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        // The first read is held and then fails; the recovery's read finds the room.
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          return reads === 1
            ? Deferred.await(release).pipe(
                Effect.andThen(Effect.fail(new ServerError({ status: 500, message: "boom" }))),
              )
            : Effect.succeed(roomDetailFixture(12));
        });
        yield* startEngine;
        yield* welcome(5, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* settle;
        yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
        yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
        yield* settle;
        yield* settle;
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(timelineIds(12)).toEqual([1]);

        // The old 500 arrives last: the recovered room stays.
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.error).toBeNull();
        expect(store.getState().rooms[12]?.detail).not.toBeNull();
        expect(timelineIds(12)).toEqual([1]);
        expect(store.getState().timelines[12]?.status).toBe("ready");
        expect(reads).toBe(2);
      }),
    ),
  );

  it.effect("refetches a subscribed thread's header and replies", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        const replies = (ids: readonly number[]) =>
          pageFixture(ids.map((id) => messageFixture(id, 12, { threadId: 88 })));

        yield* serve([]);
        yield* api.reply("GET /threads/88", threadDetail("active", true));
        yield* api.reply("GET /threads/88/messages", replies([5, 6]));
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(88);

        expect(store.getState().threadTimelines[88]?.ids).toEqual([5, 6]);

        // Closed and one reply deleted while the events were lost.
        yield* api.reply("GET /threads/88", threadDetail("closed", false));
        yield* api.reply("GET /threads/88/messages", replies([5, 7]));
        yield* socket.push({ t: "resync", topics: ["thread:88"], reason: "lagged" });
        yield* settle;

        expect(store.getState().threads[88]?.status).toBe("closed");
        expect(store.getState().threadPanes[88]?.permissions?.canClose).toBe(false);
        expect(store.getState().threadTimelines[88]?.ids).toEqual([5, 7]);
      }),
    ),
  );

  for (const retry of [false, true]) {
    it.effect(
      `recovers access while a private thread's ${retry ? "retry" : "first load"} is pending`,
      () =>
        withSync(
          Effect.gen(function* () {
            const socket = yield* MemorySocket;
            const api = yield* FakeApi;
            const release = yield* Deferred.make<void>();
            const denied = yield* Deferred.make<void>();
            const gone = new NotFound({ message: "gone" });
            let headers = 0;
            let pages = 0;

            const original = threadDetail("active", true);

            const secret: ThreadDetail = {
              ...original,
              thread: { ...original.thread, visibility: "private" },
            };

            const replies = (ids: readonly number[]) =>
              pageFixture(ids.map((id) => messageFixture(id, 12, { threadId: 88 })));

            yield* serve([]);
            yield* startEngine;
            yield* welcome(5, false);

            if (retry) {
              yield* threadActions.open(88);
              expect(store.getState().threadPanes[88]?.status).toBe("error");
            }

            yield* api.route("GET /threads/88", () => {
              headers += 1;

              return headers === 1
                ? Deferred.await(denied).pipe(Effect.andThen(Effect.fail(gone)))
                : Deferred.await(release).pipe(Effect.as(secret));
            });
            yield* api.route("GET /threads/88/messages", () => {
              pages += 1;

              return pages === 1
                ? Deferred.await(denied).pipe(Effect.andThen(Effect.fail(gone)))
                : Effect.succeed(replies([5, 6]));
            });

            const opening = yield* Effect.forkChild(
              retry ? threadActions.reload(88) : threadActions.open(88),
            );

            yield* settle;
            expect(store.getState().threadPanes[88]?.status).toBe("loading");
            expect(headers).toBe(1);
            expect(pages).toBe(1);
            yield* socket.clearSent;
            yield* pushEvents({
              seq: 6,
              topic: "user",
              type: "thread.updated",
              data: secret.thread,
            });
            yield* settle;

            expect(yield* socket.sent).toContainEqual({ t: "sub", topics: ["thread:88"] });
            expect(store.getState().threadPanes[88]?.status).toBe("loading");
            expect(headers).toBe(2);
            expect(pages).toBe(2);
            yield* pushEvents({
              seq: 7,
              topic: "user",
              type: "thread.updated",
              data: secret.thread,
            });
            expect((yield* socket.sent).filter((frame) => frame.t === "sub")).toEqual([
              { t: "sub", topics: ["thread:88"] },
            ]);
            expect(headers).toBe(2);
            expect(pages).toBe(2);
            yield* Deferred.succeed(denied, undefined);
            yield* Fiber.join(opening);
            expect(store.getState().threadPanes[88]?.status).toBe("loading");
            expect(store.getState().threadTimelines[88]?.arrived).toEqual([]);
            yield* Deferred.succeed(release, undefined);
            yield* settle;
            expect(store.getState().threadPanes[88]?.status).toBe("ready");
            expect(store.getState().threadTimelines[88]?.ids).toEqual([5, 6]);

            yield* pushEvents({
              seq: 8,
              topic: "thread:88",
              type: "message.created",
              data: messageFixture(7, 12, { threadId: 88 }),
            });

            expect(store.getState().threadTimelines[88]?.ids).toContain(7);
          }),
        ),
    );
  }

  it.effect(
    "recovers another grant after reconnect supersedes a pending private-thread recovery",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;
          const releaseOld = yield* Deferred.make<void>();
          const releaseNew = yield* Deferred.make<void>();
          const gone = new NotFound({ message: "gone" });
          let headers = 0;
          let pages = 0;

          const original = threadDetail("active", true);

          const secret: ThreadDetail = {
            ...original,
            thread: { ...original.thread, visibility: "private" },
          };

          const replies = (id: number) => pageFixture([messageFixture(id, 12, { threadId: 88 })]);

          yield* serve([]);
          yield* startEngine;
          yield* welcome(5, false);
          yield* threadActions.open(88);
          expect(store.getState().threadPanes[88]?.status).toBe("error");
          yield* api.route("GET /threads/88", () => {
            headers += 1;

            if (headers === 2) return Effect.fail(gone);

            return Deferred.await(headers === 1 ? releaseOld : releaseNew).pipe(Effect.as(secret));
          });
          yield* api.route("GET /threads/88/messages", () => {
            pages += 1;

            if (pages === 2) return Effect.fail(gone);

            return Deferred.await(pages === 1 ? releaseOld : releaseNew).pipe(
              Effect.as(replies(pages === 1 ? 5 : 6)),
            );
          });

          const grant = (seq: number): SyncEvent => ({
            seq,
            topic: "user",
            type: "thread.updated",
            data: secret.thread,
          });

          yield* pushEvents(grant(6));
          expect(headers).toBe(1);
          expect(pages).toBe(1);
          expect(store.getState().threadPanes[88]?.status).toBe("loading");

          // Access is removed offline. The reconnect cannot replay its removal tombstone.
          yield* socket.drop;
          yield* TestClock.adjust("250 millis");
          yield* welcome(7, false);
          yield* settle;
          expect(headers).toBe(2);
          expect(pages).toBe(2);
          expect(store.getState().threadPanes[88]?.status).toBe("error");
          expect(store.getState().removedThreads[88]).toBeUndefined();
          expect(yield* Deferred.isDone(releaseOld)).toBe(false);
          yield* socket.clearSent;

          yield* pushEvents(grant(8));
          expect((yield* socket.sent).filter((frame) => frame.t === "sub")).toEqual([
            { t: "sub", topics: ["thread:88"] },
          ]);
          expect(headers).toBe(3);
          expect(pages).toBe(3);
          expect(store.getState().threadPanes[88]?.status).toBe("loading");

          // Finishing the superseded recovery must not clear the new recovery's duplicate guard.
          yield* Deferred.succeed(releaseOld, undefined);
          yield* settle;
          yield* pushEvents(grant(9));
          expect((yield* socket.sent).filter((frame) => frame.t === "sub")).toEqual([
            { t: "sub", topics: ["thread:88"] },
          ]);
          expect(headers).toBe(3);
          expect(pages).toBe(3);
          expect(store.getState().threadPanes[88]?.status).toBe("loading");

          yield* Deferred.succeed(releaseNew, undefined);
          yield* settle;
          expect(store.getState().threadPanes[88]?.status).toBe("ready");
          expect(store.getState().threadTimelines[88]?.ids).toEqual([6]);
          yield* pushEvents({
            seq: 10,
            topic: "thread:88",
            type: "message.created",
            data: messageFixture(7, 12, { threadId: 88 }),
          });
          expect(store.getState().threadTimelines[88]?.ids).toEqual([6, 7]);
        }),
      ),
  );

  it.effect("subscribes again when Try again reloads a denied private thread", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(88);
        expect(store.getState().threadPanes[88]?.status).toBe("error");
        yield* socket.clearSent;

        const detail = threadDetail("active", true);

        yield* api.reply("GET /threads/88", {
          ...detail,
          thread: { ...detail.thread, visibility: "private" },
        });
        yield* api.reply("GET /threads/88/messages", pageFixture([]));
        yield* threadActions.reload(88);
        expect(store.getState().threadPanes[88]?.status).toBe("ready");
        expect((yield* socket.sent).filter((frame) => frame.t === "sub")).toEqual([
          { t: "sub", topics: ["thread:88"] },
        ]);
      }),
    ),
  );

  it.effect("installs a resynced thread's header before 501 removals land during its replies", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const entered = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let hold = false;

        yield* serve([]);
        yield* api.route("GET /threads/1/messages", () =>
          hold
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                Effect.succeed(pageFixture([])),
              )
            : Effect.succeed(pageFixture([])),
        );
        yield* startEngine;
        yield* welcome(5, false);
        // The pane is open but holds no thread: its first load failed.
        yield* threadActions.open(1);
        expect(store.getState().threads[1]).toBeUndefined();

        yield* api.reply("GET /threads/1", boardDetail());
        hold = true;
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        yield* Deferred.await(entered);
        yield* settle;
        mutations.applyEvents(
          Array.from({ length: MAX_REMOVED_THREADS + 1 }, (_, index) => ({
            seq: 100 + index,
            topic: `room:${BOARD}`,
            type: "thread.removed" as const,
            data: { threadId: 20_000 + index, roomId: BOARD },
          })),
          0,
        );
        yield* Deferred.succeed(release, undefined);
        yield* settle;

        expect(store.getState().threads[1]?.name).toBe("Post 1");
        expect(store.getState().threadPanes[1]?.status).toBe("ready");
      }),
    ),
  );

  it.effect(
    "leaves a resynced pane's replies failed, for the timeline to retry, when they don't load",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;

          yield* serve([]);
          yield* startEngine;
          yield* welcome(5, false);
          // The first open fails outright: no header, no replies.
          yield* threadActions.open(1);
          expect(store.getState().threadPanes[1]?.status).toBe("error");

          // The resync gets the header, but the replies still fail.
          yield* api.reply("GET /threads/1", boardDetail());
          yield* api.route("GET /threads/1/messages", () =>
            Effect.fail(new ServerError({ status: 500, message: "boom" })),
          );
          yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
          yield* settle;

          expect(store.getState().threadPanes[1]?.status).toBe("ready");
          expect(store.getState().threadTimelines[1]?.status).toBe("error");
        }),
      ),
  );

  it.effect("keeps the replies a resync installed when an older Try again answers after it", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const retried = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let calls = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.route("GET /threads/1/messages", () => {
          calls += 1;

          if (calls === 1) {
            return Effect.fail(new ServerError({ status: 500, message: "boom" }));
          }

          // The Try again's snapshot is taken first and answers last.
          return calls === 2
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(retried, undefined), Deferred.await(release)),
                Effect.succeed(threadReplies([5])),
              )
            : Effect.succeed(threadReplies([5, 6, 7]));
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(1);
        expect(store.getState().threadTimelines[1]?.status).toBe("error");

        const retry = yield* Effect.forkChild(threadActions.reload(1));

        yield* Deferred.await(retried);
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        expect(store.getState().threadTimelines[1]?.ids).toEqual([5, 6, 7]);

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(retry);

        expect(store.getState().threadTimelines[1]?.ids).toEqual([5, 6, 7]);
        expect(store.getState().threadTimelines[1]?.status).toBe("ready");
      }),
    ),
  );

  it.effect("keeps the replies a Try again installed when an older resync answers after it", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const resynced = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let calls = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.route("GET /threads/1/messages", () => {
          calls += 1;

          if (calls === 1) {
            return Effect.fail(new ServerError({ status: 500, message: "boom" }));
          }

          // The resync's snapshot is taken first and answers last.
          return calls === 2
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(resynced, undefined), Deferred.await(release)),
                Effect.succeed(threadReplies([5])),
              )
            : Effect.succeed(threadReplies([5, 6, 7]));
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(1);
        expect(store.getState().threadTimelines[1]?.status).toBe("error");

        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        yield* Deferred.await(resynced);
        yield* threadActions.reload(1);
        expect(store.getState().threadTimelines[1]?.ids).toEqual([5, 6, 7]);

        yield* Deferred.succeed(release, undefined);
        yield* settle;

        expect(store.getState().threadTimelines[1]?.ids).toEqual([5, 6, 7]);
        expect(store.getState().threadTimelines[1]?.status).toBe("ready");
      }),
    ),
  );

  it.effect(
    "says why, with Try again, when a resync supersedes the pane's load and both fail",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;
          const entered = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();
          let details = 0;

          yield* serve([]);
          yield* api.reply("GET /threads/1/messages", threadReplies([5]));
          yield* api.route("GET /threads/1", () => {
            details += 1;

            return details === 1
              ? Effect.andThen(
                  Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                  Effect.fail(new ServerError({ status: 500, message: "boom" })),
                )
              : Effect.fail(new ServerError({ status: 503, message: "Try again later" }));
          });
          yield* startEngine;
          yield* welcome(5, false);

          const open = yield* Effect.forkChild(threadActions.open(1));

          yield* Deferred.await(entered);
          expect(store.getState().threadPanes[1]?.status).toBe("loading");
          yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
          yield* settle;
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(open);

          expect(store.getState().threadPanes[1]).toMatchObject({
            status: "error",
            error: "Try again later",
          });
        }),
      ),
  );

  it.effect("keeps a Try again's permissions when an older resync's header answers after it", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const entered = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        const fresh = boardDetail();
        const stale = { ...fresh, permissions: { ...fresh.permissions, canClose: false } };
        let details = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1/messages", threadReplies([5]));
        yield* api.route("GET /threads/1", () => {
          details += 1;

          if (details === 1) {
            return Effect.fail(new ServerError({ status: 500, message: "boom" }));
          }

          // The resync's header is asked for first and answers last, from before the change.
          return details === 2
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                Effect.succeed(stale),
              )
            : Effect.succeed(fresh);
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(1);
        expect(store.getState().threadPanes[1]?.status).toBe("error");

        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        yield* Deferred.await(entered);
        yield* threadActions.reload(1);
        expect(store.getState().threadPanes[1]?.permissions?.canClose).toBe(true);

        yield* Deferred.succeed(release, undefined);
        yield* settle;

        expect(store.getState().threadPanes[1]?.permissions?.canClose).toBe(true);
      }),
    ),
  );

  it.effect("keeps a resync's error when the pane's older header answers after it", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const entered = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let details = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1/messages", threadReplies([5]));
        yield* api.route("GET /threads/1", () => {
          details += 1;

          return details === 1
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                Effect.succeed(boardDetail()),
              )
            : Effect.fail(new ServerError({ status: 503, message: "Try again later" }));
        });
        yield* startEngine;
        yield* welcome(5, false);

        const open = yield* Effect.forkChild(threadActions.open(1));

        yield* Deferred.await(entered);
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        expect(store.getState().threadPanes[1]?.error).toBe("Try again later");

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(open);

        expect(store.getState().threadPanes[1]).toMatchObject({
          status: "error",
          error: "Try again later",
        });
      }),
    ),
  );

  it.effect("keeps a permalink's reply pending when access goes before its replies load", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        let details = 0;
        let member = false;

        yield* serve([]);
        // The header answers while the viewer is still a member; everything after is a 404.
        yield* api.route("GET /threads/1", () => {
          details += 1;

          return details === 1 || member
            ? Effect.succeed(boardDetail())
            : Effect.fail(new NotFound({ message: "Not found" }));
        });
        yield* api.route("GET /threads/1/messages", (request) => {
          if (!member) {
            return Effect.fail(new NotFound({ message: "Not found" }));
          }

          return Effect.succeed(
            request.query?.around === "7" ? threadReplies([6, 7, 8]) : threadReplies([20, 21]),
          );
        });
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(1, 7);

        // The reply isn't known to be gone, so the pane says why instead of opening elsewhere.
        expect(store.getState().threadPanes[1]?.status).toBe("error");
        expect(store.getState().threadTimelines[1]?.status).toBe("error");

        // Access is back: the next resync still opens around the reply.
        member = true;
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;

        expect(store.getState().threadTimelines[1]?.ids).toEqual([6, 7, 8]);
        expect(store.getState().threadTimelines[1]?.status).toBe("ready");
      }),
    ),
  );

  it.effect("keeps a permalink's reply in view when a resync supersedes its load", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const entered = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let focused = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.route("GET /threads/1/messages", (request) => {
          if (request.query?.around !== "7") {
            return Effect.succeed(threadReplies([20, 21]));
          }

          focused += 1;

          return focused === 1
            ? Effect.andThen(
                Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                Effect.succeed(threadReplies([6, 7, 8])),
              )
            : Effect.succeed(threadReplies([6, 7, 8]));
        });
        yield* startEngine;
        yield* welcome(5, false);

        const open = yield* Effect.forkChild(threadActions.open(1, 7));

        yield* Deferred.await(entered);
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(open);

        expect(store.getState().threadTimelines[1]?.ids).toEqual([6, 7, 8]);
        expect(store.getState().threadPanes[1]?.status).toBe("ready");

        // The reply is in view: a later resync asks for the newest replies again.
        const before = (yield* api.requests).length;

        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;

        const pages = (yield* api.requests)
          .slice(before)
          .filter((request) => request.path === "/threads/1/messages");

        expect(pages.length).toBeGreaterThan(0);
        expect(pages[0]?.query).toBeUndefined();
      }),
    ),
  );

  it.effect("opens at the newest replies when a permalink's reply is gone", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.route("GET /threads/1/messages", (request) =>
          request.query?.around === "7"
            ? Effect.fail(new NotFound({ message: "Not found" }))
            : Effect.succeed(threadReplies([20, 21])),
        );
        yield* startEngine;
        yield* welcome(5, false);
        yield* threadActions.open(1, 7);

        expect(store.getState().threadTimelines[1]?.ids).toEqual([20, 21]);
        expect(store.getState().threadTimelines[1]?.status).toBe("ready");
        expect(store.getState().threadPanes[1]?.status).toBe("ready");

        // The gone reply isn't asked for again.
        const before = (yield* api.requests).length;

        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;

        const pages = (yield* api.requests)
          .slice(before)
          .filter((request) => request.path === "/threads/1/messages");

        expect(pages.length).toBeGreaterThan(0);
        expect(pages.every((request) => request.query?.around !== "7")).toBe(true);
      }),
    ),
  );

  it.effect(
    "opens at the newest replies when a resync finds a superseded permalink's reply gone",
    () =>
      withSync(
        Effect.gen(function* () {
          const socket = yield* MemorySocket;
          const api = yield* FakeApi;
          const entered = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();
          let focused = 0;

          yield* serve([]);
          yield* api.reply("GET /threads/1", boardDetail());
          yield* api.route("GET /threads/1/messages", (request) => {
            if (request.query?.around !== "7") {
              return Effect.succeed(threadReplies([20, 21]));
            }

            focused += 1;

            return focused === 1
              ? Effect.andThen(
                  Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
                  Effect.fail(new NotFound({ message: "Not found" })),
                )
              : Effect.fail(new NotFound({ message: "Not found" }));
          });
          yield* startEngine;
          yield* welcome(5, false);

          const open = yield* Effect.forkChild(threadActions.open(1, 7));

          yield* Deferred.await(entered);
          yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
          yield* settle;
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(open);

          expect(store.getState().threadTimelines[1]?.ids).toEqual([20, 21]);
          expect(store.getState().threadTimelines[1]?.status).toBe("ready");

          yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
          yield* settle;
          expect(focused).toBe(2);
        }),
      ),
  );

  it.effect("keeps a permalink's reply pending through a resync that fails to load it", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const entered = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let focused = 0;

        yield* serve([]);
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.route("GET /threads/1/messages", (request) => {
          if (request.query?.around !== "7") {
            return Effect.succeed(threadReplies([20, 21]));
          }

          focused += 1;

          if (focused === 1) {
            return Effect.andThen(
              Effect.andThen(Deferred.succeed(entered, undefined), Deferred.await(release)),
              Effect.succeed(threadReplies([6, 7, 8])),
            );
          }

          return focused === 2
            ? Effect.fail(new ServerError({ status: 500, message: "boom" }))
            : Effect.succeed(threadReplies([6, 7, 8]));
        });
        yield* startEngine;
        yield* welcome(5, false);

        const open = yield* Effect.forkChild(threadActions.open(1, 7));

        yield* Deferred.await(entered);
        // The resync takes over the permalink's load, and its page around the reply fails.
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(open);
        expect(store.getState().threadTimelines[1]?.status).toBe("error");

        // The next resync still opens around the reply, not at the newest replies.
        yield* socket.push({ t: "resync", topics: ["thread:1"], reason: "lagged" });
        yield* settle;

        expect(focused).toBe(3);
        expect(store.getState().threadTimelines[1]?.ids).toEqual([6, 7, 8]);
        expect(store.getState().threadTimelines[1]?.status).toBe("ready");
      }),
    ),
  );

  it.effect("drops a thread load that answers after a later reload around a reply", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const newest = yield* Deferred.make<void>();
        const around = yield* Deferred.make<void>();

        const replies = (ids: readonly number[]) =>
          pageFixture(ids.map((id) => messageFixture(id, 12, { threadId: 88 })));

        yield* serve([]);
        yield* api.reply("GET /threads/88", threadDetail("active", true));
        yield* api.route("GET /threads/88/messages", (request) =>
          request.query?.around === "3"
            ? Effect.andThen(Deferred.await(around), Effect.succeed(replies([2, 3, 4])))
            : Effect.andThen(Deferred.await(newest), Effect.succeed(replies([50, 51]))),
        );
        yield* startEngine;
        yield* welcome(5, false);

        // The pane opens on the newest replies; before they arrive, it's read in around reply 3.
        yield* Effect.forkChild(threadActions.open(88));
        yield* settle;
        yield* Effect.forkChild(threadActions.reload(88, 3));
        yield* settle;
        yield* Deferred.succeed(around, undefined);
        yield* settle;

        expect(store.getState().threadTimelines[88]?.ids).toEqual([2, 3, 4]);

        // The newest replies answer last, and are dropped.
        yield* Deferred.succeed(newest, undefined);
        yield* settle;

        expect(store.getState().threadTimelines[88]?.ids).toEqual([2, 3, 4]);
      }),
    ),
  );

  it.effect("re-reads a window that stops short of the present in place, dropping deletions", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* api.reply(
          "GET /rooms/12/messages",
          pageFixture(
            [4, 5, 6].map((id) => messageFixture(id, 12)),
            3,
            7,
          ),
        );
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(12, 5);

        expect(timelineIds(12)).toEqual([4, 5, 6]);

        // The newest page would yank the reader away; the page around the window's middle (5,
        // since deleted) is re-read instead.
        yield* api.route("GET /rooms/12/messages", (request) =>
          Effect.succeed(
            request.query?.around === "5"
              ? pageFixture(
                  [4, 6].map((id) => messageFixture(id, 12)),
                  3,
                  7,
                )
              : pageFixture(
                  [40, 41].map((id) => messageFixture(id, 12)),
                  39,
                ),
          ),
        );
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;

        expect(timelineIds(12)).toEqual([4, 6]);
        expect(store.getState().timelines[12]?.after).toBe(7);
      }),
    ),
  );

  /** Opens room 12 around 5 (4 to 6, more after) and pages down to the present (7, 8). */
  const openAndReachPresent = Effect.gen(function* () {
    const api = yield* FakeApi;

    yield* serve([]);
    yield* api.route("GET /rooms/12/messages", (request) =>
      Effect.succeed(
        request.query?.after === "6"
          ? pageFixture([7, 8].map((id) => messageFixture(id, 12)))
          : pageFixture(
              [4, 5, 6].map((id) => messageFixture(id, 12)),
              4,
              6,
            ),
      ),
    );
    yield* startEngine;
    yield* session.openRoom(12, 5);
    yield* session.loadNewer(12);

    expect(timelineIds(12)).toEqual([4, 5, 6, 7, 8]);
    expect(store.getState().timelines[12]?.after).toBeNull();
  });

  it.effect(
    "merges the first welcome's newest page into a window that paged down to the present",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          yield* openAndReachPresent;

          const generation = store.getState().timelines[12]?.generation;

          // Replacing the window with the newest page would drop 4 and 5 and jump the reader.
          yield* api.reply(
            "GET /rooms/12/messages",
            pageFixture(
              [6, 7, 8, 9].map((id) => messageFixture(id, 12)),
              6,
            ),
          );
          yield* welcome(5, false);

          expect(timelineIds(12)).toEqual([4, 5, 6, 7, 8, 9]);
          expect(store.getState().timelines[12]?.before).toBe(4);
          expect(store.getState().timelines[12]?.generation).toBe(generation);
        }),
      ),
  );

  it.effect("keeps a window the newest page no longer meets and re-reads it in place", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* openAndReachPresent;

        const generation = store.getState().timelines[12]?.generation;

        // More was posted than a page holds: the window now stops short of the present, and the
        // page around its middle (6) is re-read, without 5, deleted meanwhile.
        yield* api.route("GET /rooms/12/messages", (request) =>
          Effect.succeed(
            request.query?.around === "6"
              ? pageFixture(
                  [4, 6, 7, 8].map((id) => messageFixture(id, 12)),
                  4,
                  8,
                )
              : pageFixture(
                  [40, 41].map((id) => messageFixture(id, 12)),
                  40,
                ),
          ),
        );
        yield* welcome(5, false);

        expect(timelineIds(12)).toEqual([4, 6, 7, 8]);
        expect(store.getState().timelines[12]?.after).toBe(8);
        expect(store.getState().timelines[12]?.generation).toBe(generation);
      }),
    ),
  );

  it.effect("refreshes only the activity count when the server resumes", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* api.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 1,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* startEngine;
        yield* welcome(5, false);

        const before = (yield* api.requests).length;

        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* api.reply("GET /activity/unread_count", {
          unreadCount: 6,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* welcome(9, true);

        expect((yield* api.requests).slice(before)).toEqual([
          { method: "GET", path: "/activity/unread_count" },
          { method: "GET", path: "/presence", query: { ids: "7" } },
        ]);
        expect(store.getState().activity.unreadCount).toBe(6);
      }),
    ),
  );
});

describe("outbox", () => {
  /** Sends "hello" with the POST held until `confirm`, and the `message.created` event ready. */
  const holdSend = Effect.gen(function* () {
    const api = yield* FakeApi;
    const gate = yield* Deferred.make<void>();
    const clientId = yield* Ref.make("");

    const confirmed = Effect.map(Ref.get(clientId), (id) =>
      messageFixture(3, 12, { clientMessageId: id }),
    );

    yield* serve([messageFixture(1, 12), messageFixture(2, 12)]);
    yield* api.route("POST /rooms/12/messages", () =>
      Effect.andThen(Deferred.await(gate), confirmed),
    );
    yield* startEngine;
    yield* welcome(0, false);
    yield* session.openRoom(12, null);

    const id = yield* session.send(12, "hello");

    yield* Ref.set(clientId, id);
    yield* settle;

    expect(store.getState().pending[id]?.state).toBe("sending");

    const event: SyncEvent = {
      seq: 1,
      topic: "room:12",
      type: "message.created",
      data: yield* confirmed,
    };

    return { id, confirm: Effect.andThen(Deferred.succeed(gate, undefined), settle), event };
  });

  it.effect("reconciles when the POST reply lands before the event", () =>
    withSync(
      Effect.gen(function* () {
        const { id, confirm, event } = yield* holdSend;

        yield* confirm;

        expect(store.getState().pending[id]).toBeUndefined();
        expect(timelineIds(12)).toEqual([1, 2, 3]);

        yield* pushEvents(event);

        expect(timelineIds(12)).toEqual([1, 2, 3]);
        expect(store.getState().pendingByRoom[12]).toEqual([]);
      }),
    ),
  );

  it.effect("reconciles when the event lands before the POST reply", () =>
    withSync(
      Effect.gen(function* () {
        const { id, confirm, event } = yield* holdSend;

        yield* pushEvents(event);

        expect(store.getState().pending[id]).toBeUndefined();
        expect(timelineIds(12)).toEqual([1, 2, 3]);

        yield* confirm;

        expect(timelineIds(12)).toEqual([1, 2, 3]);
        expect(store.getState().pendingByRoom[12]).toEqual([]);
      }),
    ),
  );

  it.effect("retries a rejected send with the same client id, reply and Drive files", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const outbox = yield* Outbox;

        yield* serve([messageFixture(1, 12)]);
        yield* api.route("POST /rooms/12/messages", () =>
          Effect.fail(new Validation({ message: "Body is too long", fields: {} })),
        );
        yield* startEngine;
        yield* session.openRoom(12, null);

        const id = yield* session.send(12, "hello", {
          clientMessageId: "019a0000-0000-7000-8000-000000000001",
          reply: { messageId: 1, notify: false },
          driveFileIds: ["roadmap"],
        });

        yield* settle;

        expect(store.getState().pending[id]).toMatchObject({
          state: "failed",
          error: "Body is too long",
        });

        yield* api.reply("POST /rooms/12/messages", messageFixture(2, 12, { clientMessageId: id }));
        yield* outbox.retry(id);
        yield* settle;

        const posts = (yield* api.requests).filter((request) => request.method === "POST");

        expect(posts).toHaveLength(2);
        expect(posts[0]?.body).toMatchObject({
          clientMessageId: "019a0000-0000-7000-8000-000000000001",
          markdownSource: "hello",
          replyToMessageId: 1,
          replyNotifyAuthor: false,
          driveFileIds: ["roadmap"],
        });
        expect(posts[1]?.body).toEqual(posts[0]?.body);
        expect(store.getState().pending[id]).toBeUndefined();
        expect(timelineIds(12)).toEqual([1, 2]);
      }),
    ),
  );

  it.effect("fails a send whose reply is an empty 200 instead of leaving it sending", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([messageFixture(1, 12)]);
        yield* api.reply("POST /rooms/12/messages", null);
        yield* startEngine;
        yield* session.openRoom(12, null);

        const id = yield* session.send(12, "hello");

        yield* settle;

        expect(store.getState().pending[id]?.state).toBe("failed");
        expect(timelineIds(12)).toEqual([1]);
      }),
    ),
  );

  for (const [where, path, threadId] of [
    ["room", "POST /rooms/12/messages", null],
    ["thread", "POST /threads/88/messages", 88],
  ] as const) {
    for (const [what, reply] of [
      ["{}", {}],
      ["an error object", { error: "unavailable" }],
    ] as const) {
      it.effect(
        `fails a ${where} send whose 200 reply is ${what} instead of leaving it sending`,
        () =>
          withSync(
            Effect.gen(function* () {
              const api = yield* FakeApi;

              yield* serve([messageFixture(1, 12)]);
              yield* api.reply(path, reply);
              yield* startEngine;
              yield* session.openRoom(12, null);

              const id = yield* session.send(12, "hello", { threadId });

              yield* settle;

              expect(store.getState().pending[id]?.state).toBe("failed");
              expect(timelineIds(12)).toEqual([1]);
            }),
          ),
      );
    }

    it.effect(`fails a ${where} send whose reply is another message's`, () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          yield* serve([messageFixture(1, 12)]);
          yield* api.reply(path, messageFixture(5, 12, { threadId, clientMessageId: "other" }));
          yield* startEngine;
          yield* session.openRoom(12, null);

          const id = yield* session.send(12, "hello", { threadId });

          yield* settle;

          expect(store.getState().pending[id]).toMatchObject({
            state: "failed",
            error: "The reply was for another message",
          });
        }),
      ),
    );
  }

  it.effect("posts a sticker by id and shows it on the pending row meanwhile", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        const sticker = {
          kind: "available" as const,
          id: 2,
          name: "Dance",
          imageUrl: "/stickers/2",
          stillUrl: "/stickers/2?still=1",
          animated: true,
        };

        yield* serve([]);
        yield* api.route("POST /rooms/12/messages", () =>
          Effect.fail(new Validation({ message: "Sticker must exist", fields: {} })),
        );
        yield* startEngine;
        yield* session.openRoom(12, null);

        const id = yield* session.send(12, "", { sticker });

        expect(store.getState().pending[id]?.sticker).toEqual(sticker);

        yield* settle;

        const posts = (yield* api.requests).filter((request) => request.method === "POST");

        expect(posts[0]?.body).toMatchObject({ markdownSource: "", stickerId: 2 });
        // A failed sticker send keeps its sticker for Retry.
        expect(store.getState().pending[id]).toMatchObject({ state: "failed", sticker });
      }),
    ),
  );

  it.effect("resends after a server error, with backoff", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const attempts = yield* Ref.make(0);

        yield* serve([]);
        yield* api.route("POST /rooms/12/messages", () =>
          Effect.flatMap(
            Ref.updateAndGet(attempts, (count) => count + 1),
            (count) =>
              count === 1
                ? Effect.fail(new ServerError({ status: 503, message: "Service Unavailable" }))
                : Effect.succeed(messageFixture(1, 12, { clientMessageId: "unused" })),
          ),
        );
        yield* startEngine;

        const id = yield* session.send(12, "hello");

        yield* settle;

        expect(yield* Ref.get(attempts)).toBe(1);
        expect(store.getState().pending[id]?.state).toBe("sending");

        yield* TestClock.adjust(1000);

        expect(yield* Ref.get(attempts)).toBe(2);
      }),
    ),
  );
  it.effect("resends at once when the socket reconnects, without waiting out the backoff", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const lifecycle = yield* TestLifecycle;
        const attempts = yield* Ref.make(0);
        const reachable = yield* Ref.make(false);
        const clientId = yield* Ref.make("");

        yield* serve([]);
        yield* api.route("POST /rooms/12/messages", () =>
          Effect.flatMap(
            Ref.updateAndGet(attempts, (count) => count + 1),
            () =>
              Effect.flatMap(Ref.get(reachable), (up) =>
                up
                  ? Effect.map(Ref.get(clientId), (id) =>
                      messageFixture(1, 12, { clientMessageId: id }),
                    )
                  : Effect.fail(new NetworkError({ message: "offline" })),
              ),
          ),
        );
        yield* socket.setReachable(false);
        yield* startEngine;

        const id = yield* session.send(12, "hello");

        yield* Ref.set(clientId, id);

        // Failures at 0, 1 s, 3 s and 7 s; the next resend would wait until 15 s.
        for (const delay of [0, 1000, 2000, 4000]) {
          yield* TestClock.adjust(delay);
        }

        expect(yield* Ref.get(attempts)).toBe(4);

        yield* Ref.set(reachable, true);
        yield* socket.setReachable(true);
        yield* lifecycle.fire("online");
        yield* settle;

        expect(yield* socket.isOpen).toBe(true);
        expect(yield* Ref.get(attempts)).toBe(5);
        expect(store.getState().pending[id]).toBeUndefined();
      }),
    ),
  );
  it.effect("posts a thread reply to its thread and keeps it off the room's timeline", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const posted = yield* Ref.make<CreateMessage | null>(null);

        yield* serve([messageFixture(1, 12)]);
        yield* api.route("POST /threads/88/messages", (request) =>
          Effect.gen(function* () {
            const body = postedMessage(request);

            yield* Ref.set(posted, body);

            return messageFixture(5, 12, { threadId: 88, clientMessageId: body.clientMessageId });
          }).pipe(Effect.orDie),
        );
        yield* startEngine;
        yield* session.openRoom(12, null);

        const id = yield* session.send(12, "in the thread", {
          threadId: 88,
          attachmentSignedId: "signed-1",
        });

        yield* settle;

        expect(yield* Ref.get(posted)).toMatchObject({
          clientMessageId: id,
          markdownSource: "in the thread",
          attachmentSignedId: "signed-1",
        });
        expect(store.getState().pending[id]).toBeUndefined();
        expect(store.getState().pendingByThread[88]).toEqual([]);
        expect(store.getState().pendingByRoom[12] ?? []).toEqual([]);
        expect(timelineIds(12)).toEqual([1]);
      }),
    ),
  );
  it.effect("posts several files as one message and shows them on its pending row", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const posted = yield* Ref.make<CreateMessage | null>(null);
        const held = yield* Deferred.make<void>();

        yield* serve([messageFixture(1, 12)]);
        yield* api.route("POST /rooms/12/messages", (request) =>
          Effect.gen(function* () {
            const body = postedMessage(request);

            yield* Ref.set(posted, body);
            yield* Deferred.await(held);

            return messageFixture(5, 12, { clientMessageId: body.clientMessageId });
          }).pipe(Effect.orDie),
        );
        yield* startEngine;
        yield* session.openRoom(12, null);

        const files = ["a.png", "b.png", "c.txt"].map((filename) => ({
          filename,
          contentType: filename.endsWith(".png") ? "image/png" : "text/plain",
          byteSize: 10,
          previewUrl: null,
        }));

        const id = yield* session.send(12, "three", {
          attachmentSignedId: null,
          attachmentSignedIds: ["s-a", "s-b", "s-c"],
          attachments: files,
        });

        yield* settle;

        expect(yield* Ref.get(posted)).toMatchObject({
          clientMessageId: id,
          markdownSource: "three",
          attachmentSignedId: null,
          attachmentSignedIds: ["s-a", "s-b", "s-c"],
        });
        expect(store.getState().pending[id]?.attachments).toEqual(files);

        yield* Deferred.succeed(held, undefined);
        yield* settle;

        expect(store.getState().pending[id]).toBeUndefined();
      }),
    ),
  );
});

describe("tombstones", () => {
  it.effect("keep a removed message out of late updates and pages until they lapse", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([1, 2, 3].map((id) => messageFixture(id, 12)));
        yield* startEngine;
        yield* welcome(0, false);
        yield* session.openRoom(12, null);
        yield* pushEvents({
          seq: 1,
          topic: "room:12",
          type: "message.removed",
          data: { id: 2, roomId: 12, threadId: null },
        });

        expect(timelineIds(12)).toEqual([1, 3]);

        const edited = messageFixture(2, 12, {
          markdownSource: "edited",
          updatedAt: "2026-10-06T01:00:00.000Z",
        });

        yield* pushEvents({ seq: 2, topic: "room:12", type: "message.updated", data: edited });
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;

        expect(store.getState().messages[2]).toBeUndefined();
        expect(timelineIds(12)).toEqual([1, 3]);

        yield* TestClock.adjust(61_000);

        expect(store.getState().tombstones).toEqual({});

        yield* session.jumpToPresent(12);

        expect(timelineIds(12)).toEqual([1, 2, 3]);
      }),
    ),
  );
});

describe("typing", () => {
  it.effect("sends typing on at most every 3 s, and off at once", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const typing = yield* Typing;

        yield* startEngine;
        yield* typing.set("room:12", true);
        yield* TestClock.adjust(1000);
        yield* typing.set("room:12", true);
        yield* TestClock.adjust(2000);
        yield* typing.set("room:12", true);
        yield* typing.set("room:12", false);
        yield* typing.set("room:12", false);

        expect(typingFrames(yield* socket.sent)).toEqual([
          { t: "typing", conv: "room:12", on: true },
          { t: "typing", conv: "room:12", on: true },
          { t: "typing", conv: "room:12", on: false },
        ]);
      }),
    ),
  );

  it.effect("drops someone else's typing after 6 s, and ignores the echo of mine", () =>
    withSync(
      Effect.gen(function* () {
        yield* startEngine;
        yield* welcome(0, false);
        yield* pushEvents(
          { seq: 1, topic: "room:12", type: "typing", data: { userId: 9, on: true } },
          { seq: 2, topic: "room:12", type: "typing", data: { userId: 7, on: true } },
        );

        expect(Object.keys(store.getState().typing["room:12"] ?? {})).toEqual(["9"]);

        const expiresAt = store.getState().typing["room:12"]?.[9] ?? 0;
        const now = yield* Clock.currentTimeMillis;

        expect(expiresAt - now).toBeLessThanOrEqual(6000);

        // Dropped at the exact millisecond it lapses, not on a periodic sweep.
        yield* TestClock.adjust(expiresAt - now - 1);

        expect(store.getState().typing["room:12"]?.[9]).toBeDefined();

        yield* TestClock.adjust(1);

        expect(store.getState().typing["room:12"]?.[9]).toBeUndefined();
      }),
    ),
  );

  it.effect("a refreshed typist's earlier expiry doesn't drop them", () =>
    withSync(
      Effect.gen(function* () {
        const typing = (seq: number) =>
          pushEvents({ seq, topic: "room:12", type: "typing", data: { userId: 9, on: true } });

        yield* startEngine;
        yield* welcome(0, false);
        yield* typing(1);
        yield* TestClock.adjust(4000);
        yield* typing(2);
        yield* TestClock.adjust(3000);

        expect(store.getState().typing["room:12"]?.[9]).toBeDefined();

        yield* TestClock.adjust(3000);

        expect(store.getState().typing["room:12"]?.[9]).toBeUndefined();
      }),
    ),
  );
});

describe("people", () => {
  it.effect("fetches a live activity item's unknown creator, so its row can name them", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(0, false);
        yield* api.reply("GET /users", { users: [userFixture(8, "Lucía Fernández")] });

        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "activity.item",
          data: {
            unreadCount: 1,
            unreadRevision: 1,
            evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            item: activityItem,
          },
        });

        const lookups = (yield* api.requests).filter((request) => request.path === "/users");

        expect(lookups.at(-1)?.query).toEqual({ ids: "8" });
        expect(store.getState().activity.items[40]?.source.creatorId).toBe(8);
        expect(store.getState().users[8]?.name).toBe("Lucía Fernández");
      }),
    ),
  );
});

describe("ignores", () => {
  const blocksUpdated = (seq: number, userId: number, ignoredByMe: boolean, revision: number) =>
    ({
      seq,
      topic: "user",
      type: "blocks.updated",
      data: { viewerId: 7, userId, ignoredByMe, revision },
    }) as const;

  const listed = (revision: number, ...ids: number[]) => ({
    viewerId: 7,
    people: ids.map((id) => ({
      user: userFixture(id),
      ignoredByMe: true,
      createdAt: "2026-10-01T12:00:00Z",
    })),
    revision,
  });

  const unavailable = () =>
    Effect.fail(new ServerError({ status: 503, message: "Try again later" }));

  const blockRequests = Effect.gen(function* () {
    const api = yield* FakeApi;

    return (yield* api.requests).filter((request) => request.path === "/blocks").length;
  });

  const stale = () => ignoresStale(store.getState().ignores);

  /** Answers `GET /blocks` with `json` once `release` completes. */
  const held = (release: Deferred.Deferred<void>, json: Json) =>
    Effect.flatMap(FakeApi, (api) =>
      api.route("GET /blocks", () => Deferred.await(release).pipe(Effect.as(json))),
    );

  it.effect("retries a failed snapshot, then refetches it on the next resume", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        expect(store.getState().ignores.snapshot).toBe(0);
        expect(stale()).toBe(false);

        yield* api.route("GET /blocks", unavailable);

        const before = yield* blockRequests;

        yield* pushEvents(blocksUpdated(6, 3, true, 1));
        // Three retries with backoff (0.5 s, 1 s, 2 s), then it waits for the next chance.
        yield* TestClock.adjust("4 seconds");

        expect((yield* blockRequests) - before).toBe(4);
        expect(stale()).toBe(true);

        yield* api.reply("GET /blocks", listed(2, 3));
        yield* socket.drop;
        yield* TestClock.adjust(250);

        const resumed = yield* blockRequests;

        yield* welcome(6, true);

        expect((yield* blockRequests) - resumed).toBe(1);
        expect(store.getState().ignores.snapshot).toBe(2);
        expect(stale()).toBe(false);

        // A clean resume after that makes no further snapshot request.
        yield* socket.drop;
        yield* TestClock.adjust(500);
        yield* welcome(6, true);
        expect((yield* blockRequests) - resumed).toBe(1);
      }),
    ),
  );

  it.effect("fetches the snapshot on a resume with nothing to replay when it has none", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        store.setState({ ignores: emptyIgnores });
        yield* api.reply("GET /blocks", listed(2, 3));
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(5, true);
        expect(store.getState().ignores.snapshot).toBe(2);
      }),
    ),
  );

  it.effect("times out a stuck snapshot request, then a reconnect recovers the miss", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);

        // Every request hangs: each try times out at 10 s, then the set is left stale.
        yield* api.route("GET /blocks", () => Effect.never);

        const before = yield* blockRequests;

        yield* pushEvents(blocksUpdated(6, 3, true, 1));
        yield* TestClock.adjust("60 seconds");

        expect((yield* blockRequests) - before).toBe(4);
        expect(stale()).toBe(true);

        // Disconnected meanwhile, an ignore at 2 is missed; the reconnect can't replay it.
        yield* api.reply("GET /blocks", listed(2, 3, 4));
        yield* socket.drop;
        yield* TestClock.adjust(500);
        yield* welcome(1, false, "e2");
        yield* settle;

        expect((yield* blockRequests) - before).toBe(5);
        expect(store.getState().ignores.people[4]?.ignored).toBe(true);
        expect(stale()).toBe(false);
      }),
    ),
  );

  it.effect("abandons a request stuck from before a reconnect that can't replay", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        // The first snapshot request hangs.
        yield* api.route("GET /blocks", () => Effect.never);
        yield* startEngine;
        yield* welcome(5, false);

        // Before it would time out, the socket drops and comes back with nothing to replay.
        yield* api.reply("GET /blocks", listed(11, 4));
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        yield* settle;

        expect(yield* blockRequests).toBe(2);
        expect(store.getState().ignores.snapshot).toBe(11);
        expect(store.getState().ignores.people[4]?.ignored).toBe(true);
        expect(stale()).toBe(false);

        // Nothing is left pending: no further request goes out.
        yield* TestClock.adjust("120 seconds");
        expect(yield* blockRequests).toBe(2);
      }),
    ),
  );

  /** Answers `/boot` as A again. */
  const bootAsA = Effect.flatMap(FakeApi, (api) =>
    api.reply("GET /boot", { ...workspaceBoot, csrfToken: "token" }),
  );

  /** Answers `/boot` as B, signed in from another tab. */
  const bootAsB = Effect.flatMap(FakeApi, (api) =>
    api.reply("GET /boot", {
      ...workspaceBoot,
      user: { ...workspaceBoot.user, id: 8 },
      csrfToken: "token",
    }),
  );

  /** Stubs the page reload, noting whether the socket was still open each time. */
  const stubReload = Effect.gen(function* () {
    const socket = yield* MemorySocket;
    const openAtReload: boolean[] = [];

    vi.spyOn(pageReload, "reload").mockImplementation(() => {
      openAtReload.push(Effect.runSync(socket.isOpen));
    });

    return openAtReload;
  });

  it.effect("never lets B's snapshot vouch for A's set when /boot fails", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const reloads = yield* stubReload;

        yield* serve([]);
        yield* api.reply("GET /blocks", listed(100, 3));
        yield* startEngine;
        yield* welcome(5, false);
        expect(store.getState().ignores).toMatchObject({ userId: 7, snapshot: 100 });

        // B signs in elsewhere; this tab reconnects as B, and its `/boot` read fails.
        yield* api.route("GET /boot", () =>
          Effect.fail(new ServerError({ status: 503, message: "Try again later" })),
        );
        yield* api.reply("GET /blocks", { ...listed(2, 4), viewerId: 8 });
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        yield* settle;

        // B's snapshot says whose it is: it never lands, and the page reloads as B.
        const ignores = store.getState().ignores;

        expect(ignores).toMatchObject({ userId: 7, snapshot: 100 });
        expect(Object.keys(ignores.people)).toEqual(["3"]);
        expect(stale()).toBe(true);
        expect(reloads).toEqual([false]);
      }),
    ),
  );

  it.effect("reloads once, after the engine stops, when /boot says B signed in", () =>
    withSync(
      Effect.gen(function* () {
        const engine = yield* Engine;
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const reloads = yield* stubReload;

        yield* serve([]);
        sessionStorage.setItem("smartfire.draft.12", "A's draft");

        const running = yield* Effect.forkChild(engine.run);

        yield* settle;
        yield* welcome(5, false);

        yield* bootAsB;
        yield* socket.drop;
        yield* TestClock.adjust(250);

        const sidebars = (yield* api.requests).filter((r) => r.path === "/sidebar").length;

        yield* welcome(1, false, "e2");
        yield* settle;

        expect(reloads).toEqual([false]);
        expect(running.pollUnsafe()).toBeDefined();
        expect(sessionStorage.getItem("smartfire.draft.12")).toBeNull();
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBeNull();
        // B's sidebar was never read, so it never rendered over A's page.
        expect((yield* api.requests).filter((r) => r.path === "/sidebar").length).toBe(sidebars);
      }),
    ),
  );

  it.effect("reloads before a resume answered for B replays any of B's events", () =>
    withSync(
      Effect.gen(function* () {
        const engine = yield* Engine;
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;
        const reloads = yield* stubReload;

        yield* serve([]);

        const running = yield* Effect.forkChild(engine.run);

        yield* settle;
        yield* welcome(5, false);

        const requests = (yield* api.requests).length;

        // The cookie now signs in B; A's cursor resumes, and the server replays B's events.
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* socket.push({
          t: "welcome",
          epoch: "e1",
          seq: 5,
          resumed: true,
          replayThrough: 6,
          viewerId: 8,
        });
        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 6,
              topic: "user",
              type: "sidebar.row.upserted",
              data: sidebarRowFixture(99, "B's room"),
            },
          ],
        });
        yield* settle;

        expect(reloads).toEqual([false]);
        expect(running.pollUnsafe()).toBeDefined();
        expect(store.getState().sidebar.rows[99]).toBeUndefined();
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBeNull();
        // Nothing was read for B either.
        expect((yield* api.requests).length).toBe(requests);
      }),
    ),
  );

  it.effect("stops before reloading when a reply read outside it finds B", () =>
    withSync(
      Effect.gen(function* () {
        const engine = yield* Engine;
        const reloads = yield* stubReload;

        yield* serve([]);

        const running = yield* Effect.forkChild(engine.run);

        yield* settle;
        yield* welcome(5, false);

        // Settings read `/blocks` and the server answered for B.
        expect(answeredForThisPage(8)).toBe(false);
        yield* settle;

        expect(reloads).toEqual([false]);
        expect(running.pollUnsafe()).toBeDefined();
      }),
    ),
  );

  it.effect("drops A's snapshot still in flight when B's sign-in is found", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const reloads = yield* stubReload;
        const release = yield* Deferred.make<void>();

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        expect(store.getState().ignores.snapshot).toBe(0);

        // A's next snapshot is held in flight.
        yield* held(release, listed(101, 3, 5));
        yield* pushEvents(blocksUpdated(6, 5, true, 101));
        yield* settle;

        yield* bootAsB;
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        yield* Deferred.succeed(release, undefined);
        yield* settle;

        expect(store.getState().ignores.snapshot).toBe(0);
        expect(store.getState().ignores.people[3]).toBeUndefined();
        expect(reloads).toEqual([false]);
      }),
    ),
  );

  it.effect("asks for the snapshot at once while the boot and sidebar reads stall", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);

        // Reconnected with nothing to replay; boot and sidebar never answer.
        yield* api.route("GET /boot", () => Effect.never);
        yield* api.route("GET /sidebar", () => Effect.never);
        yield* api.reply("GET /blocks", listed(2, 4));

        const before = yield* blockRequests;

        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");
        yield* settle;

        expect((yield* blockRequests) - before).toBe(1);
        expect(store.getState().ignores.people[4]?.ignored).toBe(true);
        expect(stale()).toBe(false);

        // The stalled reads time out; the next resume reads them again.
        yield* TestClock.adjust("40 seconds");
        yield* bootAsA;
        yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
        yield* socket.drop;
        yield* TestClock.adjust("30 seconds");

        const sidebars = (yield* api.requests).filter((r) => r.path === "/sidebar").length;

        yield* welcome(1, true, "e2");
        yield* settle;

        expect((yield* api.requests).filter((r) => r.path === "/sidebar").length).toBe(
          sidebars + 1,
        );
      }),
    ),
  );

  it.effect("runs one fetch with its retries however many events ask during it", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* api.route("GET /blocks", unavailable);

        const before = yield* blockRequests;

        yield* pushEvents(blocksUpdated(6, 3, true, 1));
        yield* pushEvents(blocksUpdated(7, 4, true, 2));
        yield* TestClock.adjust("600 millis");
        yield* pushEvents(blocksUpdated(8, 5, true, 3));
        yield* TestClock.adjust("10 seconds");

        expect((yield* blockRequests) - before).toBe(4);
        expect(stale()).toBe(true);
      }),
    ),
  );

  it.effect("makes exactly one follow-up for an ask that lands mid-flight", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const release = yield* Deferred.make<void>();

        yield* serve([]);
        yield* startEngine;
        yield* welcome(5, false);
        yield* held(release, listed(1, 3));

        const before = yield* blockRequests;

        yield* pushEvents(blocksUpdated(6, 3, true, 1));
        yield* settle;
        expect((yield* blockRequests) - before).toBe(1);

        yield* pushEvents(blocksUpdated(7, 4, true, 2));
        yield* pushEvents(blocksUpdated(8, 4, false, 3));
        yield* settle;
        expect((yield* blockRequests) - before).toBe(1);

        yield* api.reply("GET /blocks", listed(3, 3));
        yield* Deferred.succeed(release, undefined);
        yield* TestClock.adjust("5 seconds");

        expect((yield* blockRequests) - before).toBe(2);
        expect(store.getState().ignores.snapshot).toBe(3);
        expect(stale()).toBe(false);
      }),
    ),
  );

  it.effect("cancels pending retries when the engine stops", () =>
    withSync(
      Effect.gen(function* () {
        const engine = yield* Engine;
        const api = yield* FakeApi;

        yield* serve([]);

        const running = yield* Effect.forkChild(engine.run);

        yield* settle;
        yield* welcome(5, false);
        yield* api.route("GET /blocks", unavailable);

        const before = yield* blockRequests;

        yield* pushEvents(blocksUpdated(6, 3, true, 1));
        yield* settle;
        expect((yield* blockRequests) - before).toBe(1);

        yield* Fiber.interrupt(running);
        yield* TestClock.adjust("10 seconds");

        expect((yield* blockRequests) - before).toBe(1);
      }),
    ),
  );
});

describe("activity follows the room list", () => {
  const countRequests = Effect.gen(function* () {
    const api = yield* FakeApi;

    return (yield* api.requests).filter((request) => request.path === "/activity/unread_count")
      .length;
  });

  const rowEvent = (seq: number, row: SidebarRow): SyncEvent => ({
    seq,
    topic: "user",
    type: "sidebar.row.upserted",
    data: row,
  });

  /** The sidebar loaded and the inbox's Unread tab shown once, the badge at 2. */
  const loaded = Effect.gen(function* () {
    const api = yield* FakeApi;

    yield* serve([]);
    yield* api.reply("GET /activity/unread_count", {
      unreadCount: 2,
      unreadRevision: 1,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    });
    yield* startEngine;
    yield* welcome(0, false);
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 2,
        unreadRevision: 1,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );
  });

  const unreadListStale = () => activityListOf(store.getState(), "all", "unread").stale;

  it.effect("reloads the inbox and its badge when a room comes into the sidebar", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* loaded;

        const before = yield* countRequests;

        expect(unreadListStale()).toBe(false);

        yield* api.reply("GET /activity/unread_count", {
          unreadCount: 5,
          unreadRevision: 2,
          evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        });
        yield* pushEvents(
          rowEvent(1, sidebarRowFixture(30, "design")),
          rowEvent(2, sidebarRowFixture(31, "ops")),
        );

        expect(unreadListStale()).toBe(true);
        expect((yield* countRequests) - before).toBe(1);
        expect(store.getState().activity.unreadCount).toBe(5);
      }),
    ),
  );

  it.effect("leaves the inbox alone when a row it already shows changes", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;

        const before = yield* countRequests;

        yield* pushEvents(rowEvent(1, { ...sidebarRowFixture(12, "general"), unreadCount: 4 }));

        expect(unreadListStale()).toBe(false);
        expect((yield* countRequests) - before).toBe(0);
      }),
    ),
  );

  it.effect("reloads it too for a room the viewer adds here, like a new DM", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;

        const before = yield* countRequests;

        mutations.applyEvents(
          [{ ...rowEvent(0, sidebarRowFixture(44, "Ada")), topic: "user:1" }],
          0,
        );
        yield* settle;

        expect(unreadListStale()).toBe(true);
        expect((yield* countRequests) - before).toBe(1);
      }),
    ),
  );
});

describe("room management refresh", () => {
  const loaded = Effect.gen(function* () {
    yield* serve([]);
    yield* startEngine;
    yield* welcome(0, false);
    yield* session.openRoom(12, null);
  });

  const changed = (seq: number, roomId = 12): SyncEvent => ({
    seq,
    topic: "user",
    type: "sidebar.row.upserted",
    data: { ...sidebarRowFixture(roomId, "Edited room"), refreshRoom: true },
  });

  it.effect(
    "refreshes loaded roster facts once per flagged batch and ignores ordinary hot rows",
    () =>
      withSync(
        Effect.gen(function* () {
          yield* loaded;
          const api = yield* FakeApi;
          const before = (yield* api.requests).length;
          let reloads = 0;

          const unsubscribe = onRoomRefresh(12, () => {
            reloads++;
          });

          yield* api.reply("GET /rooms/12", {
            ...roomDetailFixture(12),
            memberCount: 8,
            memberPreviewIds: [7, 8],
          });
          yield* pushEvents(changed(1), changed(2), changed(3, 30));

          expect(
            (yield* api.requests).slice(before).filter((request) => request.path === "/rooms/12"),
          ).toHaveLength(1);
          expect(
            (yield* api.requests).slice(before).some((request) => request.path === "/rooms/30"),
          ).toBe(false);
          expect(store.getState().rooms[12]?.detail).toMatchObject({
            memberCount: 8,
            memberPreviewIds: [7, 8],
            displayName: "Edited room",
          });
          expect(reloads).toBe(1);

          const after = (yield* api.requests).length;

          yield* pushEvents({
            seq: 4,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...sidebarRowFixture(12, "Edited room"), unreadCount: 2 },
          });

          expect(
            (yield* api.requests).slice(after).some((request) => request.path === "/rooms/12"),
          ).toBe(false);
          expect(reloads).toBe(1);
          unsubscribe();
          invalidateRoom(12);
          expect(reloads).toBe(1);
        }),
      ),
  );

  it.effect(
    "clears groupCapable when a group shrinks to a pair even if the refresh detail lags",
    () =>
      withSync(
        Effect.gen(function* () {
          yield* loaded;
          const api = yield* FakeApi;

          const pairRow = {
            ...sidebarRowFixture(12, "pair"),
            room: { ...sidebarRowFixture(12, "pair").room, kind: "direct" as const },
            directMemberIds: [7, 8],
          };

          yield* api.reply("GET /rooms/12", {
            ...roomDetailFixture(12),
            room: pairRow.room,
            directMemberIds: [7, 8, 9],
            groupCapable: true,
            memberCount: 2,
          });
          yield* pushEvents({
            seq: 1,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...pairRow, refreshRoom: true },
          });

          const detail = store.getState().rooms[12]?.detail;

          expect(detail?.memberCount).toBe(2);
          expect(detail?.directMemberIds).toEqual([7, 8]);
          expect(detail?.groupCapable).toBeUndefined();
        }),
      ),
  );

  it.effect("doesn't let a save that was on its way during a resync bring back a lost room", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const release = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        const stale = { room: row.room, detail: roomDetailFixture(12), row };

        // The save is sent, then its reply is held until after the reconnect.
        yield* api.route("PATCH /rooms/12", () => Deferred.await(release).pipe(Effect.as(stale)));

        const saving = yield* Effect.forkChild(roomActions.update(12, { type: "open" }));

        yield* settle;

        // Meanwhile the viewer is removed; the server can't resume, so the client resyncs.
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        yield* api.route("GET /rooms/12", () => Effect.fail(new NotFound({ message: "gone" })));
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        expect(store.getState().sidebar.rows[12]).toBeUndefined();
        expect(store.getState().rooms[12]?.detail).toBeNull();

        const before = (yield* api.requests).length;

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(saving);
        yield* settle;

        expect(store.getState().sidebar.rows[12]).toBeUndefined();
        expect(store.getState().rooms[12]?.detail).toBeNull();
        expect((yield* api.requests).slice(before)).toContainEqual({
          method: "GET",
          path: "/rooms/12",
        });
      }),
    ),
  );

  it.effect(
    "a repair read's NotFound that beats a pending resync leaves the resync to clear the room",
    () =>
      withSync(
        Effect.gen(function* () {
          yield* loaded;
          const api = yield* FakeApi;
          const socket = yield* MemorySocket;
          const releaseSave = yield* Deferred.make<void>();
          const releaseRepair = yield* Deferred.make<void>();
          const releaseResync = yield* Deferred.make<void>();
          const row = sidebarRowFixture(12, "general");
          const stale = { room: row.room, detail: roomDetailFixture(12), row };
          const gone = new NotFound({ message: "gone" });
          let reads = 0;

          yield* api.route("PATCH /rooms/12", () =>
            Deferred.await(releaseSave).pipe(Effect.as(stale)),
          );
          // The save's repair read and the resync's read both find the room deleted, each held.
          yield* api.route("GET /rooms/12", () => {
            reads += 1;

            if (reads === 1)
              return Deferred.await(releaseRepair).pipe(Effect.andThen(Effect.fail(gone)));

            if (reads === 2)
              return Deferred.await(releaseResync).pipe(Effect.andThen(Effect.fail(gone)));

            return Effect.fail(gone);
          });

          const saving = yield* Effect.forkChild(roomActions.update(12, { type: "open" }));

          yield* settle;
          invalidateRoom(12);
          yield* Deferred.succeed(releaseSave, undefined);
          yield* settle;
          expect(reads).toBe(1);

          // Reconnect: the sidebar no longer lists the room, and its resync read is on its way.
          yield* api.reply("GET /sidebar", sidebarFixture([]));
          yield* socket.drop;
          yield* TestClock.adjust(250);
          yield* welcome(1, false, "e2");
          expect(reads).toBe(2);

          // The repair's NotFound arrives first: it's older than the snapshot, so it's dropped.
          yield* Deferred.succeed(releaseRepair, undefined);
          yield* Fiber.join(saving);
          yield* settle;

          // The resync's own NotFound still counts, and clears the room.
          yield* Deferred.succeed(releaseResync, undefined);
          yield* settle;

          expect(store.getState().rooms[12]?.detail).toBeNull();
          expect(store.getState().sidebar.rows[12]).toBeUndefined();
          expect(reads).toBe(2);
        }),
      ),
  );

  it.effect("drops a repair read that was on its way during a resync", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const releaseSave = yield* Deferred.make<void>();
        const releaseRepair = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        const stale = { room: row.room, detail: roomDetailFixture(12), row };
        let reads = 0;

        yield* api.route("PATCH /rooms/12", () =>
          Deferred.await(releaseSave).pipe(Effect.as(stale)),
        );
        // The save's repair read is held across the resync; later reads find the room gone.
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          return reads === 1
            ? Deferred.await(releaseRepair).pipe(Effect.as(roomDetailFixture(12)))
            : Effect.fail(new NotFound({ message: "gone" }));
        });

        const saving = yield* Effect.forkChild(roomActions.update(12, { type: "open" }));

        yield* settle;
        // A management change lands while the save is on its way: its reply is superseded.
        invalidateRoom(12);
        yield* Deferred.succeed(releaseSave, undefined);
        yield* settle;
        expect(reads).toBe(1);

        // While the repair read is held, the viewer loses the room and the client resyncs.
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        expect(store.getState().rooms[12]?.detail).toBeNull();

        yield* Deferred.succeed(releaseRepair, undefined);
        yield* Fiber.join(saving);
        yield* settle;

        expect(store.getState().rooms[12]?.detail).toBeNull();
        expect(store.getState().sidebar.rows[12]).toBeUndefined();
      }),
    ),
  );

  it.effect("doesn't land a create that was on its way during a resync over the snapshot", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const release = yield* Deferred.make<void>();
        const row = sidebarRowFixture(40, "launch");
        const made = { room: row.room, detail: roomDetailFixture(40), row };

        yield* api.route("POST /rooms", () => Deferred.await(release).pipe(Effect.as(made)));

        const creating = yield* Effect.forkChild(
          roomActions.create({ type: "open", name: "launch", iconName: null, clientRoomId: "k1" }),
        );

        yield* settle;

        // The snapshot doesn't list the new room: by then the viewer has lost it again.
        yield* api.reply("GET /sidebar", sidebarFixture([]));
        yield* api.route("GET /rooms/40", () => Effect.fail(new NotFound({ message: "gone" })));
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(creating);
        yield* settle;

        expect(store.getState().sidebar.rows[40]).toBeUndefined();
        expect(store.getState().rooms[40]?.detail).toBeNull();
      }),
    ),
  );

  it.effect("refreshes a hidden row without revoking its still-readable room", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;

        yield* api.reply("GET /rooms/12", { ...roomDetailFixture(12), memberCount: 5 });
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.removed",
          data: { roomId: 12, refreshRoom: true },
        });

        expect(store.getState().sidebar.rows[12]).toBeUndefined();
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(5);
        expect(store.getState().rooms[12]?.status).toBe("ready");
      }),
    ),
  );

  it.effect("drops an older pending roster response after a newer management change", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const oldReply = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
        let requests = 0;

        yield* api.route("GET /rooms/12", () =>
          ++requests === 1
            ? Deferred.await(oldReply)
            : Effect.succeed({ ...roomDetailFixture(12), memberCount: 9 }),
        );
        yield* pushEvents(changed(1));
        yield* pushEvents(changed(2));

        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(9);
        yield* Deferred.succeed(oldReply, { ...roomDetailFixture(12), memberCount: 4 });
        yield* settle;
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(9);
      }),
    ),
  );

  it.effect("drops a pending response after a locally confirmed management reply", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const reply = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();

        yield* api.route("GET /rooms/12", () => Deferred.await(reply));
        yield* pushEvents(changed(1));
        mutations.setRoomDetail({ ...roomDetailFixture(12), memberCount: 11 }, beginRoomRequest());
        invalidateRoom(12);
        yield* Deferred.succeed(reply, { ...roomDetailFixture(12), memberCount: 4 });
        yield* settle;

        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(11);
      }),
    ),
  );
});

describe("room access refresh", () => {
  const loaded = Effect.gen(function* () {
    yield* serve([]);
    yield* startEngine;
    yield* welcome(0, false);
    yield* session.openRoom(12, null);
  });

  it.effect(
    "a flagged access loss clears detail and prevents a pending older success restoring it",
    () =>
      withSync(
        Effect.gen(function* () {
          yield* loaded;
          const api = yield* FakeApi;
          const oldReply = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
          let requests = 0;

          yield* api.route("GET /rooms/12", () =>
            ++requests === 1
              ? Deferred.await(oldReply)
              : Effect.fail(new NotFound({ message: "Room not found" })),
          );
          yield* pushEvents({
            seq: 1,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...sidebarRowFixture(12, "Room"), refreshRoom: true },
          });
          yield* pushEvents({
            seq: 2,
            topic: "user",
            type: "sidebar.row.removed",
            data: { roomId: 12, refreshRoom: true },
          });

          expect(store.getState().rooms[12]?.detail).toBeNull();
          expect(store.getState().sidebar.rows[12]).toBeUndefined();
          yield* Deferred.succeed(oldReply, roomDetailFixture(12));
          yield* settle;
          expect(store.getState().rooms[12]?.detail).toBeNull();
        }),
      ),
  );

  it.effect("a disconnected access loss clears stale detail even when both REST reads fail", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;

        yield* api.route("GET /rooms/12", () =>
          Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* api.route("GET /rooms/12/messages", () =>
          Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;

        expect(store.getState().rooms[12]?.detail).toBeNull();
        expect(store.getState().rooms[12]?.status).toBe("error");
        expect(store.getState().sidebar.rows[12]).toBeUndefined();
      }),
    ),
  );

  it.effect("a delayed resync preserves later membership fields and ignores a local delete", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const reply = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();

        yield* api.route("GET /rooms/12", () => Deferred.await(reply));
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;
        const row = sidebarRowFixture(12, "Room");

        mutations.applyEvents(
          [
            {
              seq: 0,
              topic: "user",
              type: "sidebar.row.upserted",
              data: {
                ...row,
                membership: {
                  ...row.membership,
                  involvement: "muted",
                  roomCategoryId: 4,
                  lastReadMessageId: 90,
                },
              },
            },
          ],
          0,
        );
        yield* Deferred.succeed(reply, roomDetailFixture(12));
        yield* settle;

        expect(store.getState().rooms[12]?.detail?.membership).toMatchObject({
          involvement: "muted",
          roomCategoryId: 4,
          lastReadMessageId: 90,
        });

        const deletedReply = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();

        yield* api.route("GET /rooms/12", () => Deferred.await(deletedReply));
        yield* socket.push({ t: "resync", topics: ["room:12"], reason: "lagged" });
        yield* settle;
        mutations.setRoomUnavailable(12, beginRoomRequest(), sidebarRowClock());
        invalidateRoom(12);
        yield* Deferred.succeed(deletedReply, roomDetailFixture(12));
        yield* settle;
        expect(store.getState().rooms[12]?.detail).toBeNull();
      }),
    ),
  );

  it.effect(
    "a delete that finishes after a newer room read still clears the room while the socket is down",
    () =>
      withSync(
        Effect.gen(function* () {
          yield* loaded;
          const api = yield* FakeApi;
          const socket = yield* MemorySocket;
          const started = yield* Deferred.make<void>();
          const release = yield* Deferred.make<void>();

          yield* socket.drop;
          yield* socket.setReachable(false);
          yield* api.route("DELETE /rooms/12", () =>
            Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as({ roomId: 12, deleted: true }),
            ),
          );
          yield* api.route("GET /rooms/12", () => Effect.succeed(roomDetailFixture(12)));

          const removing = yield* Effect.forkChild(roomActions.remove(12));

          yield* Deferred.await(started);
          yield* session.reloadRoom(12, null);
          expect(store.getState().rooms[12]?.detail?.membership.userId).toBe(7);
          yield* Deferred.succeed(release, undefined);
          yield* Fiber.join(removing);

          expect(yield* socket.isOpen).toBe(false);
          expect(store.getState().rooms[12]?.detail).toBeNull();
          expect(store.getState().rooms[12]?.status).toBe("error");
          expect(store.getState().sidebar.rows[12]).toBeUndefined();
        }),
      ),
  );

  it.effect("a revocation during the first load is not restored by that load's member detail", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<void>();
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([sidebarRowFixture(12, "general")]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /rooms/12/preview", { id: 12, name: "general" });
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          return Effect.fail(new NotFound({ message: "Room not found" }));
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(started);
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.removed",
          data: { roomId: 12, refreshRoom: true },
        });
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        const view = store.getState().rooms[12];

        expect(view?.detail).toBeNull();
        expect(view?.status === "error" || view?.preview != null).toBe(true);
        expect(store.getState().sidebar.rows[12]).toBeUndefined();
      }),
    ),
  );

  it.effect("a room read started before a membership push keeps the pushed membership", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
        const row = sidebarRowFixture(12, "general");

        yield* api.route("GET /rooms/12", () =>
          Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(release))),
        );

        const reloading = yield* Effect.forkChild(session.reloadRoom(12, null));

        yield* Deferred.await(started);
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: {
            ...row,
            membership: { ...row.membership, involvement: "muted" },
          },
        });
        yield* Deferred.succeed(release, roomDetailFixture(12));
        yield* Fiber.join(reloading);
        yield* settle;

        expect(store.getState().rooms[12]?.detail?.membership.involvement).toBe("muted");
        expect(store.getState().rooms[12]?.status).toBe("ready");
      }),
    ),
  );

  it.effect("an unread upsert during a membership refresh still applies the member count", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const release = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();

        const row = {
          ...sidebarRowFixture(12, "Ada", "direct", [3]),
          sidebarDisplayName: "Ada Lovelace",
        };

        yield* api.route("GET /rooms/12", () => Deferred.await(release));
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: {
            ...row,
            refreshRoom: true,
            membership: { ...row.membership, involvement: "muted" },
          },
        });
        yield* pushEvents({
          seq: 2,
          topic: "user",
          type: "sidebar.row.upserted",
          data: {
            ...row,
            unreadCount: 4,
            membership: { ...row.membership, involvement: "muted" },
          },
        });
        yield* Deferred.succeed(release, {
          ...roomDetailFixture(12),
          displayName: "Ada",
          sidebarDisplayName: "Ada Byron",
          memberCount: 9,
        });
        yield* settle;

        expect(store.getState().rooms[12]?.detail).toMatchObject({
          memberCount: 9,
          displayName: "Ada",
          sidebarDisplayName: "Ada Lovelace",
        });
        expect(store.getState().sidebar.rows[12]?.unreadCount).toBe(4);
      }),
    ),
  );

  it.effect("a membership upsert during the first load re-reads instead of staying loading", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          return Effect.succeed({ ...roomDetailFixture(12), memberCount: 6 });
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(started);
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: {
            ...row,
            membership: { ...row.membership, involvement: "muted" },
          },
        });
        yield* Deferred.succeed(release, roomDetailFixture(12));
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(6);
        expect(reads).toBe(2);
      }),
    ),
  );

  it.effect("a burst of membership events during one read schedules a single re-read", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const started = yield* Deferred.make<void>();
        const release = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;

        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(started, undefined).pipe(
              Effect.andThen(Deferred.await(release)),
            );
          }

          return Effect.succeed({ ...roomDetailFixture(12), memberCount: 8 });
        });

        const reloading = yield* Effect.forkChild(session.reloadRoom(12, null));

        yield* Deferred.await(started);

        const before = reads;

        yield* pushEvents(
          {
            seq: 1,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...row, membership: { ...row.membership, involvement: "muted" } },
          },
          {
            seq: 2,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...row, membership: { ...row.membership, involvement: "mentions" } },
          },
          {
            seq: 3,
            topic: "user",
            type: "sidebar.row.upserted",
            data: {
              ...row,
              membership: { ...row.membership, involvement: "mentions", stageRole: "host" },
            },
          },
        );
        yield* Deferred.succeed(release, roomDetailFixture(12));
        yield* Fiber.join(reloading);
        yield* settle;

        expect(reads - before).toBe(1);
        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail?.membership.stageRole).toBe("host");
      }),
    ),
  );

  const membershipUpsert = (
    seq: number,
    membership: Partial<SidebarRow["membership"]>,
  ): SyncEvent => {
    const row = sidebarRowFixture(12, "general");

    return {
      seq,
      topic: "user",
      type: "sidebar.row.upserted",
      data: { ...row, membership: { ...row.membership, ...membership } },
    };
  };

  it.effect(
    "a second membership upsert during the first load's re-read still renders that membership",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const firstStarted = yield* Deferred.make<void>();
          const releaseFirst = yield* Deferred.make<void>();
          const secondStarted = yield* Deferred.make<void>();
          const releaseSecond = yield* Deferred.make<void>();
          const row = sidebarRowFixture(12, "general");
          let reads = 0;

          yield* api.reply("GET /sidebar", sidebarFixture([row]));
          yield* api.reply("GET /rooms/12/messages", pageFixture([]));
          yield* api.reply("GET /users", { users: [] });
          yield* api.route("GET /rooms/12", () => {
            reads += 1;

            if (reads === 1) {
              return Deferred.succeed(firstStarted, undefined).pipe(
                Effect.andThen(Deferred.await(releaseFirst)),
                Effect.as(roomDetailFixture(12)),
              );
            }

            if (reads === 2) {
              return Deferred.succeed(secondStarted, undefined).pipe(
                Effect.andThen(Deferred.await(releaseSecond)),
                Effect.as({ ...roomDetailFixture(12), memberCount: 4 }),
              );
            }

            return Effect.succeed({ ...roomDetailFixture(12), memberCount: 7 });
          });
          yield* startEngine;
          yield* welcome(0, false);

          const opening = yield* Effect.forkChild(session.openRoom(12, null));

          yield* Deferred.await(firstStarted);
          yield* pushEvents(membershipUpsert(1, { involvement: "muted" }));
          yield* Deferred.succeed(releaseFirst, undefined);
          yield* Deferred.await(secondStarted);
          yield* pushEvents(membershipUpsert(2, { involvement: "mentions" }));
          yield* Deferred.succeed(releaseSecond, undefined);
          yield* Fiber.join(opening);
          yield* settle;

          expect(reads).toBe(3);
          expect(store.getState().rooms[12]?.status).toBe("ready");
          expect(store.getState().rooms[12]?.detail?.membership.involvement).toBe("mentions");
          expect(store.getState().rooms[12]?.detail?.memberCount).toBe(7);
        }),
      ),
  );

  it.effect("a refresh rejected twice still shows the fresh member count", () =>
    withSync(
      Effect.gen(function* () {
        yield* loaded;
        const api = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const secondStarted = yield* Deferred.make<void>();
        const releaseSecond = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;

        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.as({ ...roomDetailFixture(12), memberCount: 3 }),
            );
          }

          if (reads === 2) {
            return Deferred.succeed(secondStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseSecond)),
              Effect.as({ ...roomDetailFixture(12), memberCount: 4 }),
            );
          }

          return Effect.succeed({ ...roomDetailFixture(12), memberCount: 9 });
        });
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: { ...row, refreshRoom: true },
        });
        yield* Deferred.await(firstStarted);
        yield* pushEvents(membershipUpsert(2, { involvement: "muted" }));
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Deferred.await(secondStarted);
        yield* pushEvents(membershipUpsert(3, { involvement: "mentions" }));
        yield* Deferred.succeed(releaseSecond, undefined);
        yield* settle;

        expect(reads).toBe(3);
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(9);
      }),
    ),
  );

  it.effect("a first read absorbed by a refresh's re-read still ends in error, not loading", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const row = sidebarRowFixture(12, "general");
        const fail = Effect.fail(new ServerError({ status: 500, message: "boom" }));
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const refreshStarted = yield* Deferred.make<void>();
        const releaseRefresh = yield* Deferred.make<void>();
        const retryStarted = yield* Deferred.make<void>();
        const releaseRetry = yield* Deferred.make<void>();
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /users", { users: [] });
        // 1: the visit's first read, which fails. 2: a metadata refresh a membership fact
        // supersedes. 3: that refresh's re-read, which holds the slot and fails. Then 500s.
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.andThen(fail),
            );
          }

          if (reads === 2) {
            return Deferred.succeed(refreshStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseRefresh)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          if (reads === 3) {
            return Deferred.succeed(retryStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseRetry)),
              Effect.andThen(fail),
            );
          }

          return fail;
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(firstStarted);
        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: { ...row, refreshRoom: true },
        });
        yield* Deferred.await(refreshStarted);
        yield* pushEvents(membershipUpsert(2, { involvement: "muted" }));
        yield* Deferred.succeed(releaseRefresh, undefined);
        yield* Deferred.await(retryStarted);

        // The first read fails while the refresh's re-read holds the slot.
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Fiber.join(opening);

        expect(store.getState().rooms[12]?.status).toBe("loading");

        yield* Deferred.succeed(releaseRetry, undefined);
        yield* settle;
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("error");
        expect(store.getState().rooms[12]?.error).toBe("boom");
        expect(reads).toBe(4);

        // Nothing loops.
        yield* TestClock.adjust("5 seconds");

        expect(reads).toBe(4);
      }),
    ),
  );

  it.effect("five membership upserts during one re-read schedule a single follow-up", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const secondStarted = yield* Deferred.make<void>();
        const releaseSecond = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          if (reads === 2) {
            return Deferred.succeed(secondStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseSecond)),
              Effect.as({ ...roomDetailFixture(12), memberCount: 4 }),
            );
          }

          return Effect.succeed({ ...roomDetailFixture(12), memberCount: 11 });
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(firstStarted);
        yield* pushEvents(membershipUpsert(1, { involvement: "muted" }));
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Deferred.await(secondStarted);

        const duringReread = reads;

        yield* pushEvents(
          membershipUpsert(2, { involvement: "mentions" }),
          membershipUpsert(3, { involvement: "nothing" }),
          membershipUpsert(4, { involvement: "invisible" }),
          membershipUpsert(5, { involvement: "everything", stageRole: "listener" }),
          membershipUpsert(6, { involvement: "everything", stageRole: "host" }),
        );
        yield* Deferred.succeed(releaseSecond, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(reads - duringReread).toBe(1);
        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail?.membership.stageRole).toBe("host");
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(11);
      }),
    ),
  );

  it.effect("a dirtied recovery cannot leave the next visit stuck loading after an error", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const recoveryStarted = yield* Deferred.make<void>();
        const releaseRecovery = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          if (reads === 2) {
            return Deferred.succeed(recoveryStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseRecovery)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          return Effect.fail(new NetworkError({ message: "offline" }));
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(firstStarted);
        yield* pushEvents(membershipUpsert(1, { involvement: "muted" }));
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Deferred.await(recoveryStarted);
        yield* pushEvents(membershipUpsert(2, { involvement: "mentions" }));
        yield* session.closeRoom(12);

        const reopening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Fiber.join(reopening);
        yield* Deferred.succeed(releaseRecovery, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("error");
        expect(store.getState().rooms[12]?.error).toBe("offline");
      }),
    ),
  );

  it.effect("a dirtied recovery cannot clear the preview the next visit opened", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const recoveryStarted = yield* Deferred.make<void>();
        const releaseRecovery = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        const preview = { id: 12, name: "general" };
        let reads = 0;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* api.reply("GET /rooms/12/preview", preview);
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          if (reads === 2) {
            return Deferred.succeed(recoveryStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseRecovery)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          return Effect.fail(new NotFound({ message: "Room not found" }));
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(firstStarted);
        yield* pushEvents(membershipUpsert(1, { involvement: "muted" }));
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Deferred.await(recoveryStarted);
        yield* pushEvents(membershipUpsert(2, { involvement: "mentions" }));
        yield* session.closeRoom(12);

        const reopening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Fiber.join(reopening);
        yield* Deferred.succeed(releaseRecovery, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]).toMatchObject({
          status: "ready",
          detail: null,
          preview,
        });
      }),
    ),
  );

  it.effect("a recovery re-read never sets loading while room content is already shown", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const firstStarted = yield* Deferred.make<void>();
        const releaseFirst = yield* Deferred.make<void>();
        const messagesStarted = yield* Deferred.make<void>();
        const releaseMessages = yield* Deferred.make<void>();
        const followStarted = yield* Deferred.make<void>();
        const releaseFollow = yield* Deferred.make<void>();
        const row = sidebarRowFixture(12, "general");
        let reads = 0;
        // The page read held is the first one the re-read makes: a first page read may go out
        // beside the refused read's detail, and that one doesn't count.
        let refused = false;
        let held = false;

        yield* api.reply("GET /sidebar", sidebarFixture([row]));
        yield* api.reply("GET /users", { users: [] });
        yield* api.route("GET /rooms/12/messages", () => {
          if (refused && !held) {
            held = true;

            return Deferred.succeed(messagesStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseMessages)),
              Effect.as(pageFixture([])),
            );
          }

          return Effect.succeed(pageFixture([]));
        });
        yield* api.route("GET /rooms/12", () => {
          reads += 1;

          if (reads === 1) {
            return Deferred.succeed(firstStarted, undefined).pipe(
              Effect.andThen(Deferred.await(releaseFirst)),
              Effect.as(roomDetailFixture(12)),
            );
          }

          if (reads === 2) {
            return Effect.succeed({ ...roomDetailFixture(12), memberCount: 3 });
          }

          return Deferred.succeed(followStarted, undefined).pipe(
            Effect.andThen(Deferred.await(releaseFollow)),
            Effect.as({ ...roomDetailFixture(12), memberCount: 8 }),
          );
        });
        yield* startEngine;
        yield* welcome(0, false);

        const opening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* Deferred.await(firstStarted);
        yield* pushEvents(membershipUpsert(1, { involvement: "muted" }));
        refused = true;
        yield* Deferred.succeed(releaseFirst, undefined);
        yield* Deferred.await(messagesStarted);
        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(3);
        yield* pushEvents(membershipUpsert(2, { involvement: "mentions" }));
        yield* Deferred.succeed(releaseMessages, undefined);
        yield* Deferred.await(followStarted);

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail).not.toBeNull();

        yield* Deferred.succeed(releaseFollow, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[12]?.status).toBe("ready");
        expect(store.getState().rooms[12]?.detail?.memberCount).toBe(8);
      }),
    ),
  );
});

describe("decoding", () => {
  it.effect("drops an event it doesn't know and applies the rest of the batch", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([]);
        yield* startEngine;
        yield* welcome(0, false);
        yield* socket.pushText("not json");
        yield* socket.pushText(
          JSON.stringify({
            t: "batch",
            events: [{ seq: 1, topic: "user", type: "mystery", data: {} }, unreadEvent(2)],
          }),
        );
        yield* settle;

        expect(unreadCount(12)).toBe(1);
        expect(yield* socket.isOpen).toBe(true);
      }),
    ),
  );
});

describe("each connection's welcome", () => {
  const cursorAt = (seq: number) => JSON.stringify({ epoch: "e1", seq });

  it.effect("applies nothing sent before it, nor moves the cursor", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const reload = vi.spyOn(pageReload, "reload").mockImplementation(() => undefined);

        yield* serve([]);
        yield* startEngine;
        yield* welcome(10, false);
        yield* pushEvents(unreadEvent(11));
        expect(unreadCount(12)).toBe(1);
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(cursorAt(11));

        // A's cursor resumes under B's cookie, and B's events come before B's welcome.
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* socket.push({
          t: "batch",
          events: [
            unreadEvent(12),
            {
              seq: 13,
              topic: "user",
              type: "sidebar.row.upserted",
              data: sidebarRowFixture(99, "B's room"),
            },
          ],
        });
        yield* settle;

        expect(unreadCount(12)).toBe(1);
        expect(store.getState().sidebar.rows[99]).toBeUndefined();
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(cursorAt(11));
        expect(reload).not.toHaveBeenCalled();

        yield* welcome(11, true, "e1", 13, 8);

        expect(reload).toHaveBeenCalledTimes(1);
        expect(store.getState().sidebar.rows[99]).toBeUndefined();
      }),
    ),
  );

  it.effect("closes and reconnects when it doesn't decode, applying nothing", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;

        yield* serve([]);
        yield* startEngine;

        const before = unreadCount(12);

        yield* socket.pushText(JSON.stringify({ t: "welcome", epoch: "e1" }));
        yield* socket.pushText(JSON.stringify({ t: "batch", events: [unreadEvent(1)] }));
        yield* settle;

        expect(yield* socket.isOpen).toBe(false);
        expect(unreadCount(12)).toBe(before);
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBeNull();

        // The usual backoff dials again.
        yield* TestClock.adjust(1000);
        expect((yield* socket.dials).length).toBe(2);
        expect(yield* socket.isOpen).toBe(true);
      }),
    ),
  );

  it.effect("takes one without viewerId as from a server before it, mid rolling deploy", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const reload = vi.spyOn(pageReload, "reload").mockImplementation(() => undefined);

        yield* serve([]);
        yield* startEngine;
        yield* socket.push({ t: "welcome", epoch: "e1", seq: 0, resumed: false, replayThrough: 0 });
        yield* settle;
        yield* pushEvents(unreadEvent(1));

        expect(unreadCount(12)).toBe(1);
        expect(sessionStorage.getItem(CURSOR_STORAGE_KEY)).toBe(cursorAt(1));
        expect(yield* socket.isOpen).toBe(true);
        expect(reload).not.toHaveBeenCalled();
      }),
    ),
  );
});

describe("joining an open room", () => {
  const preview = { id: 90, name: "campfire" };

  const joined = () => ({
    detail: roomDetailFixture(90),
    row: sidebarRowFixture(90, "campfire"),
  });

  const previewRoutes = Effect.gen(function* () {
    const api = yield* FakeApi;

    yield* api.reply("GET /rooms/90/preview", preview);
    yield* api.route("GET /rooms/90", () =>
      Effect.fail(new NotFound({ message: "Room not found" })),
    );
  });

  it.effect("reloads the preview when a reconnect refetches the held room", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* previewRoutes;
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(90, null);

        expect(store.getState().rooms[90]?.preview).toEqual(preview);

        yield* api.reply("GET /rooms/90/preview", { id: 90, name: "renamed" });
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        expect(store.getState().rooms[90]).toMatchObject({
          status: "ready",
          detail: null,
          preview: { id: 90, name: "renamed" },
        });
        expect(store.getState().sidebar.rows[90]).toBeUndefined();
      }),
    ),
  );

  it.effect("records the membership without presence or a timeline after the viewer has left", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const release = yield* Deferred.make<void>();
        let member = false;

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () =>
          member
            ? Effect.succeed(roomDetailFixture(90))
            : Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(release).pipe(
            Effect.map(() => {
              member = true;

              return joined();
            }),
          ),
        );
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(1, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* session.closeRoom(90);

        const afterClose = (yield* socket.sent).length;

        // The join broadcast lands before the held body. The body itself must not paint the room.
        yield* pushEvents({
          seq: 2,
          topic: "user",
          type: "sidebar.row.upserted",
          data: { ...sidebarRowFixture(90, "Renamed campfire"), refreshRoom: true },
        });
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(joining);

        expect(store.getState().sidebar.rows[90]).toMatchObject({
          displayName: "Renamed campfire",
          sidebarDisplayName: "Renamed campfire",
        });
        expect(store.getState().rooms[90]?.detail).toMatchObject({
          displayName: "Renamed campfire",
          sidebarDisplayName: "Renamed campfire",
        });
        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().timelines[90]?.ids ?? []).toEqual([]);
        expect(
          (yield* socket.sent).slice(afterClose).filter((frame) => frame.t === "present"),
        ).toEqual([]);
        expect((yield* api.requests).some((request) => request.path === "/rooms/90/messages")).toBe(
          false,
        );
      }),
    ),
  );

  it.effect("does not restore a room deleted while the join was in flight", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const release = yield* Deferred.make<void>();

        yield* serve([]);
        yield* previewRoutes;
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(release).pipe(Effect.as(joined())),
        );
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 6,
              topic: "user",
              type: "sidebar.row.removed",
              data: { roomId: 90, refreshRoom: true },
            },
          ],
        });
        yield* settle;
        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(joining);
        yield* settle;

        expect(store.getState().sidebar.rows[90]).toBeUndefined();
        expect(store.getState().rooms[90]?.detail).toBeNull();
        expect(store.getState().rooms[90]?.status).toBe("error");
        expect(
          (yield* api.requests).filter(
            (request) => request.method === "GET" && request.path === "/rooms/90",
          ),
        ).toHaveLength(2);
      }),
    ),
  );

  it.effect("loads the permalink's message after joining", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([]);
        yield* previewRoutes;
        yield* api.reply("POST /rooms/90/join", joined());
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(5, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, 5);
        yield* session.joinOpenRoom(90);

        expect(timelineIds(90)).toEqual([5]);
        expect(yield* api.requests).toContainEqual({
          method: "GET",
          path: "/rooms/90/messages",
          query: { around: "5" },
        });
      }),
    ),
  );

  it.effect("installs the room when the join has no sidebar row", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([]);
        yield* previewRoutes;
        yield* api.reply("POST /rooms/90/join", { detail: roomDetailFixture(90), row: null });
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(1, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);
        yield* session.joinOpenRoom(90);

        expect(store.getState().sidebar.rows[90]).toBeUndefined();
        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().rooms[90]?.preview).toBeNull();
        expect(timelineIds(90)).toEqual([1]);
      }),
    ),
  );

  it.effect("a return's preview cannot clear a join, and the new visit's focus wins", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const releaseJoin = yield* Deferred.make<void>();
        const releasePreview = yield* Deferred.make<void>();
        const releaseRefresh = yield* Deferred.make<void>();
        let previews = 0;
        let memberReads = 0;
        let member = false;

        const refreshed = { ...roomDetailFixture(90), pinsCount: 4 };

        yield* serve([]);
        yield* api.route("GET /rooms/90", () => {
          if (!member) {
            return Effect.fail(new NotFound({ message: "Room not found" }));
          }

          memberReads += 1;

          if (memberReads === 1) {
            return Effect.succeed(roomDetailFixture(90));
          }

          return Deferred.await(releaseRefresh).pipe(Effect.as(refreshed));
        });
        yield* api.route("GET /rooms/90/preview", () => {
          previews += 1;

          if (previews === 1) {
            return Effect.succeed(preview);
          }

          return Deferred.await(releasePreview).pipe(Effect.as(preview));
        });
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(releaseJoin).pipe(
            Effect.map(() => {
              member = true;

              return joined();
            }),
          ),
        );
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(9, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, 5);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* session.closeRoom(90);

        const returning = yield* Effect.forkChild(session.openRoom(90, 9));

        yield* settle;
        yield* Deferred.succeed(releaseJoin, undefined);
        yield* Fiber.join(joining);
        yield* settle;

        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().rooms[90]?.preview).toBeNull();

        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 2,
              topic: "user",
              type: "sidebar.row.upserted",
              data: { ...sidebarRowFixture(90, "campfire"), refreshRoom: true },
            },
          ],
        });
        yield* settle;
        yield* Deferred.succeed(releaseRefresh, undefined);
        yield* settle;

        expect(store.getState().rooms[90]?.detail?.pinsCount).toBe(4);
        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().rooms[90]?.preview).toBeNull();

        yield* Deferred.succeed(releasePreview, undefined);
        yield* Fiber.join(returning);
        yield* settle;

        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().rooms[90]?.detail?.pinsCount).toBe(4);
        expect(store.getState().rooms[90]?.preview).toBeNull();
        expect(timelineIds(90)).toEqual([9]);
        expect(
          (yield* api.requests).some(
            (request) => request.path === "/rooms/90/messages" && request.query?.around === "5",
          ),
        ).toBe(false);
        expect(yield* api.requests).toContainEqual({
          method: "GET",
          path: "/rooms/90/messages",
          query: { around: "9" },
        });
      }),
    ),
  );

  it.effect("finishes the join when a rename arrives during the recovery read", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const releaseJoin = yield* Deferred.make<void>();
        const releaseRead = yield* Deferred.make<void>();
        let reads = 0;

        const renamed = {
          ...roomDetailFixture(90),
          displayName: "bonfire",
          room: { ...roomDetailFixture(90).room, name: "bonfire" },
        };

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () => {
          reads += 1;

          if (reads === 1) {
            return Effect.fail(new NotFound({ message: "Room not found" }));
          }

          if (reads === 2) {
            return Deferred.await(releaseRead).pipe(Effect.as(roomDetailFixture(90)));
          }

          return Effect.succeed(renamed);
        });
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(releaseJoin).pipe(Effect.as(joined())),
        );
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(1, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 2,
              topic: "user",
              type: "sidebar.row.upserted",
              data: { ...sidebarRowFixture(90, "campfire"), refreshRoom: true },
            },
          ],
        });
        yield* settle;
        yield* Deferred.succeed(releaseJoin, undefined);
        yield* settle;
        yield* socket.push({
          t: "batch",
          events: [
            {
              seq: 3,
              topic: "user",
              type: "sidebar.row.upserted",
              data: { ...sidebarRowFixture(90, "bonfire"), refreshRoom: true },
            },
          ],
        });
        yield* settle;
        yield* Deferred.succeed(releaseRead, undefined);
        yield* TestClock.adjust("1 second");
        yield* Fiber.join(joining);
        yield* settle;

        expect(store.getState().rooms[90]?.preview).toBeNull();
        expect(store.getState().rooms[90]?.status).toBe("ready");
        expect(store.getState().rooms[90]?.detail?.displayName).toBe("bonfire");
        expect(timelineIds(90)).toEqual([1]);
        expect(
          (yield* socket.sent).filter(
            (frame) => frame.t === "sub" && frame.topics.includes("room:90"),
          ).length,
        ).toBeGreaterThan(1);
      }),
    ),
  );

  it.effect("subscribes again after a refused preview topic was left in the hot cache", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        let member = false;

        const subs = () =>
          socket.sent.pipe(
            Effect.map(
              (sent) =>
                sent.filter((frame) => frame.t === "sub" && frame.topics.includes("room:90"))
                  .length,
            ),
          );

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () =>
          member
            ? Effect.succeed(roomDetailFixture(90))
            : Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* api.route("POST /rooms/90/join", () =>
          Effect.sync(() => {
            member = true;

            return joined();
          }),
        );
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(1, 90)]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);
        yield* session.closeRoom(90);

        const before = yield* subs();

        yield* session.joinOpenRoom(90);
        yield* session.openRoom(90, null);

        expect(yield* subs()).toBe(before + 1);
        expect(store.getState().rooms[90]?.preview).toBeNull();
        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
      }),
    ),
  );

  it.effect("a closed room's preview 404 on reconnect is unavailable", () =>
    withSync(
      Effect.gen(function* () {
        const socket = yield* MemorySocket;
        const api = yield* FakeApi;

        yield* serve([]);
        yield* previewRoutes;
        yield* startEngine;
        yield* welcome(5, false);
        yield* session.openRoom(90, null);

        expect(store.getState().rooms[90]?.preview).toEqual(preview);

        yield* api.route("GET /rooms/90/preview", () =>
          Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* socket.drop;
        yield* TestClock.adjust(250);
        yield* welcome(1, false, "e2");

        expect(store.getState().rooms[90]).toMatchObject({
          status: "error",
          detail: null,
          preview: null,
        });
      }),
    ),
  );

  it.effect("a cached membership does not stand in for a 404, so the join preview loads", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;

        yield* serve([messageFixture(1, 12)]);
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(12, null);

        expect(store.getState().rooms[12]?.detail?.membership.userId).toBe(7);

        yield* session.closeRoom(12);
        mutations.loadSidebar(sidebarFixture([]), sidebarRowClock());
        markSidebarSnapshot();

        expect(store.getState().rooms[12]?.detail).not.toBeNull();
        expect(store.getState().sidebar.rows[12]).toBeUndefined();

        yield* api.route("GET /rooms/12", () =>
          Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* api.reply("GET /rooms/12/preview", { id: 12, name: "general" });

        const before = (yield* api.requests).length;

        yield* session.openRoom(12, null);

        const opened = (yield* api.requests).slice(before);

        expect(opened.some((request) => request.path === "/rooms/12/messages")).toBe(false);
        expect(opened).toContainEqual({ method: "GET", path: "/rooms/12/preview" });
        expect(store.getState().rooms[12]).toMatchObject({
          status: "ready",
          detail: null,
          preview: { id: 12, name: "general" },
        });

        const again = (yield* api.requests).length;

        yield* session.reloadRoom(12, null);

        const retried = (yield* api.requests).slice(again);

        expect(retried).toContainEqual({ method: "GET", path: "/rooms/12" });
        expect(retried).toContainEqual({ method: "GET", path: "/rooms/12/preview" });
        expect(store.getState().rooms[12]).toMatchObject({
          status: "ready",
          detail: null,
          preview: { id: 12, name: "general" },
        });
      }),
    ),
  );

  it.effect("a room read that started before the join does not drop that join", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const release = yield* Deferred.make<void>();

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () =>
          Deferred.await(release).pipe(
            Effect.andThen(Effect.fail(new NotFound({ message: "Room not found" }))),
          ),
        );
        yield* api.reply("POST /rooms/90/join", joined());
        yield* api.reply("GET /rooms/90/messages", pageFixture([messageFixture(1, 90)]));
        yield* startEngine;
        yield* welcome(1, false);

        const opening = yield* Effect.forkChild(session.openRoom(90, null));

        yield* settle;
        yield* session.joinOpenRoom(90);

        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(timelineIds(90)).toEqual([1]);

        yield* Deferred.succeed(release, undefined);
        yield* Fiber.join(opening);
        yield* settle;

        expect(store.getState().rooms[90]?.detail?.membership.userId).toBe(7);
        expect(store.getState().rooms[90]?.preview).toBeNull();
        expect(timelineIds(90)).toEqual([1]);
        expect((yield* api.requests).some((request) => request.path === "/rooms/90/preview")).toBe(
          false,
        );
      }),
    ),
  );

  it.effect("a failed recovery does not restore a join the server already revoked", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const release = yield* Deferred.make<void>();
        let reads = 0;

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () => {
          reads += 1;

          return reads === 1
            ? Effect.fail(new NotFound({ message: "Room not found" }))
            : Effect.fail(new ServerError({ status: 500, message: "unavailable" }));
        });
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(release).pipe(Effect.as(joined())),
        );
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* pushEvents({
          seq: 2,
          topic: "user",
          type: "sidebar.row.removed",
          data: { roomId: 90, refreshRoom: true },
        });
        yield* Deferred.succeed(release, undefined);
        yield* TestClock.adjust("1 second");
        yield* Fiber.join(joining);
        yield* settle;

        expect(reads).toBe(4);
        expect(store.getState().sidebar.rows[90]).toBeUndefined();
        expect(store.getState().rooms[90]?.detail).toBeNull();
        expect(store.getState().rooms[90]?.status).toBe("error");
        expect(store.getState().rooms[90]?.error).toBe("unavailable");

        yield* api.route("GET /rooms/90", () =>
          Effect.fail(new NotFound({ message: "Room not found" })),
        );
        yield* api.reply("GET /rooms/90/preview", { id: 90, name: "again" });

        const before = (yield* api.requests).filter(
          (request) => request.path === "/rooms/90/preview",
        ).length;

        yield* session.reloadRoom(90, null);

        expect(store.getState().sidebar.rows[90]).toBeUndefined();
        expect(store.getState().rooms[90]).toMatchObject({
          status: "ready",
          detail: null,
          preview: { id: 90, name: "again" },
        });
        expect(
          (yield* api.requests).filter((request) => request.path === "/rooms/90/preview").length,
        ).toBe(before + 1);
      }),
    ),
  );

  it.effect("a superseded join is re-read at most three times", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const release = yield* Deferred.make<void>();

        const gates = [
          yield* Deferred.make<void>(),
          yield* Deferred.make<void>(),
          yield* Deferred.make<void>(),
        ];

        let reads = 0;

        yield* serve([]);
        yield* api.reply("GET /rooms/90/preview", preview);
        yield* api.route("GET /rooms/90", () => {
          reads += 1;

          if (reads === 1) {
            return Effect.fail(new NotFound({ message: "Room not found" }));
          }

          const gate = gates[reads - 2];

          if (gate === undefined) {
            return Effect.die("join recovery did not stop");
          }

          return Deferred.await(gate).pipe(Effect.as(roomDetailFixture(90)));
        });
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(release).pipe(Effect.as(joined())),
        );
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* pushEvents({
          seq: 2,
          topic: "user",
          type: "sidebar.row.upserted",
          data: { ...sidebarRowFixture(90, "campfire"), refreshRoom: true },
        });
        yield* Deferred.succeed(release, undefined);
        yield* settle;

        for (const [index, gate] of gates.entries()) {
          yield* pushEvents({
            seq: 3 + index,
            topic: "user",
            type: "sidebar.row.upserted",
            data: { ...sidebarRowFixture(90, "campfire"), refreshRoom: true },
          });
          yield* Deferred.succeed(gate, undefined);
          yield* TestClock.adjust(index === 0 ? "200 millis" : "800 millis");
        }

        yield* Fiber.join(joining);
        yield* settle;

        expect(reads).toBe(4);
        expect(store.getState().rooms[90]?.detail).toBeNull();
        expect(store.getState().rooms[90]?.status).toBe("error");
      }),
    ),
  );

  const lateRefresh = (outcome: "join" | "unavailable") =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const releaseRefresh = yield* Deferred.make<ReturnType<typeof roomDetailFixture>>();
        const releasePreview = yield* Deferred.make<void>();
        let opened = false;
        let holdRefresh = true;

        yield* serve([]);
        yield* api.route("GET /rooms/12", () => {
          if (!opened) {
            opened = true;

            return Effect.succeed(roomDetailFixture(12));
          }

          if (holdRefresh) {
            return Deferred.await(releaseRefresh);
          }

          return Effect.fail(new NotFound({ message: "Room not found" }));
        });
        yield* api.route("GET /rooms/12/preview", () =>
          outcome === "join"
            ? Deferred.await(releasePreview).pipe(Effect.as({ id: 12, name: "general" }))
            : Deferred.await(releasePreview).pipe(
                Effect.andThen(Effect.fail(new NotFound({ message: "Room not found" }))),
              ),
        );
        yield* api.reply("GET /rooms/12/messages", pageFixture([]));
        yield* startEngine;
        yield* welcome(0, false);
        yield* session.openRoom(12, null);

        yield* pushEvents({
          seq: 1,
          topic: "user",
          type: "sidebar.row.upserted",
          data: { ...sidebarRowFixture(12, "general"), refreshRoom: true },
        });
        yield* pushEvents({
          seq: 2,
          topic: "user",
          type: "sidebar.row.removed",
          data: { roomId: 12, refreshRoom: true },
        });
        yield* socket.drop;
        yield* session.closeRoom(12);
        holdRefresh = false;

        const reopening = yield* Effect.forkChild(session.openRoom(12, null));

        yield* settle;
        yield* Deferred.succeed(releaseRefresh, roomDetailFixture(12));
        yield* settle;
        yield* Deferred.succeed(releasePreview, undefined);
        yield* Fiber.join(reopening);
        yield* settle;

        expect(store.getState().rooms[12]?.detail).toBeNull();

        if (outcome === "join") {
          expect(store.getState().rooms[12]).toMatchObject({
            status: "ready",
            preview: { id: 12, name: "general" },
          });
        } else {
          expect(store.getState().rooms[12]).toMatchObject({
            status: "error",
            preview: null,
          });
        }
      }),
    );

  it.effect(
    "a refresh started before a leave cannot hide the join preview opened after disconnect",
    () => lateRefresh("join"),
  );

  it.effect(
    "a refresh started before a leave cannot hide an unavailable room opened after disconnect",
    () => lateRefresh("unavailable"),
  );

  const staleJoinRecovery = (
    outcome: "join" | "unavailable",
    first: "recovery" | "preview" = "recovery",
  ) =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const releaseJoin = yield* Deferred.make<void>();
        const releaseRecovery = yield* Deferred.make<void>();
        const releasePreview = yield* Deferred.make<void>();
        let reads = 0;
        let previews = 0;

        yield* serve([]);
        yield* api.route("GET /rooms/90", () => {
          reads += 1;

          if (reads === 1) {
            return Effect.fail(new NotFound({ message: "Room not found" }));
          }

          if (reads === 2) {
            return Deferred.await(releaseRecovery).pipe(Effect.as(roomDetailFixture(90)));
          }

          return Effect.fail(new NotFound({ message: "Room not found" }));
        });
        yield* api.route("GET /rooms/90/preview", () => {
          previews += 1;

          if (previews === 1) {
            return Effect.succeed(preview);
          }

          return outcome === "join"
            ? Deferred.await(releasePreview).pipe(Effect.as(preview))
            : Deferred.await(releasePreview).pipe(
                Effect.andThen(Effect.fail(new NotFound({ message: "Room not found" }))),
              );
        });
        yield* api.route("POST /rooms/90/join", () =>
          Deferred.await(releaseJoin).pipe(Effect.as(joined())),
        );
        yield* api.reply("GET /rooms/90/messages", pageFixture([]));
        yield* startEngine;
        yield* welcome(1, false);
        yield* session.openRoom(90, null);

        const joining = yield* Effect.forkChild(session.joinOpenRoom(90));

        yield* settle;
        yield* session.closeRoom(90);
        yield* Deferred.succeed(releaseJoin, undefined);
        yield* settle;
        expect(reads).toBe(2);

        yield* socket.drop;
        const reopening = yield* Effect.forkChild(session.openRoom(90, null));

        yield* settle;

        if (first === "preview") {
          yield* Deferred.succeed(releasePreview, undefined);
          yield* settle;
          yield* Deferred.succeed(releaseRecovery, undefined);
        } else {
          yield* Deferred.succeed(releaseRecovery, undefined);
          yield* settle;
          yield* Deferred.succeed(releasePreview, undefined);
        }

        yield* Fiber.join(reopening);
        yield* Fiber.join(joining);
        yield* settle;

        expect(store.getState().rooms[90]?.detail).toBeNull();

        if (outcome === "join") {
          expect(store.getState().rooms[90]).toMatchObject({
            status: "ready",
            preview,
          });
        } else {
          expect(store.getState().rooms[90]).toMatchObject({
            status: "error",
            preview: null,
          });
        }
      }),
    );

  it.effect(
    "a join recovery started before disconnect cannot hide a preview opened after an unseen revocation",
    () => staleJoinRecovery("join"),
  );

  it.effect(
    "a join recovery started before disconnect cannot hide an unavailable room opened after an unseen revocation",
    () => staleJoinRecovery("unavailable"),
  );

  it.effect("a newer preview stays when an older join recovery lands after it", () =>
    staleJoinRecovery("join", "preview"),
  );

  it.effect("a newer unavailable room stays when an older join recovery lands after it", () =>
    staleJoinRecovery("unavailable", "preview"),
  );
});

describe("boards and open work panes", () => {
  it.effect(
    "has an open board's automations refetched when its room resyncs or the server restarts",
    () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;
          const socket = yield* MemorySocket;
          const detail = roomDetailFixture(BOARD);
          detail.room.kind = "board";
          yield* api.reply(
            "GET /sidebar",
            sidebarFixture([sidebarRowFixture(BOARD, "Roadmap", "board")]),
          );
          yield* api.reply(`GET /rooms/${BOARD}`, detail);
          yield* api.reply(`GET /rooms/${BOARD}/board`, boardListing());
          yield* session.openRoom(BOARD, null);
          yield* boardActions.open(BOARD, { status: "all", owner: "anyone", tag: "" });
          yield* startEngine;
          yield* welcome(0, true);

          const signal = () => store.getState().boardAutomationsChanged[BOARD] ?? 0;
          const before = signal();

          // Replay expired: the events it names are gone, a settings change among them.
          yield* socket.push({ t: "resync", topics: [`room:${BOARD}`], reason: "missed" });
          yield* settle;
          expect(signal()).toBe(before + 1);

          // The server restarted and can't resume.
          yield* socket.drop;
          yield* TestClock.adjust(250);
          yield* welcome(1, false, "e2");
          expect(signal()).toBe(before + 2);
        }),
      ),
  );

  it.effect("resyncs board metadata, access and work without fetching a board timeline", () =>
    withSync(
      Effect.gen(function* () {
        const api = yield* FakeApi;
        const socket = yield* MemorySocket;
        const detail = roomDetailFixture(BOARD);
        detail.room.kind = "board";
        yield* api.reply(
          "GET /sidebar",
          sidebarFixture([sidebarRowFixture(BOARD, "Roadmap", "board")]),
        );
        yield* api.reply(`GET /rooms/${BOARD}`, detail);
        yield* api.reply(`GET /rooms/${BOARD}/board`, boardListing());
        yield* api.reply("GET /threads/1", boardDetail());
        yield* api.reply("GET /threads/1/messages", pageFixture([]));
        yield* session.openRoom(BOARD, null);
        yield* boardActions.open(BOARD, { status: "all", owner: "anyone", tag: "" });
        yield* threadActions.open(1);
        yield* startEngine;
        yield* welcome(0, true);
        const beforeRequests = yield* api.requests;

        const detailLoads = beforeRequests.filter(
          (request) => request.path === "/threads/1",
        ).length;

        const boardLoads = beforeRequests.filter(
          (request) => request.path === "/rooms/900/board",
        ).length;

        const changed = boardDetail(boardThread(1, "done", 7, ["api"], 1));

        if (changed.work !== null) changed.work.resultMarkdown = "Finished";
        yield* api.reply("GET /threads/1", changed);
        yield* pushEvents({
          seq: 1,
          topic: "room:900",
          type: "thread.updated",
          data: changed.thread,
        });
        expect(store.getState().threadPanes[1]?.work?.resultMarkdown).toBe("Finished");
        expect(store.getState().threadPanes[1]?.workFacts?.tags).toEqual(["api"]);
        const requests = yield* api.requests;
        expect(requests.filter((request) => request.path === "/threads/1")).toHaveLength(
          detailLoads + 1,
        );
        expect(requests.some((request) => request.path === "/rooms/900/messages")).toBe(false);
        const roomLoads = requests.filter((request) => request.path === "/rooms/900").length;
        yield* api.reply(`GET /rooms/${BOARD}`, { ...detail, memberCount: 7 });
        yield* socket.push({ t: "resync", topics: ["room:900"], reason: "missed" });
        yield* settle;
        expect(store.getState().rooms[BOARD]?.detail?.memberCount).toBe(7);
        expect(
          (yield* api.requests).filter((request) => request.path === "/rooms/900"),
        ).toHaveLength(roomLoads + 1);
        expect(
          (yield* api.requests).filter((request) => request.path === "/rooms/900/board"),
        ).toHaveLength(boardLoads + 1);
        expect(
          (yield* api.requests).some((request) => request.path === "/rooms/900/messages"),
        ).toBe(false);
        yield* api.route(`GET /rooms/${BOARD}`, () =>
          Effect.fail(new NotFound({ message: "gone" })),
        );
        yield* socket.push({ t: "resync", topics: ["room:900"], reason: "missed" });
        yield* settle;
        expect(store.getState().rooms[BOARD]?.detail).toBeNull();
        expect(store.getState().sidebar.rows[BOARD]).toBeUndefined();
        expect(store.getState().boards[BOARD]?.status).toBe("error");
      }),
    ),
  );
});

describe("an open room visit always settles", () => {
  type Outcome = "ok" | "404" | "500";

  const outcomes: readonly Outcome[] = ["ok", "404", "500"];

  /** Every order of three requests. */
  const orders: readonly (readonly number[])[] = [
    [1, 2, 3],
    [1, 3, 2],
    [2, 1, 3],
    [2, 3, 1],
    [3, 1, 2],
    [3, 2, 1],
  ];

  const cases = (["resync", "upsert", "removal", "late removal"] as const).flatMap((fact) =>
    orders.flatMap((order) =>
      outcomes.flatMap((first) =>
        outcomes.flatMap((refresh) =>
          outcomes.flatMap((third) =>
            (["ok", "500"] as const).map((later) => ({
              fact,
              order,
              answers: [first, refresh, third] as const,
              later,
            })),
          ),
        ),
      ),
    ),
  );

  const answer = (outcome: Outcome) => {
    if (outcome === "ok") return Effect.succeed(roomDetailFixture(12));

    return Effect.fail(
      outcome === "404"
        ? new NotFound({ message: "gone" })
        : new ServerError({ status: 500, message: "boom" }),
    );
  };

  for (const { fact, order, answers, later } of cases) {
    // Requests are numbered as they arrive. 1 is the visit's first read and 2 a metadata refresh.
    // Then a membership fact supersedes both: a user resync that gives the room back (3 is its
    // recovery read), or a membership push (3 is the first re-read: the refresh's, holding the
    // slot, when the refresh lands first, else the first read's). `order` is the order 1, 2 and 3
    // land in; one not yet sent at its turn is skipped and lands later as a re-read. Re-reads
    // answer `later`, in arrival order. The removal facts add a removal push after the membership
    // push: before anything lands, or after the second landing. A request sent after the removal
    // answers 404, as the server would, and nothing older may bring the room's content back.
    // "late removal" sends a second membership push after the first landing and the removal after
    // the second, so the visit can reach its read cap with the removal overtaking the last read.
    it.effect(
      `${fact}: first ${answers[0]}, refresh ${answers[1]}, third ${answers[2]}, landing ${order.join("")}, re-reads ${later}`,
      () =>
        withSync(
          Effect.gen(function* () {
            const socket = yield* MemorySocket;
            const api = yield* FakeApi;

            const held: { readonly ordinal: number; readonly gate: Deferred.Deferred<Outcome> }[] =
              [];

            let issued = 0;

            /** Requests sent before the removal push; null until it arrives. */
            let removedAfter: number | null = null;

            const remove = (seq: number) =>
              Effect.gen(function* () {
                removedAfter = issued;
                yield* pushEvents({
                  seq,
                  topic: "user",
                  type: "sidebar.row.removed",
                  data: { roomId: 12, refreshRoom: true },
                });
                yield* settle;
              });

            const land = (ordinal: number, outcome: Outcome) =>
              Effect.gen(function* () {
                const index = held.findIndex((entry) => entry.ordinal === ordinal);

                if (index === -1) return;

                const [entry] = held.splice(index, 1);

                if (entry !== undefined) yield* Deferred.succeed(entry.gate, outcome);

                yield* settle;
                yield* settle;
              });

            const row = sidebarRowFixture(12, "general");

            const muted = {
              ...row,
              membership: { ...row.membership, involvement: "muted" as const },
            };

            yield* api.reply("GET /sidebar", sidebarFixture(fact === "resync" ? [] : [row]));
            yield* api.reply("GET /rooms/12/messages", pageFixture([]));
            yield* api.reply("GET /users", { users: [] });
            yield* api.route("GET /rooms/12/preview", () =>
              Effect.fail(new NotFound({ message: "gone" })),
            );
            yield* api.route("GET /rooms/12", () =>
              Effect.gen(function* () {
                const gate = yield* Deferred.make<Outcome>();

                issued += 1;

                const ordinal = issued;
                const revoked = removedAfter !== null && ordinal > removedAfter;

                held.push({ ordinal, gate });

                const outcome = yield* Deferred.await(gate);

                return yield* answer(revoked ? "404" : outcome);
              }),
            );
            yield* startEngine;
            yield* welcome(0, false);
            yield* Effect.forkChild(session.openRoom(12, null));
            yield* settle;

            if (fact === "resync") {
              // The push adds the row, muted; the resync gives it back as it was.
              yield* pushEvents({
                seq: 1,
                topic: "user",
                type: "sidebar.row.upserted",
                data: { ...muted, refreshRoom: true },
              });
              yield* api.reply("GET /sidebar", sidebarFixture([row]));
              yield* socket.push({ t: "resync", topics: ["user"], reason: "skipped" });
              yield* settle;
              yield* settle;
            } else {
              yield* pushEvents({
                seq: 1,
                topic: "user",
                type: "sidebar.row.upserted",
                data: { ...row, refreshRoom: true },
              });
              yield* pushEvents({
                seq: 2,
                topic: "user",
                type: "sidebar.row.upserted",
                data: muted,
              });
            }

            if (fact === "removal") yield* remove(3);

            for (const [index, ordinal] of order.entries()) {
              yield* land(ordinal, answers[ordinal - 1] ?? later);

              // Another membership push, then the removal, each overtaking the reads in flight.
              if (fact === "late removal" && index === 0) {
                yield* pushEvents({
                  seq: 3,
                  topic: "user",
                  type: "sidebar.row.upserted",
                  data: { ...row, membership: { ...row.membership, involvement: "mentions" } },
                });
              }

              if (fact === "late removal" && index === 1) yield* remove(4);
            }

            // Re-reads land in order. A loop would never drain.
            for (let round = 0; round < 12 && held.length > 0; round++) {
              const next = held[0];

              if (next !== undefined) yield* land(next.ordinal, later);

              if (held.length === 0) yield* TestClock.adjust("2 seconds");
            }

            expect(held).toEqual([]);
            expect(session.roomVisitToken(12)).not.toBeNull();
            expect(["ready", "error"]).toContain(store.getState().rooms[12]?.status);

            if (removedAfter !== null) {
              expect(store.getState().rooms[12]?.detail).toBeNull();
              expect(store.getState().rooms[12]?.status).toBe("error");
            }
          }),
        ),
    );
  }
});

describe("an open room visit settles within the cap while membership pushes keep coming", () => {
  type Answer = "404" | "preview" | "ok" | "500";

  /** What the visit shows once its third refused read lands its own outcome. */
  const settled = (answer: Answer) => {
    const room = store.getState().rooms[12];

    if (answer === "404") return room?.status === "error" && room.error !== "boom";

    if (answer === "preview") return room?.preview != null;

    if (answer === "ok") return room?.status === "ready" && room.detail != null;

    return room?.status === "error" && room.error === "boom";
  };

  for (const refreshFirst of [false, true]) {
    it.effect(
      `a removal that overtakes the third read wins over its stale detail${refreshFirst ? ", refresh landing first" : ""}`,
      () =>
        withSync(
          Effect.gen(function* () {
            const api = yield* FakeApi;
            const row = sidebarRowFixture(12, "general");
            const held: Deferred.Deferred<void>[] = [];
            let reads = 0;

            const upsert = (seq: number, involvement: "muted" | "mentions") =>
              pushEvents({
                seq,
                topic: "user",
                type: "sidebar.row.upserted",
                data: { ...row, membership: { ...row.membership, involvement } },
              });

            const land = (read: number) =>
              Effect.gen(function* () {
                const gate = held[read - 1];

                if (gate !== undefined) yield* Deferred.succeed(gate, undefined);

                yield* settle;
                yield* settle;
              });

            yield* api.reply("GET /sidebar", sidebarFixture([row]));
            yield* api.reply("GET /rooms/12/messages", pageFixture([]));
            yield* api.reply("GET /users", { users: [] });
            yield* api.route("GET /rooms/12/preview", () =>
              Effect.fail(new NotFound({ message: "gone" })),
            );
            // Reads 1-3 are the visit's and answer the room. Read 4 is the removal's refresh.
            yield* api.route("GET /rooms/12", () =>
              Effect.gen(function* () {
                const gate = yield* Deferred.make<void>();

                reads += 1;

                const read = reads;

                held.push(gate);
                yield* Deferred.await(gate);

                if (read === 4) return yield* Effect.fail(new NotFound({ message: "gone" }));

                return roomDetailFixture(12);
              }),
            );
            yield* startEngine;
            yield* welcome(0, false);
            yield* Effect.forkChild(session.openRoom(12, null));
            yield* settle;

            // Two refusals.
            yield* upsert(1, "muted");
            yield* land(1);
            yield* upsert(2, "mentions");
            yield* land(2);

            expect(reads).toBe(3);

            // The removal overtakes read 3 and starts its refresh.
            yield* pushEvents({
              seq: 3,
              topic: "user",
              type: "sidebar.row.removed",
              data: { roomId: 12, refreshRoom: true },
            });

            expect(reads).toBe(4);

            if (refreshFirst) {
              yield* land(4);
              yield* land(3);
            } else {
              yield* land(3);
              yield* land(4);
            }

            yield* TestClock.adjust("5 seconds");

            expect(reads).toBe(4);
            expect(session.roomVisitToken(12)).not.toBeNull();
            expect(store.getState().rooms[12]?.status).toBe("error");
            expect(store.getState().rooms[12]?.detail).toBeNull();
            expect(store.getState().rooms[12]?.error).toBe("This room is no longer available");
            expect(store.getState().sidebar.rows[12]).toBeUndefined();
          }),
        ),
    );
  }

  for (const answer of ["404", "preview", "ok", "500"] as const) {
    // Every room read is overtaken by a push that changes the membership, for five reads; then
    // the pushes stop. A 404 also fetches the preview: a 404 (unavailable) or a preview.
    it.effect(`every read answers ${answer}`, () =>
      withSync(
        Effect.gen(function* () {
          const api = yield* FakeApi;

          const row = {
            ...sidebarRowFixture(12, "Ada", "direct", [3]),
            sidebarDisplayName: "Ada Lovelace",
          };

          const held: Deferred.Deferred<void>[] = [];
          let reads = 0;
          let seq = 0;

          yield* api.reply("GET /sidebar", sidebarFixture([row]));
          yield* api.reply("GET /rooms/12/messages", pageFixture([]));
          yield* api.reply("GET /users", { users: [] });

          if (answer === "preview") {
            yield* api.reply("GET /rooms/12/preview", { id: 12, name: "general" });
          } else {
            yield* api.route("GET /rooms/12/preview", () =>
              Effect.fail(new NotFound({ message: "gone" })),
            );
          }

          yield* api.route("GET /rooms/12", () =>
            Effect.gen(function* () {
              const gate = yield* Deferred.make<void>();

              reads += 1;
              held.push(gate);
              yield* Deferred.await(gate);

              if (answer === "ok") return roomDetailFixture(12);

              return yield* Effect.fail(
                answer === "500"
                  ? new ServerError({ status: 500, message: "boom" })
                  : new NotFound({ message: "gone" }),
              );
            }),
          );
          yield* startEngine;
          yield* welcome(0, false);
          yield* Effect.forkChild(session.openRoom(12, null));
          yield* settle;

          for (let round = 0; round < 12 && held.length > 0; round++) {
            const gate = held.shift();

            if (reads <= 5) {
              seq += 1;
              yield* pushEvents({
                seq,
                topic: "user",
                type: "sidebar.row.upserted",
                data: {
                  ...row,
                  membership: {
                    ...row.membership,
                    involvement: seq % 2 === 1 ? "muted" : "mentions",
                  },
                },
              });
            }

            if (gate !== undefined) yield* Deferred.succeed(gate, undefined);

            yield* settle;
            yield* settle;

            // Two refused reads read again; the third lands its own outcome.
            if (reads < 3) expect(store.getState().rooms[12]?.status).toBe("loading");

            if (round === 2) {
              expect(settled(answer)).toBe(true);

              if (answer === "ok") {
                expect(store.getState().rooms[12]?.detail).toMatchObject({
                  displayName: "Ada",
                  sidebarDisplayName: "Ada Lovelace",
                });
              }
            }
          }

          yield* TestClock.adjust("5 seconds");

          expect(held).toEqual([]);
          expect(reads).toBeLessThanOrEqual(6);
          expect(session.roomVisitToken(12)).not.toBeNull();
          expect(settled(answer)).toBe(true);
        }),
      ),
    );
  }
});
