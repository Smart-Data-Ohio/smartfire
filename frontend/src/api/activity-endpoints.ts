/**
 * The S3 activity inbox's endpoints: a page of the inbox, the unread badge, a state change and
 * `open`. Each types the reply as its generated DTO (see endpoints.ts).
 */
import { Effect } from "effect";
import type { ActivityAction } from "../gen/ActivityAction.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ActivityItemChanged } from "../gen/ActivityItemChanged.ts";
import type { ActivityList } from "../gen/ActivityList.ts";
import type { ActivityState } from "../gen/ActivityState.ts";
import type { ActivityTab } from "../gen/ActivityTab.ts";
import type { ActivityUnreadCount } from "../gen/ActivityUnreadCount.ts";
import { call, get, wire } from "./call.ts";

/** A successful item mutation: the change, with the authorized item. */
export type ActivityItemMutation = ActivityItemChanged & { readonly item: ActivityItem };

/**
 * `GET /activity?status=&type=&before=`: up to 100 items in one state and tab, newest
 * `updatedAt` first. `before` is the previous page's `nextCursor`.
 */
export const activityList = Effect.fn("api.activityList")(function* (
  status: ActivityState,
  tab: ActivityTab,
  before: string | null,
) {
  const query = before === null ? { status, type: tab } : { status, type: tab, before };

  return yield* call(get("/activity", query), wire<ActivityList>());
});

/** `GET /activity/unread_count`: the badge, across every type. */
export const activityUnreadCount = Effect.fn("api.activityUnreadCount")(function* () {
  return yield* call(get("/activity/unread_count"), wire<ActivityUnreadCount>());
});

/**
 * `PATCH /activity/:id {action}`: mark read or unread, handled or not. The reply carries the
 * item and the unread count afterwards.
 */
export const updateActivityItem = Effect.fn("api.updateActivityItem")(function* (
  activityItemId: number,
  action: ActivityAction,
) {
  return yield* call(
    { method: "PATCH", path: `/activity/${activityItemId}`, body: { action } },
    wire<ActivityItemMutation>(),
  );
});

/** `POST /activity/:id/open`: marks it read (never handled) before the app goes to the source. */
export const openActivityItem = Effect.fn("api.openActivityItem")(function* (
  activityItemId: number,
) {
  return yield* call(
    { method: "POST", path: `/activity/${activityItemId}/open` },
    wire<ActivityItemMutation>(),
  );
});

/** `POST /activity/read`: marks every accessible unread activity item read. */
export const markAllActivityRead = Effect.fn("api.markAllActivityRead")(function* () {
  return yield* call({ method: "POST", path: "/activity/read" }, wire<ActivityUnreadCount>());
});
