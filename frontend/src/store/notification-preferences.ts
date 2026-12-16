import type { Involvement } from "../gen/Involvement.ts";
import type { NotificationLevel } from "../gen/NotificationLevel.ts";
import type { NotificationSettings } from "../gen/NotificationSettings.ts";
import type { SidebarRow } from "./model.ts";
import type { SidebarState } from "./state.ts";
import { placementOf, sharedLayout } from "./workspace-layout.ts";

export const NOTIFICATION_LEVELS = [
  { value: "everything", label: "All messages" },
  { value: "mentions", label: "Only mentions" },
  { value: "nothing", label: "No notifications" },
] as const satisfies readonly { readonly value: NotificationLevel; readonly label: string }[];

/** Placement facts that decide whether a room inherits a personal or shared category mute. */
export interface RoomMuteContext {
  readonly favorited: boolean;
  readonly roomCategoryId: number | null;
  readonly workspaceCategoryId: number | null;
}

export type InheritedCategoryMute =
  | { readonly kind: "room"; readonly categoryId: number }
  | { readonly kind: "workspace"; readonly categoryId: number };

function muteActive(until: string | null | undefined, now: number): boolean {
  return until === null || (until !== undefined && Date.parse(until) > now);
}

export function roomDirectlyMuted(
  preferences: NotificationSettings | undefined,
  roomId: number,
  now: number,
): boolean {
  return muteActive(preferences?.roomMuteUntil[String(roomId)], now);
}

export function roomCategoryMuted(
  preferences: NotificationSettings | undefined,
  categoryId: number,
  now: number,
): boolean {
  return muteActive(preferences?.roomCategoryMuteUntil[String(categoryId)], now);
}

export function workspaceCategoryMuted(
  preferences: NotificationSettings | undefined,
  categoryId: number,
  now: number,
): boolean {
  return muteActive(preferences?.workspaceCategoryMuteUntil[String(categoryId)], now);
}

/**
 * The active category mute a room inherits, matching sidebar section precedence:
 * favourites never inherit a category mute; a personal category wins over a shared category.
 */
export function inheritedCategoryMute(
  preferences: NotificationSettings | undefined,
  context: RoomMuteContext | undefined,
  now: number,
): InheritedCategoryMute | null {
  if (preferences === undefined || context === undefined || context.favorited) {
    return null;
  }

  if (context.roomCategoryId !== null) {
    return roomCategoryMuted(preferences, context.roomCategoryId, now)
      ? { kind: "room", categoryId: context.roomCategoryId }
      : null;
  }

  if (context.workspaceCategoryId !== null) {
    return workspaceCategoryMuted(preferences, context.workspaceCategoryId, now)
      ? { kind: "workspace", categoryId: context.workspaceCategoryId }
      : null;
  }

  return null;
}

/** Resolves a row's effective placement in `sidebar` (with pending overlays applied). */
export function roomMuteContextFor(sidebar: SidebarState, row: SidebarRow): RoomMuteContext {
  const patch = sidebar.overlay.memberships[row.room.id];

  const favoritePosition =
    patch?.favoritePosition !== undefined
      ? patch.favoritePosition
      : row.membership.favoritePosition;

  const rawRoomCategoryId =
    patch?.roomCategoryId !== undefined ? patch.roomCategoryId : row.membership.roomCategoryId;

  const categoryIds = new Set(sidebar.categories.map((category) => category.id));

  for (const [id, category] of Object.entries(sidebar.overlay.categories)) {
    if (category === null) {
      categoryIds.delete(Number(id));
    } else {
      categoryIds.add(category.id);
    }
  }

  const layout = sharedLayout(sidebar);
  const sharedIds = new Set(layout.categories.map((category) => category.id));

  const rawSharedId =
    row.room.kind === "direct"
      ? null
      : (placementOf(layout, row.room.id)?.workspaceCategoryId ?? null);

  return {
    favorited: favoritePosition !== null,
    roomCategoryId:
      rawRoomCategoryId !== null && categoryIds.has(rawRoomCategoryId) ? rawRoomCategoryId : null,
    workspaceCategoryId: rawSharedId !== null && sharedIds.has(rawSharedId) ? rawSharedId : null,
  };
}

