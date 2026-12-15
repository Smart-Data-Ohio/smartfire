import { describe, expect, it } from "vitest";
import type { Involvement } from "../../gen/Involvement.ts";
import type { RoomKind, SidebarRow } from "../../store/model.ts";
import { initialState, type SidebarState } from "../../store/state.ts";
import {
  notificationLabel,
  peekingRows,
  rowPillCount,
  rowState,
  rowUnread,
  sectionStatus,
  sectionsForDestination,
  sectionUnread,
  sidebarSections,
  sidebarTotals,
} from "./sections.ts";

interface RowOptions {
  readonly kind?: RoomKind;
  readonly favorite?: number;
  readonly category?: number;
  readonly updatedAt?: string;
  readonly unread?: number;
  readonly mentions?: number;
  readonly muted?: boolean;
  readonly involvement?: Involvement;
  /** The server's `notificationCount`; by default what its policy gives for the options. */
  readonly notifications?: number;
}

/** `crates/api/src/dto.rs` `notification_count` for a row with no thread or inbox-only pings. */
function policyCount(involvement: Involvement, unread: number, mentions: number): number {
  switch (involvement) {
    case "everything":
      return unread;
    case "mentions":
    case "muted":
      return mentions;
    default:
      return 0;
  }
}

function row(id: number, name: string, options: RowOptions = {}): SidebarRow {
  const unread = options.unread ?? 0;
  const mentions = options.mentions ?? 0;

  // A DM notifies for everything by default, a channel for mentions (the server's defaults).
  const involvement: Involvement =
    options.involvement ??
    (options.muted === true ? "muted" : options.kind === "direct" ? "everything" : "mentions");

  return {
    revision: 0,
    evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    room: {
      id,
      kind: options.kind ?? "open",
      name,
      iconName: null,
      creatorId: 1,
      createdAt: "2026-10-01T00:00:00.000Z",
      updatedAt: options.updatedAt ?? "2026-10-01T00:00:00.000Z",
      topic: null,
      voiceBitrate: null,
      voiceUserLimit: null,
    },
    membership: {
      id: id * 10,
      roomId: id,
      userId: 1,
      involvement,
      unreadAt: unread > 0 ? "2026-10-05T00:00:00.000Z" : null,
      lastReadMessageId: null,
      roomCategoryId: options.category ?? null,
      favoritePosition: options.favorite ?? null,
      stageRole: null,
    },
    displayName: name,
    sidebarDisplayName: name,
    directMemberIds: [],
    unreadCount: unread,
    mentionCount: mentions,
    notificationCount: options.notifications ?? policyCount(involvement, unread, mentions),
    threadNotificationCount: 0,
  };
}

function sidebarOf(rows: readonly SidebarRow[]): SidebarState {
  return {
    ...initialState.sidebar,
    status: "ready",
    order: rows.map((entry) => entry.room.id),
    rows: Object.fromEntries(rows.map((entry) => [entry.room.id, entry])),
    categories: [{ id: 7, name: "Projects", collapsed: false, position: 0 }],
  };
}

