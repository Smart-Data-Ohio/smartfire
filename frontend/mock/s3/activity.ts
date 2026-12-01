/**
 * The activity inbox: the list (by state and type tab, keyset-paged newest first), the unread
 * badge, state changes and "open". Other modules record items through `record` (a reminder went
 * out, a scheduled message was dropped, the ambient loop) and drop them with `removeWhere`; every
 * change is published on the viewer's `user` topic with the unread count.
 */
import type { ActivityAction } from "../../src/gen/ActivityAction.ts";
import type { ActivityEventType } from "../../src/gen/ActivityEventType.ts";
import type { ActivityItem } from "../../src/gen/ActivityItem.ts";
import type { ActivityItemChanged } from "../../src/gen/ActivityItemChanged.ts";
import type { ActivityList } from "../../src/gen/ActivityList.ts";
import type { ActivitySource } from "../../src/gen/ActivitySource.ts";
import type { ActivitySourceType } from "../../src/gen/ActivitySourceType.ts";
import type { ActivityState } from "../../src/gen/ActivityState.ts";
import type { ActivityTab } from "../../src/gen/ActivityTab.ts";
import type { ActivityUnreadCount } from "../../src/gen/ActivityUnreadCount.ts";
import { notFound, ok, validation } from "../http.ts";
import { type Json, stringField } from "../json.ts";
import type { ScheduledHooks } from "../s2/composer.ts";
import { firstId, type Route, route, type S2Context } from "../s2/context.ts";
import { canAccessThread, iso } from "../s2/model.ts";
import { inSidebar } from "../seed.ts";
import type { Outgoing } from "../sync.ts";
import type { Namer } from "./conversations.ts";
import { activityStateOf, beforeOf, keysetPage, oneOf, withActivityState } from "./model.ts";
import { droppedSource } from "./sources.ts";

/** At most this many items a page. */
export const ACTIVITY_PAGE_SIZE = 100;

const STATES: readonly ActivityState[] = ["unread", "read", "handled"];

const TABS: readonly ActivityTab[] = [
  "all",
  "mentions",
  "threads",
  "events",
  "agents",
  "github",
  "huddles",
  "reminders",
  "security",
];

/** `ActivityItem::query_accessible`: the types each tab holds ("all" holds every type). */
export const TAB_TYPES: Readonly<
  Record<Exclude<ActivityTab, "all">, readonly ActivityEventType[]>
> = {
  mentions: ["mention", "reply", "keyword_alert"],
  threads: ["thread_activity", "work_update", "work_assignment", "work_sla"],
  events: ["event_invitation", "event_update", "event_cancelled", "event_reminder"],
  agents: ["agent_approval_request", "agent_budget_exceeded"],
  github: ["pr_review_request"],
  huddles: ["huddle_started", "huddle_missed"],
  reminders: ["message_reminder"],
  security: ["new_sign_in", "two_factor_lockout"],
};

const ACTIONS: readonly ActivityAction[] = ["read", "unread", "handled", "unhandled"];

/** Source types whose unread badge counts follow room/category mute (`unmuted_activity_sql`). */
const MUTED_ROOM_SOURCE_TYPES = new Set<ActivitySourceType>([
  "message",
  "saved_item",
  "work_thread_event",
  "board_sla_nudge",
  "huddle_grant",
  "event",
]);

/** An item to record: what happened, what it's about, and when. */
export interface ActivityDraft {
  readonly eventType: ActivityEventType;
  readonly source: ActivitySource;
  /** When it was recorded (ms); now by default. */
  readonly at?: number;
}

/** The activity module. */
export interface Activity {
  readonly routes: readonly Route[];
  /**
   * Records an item and publishes it. An item for the same source already in the inbox (one per
   * source) is re-armed instead (`refresh_unread`): unread again, moved to the top, with the new
   * type and details.
   */
  record(draft: ActivityDraft): ActivityItem;
  /** Deletes every item `matches` picks (their source went), publishing each removal. */
  removeWhere(matches: (item: ActivityItem) => boolean): void;
  /**
   * Updates the source of every item `matches` picks (an approval was decided), publishing each;
   * unlike `record`, the item keeps its state and place.
   */
  updateSourceWhere(
    matches: (item: ActivityItem) => boolean,
    change: (source: ActivitySource) => ActivitySource,
  ): void;
  /** The viewer's unread items across every type. */
  unreadCount(): number;
  /** Marks matching reachable unread items read and publishes one `activity.read` event. */
  markWhereRead(matches: (item: ActivityItem) => boolean): void;
}

/** Whether `tab` shows items of `type`. */
export function inTab(tab: ActivityTab, type: ActivityEventType): boolean {
  return tab === "all" || TAB_TYPES[tab].includes(type);
}