export function roomMuted(
  preferences: NotificationSettings | undefined,
  roomId: number,
  now: number,
  context?: RoomMuteContext,
): boolean {
  return (
    roomDirectlyMuted(preferences, roomId, now) ||
    inheritedCategoryMute(preferences, context, now) !== null
  );
}

export function roomNotificationLevel(
  preferences: NotificationSettings | undefined,
  roomId: number,
  stored: Involvement,
): Involvement {
  const level = preferences?.roomNotificationLevels[String(roomId)];

  return level === null ? (preferences?.defaultNotificationLevel ?? stored) : (level ?? stored);
}

export function notificationRow(
  row: SidebarRow,
  preferences: NotificationSettings | undefined,
  now: number,
  context?: RoomMuteContext,
): SidebarRow {
  if (preferences === undefined) return row;
  const muted = roomMuted(preferences, row.room.id, now, context);
  const level = roomNotificationLevel(preferences, row.room.id, row.membership.involvement);

  return {
    ...row,
    membership: {
      ...row.membership,
      involvement: muted ? "muted" : level,
      unreadAt: muted ? null : row.membership.unreadAt,
    },
    mentionCount: muted ? 0 : row.mentionCount,
    notificationCount: muted ? 0 : row.notificationCount,
    threadNotificationCount: muted ? 0 : row.threadNotificationCount,
  };
}

function sameEntries<Value extends string | null>(
  left: Readonly<Record<string, Value>>,
  right: Readonly<Record<string, Value>>,
): boolean {
  const keys = Object.keys(left);

  return (
    keys.length === Object.keys(right).length &&
    keys.every((key) => Object.hasOwn(right, key) && left[key] === right[key])
  );
}

function sameList<Item>(
  left: readonly Item[],
  right: readonly Item[],
  same: (left: Item, right: Item) => boolean,
): boolean {
  return (
    left.length === right.length &&
    left.every((item, index) => {
      const other = right[index];

      return other !== undefined && same(item, other);
    })
  );
}

/** Whether two reads of the notification settings say the same thing. */
export function sameNotificationSettings(
  left: NotificationSettings,
  right: NotificationSettings,
): boolean {
  return (
    left.messageSound === right.messageSound &&
    left.messageSoundUrl === right.messageSoundUrl &&
    left.messageSoundVolume === right.messageSoundVolume &&
    left.messageChimeVolume === right.messageChimeVolume &&
    sameNotificationPolicy(left, right)
  );
}

export function sameNotificationPolicy(
  left: NotificationSettings,
  right: NotificationSettings,
): boolean {
  return (
    left.defaultNotificationLevel === right.defaultNotificationLevel &&
    left.dndEnabled === right.dndEnabled &&
    left.quietHoursEnabled === right.quietHoursEnabled &&
    left.quietHoursStart === right.quietHoursStart &&
    left.quietHoursEnd === right.quietHoursEnd &&
    left.meetingDndEnabled === right.meetingDndEnabled &&
    left.oooNotifyEnabled === right.oooNotifyEnabled &&
    sameEntries(left.roomNotificationLevels, right.roomNotificationLevels) &&
    sameEntries(left.roomMuteUntil, right.roomMuteUntil) &&
    sameEntries(left.roomCategoryMuteUntil, right.roomCategoryMuteUntil) &&
    sameEntries(left.workspaceCategoryMuteUntil, right.workspaceCategoryMuteUntil) &&
    sameList(left.keywordAlerts, right.keywordAlerts, (a, b) => a === b) &&
    sameList(
      left.allowedPeople,
      right.allowedPeople,
      (a, b) => a.userId === b.userId && a.name === b.name,
    ) &&
    sameList(
      left.inbox,
      right.inbox,
      (a, b) =>
        a.key === b.key &&
        a.label === b.label &&
        a.description === b.description &&
        a.enabled === b.enabled,
    )
  );
}