describe("sidebarSections", () => {
  it("partitions rows like the classic sidebar", () => {
    const sections = sidebarSections(
      sidebarOf([
        row(1, "alpha"),
        row(2, "beta", { favorite: 2 }),
        row(3, "gamma", { favorite: 1 }),
        row(4, "launch", { category: 7 }),
        row(5, "lounge", { kind: "voice" }),
        row(6, "Ada", { kind: "direct", updatedAt: "2026-10-02T00:00:00.000Z" }),
        row(8, "Grace", { kind: "direct", updatedAt: "2026-10-04T00:00:00.000Z" }),
        row(9, "orphan", { category: 99 }),
      ]),
    );

    expect(
      sections.map((section) => [section.key, section.rows.map((entry) => entry.room.id)]),
    ).toEqual([
      ["favorites", [3, 2]],
      ["category-7", [4]],
      ["channels", [1, 9]],
      ["voice", [5]],
      ["direct", [8, 6]],
    ]);
  });

  it("gives boards their own section after Channels, and leaves boards placed by you or starred", () => {
    const sections = sidebarSections(
      sidebarOf([
        row(1, "alpha"),
        row(2, "roadmap", { kind: "board" }),
        row(3, "lounge", { kind: "voice" }),
        row(4, "ideas", { kind: "board" }),
        row(5, "bugs", { kind: "board", favorite: 0 }),
        row(6, "launch-board", { kind: "board", category: 7 }),
      ]),
    );

    expect(
      sections.map((section) => [section.key, section.title, section.rows.map((r) => r.room.id)]),
    ).toEqual([
      ["favorites", "Favourites", [5]],
      ["category-7", "Projects", [6]],
      ["channels", "Channels", [1]],
      ["boards", "Boards", [2, 4]],
      ["voice", "Voice", [3]],
      ["direct", "Direct messages", []],
    ]);
  });

  it("keeps every category, Channels and Direct messages even when empty", () => {
    expect(sidebarSections(sidebarOf([])).map((section) => section.key)).toEqual([
      "category-7",
      "channels",
      "direct",
    ]);
  });

  it("leaves invisible rooms out", () => {
    const hidden = row(2, "hidden");

    const sections = sidebarSections(
      sidebarOf([
        row(1, "alpha"),
        { ...hidden, membership: { ...hidden.membership, involvement: "invisible" } },
      ]),
    );

    expect(
      sections.find((section) => section.key === "channels")?.rows.map((entry) => entry.room.id),
    ).toEqual([1]);
  });

  it("draws pending organising changes over the server's rows", () => {
    const base = sidebarOf([row(1, "alpha"), row(2, "beta", { favorite: 0 })]);

    const sections = sidebarSections({
      ...base,
      overlay: {
        memberships: { 1: { roomCategoryId: -1 }, 2: { favoritePosition: null } },
        categories: { [-1]: { id: -1, name: "Drafts", collapsed: false, position: 1 }, 7: null },
      },
    });

    expect(
      sections.map((section) => [section.key, section.rows.map((entry) => entry.room.id)]),
    ).toEqual([
      ["category--1", [1]],
      ["channels", [2]],
      ["direct", []],
    ]);
  });

  it("places direct messages in personal categories sorted by display name and returns uncategorized ones to Direct messages", () => {
    const noteToSelf: SidebarRow = {
      ...row(14, "Riel St. Amand", { kind: "direct", category: 7 }),
      noteToSelf: true,
    };

    const sections = sidebarSections(
      sidebarOf([
        row(10, "Zara Park", { kind: "direct", category: 7, unread: 2 }),
        row(11, "ops", { kind: "open", category: 7 }),
        row(12, "Alice Chen", { kind: "direct", category: 7 }),
        row(13, "Jonah, Priya", { kind: "direct", category: 7 }),
        noteToSelf,
        row(15, "Bob Lee", { kind: "direct", updatedAt: "2026-10-05T00:00:00.000Z" }),
      ]),
    );

    const projects = sections.find((section) => section.key === "category-7");

    expect(projects?.rows.map((entry) => entry.sidebarDisplayName)).toEqual([
      "Alice Chen",
      "Jonah, Priya",
      "ops",
      "Riel St. Amand",
      "Zara Park",
    ]);
    expect(sectionUnread(projects?.rows ?? [])).toEqual({ unread: true, count: 2 });
    expect(
      sections.find((section) => section.key === "direct")?.rows.map((entry) => entry.room.id),
    ).toEqual([15]);
  });

  it("filters sections for the DMs destination without dropping categorized or favourited DMs", () => {
    const state: SidebarState = {
      ...sidebarOf([
        row(1, "general", { favorite: 0 }),
        row(2, "Maya", { kind: "direct", favorite: 1 }),
        row(3, "launch-channel", { category: 7 }),
        row(4, "Ember", { kind: "direct", category: 7 }),
        row(5, "ops-only", { category: 8 }),
        row(6, "roadmap", { kind: "board" }),
        row(7, "Bob", { kind: "direct" }),
      ]),
      categories: [
        { id: 7, name: "Projects", collapsed: false, position: 0 },
        { id: 8, name: "Ops", collapsed: false, position: 1 },
      ],
    };

    const all = sidebarSections(state);

    expect(sectionsForDestination(all, "home")).toBe(all);
    expect(
      sectionsForDestination(all, "dms").map((section) => [
        section.key,
        section.rows.map((entry) => entry.room.id),
      ]),
    ).toEqual([
      ["favorites", [2]],
      ["category-7", [4]],
      ["direct", [7]],
    ]);

    // When no DM is starred or categorized, only Direct messages stays (even when empty).
    const noDms = sidebarSections(sidebarOf([row(1, "general", { favorite: 0 })]));

    expect(
      sectionsForDestination(noDms, "dms").map((section) => [section.key, section.rows]),
    ).toEqual([["direct", []]]);
  });
});