/** The item after `action`, stamped `now`; the same object when nothing changes. */
export function applyAction(item: ActivityItem, action: ActivityAction, now: string): ActivityItem {
  let readAt = item.readAt;
  let handledAt = item.handledAt;

  switch (action) {
    case "read":
      readAt ??= now;
      break;
    case "unread":
      readAt = null;
      handledAt = null;
      break;
    case "handled":
      readAt ??= now;
      handledAt ??= now;
      break;
    case "unhandled":
      // Keeps `readAt` as it is: an unread item stays unread.
      handledAt = null;
      break;
  }

  if (readAt === item.readAt && handledAt === item.handledAt) return item;

  // Every state change bumps the sort key (`save_state`): the item moves to the top of its list.
  return withActivityState({ ...item, readAt, handledAt, updatedAt: now });
}

/** The action a body asks for (`{action}`); 422 for anything else. */
function actionOf(body: Json | undefined): ActivityAction {
  const action = ACTIONS.find((candidate) => candidate === stringField(body, "action"));

  if (action === undefined) {
    throw validation("action", "Action must be read, unread, handled or unhandled");
  }

  return action;
}

/** Creates the activity module. */
export function createActivity(
  ctx: S2Context,
  isRoomMuted: (roomId: number) => boolean = () => false,
): Activity {
  const items = () => ctx.world().activity;

  const reachable = (item: ActivityItem): boolean => {
    if (item.source.threadId === null || item.source.sourceType === "scheduled_message") {
      return true;
    }

    const thread = ctx.world().threads.get(item.source.threadId);

    return thread !== undefined && canAccessThread(ctx.world(), thread);
  };

  const unreadCount = () => {
    let count = 0;

    for (const item of items().values()) {
      const roomId = item.source.roomId;

      const suppressedByRoomMute =
        roomId !== null &&
        MUTED_ROOM_SOURCE_TYPES.has(item.source.sourceType) &&
        isRoomMuted(roomId);

      if (reachable(item) && activityStateOf(item) === "unread" && !suppressedByRoomMute) {
        count++;
      }
    }

    return count;
  };

  const unreadSnapshot = (): ActivityUnreadCount => ({
    unreadCount: unreadCount(),
    unreadRevision: ctx.world().activityRevision,
    evaluatedAt: new Date(ctx.now()).toISOString().replace("Z", "000000Z"),
  });

  const itemOr404 = (id: number): ActivityItem => {
    const item = items().get(id);

    if (item === undefined || !reachable(item)) throw notFound("Activity item not found");

    return item;
  };

  const publish = (item: ActivityItem) => {
    if (!reachable(item)) return;
    const data: ActivityItemChanged = { item, ...unreadSnapshot() };

    ctx.publish([{ topic: "user", type: "activity.item", data }]);
  };

  const keyOf = (item: ActivityItem) => ({ at: item.updatedAt, id: item.id });

  const list = (query: URLSearchParams): ActivityList => {
    const status = oneOf(query.get("status"), STATES, "unread");
    const tab = oneOf(query.get("type"), TABS, "all");

    const matching = [...items().values()].filter(
      (item) => reachable(item) && item.state === status && inTab(tab, item.eventType),
    );

    const page = keysetPage(matching, keyOf, beforeOf(query), ACTIVITY_PAGE_SIZE);

    const creators = page.rows.flatMap((item) => {
      const creatorId = item.source.creatorId;

      return creatorId === null ? [] : [creatorId];
    });

    return {
      items: [...page.rows],
      users: ctx.usersFor(creators),
      ...unreadSnapshot(),
      nextCursor: page.nextCursor,
    };
  };

  const change = (id: number, action: ActivityAction): ActivityItemChanged => {
    const current = itemOr404(id);
    const next = applyAction(current, action, iso(ctx.now()));

    if (next !== current) {
      items().set(id, next);
      ctx.world().activityRevision++;
      publish(next);
    }

    return { item: next, ...unreadSnapshot() };
  };

  const record = (draft: ActivityDraft): ActivityItem => {
    const world = ctx.world();
    const at = iso(draft.at ?? ctx.now());

    const existing = [...items().values()].find(
      (item) =>
        item.source.sourceType === draft.source.sourceType &&
        item.source.sourceId === draft.source.sourceId,
    );

    const item: ActivityItem =
      existing === undefined
        ? {
            id: world.nextActivityId++,
            eventType: draft.eventType,
            state: "unread",
            readAt: null,
            handledAt: null,
            createdAt: at,
            updatedAt: at,
            source: draft.source,
          }
        : {
            ...existing,
            eventType: draft.eventType,
            state: "unread",
            readAt: null,
            handledAt: null,
            updatedAt: at,
            source: draft.source,
          };

    items().set(item.id, item);
    world.activityRevision++;
    publish(item);

    return item;
  };

  const removeWhere = (matches: (item: ActivityItem) => boolean) => {
    for (const item of [...items().values()]) {
      if (!matches(item)) continue;

      items().delete(item.id);
      ctx.world().activityRevision++;
      ctx.publish([
        {
          topic: "user",
          type: "activity.removed",
          data: { id: item.id, ...unreadSnapshot() },
        },
      ]);
    }
  };

  const updateSourceWhere = (
    matches: (item: ActivityItem) => boolean,
    change: (source: ActivitySource) => ActivitySource,
  ) => {
    for (const item of [...items().values()]) {
      if (!matches(item)) continue;

      const next = { ...item, source: change(item.source) };

      items().set(item.id, next);
      publish(next);
    }
  };

  const markAllRead = (): ActivityUnreadCount => {
    const readAt = iso(ctx.now());
    const affectedRooms = new Set<number>();
    let changed = false;

    for (const item of [...items().values()]) {
      if (!reachable(item) || activityStateOf(item) !== "unread") continue;

      const next = applyAction(item, "read", readAt);

      if (next !== item) {
        items().set(item.id, next);
        changed = true;

        if (item.source.sourceType === "message" && item.source.roomId !== null) {
          affectedRooms.add(item.source.roomId);
        }
      }
    }

    if (changed) {
      ctx.world().activityRevision++;
    }

    const readRevision = ctx.world().activityRevision;

    const events: Outgoing[] = [
      {
        topic: "user",
        type: "activity.read",
        data: { itemIds: null, readAt, readRevision, ...unreadSnapshot() },
      },
    ];

    const remainingMentionsByRoom = new Map<number, number>();

    for (const item of items().values()) {
      if (
        reachable(item) &&
        activityStateOf(item) === "unread" &&
        item.source.sourceType === "message" &&
        item.eventType === "mention" &&
        item.source.roomId !== null
      ) {
        remainingMentionsByRoom.set(
          item.source.roomId,
          (remainingMentionsByRoom.get(item.source.roomId) ?? 0) + 1,
        );
      }
    }

    for (const record of ctx.world().rooms.values()) {
      const expected = remainingMentionsByRoom.get(record.room.id) ?? 0;
      const reconciled = record.mentionCount !== expected;

      if (reconciled) {
        record.mentionCount = expected;
      }

      if ((reconciled || affectedRooms.has(record.room.id)) && inSidebar(record)) {
        events.push({
          topic: "user",
          type: "sidebar.row.upserted",
          data: ctx.sidebarRow(record),
        });
      }
    }

    ctx.publish(events);

    return unreadSnapshot();
  };

  const markWhereRead = (matches: (item: ActivityItem) => boolean) => {
    const readAt = iso(ctx.now());
    const itemIds: number[] = [];

    for (const item of [...items().values()]) {
      if (!reachable(item) || activityStateOf(item) !== "unread" || !matches(item)) continue;

      const next = applyAction(item, "read", readAt);

      if (next !== item) {
        items().set(item.id, next);
        itemIds.push(item.id);
      }
    }

    if (itemIds.length > 0) {
      ctx.world().activityRevision++;
      const readRevision = ctx.world().activityRevision;

      ctx.publish([
        {
          topic: "user",
          type: "activity.read",
          data: { itemIds, readAt, readRevision, ...unreadSnapshot() },
        },
      ]);
    }
  };

  return {
    routes: [
      route("GET", /^\/activity$/, (request) => ok(list(request.query))),
      route("GET", /^\/activity\/unread_count$/, () => ok(unreadSnapshot())),
      route("POST", /^\/activity\/read$/, () => ok(markAllRead())),
      route("PATCH", /^\/activity\/(\d+)$/, (request) => {
        const id = firstId(request);

        itemOr404(id);

        return ok(change(id, actionOf(request.body)));
      }),
      route("POST", /^\/activity\/(\d+)\/open$/, (request) => ok(change(firstId(request), "read"))),
    ],
    record,
    removeWhere,
    updateSourceWhere,
    unreadCount,
    markWhereRead,
  };
}

/** The composer's scheduled-message hooks that keep the inbox in step: drops recorded, cancels cleared. */
export function scheduledInboxHooks(names: Namer, activity: Activity): ScheduledHooks {
  return {
    dropped: (message) =>
      activity.record({
        eventType: "scheduled_message_dropped",
        source: droppedSource(names, message),
      }),
    cancelled: (id) =>
      activity.removeWhere(
        (item) => item.source.sourceType === "scheduled_message" && item.source.sourceId === id,
      ),
  };
}
