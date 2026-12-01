import { describe, expect, it } from "vitest";
import { sidebarFixture, sidebarRowFixture } from "../api/testing.ts";
import { notificationPreferencesFixture } from "../test/notification-fixtures.ts";
import {
  inheritedCategoryMute,
  notificationRow,
  roomCategoryMuted,
  roomDirectlyMuted,
  roomMuteContextFor,
  roomMuted,
  roomNotificationLevel,
  workspaceCategoryMuted,
} from "./notification-preferences.ts";
import { organizedSidebar } from "./organize.ts";
import { initialState } from "./state.ts";

const now = Date.parse("2026-10-10T12:00:00Z");

const end = now + 15 * 60_000;

describe("room notification preferences", () => {
  it("inherits changes to the account default and keeps explicit and legacy room choices", () => {
    expect(roomNotificationLevel(notificationPreferencesFixture, 4, "everything")).toBe("mentions");
    expect(
      roomNotificationLevel(
        { ...notificationPreferencesFixture, defaultNotificationLevel: "nothing" },
        4,
        "everything",
      ),
    ).toBe("nothing");
    expect(roomNotificationLevel(notificationPreferencesFixture, 5, "everything")).toBe("nothing");
    expect(roomNotificationLevel(notificationPreferencesFixture, 6, "everything")).toBe(
      "everything",
    );
  });

  it("expires exactly at the deadline and keeps indefinite mutes", () => {
    expect(roomMuted(notificationPreferencesFixture, 4, end - 1)).toBe(true);
    expect(roomMuted(notificationPreferencesFixture, 4, end)).toBe(false);
    expect(roomMuted(notificationPreferencesFixture, 5, end)).toBe(true);
    expect(roomMuted(notificationPreferencesFixture, 6, now)).toBe(false);
  });

  it("suppresses every room badge without destroying the unread state it restores", () => {
    const row = {
      ...sidebarRowFixture(4, "general"),
      notificationCount: 8,
      mentionCount: 2,
      threadNotificationCount: 3,
    };

    expect(notificationRow(row, notificationPreferencesFixture, now)).toMatchObject({
      membership: { involvement: "muted", unreadAt: null },
      notificationCount: 0,
      mentionCount: 0,
      threadNotificationCount: 0,
    });
    expect(notificationRow(row, notificationPreferencesFixture, end)).toMatchObject({
      membership: { involvement: "mentions", unreadAt: row.membership.unreadAt },
      notificationCount: 8,
      mentionCount: 2,
      threadNotificationCount: 3,
    });
  });

  it("inherits personal and shared category mutes with favorite and personal precedence", () => {
    const prefs = {
      ...notificationPreferencesFixture,
      roomMuteUntil: { "14": null },
      roomCategoryMuteUntil: { "10": "2026-10-10T12:15:00Z" },
      workspaceCategoryMuteUntil: { "20": null },
    };

    expect(roomCategoryMuted(prefs, 10, end - 1)).toBe(true);
    expect(roomCategoryMuted(prefs, 10, end)).toBe(false);
    expect(workspaceCategoryMuted(prefs, 20, end)).toBe(true);

    // Personal category mute applies and expires on schedule.
    expect(
      inheritedCategoryMute(
        prefs,
        { favorited: false, roomCategoryId: 10, workspaceCategoryId: null },
        end - 1,
      ),
    ).toEqual({ kind: "room", categoryId: 10 });
    expect(
      roomMuted(prefs, 11, end - 1, {
        favorited: false,
        roomCategoryId: 10,
        workspaceCategoryId: null,
      }),
    ).toBe(true);
    expect(
      roomMuted(prefs, 11, end, {
        favorited: false,
        roomCategoryId: 10,
        workspaceCategoryId: null,
      }),
    ).toBe(false);

    // Personal category overrides shared category even when the personal category is unmuted.
    expect(
      inheritedCategoryMute(
        prefs,
        { favorited: false, roomCategoryId: 99, workspaceCategoryId: 20 },
        now,
      ),
    ).toBeNull();
    expect(
      roomMuted(prefs, 12, now, { favorited: false, roomCategoryId: 99, workspaceCategoryId: 20 }),
    ).toBe(false);

    // Without a personal category, shared category mute applies unless favorited.
    expect(
      inheritedCategoryMute(
        prefs,
        { favorited: false, roomCategoryId: null, workspaceCategoryId: 20 },
        now,
      ),
    ).toEqual({ kind: "workspace", categoryId: 20 });
    expect(
      inheritedCategoryMute(
        prefs,
        { favorited: true, roomCategoryId: null, workspaceCategoryId: 20 },
        now,
      ),
    ).toBeNull();
    expect(
      roomMuted(prefs, 13, now, { favorited: true, roomCategoryId: 10, workspaceCategoryId: 20 }),
    ).toBe(false);

    // Independent room mute stays active even when favorited or when category is unmuted.
    expect(roomDirectlyMuted(prefs, 14, now)).toBe(true);
    expect(
      roomMuted(prefs, 14, now, {
        favorited: true,
        roomCategoryId: null,
        workspaceCategoryId: null,
      }),
    ).toBe(true);
  });

  it("applies category mutes in organizedSidebar and skips direct rooms for shared categories", () => {
    const sharedRoom = {
      ...sidebarRowFixture(11, "design"),
      notificationCount: 3,
      mentionCount: 1,
      threadNotificationCount: 1,
    };

    const directRoom = {
      ...sidebarRowFixture(12, "maya", "direct"),
      notificationCount: 2,
    };

    const favRoom = {
      ...sidebarRowFixture(13, "starred"),
      membership: { ...sidebarRowFixture(13, "starred").membership, favoritePosition: 0 },
      notificationCount: 4,
    };

    const base = sidebarFixture([sharedRoom, directRoom, favRoom]);

    const sidebar = {
      ...initialState.sidebar,
      status: "ready" as const,
      order: base.rows.map((r) => r.room.id),
      rows: Object.fromEntries(base.rows.map((r) => [r.room.id, r])),
      categories: [],
      workspaceLayout: {
        categories: [{ id: 20, name: "Engineering", position: 0 }],
        rooms: [
          { roomId: 11, workspaceCategoryId: 20, position: 0 },
          { roomId: 12, workspaceCategoryId: 20, position: 1 },
          { roomId: 13, workspaceCategoryId: 20, position: 2 },
        ],
      },
      notificationPreferences: {
        ...notificationPreferencesFixture,
        roomMuteUntil: {},
        roomCategoryMuteUntil: {},
        workspaceCategoryMuteUntil: { "20": null },
      },
      notificationClock: now,
    };

    expect(roomMuteContextFor(sidebar, directRoom)).toEqual({
      favorited: false,
      roomCategoryId: null,
      workspaceCategoryId: null,
    });

    const view = organizedSidebar(sidebar);

    expect(view.rows[11]?.membership.involvement).toBe("muted");
    expect(view.rows[11]?.notificationCount).toBe(0);
    expect(view.rows[12]?.membership.involvement).not.toBe("muted");
    expect(view.rows[12]?.notificationCount).toBe(2);
    expect(view.rows[13]?.membership.involvement).not.toBe("muted");
    expect(view.rows[13]?.notificationCount).toBe(4);
  });
});
