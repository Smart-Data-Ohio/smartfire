import { describe, expect, it } from "vitest";
import { meFixture, roomDetailFixture, sidebarFixture, sidebarRowFixture } from "../api/testing.ts";
import type { MessageDTO, MessagePage, PendingMessage, SidebarRow, SyncEvent } from "./model.ts";
import {
  addPending,
  applyEvents,
  applyPage,
  applyThreadPage,
  loadSidebar,
  markRoomRead,
  prune,
  receiveMessage,
  setMe,
  setPageReplacing,
  setRoomDetail,
} from "./reducers.ts";
import { initialState, type State, TOMBSTONE_TTL_MS, TYPING_TTL_MS } from "./state.ts";

type DistributiveOmit<T, K extends PropertyKey> = T extends unknown ? Omit<T, K> : never;

const ROOM = 4;

function message(id: number, minute: number, extra: Partial<MessageDTO> = {}): MessageDTO {
  const createdAt = `2026-10-06T09:${String(minute).padStart(2, "0")}:00.000Z`;

  return {
    id,
    roomId: ROOM,
    threadId: null,
    creatorId: 2,
    clientMessageId: `client-${id}`,
    sound: null,
    bodyHtml: `<p>${id}</p>`,
    markdownSource: `${id}`,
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
    cardsAsOf: createdAt,
    steps: [],
    createdAt,
    updatedAt: createdAt,
    ...extra,
  };
}

function page(messages: readonly MessageDTO[], before: number | null = null): MessagePage {
  return { messages: [...messages], users: [], before, after: null, saved: [] };
}

function event(seq: number, payload: DistributiveOmit<SyncEvent, "seq">): SyncEvent {
  return { ...payload, seq };
}

function opened(messages: readonly MessageDTO[]): State {
  return applyPage(initialState, ROOM, page(messages), "replace");
}

function ids(state: State): readonly number[] {
  return state.timelines[ROOM]?.ids ?? [];
}

const pending: PendingMessage = {
  clientMessageId: "mine-1",
  roomId: ROOM,
  threadId: null,
  attachmentSignedId: null,
  attachment: null,
  replyToMessageId: null,
  replyNotifyAuthor: null,
  creatorId: 1,
  markdownSource: "hello",
  createdAt: "2026-10-06T09:30:00.000Z",
  state: "sending",
  error: null,
};

describe("applyPage", () => {
  it("replaces, prepends and appends windows in timeline order", () => {
    const first = applyPage(initialState, ROOM, page([message(3, 3), message(4, 4)], 3), "replace");
    const older = applyPage(first, ROOM, page([message(1, 1), message(2, 2)]), "older");

    expect(ids(older)).toEqual([1, 2, 3, 4]);
    expect(older.timelines[ROOM]?.before).toBeNull();
    expect(older.timelines[ROOM]?.generation).toBe(first.timelines[ROOM]?.generation);
  });

  for (const threadId of [null, 70]) {
    it(`reconciles fetched sends in a ${threadId === null ? "room" : "thread"} and keeps unsaved sends`, () => {
      const sent = addPending(initialState, { ...pending, threadId });
      const unsaved = { ...pending, threadId, clientMessageId: "mine-2" };
      const start = addPending(sent, unsaved);
      const confirmed = message(9, 30, { clientMessageId: "mine-1", creatorId: 1, threadId });

      const next =
        threadId === null
          ? applyPage(start, ROOM, page([confirmed]), "replace")
          : applyThreadPage(start, threadId, page([confirmed]), "replace");

      expect(next.pending).toEqual({ "mine-2": unsaved });
      expect(threadId === null ? next.pendingByRoom[ROOM] : next.pendingByThread[threadId]).toEqual(
        ["mine-2"],
      );
      expect(
        threadId === null ? next.timelines[ROOM]?.ids : next.threadTimelines[threadId]?.ids,
      ).toEqual([9]);
    });
  }
});

