/**
 * Test doubles for the API layer: wire fixtures typed as the generated DTOs, and `FakeApi`, an
 * `ApiClient` that answers from routes the test registers. Only tests import this module.
 */
import { Context, Effect, Layer, Ref } from "effect";
import type { Me } from "../gen/Me.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { MessagePage } from "../gen/MessagePage.ts";
import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { Sidebar } from "../gen/Sidebar.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";
import type { TaskItem } from "../gen/TaskItem.ts";
import type { User } from "../gen/User.ts";
import { ApiClient, type ApiRequest } from "./client.ts";
import type { Json } from "./json.ts";

export { emitResync, emitSyncEvents } from "../sync/signals.ts";

/** The address bar the app's real client leaves through: a test spies on its `assign`. */
export { addressBar } from "./client.ts";

import { wire } from "./call.ts";
import { type ApiFailure, NotFound, ServerError } from "./errors.ts";

export function userFixture(id: number, name = `User ${id}`): User {
  return {
    id,
    name,
    role: "member",
    status: "active",
    bio: null,
    avatarUrl: `/users/${id}/avatar`,
    hasAvatar: false,
    customStatus: null,
    avatarIcon: null,
    agent: null,
    botAvatar: null,
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000000Z",
    accountName: name,
    pronouns: null,
    bannerUrl: null,
    bannerStillUrl: null,
  };
}

/** A server row version with fixed-width microseconds, as on users and the S4 records. */
export function rowVersionFixture(ms: number): string {
  return new Date(ms).toISOString().replace(/Z$/, "000Z");
}

/** A root message in `roomId`, created `id` seconds after midnight so ids and times agree. */
export function messageFixture(
  id: number,
  roomId: number,
  change?: Partial<MessageDTO>,
): MessageDTO {
  const at = new Date(Date.UTC(2026, 9, 6, 0, 0, id)).toISOString();

  return {
    id,
    roomId,
    threadId: null,
    creatorId: 7,
    clientMessageId: `client-${id}`,
    sound: null,
    bodyHtml: `<p>Message ${id}</p>`,
    markdownSource: `Message ${id}`,
    systemNote: false,
    action: false,
    streaming: false,
    embedsSuppressed: false,
    embeds: null,
    webhook: null,
    replyToMessageId: null,
    forwardedFromMessageId: null,
    forwardedAt: null,
    forwardNote: null,
    editedAt: null,
    attachment: null,
    reactions: [],
    boosts: [],
    pinned: false,
    thread: null,
    poll: null,
    cards: [],
    cardsAsOf: at,
    steps: [],
    createdAt: at,
    updatedAt: at,
    ...change,
  };
}

export function pageFixture(
  messages: readonly MessageDTO[],
  before: number | null = null,
  after: number | null = null,
): MessagePage {
  return { messages: [...messages], users: [userFixture(7)], before, after, saved: [] };
}

export const meFixture: Me = {
  user: userFixture(7, "Ada Lovelace"),
  emailAddress: "ada@example.com",
  preferences: {
    settingsRevision: 0,
    theme: "system",
    textSize: "default",
    timeZone: "America/New_York",
    timeZoneExplicit: false,
    tourCompleted: true,
    voiceMode: "push_to_talk",
    pushToTalkKey: "`",
    appearancePreferences: null,
  },
  presenceSetting: "auto",
  doNotDisturb: { enabled: false, until: null },
  quietHours: null,
  chatSounds: { muted: false, quietHours: null, timeZone: "UTC", quietWindows: [] },
  outOfOffice: null,
  lastRoomId: 12,
};

export function sidebarRowFixture(
  roomId: number,
  name: string,
  kind: SidebarRow["room"]["kind"] = "open",
  directMemberIds: readonly number[] = [],
): SidebarRow {
  return {
    revision: 0,
    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    room: {
      id: roomId,
      kind,
      name: kind === "direct" ? null : name,
      iconName: null,
      creatorId: 7,
      createdAt: "2026-01-01T00:00:00.000Z",
      updatedAt: "2026-01-01T00:00:00.000Z",
      topic: null,
      voiceBitrate: null,
      voiceUserLimit: null,
    },
    membership: {
      id: roomId * 10,
      roomId,
      userId: 7,
      involvement: "everything",
      unreadAt: null,
      lastReadMessageId: null,
      roomCategoryId: null,
      favoritePosition: null,
      stageRole: null,
    },
    displayName: name,
    sidebarDisplayName: name,
    directMemberIds: [...directMemberIds],
    unreadCount: 0,
    mentionCount: 0,
    notificationCount: 0,
    threadNotificationCount: 0,
  };
}