describe("sidebarSections with the shared layout", () => {
  const product = { id: 30, name: "Product", position: 1 };
  const support = { id: 31, name: "Support", position: 0 };
  const empty = { id: 32, name: "Later", position: 2 };

  const shared = (rows: readonly SidebarRow[], overlay = false): SidebarState => {
    const base = sidebarOf(rows);

    const layout = {
      categories: [product, support, empty],
      rooms: [
        { roomId: 1, workspaceCategoryId: null, position: 1 },
        { roomId: 2, workspaceCategoryId: null, position: 0 },
        { roomId: 3, workspaceCategoryId: null, position: null },
        { roomId: 4, workspaceCategoryId: 30, position: 1 },
        { roomId: 5, workspaceCategoryId: 30, position: 0 },
        { roomId: 6, workspaceCategoryId: 31, position: 0 },
        { roomId: 7, workspaceCategoryId: 30, position: 2 },
        { roomId: 8, workspaceCategoryId: 31, position: 1 },
        { roomId: 9, workspaceCategoryId: null, position: 0 },
        { roomId: 10, workspaceCategoryId: 30, position: 3 },
        { roomId: 11, workspaceCategoryId: null, position: 0 },
      ],
    };

    return overlay
      ? {
          ...base,
          workspaceOverlay: {
            ...layout,
            rooms: layout.rooms.map((place) =>
              place.roomId === 1 ? { ...place, workspaceCategoryId: 31, position: 2 } : place,
            ),
          },
        }
      : { ...base, workspaceLayout: layout };
  };

  const rows = [
    row(1, "alpha"),
    row(2, "beta"),
    row(3, "gamma"),
    row(4, "design"),
    // Personal organisation wins: a favourite and a channel in the viewer's own category.
    row(5, "launch", { favorite: 0 }),
    row(6, "help", { category: 7 }),
    row(7, "stage", { kind: "stage" }),
    row(8, "Ada", { kind: "direct" }),
    row(9, "lounge", { kind: "voice" }),
    row(10, "roadmap", { kind: "board" }),
    row(11, "ideas", { kind: "board" }),
  ];

  const layoutOf = (sections: ReturnType<typeof sidebarSections>) =>
    sections.map((section) => [section.key, section.rows.map((entry) => entry.room.id)]);

  it("puts favourites and personal categories first, then the shared hierarchy for the rest", () => {
    expect(layoutOf(sidebarSections(shared(rows)))).toEqual([
      ["favorites", [5]],
      ["category-7", [6]],
      // Support (position 0) before Product; Support's room 6 is in a personal category and a
      // direct message never takes a shared place, so it has nothing left to show.
      // A board the administrators put in a shared category stays there; the rest get Boards.
      ["shared-30", [4, 7, 10]],
      ["channels", [2, 1, 3]],
      ["boards", [11]],
      ["voice", [9]],
      ["direct", [8]],
    ]);
  });

  it("shows administrators every shared category, empty ones included, in order", () => {
    expect(sidebarSections(shared(rows), { admin: true }).map((section) => section.key)).toEqual([
      "favorites",
      "category-7",
      "shared-31",
      "shared-30",
      "shared-32",
      "channels",
      "boards",
      "voice",
      "direct",
    ]);
  });

  it("draws a pending shared change over the layout", () => {
    const sections = sidebarSections(shared(rows, true), { admin: true });

    expect(
      sections.find((section) => section.key === "shared-31")?.rows.map((entry) => entry.room.id),
    ).toEqual([1]);
    expect(
      sections.find((section) => section.key === "channels")?.rows.map((entry) => entry.room.id),
    ).toEqual([2, 3]);
  });

  it("names the shared category a section shows", () => {
    const section = sidebarSections(shared(rows)).find((candidate) => candidate.kind === "shared");

    expect(section?.title).toBe("Product");
    expect(section?.sharedCategory).toEqual(product);
    expect(section?.category).toBeNull();
  });
});