describe("applyPage resync", () => {
  /** A window around 3 that has paged down to the present: 2 to 5, older history before 2. */
  const atPresent = () =>
    applyPage(
      applyPage(
        initialState,
        ROOM,
        { ...page([message(2, 2), message(3, 3)], 2), after: 3 },
        "replace",
      ),
      ROOM,
      page([message(4, 4), message(5, 5)], 4),
      "newer",
    );

  it("merges a newest page the window meets in place, keeping its history and placement", () => {
    const start = atPresent();
    const next = applyPage(start, ROOM, page([message(4, 4), message(6, 6)], 4), "resync");

    expect(ids(next)).toEqual([2, 3, 4, 6]);
    expect(next.timelines[ROOM]?.before).toBe(2);
    expect(next.timelines[ROOM]?.after).toBeNull();
    expect(next.timelines[ROOM]?.generation).toBe(start.timelines[ROOM]?.generation);
  });

  it("keeps a window the newest page no longer meets, now stopping short of the present", () => {
    // 30 arrives live while the page is on its way; the page starts at 20, past the window's end.
    const waiting = receiveMessage(setPageReplacing(atPresent(), ROOM), message(30, 30));
    const next = applyPage(waiting, ROOM, page([message(20, 20), message(21, 21)], 20), "resync");

    expect(ids(next)).toEqual([2, 3, 4, 5]);
    expect(next.timelines[ROOM]?.after).toBe(5);
    expect(next.timelines[ROOM]?.arrived).toBeNull();
    expect(next.timelines[ROOM]?.generation).toBe(waiting.timelines[ROOM]?.generation);
  });

  it("leaves a window away from the present to be re-read around its middle", () => {
    const away = applyPage(initialState, ROOM, { ...page([message(2, 2)]), after: 2 }, "replace");

    const next = applyPage(away, ROOM, page([message(9, 9)], 9), "resync");

    expect(next.timelines[ROOM]).toBe(away.timelines[ROOM]);
    expect(next.messages[9]).toBeUndefined();
  });

  it("lands as a fresh window when there's no window to keep", () => {
    const next = applyPage(initialState, ROOM, page([message(8, 8), message(9, 9)], 8), "resync");

    expect(ids(next)).toEqual([8, 9]);
    expect(next.timelines[ROOM]?.status).toBe("ready");
    expect(next.timelines[ROOM]?.after).toBeNull();
    expect(next.timelines[ROOM]?.generation).toBe(1);
  });

  it("merges a thread's newest replies in place, as for a room", () => {
    const THREAD = 70;

    const start = applyThreadPage(
      initialState,
      THREAD,
      page([message(2, 2), message(3, 3)], 2),
      "replace",
    );

    const next = applyThreadPage(start, THREAD, page([message(3, 3), message(4, 4)], 3), "resync");

    expect(next.threadTimelines[THREAD]?.ids).toEqual([2, 3, 4]);
    expect(next.threadTimelines[THREAD]?.before).toBe(2);
    expect(next.threadTimelines[THREAD]?.generation).toBe(
      start.threadTimelines[THREAD]?.generation,
    );
  });
});

describe("receiveMessage", () => {
  it("reconciles a pending send when the POST reply arrives first, then ignores the event", () => {
    const sent = addPending(opened([message(1, 1)]), pending);
    const confirmed = message(9, 30, { clientMessageId: "mine-1", creatorId: 1 });
    const afterReply = receiveMessage(sent, confirmed);

    const afterEvent = applyEvents(
      afterReply,
      [event(1, { topic: `room:${ROOM}`, type: "message.created", data: confirmed })],
      0,
    );

    expect(ids(afterEvent)).toEqual([1, 9]);
    expect(afterEvent.pending).toEqual({});
    expect(afterEvent.pendingByRoom[ROOM]).toEqual([]);
  });

  it("reconciles when the event arrives first, then ignores the POST reply", () => {
    const sent = addPending(opened([message(1, 1)]), pending);
    const confirmed = message(9, 30, { clientMessageId: "mine-1", creatorId: 1 });

    const afterEvent = applyEvents(
      sent,
      [event(1, { topic: `room:${ROOM}`, type: "message.created", data: confirmed })],
      0,
    );

    const afterReply = receiveMessage(afterEvent, confirmed);

    expect(ids(afterReply)).toEqual([1, 9]);
    expect(afterReply.pending).toEqual({});
  });

  it("leaves a window that stops short of the present alone", () => {
    const state = applyPage(initialState, ROOM, { ...page([message(1, 1)]), after: 1 }, "replace");

    expect(ids(receiveMessage(state, message(2, 2)))).toEqual([1]);
  });
});