export function sidebarFixture(
  rows: readonly SidebarRow[],
  placeholders: readonly number[] = [],
): Sidebar {
  return {
    rows: [...rows],
    categories: [],
    users: [userFixture(7, "Ada Lovelace")],
    directPlaceholderUserIds: [...placeholders],
    canCreateRooms: true,
    workspaceLayout: { categories: [], rooms: [] },
  };
}

export function roomDetailFixture(roomId: number, unread: RoomDetail["unread"] = null): RoomDetail {
  const row = sidebarRowFixture(roomId, `room-${roomId}`);

  return {
    room: row.room,
    membership: row.membership,
    displayName: row.displayName,
    sidebarDisplayName: row.sidebarDisplayName,
    memberCount: 3,
    pinsCount: 0,
    directMemberIds: [],
    memberPreviewIds: [7],
    users: [userFixture(7, "Ada Lovelace")],
    unread,
  };
}

/** An open item of agent 9's with two options, answered in a direct message. */
export function taskFixture(id: number, change: Partial<TaskItem> = {}): TaskItem {
  return {
    id,
    agentUserId: 9,
    title: `Task ${id}`,
    description: null,
    blocks: [],
    sources: [],
    options: [
      { id: "low", label: "100 a minute" },
      { id: "high", label: "300 a minute" },
    ],
    multiple: false,
    destination: {
      kind: "dm",
      available: true,
      roomId: null,
      roomName: null,
      threadId: null,
      messageId: null,
    },
    state: "open",
    closureReason: null,
    answer: null,
    version: 1,
    unread: true,
    createdAt: "2026-10-06T16:00:00.000Z",
    updatedAt: "2026-10-06T16:00:00.000Z",
    closedAt: null,
    ...change,
  };
}

/** Answers one request, or fails like the real client would. */
export type FakeHandler = (request: ApiRequest) => Effect.Effect<Json, ApiFailure>;

/** `ApiClient` backed by test routes, keyed `"GET /rooms/12"` (path only, query ignored). */
export class FakeApi extends Context.Service<
  FakeApi,
  {
    /** Answers `key` with `handler` from now on (replacing any earlier route). */
    readonly route: (key: string, handler: FakeHandler) => Effect.Effect<void>;
    /** Shorthand: answers `key` with `json`. */
    readonly reply: (key: string, json: Json) => Effect.Effect<void>;
    /** Every request so far, oldest first. */
    readonly requests: Effect.Effect<readonly ApiRequest[]>;
    /** Records `request` and runs its route; an unknown route is a 404. */
    readonly dispatch: (request: ApiRequest) => Effect.Effect<Json, ApiFailure>;
  }
>()("smartfire/api/FakeApi") {
  static readonly layer = Layer.effect(
    FakeApi,
    Effect.gen(function* () {
      const routes = yield* Ref.make<ReadonlyMap<string, FakeHandler>>(new Map());
      const requests = yield* Ref.make<readonly ApiRequest[]>([]);

      const route = (key: string, handler: FakeHandler) =>
        Ref.update(routes, (current) => new Map(current).set(key, handler));

      const dispatch = Effect.fnUntraced(function* (request: ApiRequest) {
        yield* Ref.update(requests, (list) => [...list, request]);

        const handler = (yield* Ref.get(routes)).get(`${request.method} ${request.path}`);

        if (handler === undefined) {
          return yield* new NotFound({ message: `No route for ${request.method} ${request.path}` });
        }

        return yield* handler(request);
      });

      return FakeApi.of({
        route,
        reply: (key, json) => route(key, () => Effect.succeed(json)),
        requests: Ref.get(requests),
        dispatch,
      });
    }),
  );

  /** `FakeApi` plus the `ApiClient` it drives (success bodies still go through their decoder). */
  static readonly layerClient = Layer.effect(
    ApiClient,
    Effect.map(FakeApi, (fake) => {
      const execute: ApiClient["Service"]["execute"] = (request, decode) =>
        fake.dispatch(request).pipe(
          Effect.flatMap(decode),
          Effect.catchTag("DecodeError", (error) =>
            Effect.fail(new ServerError({ status: 200, message: error.message })),
          ),
        );

      return ApiClient.of({
        execute,
        executeWithStatus: (request, decode) =>
          Effect.map(execute(request, decode), (body) => ({ status: 200, body })),
        setCsrfToken: () => Effect.void,
        csrfToken: Effect.succeed("test-csrf-token"),
      });
    }),
  ).pipe(Layer.provideMerge(FakeApi.layer));
}

export function decodeSidebar(json: Json): Sidebar {
  return Effect.runSync(wire<Sidebar>()(json));
}