describe("sidebarTotals", () => {
  it("counts unread rooms, and notifications as each row's policy count", () => {
    const totals = sidebarTotals(
      sidebarOf([
        row(1, "alpha", { unread: 3, mentions: 1 }),
        row(2, "Ada", { kind: "direct", unread: 2 }),
        // Muted: unread only because of the mention, which counts like any other.
        row(3, "noise", { unread: 9, mentions: 4, muted: true }),
        row(4, "hush", { muted: true }),
        row(5, "Bo", { kind: "direct", unread: 6, mentions: 1, muted: true }),
        // A thread ping in a read room still counts (the server's count, not the unread roots).
        row(6, "ops", { involvement: "everything", notifications: 1 }),
      ]),
    );

    // "ops" reads as unread too: its ping bolds it, so the rail's dot agrees with the row.
    expect(totals).toEqual({
      unreadRooms: 5,
      mentions: 1 + 2 + 4 + 1 + 1,
      directMentions: 2 + 1,
    });
  });

  it("counts each sidebar state once, however many selectors ask", () => {
    const sidebar = sidebarOf([row(1, "alpha", { unread: 3, mentions: 1 })]);
    const first = sidebarTotals(sidebar);

    expect(sidebarTotals(sidebar)).toBe(first);

    const changed = { ...sidebar, rows: { ...sidebar.rows } };

    expect(sidebarTotals(changed)).not.toBe(first);
    expect(sidebarTotals(changed)).toEqual(first);
  });
});

describe("sidebarTotals through pending changes", () => {
  it("stops counting a room at once when it is being hidden, muted or set to nothing", () => {
    const base = sidebarOf([
      row(1, "alpha", { unread: 3, mentions: 1 }),
      row(2, "Ada", { kind: "direct", unread: 2 }),
      row(3, "beta", { unread: 1, mentions: 2 }),
    ]);

    const pending: SidebarState = {
      ...base,
      overlay: {
        memberships: {
          1: { involvement: "invisible" },
          2: { involvement: "muted", unreadAt: null },
        },
        categories: {},
      },
    };

    const quiet: SidebarState = {
      ...base,
      overlay: { memberships: { 3: { involvement: "nothing" } }, categories: {} },
    };

    expect(sidebarTotals(base)).toEqual({ unreadRooms: 3, mentions: 5, directMentions: 2 });
    expect(sidebarTotals(pending)).toEqual({ unreadRooms: 1, mentions: 2, directMentions: 0 });
    expect(sidebarTotals(quiet).mentions).toBe(3);
  });
});

describe("rows", () => {
  it("read a muted room as unread once mentioned, and count its mentions", () => {
    const mentioned = row(3, "noise", { unread: 9, mentions: 4, muted: true });
    const quiet = row(4, "hush", { muted: true });

    expect(rowPillCount(mentioned)).toBe(4);
    expect(rowState(mentioned, false)).toBe("unread");
    expect(rowState(quiet, false)).toBe("muted");
    expect(rowState(mentioned, true)).toBe("selected");
    expect(rowState(row(1, "alpha"), false)).toBeNull();
  });
});

describe("rowUnread", () => {
  it("bolds a row with a ping even when its root timeline is read", () => {
    // A thread @mention: the membership stays read, but classic would have notified.
    const pinged = row(4, "alerts", { involvement: "everything", notifications: 1 });
    // A muted room's thread mention counts and bolds too, as classic still pushes it.
    const mutedPing = row(5, "noise", { muted: true, mentions: 1 });

    expect(rowUnread(pinged)).toBe(true);
    expect(rowState(pinged, false)).toBe("unread");
    expect(rowPillCount(mutedPing)).toBe(1);
    expect(rowState(mutedPing, false)).toBe("unread");
    expect(sectionUnread([pinged])).toEqual({ unread: true, count: 1 });
    expect(sidebarTotals(sidebarOf([pinged, mutedPing]))).toEqual({
      unreadRooms: 2,
      mentions: 2,
      directMentions: 0,
    });
    // "nothing" never notifies, so a stale server count neither bolds nor counts.
    expect(rowUnread(row(6, "quiet", { involvement: "nothing", notifications: 2 }))).toBe(false);
    expect(rowUnread(row(1, "general"))).toBe(false);
  });
});