describe("tombstones", () => {
  it("keep a removed message from coming back until they lapse", () => {
    const removed = applyEvents(
      opened([message(1, 1), message(2, 2)]),
      [
        event(1, {
          topic: `room:${ROOM}`,
          type: "message.removed",
          data: { id: 2, roomId: ROOM, threadId: null },
        }),
      ],
      1000,
    );

    const late = applyEvents(
      removed,
      [event(2, { topic: `room:${ROOM}`, type: "message.created", data: message(2, 2) })],
      1500,
    );

    expect(ids(late)).toEqual([1]);
    expect(ids(applyPage(late, ROOM, page([message(1, 1), message(2, 2)]), "replace"))).toEqual([
      1,
    ]);
    expect(prune(late, 1000 + TOMBSTONE_TTL_MS).tombstones).toEqual({});
  });
});

describe("typing", () => {
  it("lists a typist until the TTL, and drops them when they post", () => {
    const topic = `room:${ROOM}`;

    const typing = applyEvents(
      initialState,
      [event(1, { topic, type: "typing", data: { userId: 2, on: true } })],
      0,
    );

    expect(Object.keys(typing.typing[topic] ?? {})).toEqual(["2"]);
    expect(Object.keys(prune(typing, TYPING_TTL_MS).typing[topic] ?? {})).toEqual([]);

    const posted = applyEvents(
      typing,
      [event(2, { topic, type: "message.created", data: message(5, 5) })],
      10,
    );

    expect(Object.keys(posted.typing[topic] ?? {})).toEqual([]);
  });
});

describe("sidebar counts", () => {
  const row: SidebarRow = {
    revision: 0,
    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    room: {
      id: ROOM,
      kind: "open",
      name: "general",
      iconName: null,
      creatorId: 1,
      createdAt: "2026-10-01T00:00:00.000Z",
      updatedAt: "2026-10-01T00:00:00.000Z",
      topic: null,
      voiceBitrate: null,
      voiceUserLimit: null,
    },
    membership: {
      id: 40,
      roomId: ROOM,
      userId: 1,
      involvement: "mentions",
      unreadAt: null,
      lastReadMessageId: null,
      roomCategoryId: null,
      favoritePosition: null,
      stageRole: null,
    },
    displayName: "general",
    sidebarDisplayName: "general",
    directMemberIds: [],
    unreadCount: 0,
    mentionCount: 0,
    notificationCount: 0,
    threadNotificationCount: 0,
  };

  it("counts room.unread events and clears on read", () => {
    const loaded = loadSidebar(
      initialState,
      {
        rows: [row],
        categories: [],
        users: [],
        directPlaceholderUserIds: [],
        canCreateRooms: true,
        workspaceLayout: { categories: [], rooms: [] },
      },
      0,
    );

    const unread = applyEvents(
      loaded,
      [
        event(1, {
          topic: "user",
          type: "room.unread",
          data: { roomId: ROOM, messageId: 7, mentioned: false },
        }),
        event(2, {
          topic: "user",
          type: "room.unread",
          data: { roomId: ROOM, messageId: 8, mentioned: true },
        }),
      ],
      0,
    );

    expect(unread.sidebar.rows[ROOM]).toMatchObject({
      unreadCount: 2,
      mentionCount: 1,
      notificationCount: 1,
    });
    expect(unread.sidebar.rows[ROOM]?.membership.unreadAt).not.toBeNull();

    const read = markRoomRead(unread, ROOM);

    // The red count clears with the read, as the server's row will; the inbox keeps its mention.
    expect(read.sidebar.rows[ROOM]).toMatchObject({
      unreadCount: 0,
      mentionCount: 1,
      notificationCount: 0,
    });
    expect(read.sidebar.rows[ROOM]?.membership.unreadAt).toBeNull();
  });

  it("redundant room.read events preserve a read room and its thread and inbox pings", () => {
    const readRow = {
      ...row,
      mentionCount: 2,
      notificationCount: 1,
      threadNotificationCount: 1,
    };

    const loaded = loadSidebar(
      applyPage(initialState, ROOM, page([message(7, 7)]), "replace"),
      {
        rows: [readRow],
        categories: [],
        users: [],
        directPlaceholderUserIds: [],
        canCreateRooms: true,
        workspaceLayout: { categories: [], rooms: [] },
      },
      0,
    );

    const once = applyEvents(
      loaded,
      [event(1, { topic: "user", type: "room.read", data: { roomId: ROOM } })],
      0,
    );

    const twice = applyEvents(
      once,
      [event(2, { topic: "user", type: "room.read", data: { roomId: ROOM } })],
      0,
    );

    expect(twice.sidebar.rows[ROOM]).toEqual(readRow);
    expect(twice.timelines).toBe(loaded.timelines);
    expect(twice.activity).toBe(loaded.activity);
  });

  it("leaves thread pings on a room read: only reading the thread clears them", () => {
    const pinged = {
      ...row,
      unreadCount: 2,
      notificationCount: 3,
      threadNotificationCount: 1,
      membership: { ...row.membership, unreadAt: "2026-10-05T00:00:00.000Z" },
    };

    const loaded = loadSidebar(
      initialState,
      {
        rows: [pinged],
        categories: [],
        users: [],
        directPlaceholderUserIds: [],
        canCreateRooms: true,
        workspaceLayout: { categories: [], rooms: [] },
      },
      0,
    );

    expect(markRoomRead(loaded, ROOM).sidebar.rows[ROOM]).toMatchObject({
      unreadCount: 0,
      notificationCount: 1,
      threadNotificationCount: 1,
    });
  });

  it("seeds the timeline's unread divider from the room detail", () => {
    const state = setRoomDetail(initialState, {
      room: row.room,
      membership: row.membership,
      displayName: "general",
      sidebarDisplayName: "general",
      memberCount: 3,
      pinsCount: 0,
      directMemberIds: [],
      memberPreviewIds: [],
      users: [],
      unread: { firstUnreadMessageId: 12, count: 5 },
    });

    expect(state.timelines[ROOM]).toMatchObject({ unreadFromId: 12, unreadCount: 5 });
  });
});

describe("setMe appearance ordering", () => {
  it("applies delayed profile and other preferences while preserving newer appearance", () => {
    const held = {
      ...meFixture,
      preferences: {
        ...meFixture.preferences,
        settingsRevision: 20,
        theme: "dark",
        textSize: "large",
        appearancePreferences: { version: 1, palette: "forest" },
      },
    } satisfies typeof meFixture;

    const delayed = {
      ...meFixture,
      user: { ...meFixture.user, name: "Grace", updatedAt: "2026-10-10T12:00:00.000000Z" },
      emailAddress: "grace@example.com",
      presenceSetting: "invisible",
      preferences: {
        ...meFixture.preferences,
        settingsRevision: 10,
        timeZone: "UTC",
        voiceMode: "voice_activity",
        tourCompleted: false,
      },
    } satisfies typeof meFixture;

    const next = setMe({ ...initialState, me: held }, delayed);
    expect(next.me).toEqual({
      ...delayed,
      presenceSetting: held.presenceSetting,
      preferences: {
        ...delayed.preferences,
        settingsRevision: 20,
        theme: "dark",
        textSize: "large",
        appearancePreferences: { version: 1, palette: "forest" },
      },
    });
    expect(next.users[held.user.id]?.name).toBe("Grace");
  });
});

describe("sidebar rows over a loaded room detail", () => {
  const GROUP = 31;

  function loadedGroup(): State {
    return setRoomDetail(initialState, {
      ...roomDetailFixture(GROUP),
      directMemberIds: [3, 4],
      groupCapable: true,
    });
  }

  function withRow(state: State, groupCapable?: boolean): State {
    const row = sidebarRowFixture(GROUP, "Grace", "direct", [3]);

    return loadSidebar(
      state,
      sidebarFixture([groupCapable === undefined ? row : { ...row, groupCapable }]),
      0,
    );
  }

  it("clears groupCapable when the group shrinks to a pair and the row omits it", () => {
    const detail = withRow(loadedGroup()).rooms[GROUP]?.detail;

    expect(detail?.directMemberIds).toEqual([3]);
    expect(detail !== null && detail !== undefined && "groupCapable" in detail).toBe(false);
  });

  it("keeps groupCapable for an unnamed two-person group whose row carries it", () => {
    expect(withRow(loadedGroup(), true).rooms[GROUP]?.detail).toMatchObject({
      directMemberIds: [3],
      groupCapable: true,
    });
  });
});