describe("peekingRows", () => {
  it("keeps a folded section's pinged rows on show, even with the room timeline read", () => {
    const pinged = row(4, "alerts", { involvement: "everything", notifications: 1 });
    const unreadRoom = row(5, "design", { unread: 2 });
    const selected = row(6, "general");
    const quiet = row(7, "random");

    expect(
      peekingRows([pinged, unreadRoom, selected, quiet], 6).map((entry) => entry.room.id),
    ).toEqual([4, 5, 6]);
  });
});

describe("the red pill: what would have notified you", () => {
  it("leaves plain unread activity in a channel to the bold name, with no count", () => {
    const busy = row(1, "general", { unread: 12 });

    expect(rowState(busy, false)).toBe("unread");
    expect(rowPillCount(busy)).toBe(0);
    expect(rowPillCount(row(2, "private", { kind: "closed", unread: 3 }))).toBe(0);
  });

  it("is the server's notification count: mentions, replies, thread pings", () => {
    expect(rowPillCount(row(1, "general", { unread: 12, mentions: 2 }))).toBe(2);
    // A reply and a thread mention the mention count leaves out.
    expect(rowPillCount(row(1, "general", { unread: 12, mentions: 1, notifications: 3 }))).toBe(3);
  });

  it("counts every unread message where every message notifies (a DM, an everything room)", () => {
    expect(rowPillCount(row(2, "Ada", { kind: "direct", unread: 3 }))).toBe(3);
    expect(rowPillCount(row(4, "alerts", { unread: 5, involvement: "everything" }))).toBe(5);
    // A thread @mention in a read "everything" room still counts.
    expect(rowPillCount(row(4, "alerts", { involvement: "everything", notifications: 1 }))).toBe(1);
  });

  it("follows the policy for a DM set to mentions, and counts nothing for nothing", () => {
    expect(
      rowPillCount(row(2, "Ada", { kind: "direct", unread: 3, involvement: "mentions" })),
    ).toBe(0);
    // Overlaid involvement wins at once over a count the server made for the old one.
    expect(rowPillCount(row(5, "quiet", { involvement: "nothing", notifications: 4 }))).toBe(0);
    expect(rowPillCount(row(5, "noise", { muted: true, mentions: 1, notifications: 6 }))).toBe(1);
  });
});

describe("a folded section's summary", () => {
  it("marks plain unread without a count, and totals the notifications inside", () => {
    expect(sectionUnread([row(1, "general", { unread: 12 }), row(2, "design")])).toEqual({
      unread: true,
      count: 0,
    });
    expect(
      sectionUnread([
        row(1, "general", { unread: 12, mentions: 1 }),
        row(2, "Ada", { kind: "direct", unread: 2 }),
      ]),
    ).toEqual({ unread: true, count: 3 });
    expect(sectionUnread([row(1, "general"), row(2, "design")])).toEqual({
      unread: false,
      count: 0,
    });
  });
});

describe("notificationLabel", () => {
  it("names the red count for screen readers", () => {
    expect(notificationLabel(1)).toBe("1 notification");
    expect(notificationLabel(4)).toBe("4 notifications");
  });
});

describe("sectionStatus", () => {
  it("says what a folded category hides, or nothing when it is all read", () => {
    expect(sectionStatus({ unread: false, count: 0 })).toBeNull();
    expect(sectionStatus({ unread: true, count: 0 })).toBe("Unread");
    expect(sectionStatus({ unread: true, count: 2 })).toBe("Unread, 2 notifications");
    expect(sectionStatus({ unread: false, count: 1 })).toBe("1 notification");
  });
});
