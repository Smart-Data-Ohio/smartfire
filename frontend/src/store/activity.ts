/**
 * The activity inbox in the store: every item seen, one keyset-paged list per tab and state, and
 * the unread badge. Pure reducers and selectors; `store.ts` wraps the reducers in `mutations`.
 *
 * An item that changes state moves between the lists at once (handled leaves Unread and joins
 * Handled, if that list's loaded window reaches its place). The unread count projects changes
 * against a server snapshot until confirmations establish which adjustments the next count covers.
 *
 * Server copies (pages, replies, `activity.item`) replace a held item only when their `updatedAt`
 * is newer than the newest server copy seen, so a late reply or page can't undo a newer event.
 * An optimistic change shows at once and counts until a server snapshot confirms it; it settles to the
 * server's reply, or back to the copy it started from, only while it is still what's shown.
 */

import type { ActivityAction } from "../gen/ActivityAction.ts";
import type { ActivityEventType } from "../gen/ActivityEventType.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { ActivityItemsRead } from "../gen/ActivityItemsRead.ts";
import type { ActivityList } from "../gen/ActivityList.ts";
import type { ActivityState } from "../gen/ActivityState.ts";
import type { ActivityTab } from "../gen/ActivityTab.ts";
import type { ActivityUnreadCount } from "../gen/ActivityUnreadCount.ts";
import { isRemovedThread } from "./conversations.ts";
import { type IgnoreSet, isIgnored } from "./ignores.ts";
import { mergeUserList } from "./ordering.ts";
import {
  type Cursor,
  eachPaged,
  emptyPagedList,
  type IdOrder,
  type PagedList,
  pagedCurrent,
  pagedFailed,
  pagedLanded,
  pagedLoading,
  pagedLoadingMore,
  pagedOutdated,
  pagedPlaced,
  pagedStale,
  pagedWithout,
} from "./paged-list.ts";
import { compareSnapshots } from "./snapshot-order.ts";
import type { State } from "./state.ts";

/** What `PATCH /activity/:id` does: "unhandled" clears handled and keeps it read. */
export type { ActivityAction };

interface PendingUnread {
  readonly itemId: number;
  readonly unread: boolean;
  readonly delta: number;
  readonly revision: number | null;
  readonly beforeRevision: number | undefined;
  readonly version: string | undefined;
  readonly removed: boolean;
  /** A snapshot at this revision or later includes the change. */
  readonly coveredAtRevision: number | null;
  /** The latest authoritative row, including confirmations at an unchanged timestamp. */
  readonly serverItem: { readonly item: ActivityItem; readonly revision: number } | null;
  /** A request can finish before the shared count covers its confirmed adjustment. */
  readonly settled: boolean;
  readonly before: ActivityItem;
  readonly optimistic: ActivityItem;
}

interface PendingAllRead {
  readonly token: number;
  readonly revision: number | null;
  readonly coveredAtRevision: number | null;
  readonly settled: boolean;
  readonly before: Readonly<Record<number, ActivityItem>>;
  readonly beforeRevisions: Readonly<Record<number, number | undefined>>;
  readonly optimistic: Readonly<Record<number, ActivityItem>>;
  readonly cursors: Readonly<Record<string, Cursor | null>>;
  readonly cursorRevisions: Readonly<Record<string, number | undefined>>;
  readonly cursorPageSeq: Readonly<Record<string, number>>;
}

function observedItem(
  change: PendingUnread,
  item: ActivityItem,
  revision: number,
): PendingUnread["serverItem"] {
  const held = change.serverItem;

  return held === null ||
    newerThan(item.updatedAt, held.item.updatedAt) ||
    (!newerThan(held.item.updatedAt, item.updatedAt) && revision > held.revision)
    ? { item, revision }
    : held;
}

interface ReadWatermark {
  readonly revision: number;
  readonly readAt: string;
}

export interface ActivitySlice {
  /** Every item any list or event brought, by id. */
  readonly items: Readonly<Record<number, ActivityItem>>;
  /** By `activityListKey(tab, status)`. */
  readonly lists: Readonly<Record<string, PagedList>>;
  /** The newest page revision landed for each list window (`activityListKey(tab, status)`). */
  readonly listRevisions: Readonly<Record<string, number>>;
  /** Monotonic per-list page counter incremented on every landed page (even at the same revision). */
  readonly listPageSeq: Readonly<Record<string, number>>;
  /** The badge: unread items across every type; `null` until first known. */
  readonly unreadCount: number | null;
  /** The `updatedAt` of the newest server copy of each item (optimistic copies don't count). */
  readonly versions: Readonly<Record<number, string>>;
  /** The newest server revision observed per item (breaks same-millisecond ties). */
  readonly itemRevisions: Readonly<Record<number, number>>;
  /** Committed inbox-wide read watermark so older pages/events cannot restore cleared unreads. */
  readonly allReadWatermark: ReadWatermark | null;
  /** Committed per-item read watermarks from room/thread reads (including unloaded items). */
  readonly readItemWatermarks: Readonly<Record<number, ReadWatermark>>;
  /** Newest server revision at which each user was unignored (guards stale bulk-read watermarks). */
  readonly unignoredRevisions: Readonly<Record<number, number>>;
  /** The server count used as the base for adjustments not yet absorbed by a snapshot. */
  readonly serverUnread: ActivityUnreadCount | null;
  /** The newest snapshot waiting for confirmations to resolve its pending overlap. */
  readonly deferredUnread: ActivityUnreadCount | null;
  /** Local fence for replies started before a reconnect, deadline or new server epoch. */
  readonly generation: number;
  /** The generation the held count belongs to; an older one is only a display fallback. */
  readonly serverUnreadGeneration: number;
  /** How each change on its way moves the badge, by its token. */
  readonly pendingUnread: Readonly<Record<number, PendingUnread>>;
  /** An in-flight bulk "mark all as read" until a snapshot covers it. */
  readonly pendingAllRead: PendingAllRead | null;
}

export const emptyActivity: ActivitySlice = {
  items: {},
  lists: {},
  listRevisions: {},
  listPageSeq: {},
  unreadCount: null,
  versions: {},
  itemRevisions: {},
  allReadWatermark: null,
  readItemWatermarks: {},
  unignoredRevisions: {},
  serverUnread: null,
  deferredUnread: null,
  generation: 0,
  serverUnreadGeneration: 0,
  pendingUnread: {},
  pendingAllRead: null,
};

/** Whether `incoming` is a later server copy than the `held` version. */
function newerThan(incoming: string, held: string | undefined): boolean {
  if (held === undefined) {
    return true;
  }

  const a = Date.parse(incoming);
  const b = Date.parse(held);

  return Number.isNaN(a) || Number.isNaN(b) ? incoming > held : a > b;
}

/** Converts a server nanosecond `evaluatedAt` timestamp to standard millisecond RFC 3339. */
function normalizeServerIso(timestamp: string): string {
  const parsed = Date.parse(timestamp);

  return Number.isNaN(parsed) ? timestamp : new Date(parsed).toISOString();
}

function maxWatermark(
  held: ReadWatermark | null | undefined,
  incoming: ReadWatermark,
): ReadWatermark {
  if (held === null || held === undefined) {
    return incoming;
  }

  if (incoming.revision !== held.revision) {
    return incoming.revision > held.revision ? incoming : held;
  }

  return newerThan(incoming.readAt, held.readAt) ? incoming : held;
}

function watermarkCovers(
  watermark: ReadWatermark | null | undefined,
  item: ActivityItem,
  incomingRevision: number | null,
): watermark is ReadWatermark {
  if (watermark === null || watermark === undefined) {
    return false;
  }

  if (incomingRevision !== null) {
    return incomingRevision <= watermark.revision;
  }

  return !newerThan(item.updatedAt, watermark.readAt);
}

interface ReconciledItem {
  readonly item: ActivityItem;
  readonly revision: number | null;
}

/**
 * Whether an inbox-wide bulk read at `readRevision` covers `item`. The server leaves ignored-author
 * items untouched, so a bulk read must skip currently ignored authors as well as any bulk read
 * committed before an author was unignored.
 */
function eligibleForAllReadAt(state: State, item: ActivityItem, readRevision: number): boolean {
  if (activityIsIgnored(state, item)) {
    return false;
  }

  const creatorId = item.source.creatorId;

  if (creatorId === null) {
    return true;
  }

  const entry = state.ignores.people[creatorId];

  if (entry !== undefined && !entry.ignored && readRevision < entry.revision) {
    return false;
  }

  const unignoredRev = state.activity.unignoredRevisions[creatorId];

  if (unignoredRev !== undefined && readRevision < unignoredRev) {
    return false;
  }

  if (
    item.source.ignored === true &&
    state.ignores.snapshot !== null &&
    readRevision < state.ignores.snapshot
  ) {
    return false;
  }

  return true;
}

/** Whether unread windows may still hold ignored-author saved reminders after a bulk clear. */
function mayHaveIgnoredReminders(state: State): boolean {
  return (
    Object.values(state.ignores.people).some((entry) => entry.ignored) ||
    Object.values(state.activity.items).some(
      (item) => item.state === "unread" && activityIsIgnored(state, item),
    )
  );
}

/** Reconciles an incoming unread server copy against newer committed read watermarks. */
function reconcileWithReadWatermarks(
  state: State,
  item: ActivityItem,
  incomingRevision: number | null,
): ReconciledItem {
  const activity = state.activity;

  if (item.state !== "unread") {
    return { item, revision: incomingRevision };
  }

  let covering: ReadWatermark | null = null;

  if (
    activity.allReadWatermark !== null &&
    eligibleForAllReadAt(state, item, activity.allReadWatermark.revision) &&
    watermarkCovers(activity.allReadWatermark, item, incomingRevision)
  ) {
    covering = activity.allReadWatermark;
  }

  const itemWatermark = activity.readItemWatermarks[item.id];

  if (watermarkCovers(itemWatermark, item, incomingRevision)) {
    covering = maxWatermark(covering, itemWatermark);
  }

  if (covering === null) {
    return { item, revision: incomingRevision };
  }

  const nextUpdatedAt = newerThan(covering.readAt, item.updatedAt)
    ? covering.readAt
    : item.updatedAt;

  return {
    item: {
      ...item,
      state: "read",
      readAt: item.readAt ?? covering.readAt,
      handledAt: null,
      updatedAt: nextUpdatedAt,
    },
    revision: covering.revision,
  };
}

/** Whether an incoming server copy is newer than the held copy, breaking same-ms ties by revision. */
function newerServerCopy(
  incomingUpdatedAt: string,
  incomingRevision: number | null,
  heldUpdatedAt: string | undefined,
  heldRevision: number | undefined,
): boolean {
  if (heldUpdatedAt === undefined) {
    return true;
  }

  if (newerThan(incomingUpdatedAt, heldUpdatedAt)) {
    return true;
  }

  if (newerThan(heldUpdatedAt, incomingUpdatedAt)) {
    return false;
  }

  if (incomingRevision !== null && heldRevision !== undefined) {
    return incomingRevision > heldRevision;
  }

  return false;
}

/** The badge: the server's count moved by every change on its way. */
function shownCount(
  server: number | null,
  pending: ActivitySlice["pendingUnread"],
  pendingAllRead: PendingAllRead | null,
): number | null {
  if (server === null) {
    return null;
  }

  if (pendingAllRead !== null && pendingAllRead.coveredAtRevision === null) {
    return 0;
  }

  return Math.max(
    0,
    Object.values(pending).reduce((total, change) => total + change.delta, server),
  );
}

function absorbedAllRead(
  pendingAllRead: PendingAllRead | null,
  revision: number | null,
): PendingAllRead | null {
  if (pendingAllRead === null) {
    return null;
  }

  const covered =
    revision !== null &&
    pendingAllRead.coveredAtRevision !== null &&
    pendingAllRead.coveredAtRevision <= revision;

  return covered && pendingAllRead.settled ? null : pendingAllRead;
}

/** Drops adjustments a count already covers, retaining active requests for row settlement. */
function absorbedUnread(
  pending: ActivitySlice["pendingUnread"],
  revision: number | null,
): ActivitySlice["pendingUnread"] {
  return Object.fromEntries(
    Object.entries(pending).flatMap(([token, change]) => {
      const covered =
        change.delta === 0 ||
        (revision !== null &&
          change.coveredAtRevision !== null &&
          change.coveredAtRevision <= revision);

      return !covered
        ? [[token, change]]
        : change.settled
          ? []
          : [[token, { ...change, delta: 0 }]];
    }),
  );
}

function compareCounts(incoming: ActivityUnreadCount, held: ActivityUnreadCount): number {
  return compareSnapshots(
    { revision: incoming.unreadRevision, evaluatedAt: incoming.evaluatedAt },
    { revision: held.unreadRevision, evaluatedAt: held.evaluatedAt },
  );
}

/** A response cannot confirm changes from before the newest count evaluation. */
function acceptedCount(
  activity: ActivitySlice,
  unread: ActivityUnreadCount | null,
): ActivityUnreadCount | null {
  if (unread === null) return null;

  const held =
    activity.serverUnreadGeneration === activity.generation ? activity.serverUnread : null;

  return [held, activity.deferredUnread].some(
    (count) => count !== null && compareCounts(unread, count) < 0,
  )
    ? null
    : unread;
}

/** Installs the newest snapshot only when it covers every outstanding badge adjustment. */
function withCounts(
  activity: ActivitySlice,
  unread: ActivityUnreadCount | null,
  pendingUnread: ActivitySlice["pendingUnread"] = activity.pendingUnread,
  requestSequence?: number,
  pendingAllRead: PendingAllRead | null = activity.pendingAllRead,
): ActivitySlice {
  unread = acceptedCount(activity, unread);
  const held = activity.serverUnread;
  let snapshot = activity.serverUnreadGeneration === activity.generation ? held : null;
  const projected = absorbedUnread(pendingUnread, snapshot?.unreadRevision ?? null);
  const projectedAllRead = absorbedAllRead(pendingAllRead, snapshot?.unreadRevision ?? null);

  for (const candidate of [activity.deferredUnread, unread]) {
    if (
      candidate !== null &&
      (snapshot === null ||
        compareCounts(candidate, snapshot) > 0 ||
        (compareCounts(candidate, snapshot) === 0 &&
          (candidate === activity.deferredUnread || requestSequence !== undefined)))
    ) {
      snapshot = {
        unreadCount: candidate.unreadCount,
        unreadRevision: candidate.unreadRevision,
        evaluatedAt: candidate.evaluatedAt,
      };
    }
  }

  const waitingForAllRead =
    projectedAllRead !== null &&
    (projectedAllRead.coveredAtRevision === null ||
      snapshot === null ||
      snapshot.unreadRevision < projectedAllRead.coveredAtRevision);

  const waiting =
    waitingForAllRead ||
    Object.values(projected).some(
      (change) =>
        change.delta !== 0 &&
        (change.coveredAtRevision === null ||
          snapshot === null ||
          snapshot.unreadRevision < change.coveredAtRevision),
    );

  const serverUnread = waiting ? held : (snapshot ?? held);

  const serverUnreadGeneration =
    !waiting && snapshot !== null ? activity.generation : activity.serverUnreadGeneration;

  const remaining = waiting
    ? projected
    : absorbedUnread(projected, snapshot?.unreadRevision ?? null);

  const remainingAllRead = waiting
    ? projectedAllRead
    : absorbedAllRead(projectedAllRead, snapshot?.unreadRevision ?? null);

  return {
    ...activity,
    serverUnread,
    serverUnreadGeneration,
    deferredUnread: waiting && snapshot !== held ? snapshot : null,
    pendingUnread: remaining,
    pendingAllRead: remainingAllRead,
    unreadCount: shownCount(serverUnread?.unreadCount ?? null, remaining, remainingAllRead),
  };
}

/**
 * Reconciles pending item changes against authoritative rows and count snapshots.
 * Row baselines (`serverItem`) record `itemRevision` independently of count acceptance so an
 * unrelated newer count never drops a confirmed row, and a deferred count revision never inflates
 * an older write's row revision. Badge coverage (`coveredAtRevision`) uses `unread.unreadRevision`
 * only when the count snapshot itself is accepted.
 */
function confirmedUnread(
  activity: ActivitySlice,
  unread: ActivityUnreadCount | null,
  items: readonly ActivityItem[],
  removedId?: number,
  itemRevision?: number,
): ActivitySlice["pendingUnread"] {
  const held = activity.serverUnread;

  const countAccepted =
    unread !== null &&
    acceptedCount(activity, unread) !== null &&
    !(
      held !== null &&
      activity.serverUnreadGeneration === activity.generation &&
      (compareCounts(unread, held) < 0 ||
        (compareCounts(unread, held) === 0 && unread.unreadCount !== held.unreadCount))
    );

  const rowRevision = itemRevision ?? (countAccepted ? unread.unreadRevision : null);

  if (!countAccepted && (rowRevision === null || items.length === 0)) {
    return activity.pendingUnread;
  }

  const newestTokens = new Map<number, number>();

  for (const [token, change] of Object.entries(activity.pendingUnread)) {
    newestTokens.set(change.itemId, Math.max(newestTokens.get(change.itemId) ?? -1, Number(token)));
  }

  return Object.fromEntries(
    Object.entries(activity.pendingUnread).map(([token, change]) => {
      const countCovered =
        countAccepted && (change.revision === null || unread.unreadRevision >= change.revision);

      const removed = countCovered && change.itemId === removedId;

      const item =
        rowRevision !== null
          ? items.find((candidate) => {
              const version = activity.versions[candidate.id];
              const heldRev = activity.itemRevisions[candidate.id];

              const newerOrEqualByTime =
                (change.version === undefined || !newerThan(change.version, candidate.updatedAt)) &&
                (version === undefined || !newerThan(version, candidate.updatedAt));

              const notOlderByRevision =
                (change.beforeRevision === undefined || rowRevision >= change.beforeRevision) &&
                (heldRev === undefined || rowRevision >= heldRev);

              return candidate.id === change.itemId && newerOrEqualByTime && notOlderByRevision;
            })
          : undefined;

      const confirmed =
        countCovered && item !== undefined && (item.state === "unread") === change.unread;

      const serverItem =
        item === undefined || rowRevision === null
          ? change.serverItem
          : observedItem(change, item, rowRevision);

      // A later state can undo the confirmed change before the displayed base absorbs it.
      // Earlier transitions on the same item keep their deltas so the newest step composes them.
      const changedAfterConfirmation =
        countAccepted &&
        newestTokens.get(change.itemId) === Number(token) &&
        !removed &&
        !change.removed &&
        change.coveredAtRevision !== null &&
        serverItem !== null &&
        serverItem.revision > change.coveredAtRevision &&
        (activity.serverUnreadGeneration !== activity.generation ||
          held === null ||
          held.unreadRevision < change.coveredAtRevision);

      return [
        token,
        removed || confirmed || serverItem !== change.serverItem
          ? {
              ...change,
              serverItem,
              delta: changedAfterConfirmation
                ? unreadDelta(change.before, serverItem.item)
                : change.delta,
              coveredAtRevision:
                countAccepted && (removed || confirmed)
                  ? Math.min(change.coveredAtRevision ?? Infinity, unread.unreadRevision)
                  : change.coveredAtRevision,
              removed: removed || change.removed,
            }
          : change,
      ];
    }),
  );
}

/** Fences old requests and abandons optimism; only a new boot resets server ordering. */
export function beginActivityGeneration(state: State, newEpoch = true): State {
  let activity = state.activity;

  for (const change of Object.values(activity.pendingUnread)) {
    if (!change.removed && activity.items[change.itemId] === change.optimistic) {
      const item = change.serverItem?.item ?? change.before;
      const revision = change.serverItem?.revision ?? change.beforeRevision ?? null;

      activity = settleShownItem(activity, item, revision);
    }
  }

  const pendingAllRead = activity.pendingAllRead;

  if (pendingAllRead !== null) {
    for (const [id, optimistic] of Object.entries(pendingAllRead.optimistic)) {
      const before = pendingAllRead.before[Number(id)];

      if (before !== undefined && activity.items[Number(id)] === optimistic) {
        activity = settleShownItem(
          activity,
          before,
          pendingAllRead.beforeRevisions[Number(id)] ?? null,
        );
      }
    }
  }

  // On the same server, the held candidate becomes authoritative once optimism is abandoned.
  if (!newEpoch) {
    activity = withCounts(activity, null, {}, undefined, null);
  }

  return withActivity(state, {
    ...activity,
    generation: activity.generation + 1,
    serverUnreadGeneration:
      !newEpoch && activity.serverUnreadGeneration === activity.generation
        ? activity.generation + 1
        : activity.serverUnreadGeneration,
    deferredUnread: null,
    versions: newEpoch ? {} : activity.versions,
    itemRevisions: newEpoch ? {} : activity.itemRevisions,
    listRevisions: newEpoch ? {} : activity.listRevisions,
    listPageSeq: newEpoch ? {} : activity.listPageSeq,
    allReadWatermark: newEpoch ? null : activity.allReadWatermark,
    readItemWatermarks: newEpoch ? {} : activity.readItemWatermarks,
    unignoredRevisions: newEpoch ? {} : activity.unignoredRevisions,
    pendingUnread: {},
    pendingAllRead: null,
    unreadCount: activity.serverUnread?.unreadCount ?? null,
    lists: eachPaged(activity.lists, (list) => ({
      ...pagedStale(list),
      status: list.status === "ready" ? "ready" : "idle",
      loadingMore: false,
      firstPageLoading: false,
      generation: list.generation + 1,
    })),
  });
}

/** The tabs in the inbox's order. */
export const ACTIVITY_TABS: readonly ActivityTab[] = [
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

/** The states, as the inbox's status filter offers them. */
export const ACTIVITY_STATUSES: readonly ActivityState[] = ["unread", "read", "handled"];

/**
 * The event types each tab holds (`ActivityItem::query_accessible`). `all` holds every type, and
 * is the only tab with `scheduled_message_dropped`.
 */
export const ACTIVITY_TAB_TYPES: Readonly<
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

/** The key of one tab's list in one state. */
export function activityListKey(tab: ActivityTab, status: ActivityState): string {
  return `${tab}:${status}`;
}

/** Whether `tab` shows items of `type`. */
export function inActivityTab(tab: ActivityTab, type: ActivityEventType): boolean {
  return tab === "all" || ACTIVITY_TAB_TYPES[tab].includes(type);
}

/** Which list a key names: one tab in one state. */
interface ActivityListName {
  readonly tab: ActivityTab;
  readonly status: ActivityState;
}

/** The tab and state a list key names; `null` for a key this module didn't make. */
function parseListKey(key: string): ActivityListName | null {
  const [rawTab, rawStatus] = key.split(":");
  const tab = ACTIVITY_TABS.find((candidate) => candidate === rawTab);
  const status = ACTIVITY_STATUSES.find((candidate) => candidate === rawStatus);

  return tab === undefined || status === undefined ? null : { tab, status };
}

/** The inbox's order: newest `updatedAt` first, then the higher id. */
function activityOrder(items: ActivitySlice["items"]): IdOrder {
  return (left, right) => {
    const a = items[left];
    const b = items[right];

    if (a === undefined || b === undefined) {
      return 0;
    }

    if (a.updatedAt !== b.updatedAt) {
      return a.updatedAt < b.updatedAt ? 1 : -1;
    }

    return right - left;
  };
}

/** One tab's list in one state, or an empty one never loaded. */
export function activityListOf(state: State, tab: ActivityTab, status: ActivityState): PagedList {
  return state.activity.lists[activityListKey(tab, status)] ?? emptyPagedList;
}

function withActivity(state: State, activity: ActivitySlice): State {
  return activity === state.activity ? state : { ...state, activity };
}

function updateList(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
  change: (list: PagedList) => PagedList,
): State {
  const key = activityListKey(tab, status);

  return withActivity(state, {
    ...state.activity,
    lists: { ...state.activity.lists, [key]: change(activityListOf(state, tab, status)) },
  });
}

/** A first page (`more: false`) or a next page is on its way. */
export function setActivityListLoading(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
  more: boolean,
): State {
  return updateList(state, tab, status, more ? pagedLoadingMore : pagedLoading);
}

export function setActivityListFailed(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
  error: string,
  generation: number,
  mode: "replace" | "more",
  activityGeneration = state.activity.generation,
): State {
  if (activityGeneration !== state.activity.generation) {
    return state;
  }

  return updateList(state, tab, status, (list) => pagedFailed(list, error, generation, mode));
}

/** The list generation a page belongs to. */
export interface ActivityLoadStart {
  readonly generation: number;
  readonly activityGeneration: number;
  readonly requestSequence?: number;
  /** The state's `removalCount` when the load started. */
  readonly removals: number;
}

/** What a load of `tab` in `status` started from; pass it back to `landActivityPage`. */
export function activityLoadStart(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
): ActivityLoadStart {
  return {
    generation: activityListOf(state, tab, status).generation,
    activityGeneration: state.activity.generation,
    removals: state.removalCount,
  };
}

/**
 * A page of one tab and state landed: its items join the store where newer than the copy held,
 * its people too, and the badge takes the page's count only if its revision is newer. A
 * page from a load the list has since restarted contributes only its count snapshot. Items from
 * a thread removed meanwhile stay out, and a list a removal made stale while the load was on its
 * way stays stale, so it loads again when next shown.
 */
export function landActivityPage(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
  listed: ActivityList,
  mode: "replace" | "more",
  start: ActivityLoadStart,
): State {
  if (start.activityGeneration !== state.activity.generation) {
    return state;
  }

  const page = {
    ...listed,
    items: listed.items.filter((item) => !isRemovedThread(state, item.source.threadId)),
  };

  // A thread removed while the page was on its way is a new invalidation; a page that only held
  // rows of threads removed before it was asked for is out of date, but reloading at once could
  // bring the same page again.
  const removedMeanwhile = state.removalCount > start.removals;
  const outdated = page.items.length < listed.items.length;

  const reconciledPage = page.items.map((item) =>
    reconcileWithReadWatermarks(state, item, page.unreadRevision),
  );

  const counted = withCounts(
    state.activity,
    page,
    confirmedUnread(
      state.activity,
      acceptedCount(state.activity, page),
      reconciledPage.map((entry) => entry.item),
      undefined,
      page.unreadRevision,
    ),
    start.requestSequence,
  );

  if (!pagedCurrent(activityListOf(state, tab, status), start.generation)) {
    return withActivity(state, counted);
  }

  const items = { ...state.activity.items };
  const versions = { ...state.activity.versions };
  const itemRevisions = { ...state.activity.itemRevisions };
  const changedItems: ActivityItem[] = [];
  let readItemWatermarks = state.activity.readItemWatermarks;

  for (const entry of reconciledPage) {
    const item = entry.item;

    if (
      newerServerCopy(item.updatedAt, entry.revision, versions[item.id], itemRevisions[item.id])
    ) {
      const previous = items[item.id];

      items[item.id] = item;
      versions[item.id] = item.updatedAt;

      const placementUnchanged =
        previous !== undefined &&
        previous.state === item.state &&
        previous.eventType === item.eventType &&
        previous.updatedAt === item.updatedAt;

      if (!placementUnchanged) {
        changedItems.push(item);
      }

      if (entry.revision !== null) {
        itemRevisions[item.id] = Math.max(itemRevisions[item.id] ?? -1, entry.revision);
      }

      if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
        const { [item.id]: _cleared, ...rest } = readItemWatermarks;

        readItemWatermarks = rest;
      }
    }
  }

  const key = activityListKey(tab, status);
  const existingList = activityListOf(state, tab, status);
  const heldListRev = state.activity.listRevisions[key];

  // Only a page strictly older than the bulk clear is superseded; a fresh page fetched at the
  // clear's own revision can still hold unread ignored-author reminders with a valid nextCursor.
  const staleByAllRead =
    status === "unread" &&
    state.activity.allReadWatermark !== null &&
    page.unreadRevision < state.activity.allReadWatermark.revision;

  const olderReplaceWindow =
    mode === "replace" && heldListRev !== undefined && page.unreadRevision < heldListRev;

  const pageIds = reconciledPage
    .filter((entry) => {
      const held = items[entry.item.id] ?? entry.item;

      return held.state === status && inActivityTab(tab, held.eventType);
    })
    .map((entry) => entry.item.id);

  let landedIds = pageIds;

  if (mode === "replace") {
    const seen = new Set(pageIds);
    const extras: number[] = [];

    if (olderReplaceWindow) {
      for (const id of existingList.ids) {
        const held = items[id];

        if (
          !seen.has(id) &&
          held !== undefined &&
          held.state === status &&
          inActivityTab(tab, held.eventType)
        ) {
          seen.add(id);
          extras.push(id);
        }
      }
    }

    for (const held of Object.values(items)) {
      const heldRev = itemRevisions[held.id];

      if (
        !seen.has(held.id) &&
        heldRev !== undefined &&
        heldRev > page.unreadRevision &&
        held.state === status &&
        inActivityTab(tab, held.eventType)
      ) {
        seen.add(held.id);
        extras.push(held.id);
      }
    }

    if (extras.length > 0) {
      landedIds = [...pageIds, ...extras].sort(activityOrder(items));
    }
  }

  const cursor: Cursor | null = olderReplaceWindow
    ? existingList.nextCursor
    : staleByAllRead
      ? null
      : page.nextCursor;

  const nextListRev = olderReplaceWindow
    ? heldListRev
    : staleByAllRead && state.activity.allReadWatermark !== null
      ? Math.max(page.unreadRevision, state.activity.allReadWatermark.revision)
      : Math.max(heldListRev ?? -1, page.unreadRevision);

  const landed = pagedLanded(existingList, landedIds, cursor, mode, start.generation);

  let nextLists: ActivitySlice["lists"] = {
    ...state.activity.lists,
    [key]: removedMeanwhile ? pagedStale(landed) : outdated ? pagedOutdated(landed) : landed,
  };

  // Reconcile items whose state/type changed on this page across all other loaded status lists.
  if (changedItems.length > 0) {
    const order = activityOrder(items);

    nextLists = eachPaged(nextLists, (list, listKey) => {
      if (listKey === key) {
        return list;
      }

      const parsed = parseListKey(listKey);

      if (parsed === null) {
        return list;
      }

      let updatedList = list;

      for (const changed of changedItems) {
        const belongs =
          changed.state === parsed.status && inActivityTab(parsed.tab, changed.eventType);

        updatedList = pagedPlaced(updatedList, changed.id, belongs, order);
      }

      return updatedList;
    });
  }

  return {
    ...state,
    users: mergeUserList(state.users, page.users),
    activity: {
      ...counted,
      items,
      versions,
      itemRevisions,
      listRevisions: { ...state.activity.listRevisions, [key]: nextListRev },
      listPageSeq: {
        ...state.activity.listPageSeq,
        [key]: (state.activity.listPageSeq[key] ?? 0) + 1,
      },
      readItemWatermarks,
      lists: nextLists,
    },
  };
}

/** `item` shown: stored, and moved into or out of every loaded list. */
function showItem(activity: ActivitySlice, item: ActivityItem): ActivitySlice {
  const items = { ...activity.items, [item.id]: item };
  const order = activityOrder(items);

  const lists = eachPaged(activity.lists, (list, key) => {
    const parsed = parseListKey(key);

    if (parsed === null) {
      return list;
    }

    const belongs = item.state === parsed.status && inActivityTab(parsed.tab, item.eventType);

    return pagedPlaced(list, item.id, belongs, order);
  });

  return { ...activity, items, lists };
}

/** A server copy: shown when newer than the newest server copy seen, else only recorded. */
function serverCopy(
  activity: ActivitySlice,
  item: ActivityItem,
  revision: number | null = null,
): ActivitySlice {
  if (
    !newerServerCopy(
      item.updatedAt,
      revision,
      activity.versions[item.id],
      activity.itemRevisions[item.id],
    )
  ) {
    return activity;
  }

  let readItemWatermarks = activity.readItemWatermarks;

  if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
    const { [item.id]: _cleared, ...rest } = readItemWatermarks;

    readItemWatermarks = rest;
  }

  const itemRevisions =
    revision === null
      ? activity.itemRevisions
      : {
          ...activity.itemRevisions,
          [item.id]: Math.max(activity.itemRevisions[item.id] ?? -1, revision),
        };

  return {
    ...showItem(activity, item),
    versions: { ...activity.versions, [item.id]: item.updatedAt },
    itemRevisions,
    readItemWatermarks,
  };
}

/** Settles a held optimistic row without lowering its recorded server timestamp. */
function settleShownItem(
  activity: ActivitySlice,
  item: ActivityItem,
  revision: number | null = null,
): ActivitySlice {
  const held = activity.versions[item.id];
  const version = held === undefined || newerThan(item.updatedAt, held) ? item.updatedAt : held;
  let readItemWatermarks = activity.readItemWatermarks;

  if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
    const { [item.id]: _cleared, ...rest } = readItemWatermarks;

    readItemWatermarks = rest;
  }

  const itemRevisions =
    revision === null
      ? activity.itemRevisions
      : {
          ...activity.itemRevisions,
          [item.id]: Math.max(activity.itemRevisions[item.id] ?? -1, revision),
        };

  return {
    ...showItem(activity, item),
    versions: { ...activity.versions, [item.id]: version },
    itemRevisions,
    readItemWatermarks,
  };
}

/**
 * An item as the server has it now (a reply or an `activity.item` event): shown unless an equal
 * or newer copy is already held. `unread` is the server's snapshot afterwards (`null` keeps
 * the badge); it lands even when the item doesn't.
 */
export function applyActivityItem(
  state: State,
  item: ActivityItem,
  unread: ActivityUnreadCount | null,
): State {
  const reconciled = reconcileWithReadWatermarks(state, item, unread?.unreadRevision ?? null);

  const next = withCounts(
    // A reply about a thread removed meanwhile (a change sent before) doesn't bring it back.
    isRemovedThread(state, reconciled.item.source.threadId)
      ? state.activity
      : serverCopy(state.activity, reconciled.item, reconciled.revision),
    unread,
    confirmedUnread(
      state.activity,
      unread,
      [reconciled.item],
      undefined,
      reconciled.revision ?? undefined,
    ),
  );

  return withActivity(state, next);
}

/** A change on its way, shown at once: `item` as it will be, moving the badge by `unreadDelta`. */
export function showActivityChange(
  state: State,
  item: ActivityItem,
  token: number,
  unreadDelta: number,
): State {
  const shown = showItem(state.activity, item);

  return withActivity(
    state,
    withCounts(shown, null, {
      ...state.activity.pendingUnread,
      [token]: {
        itemId: item.id,
        unread: item.state === "unread",
        delta: unreadDelta,
        revision:
          state.activity.serverUnreadGeneration === state.activity.generation
            ? (state.activity.serverUnread?.unreadRevision ?? null)
            : null,
        beforeRevision: state.activity.itemRevisions[item.id],
        removed: false,
        version: state.activity.versions[item.id],
        coveredAtRevision: null,
        serverItem: null,
        settled: false,
        before: state.activity.items[item.id] ?? item,
        optimistic: item,
      },
    }),
  );
}

/** How a change on its way ended. */
export interface ActivityChangeEnd {
  /** The generation the request started in. */
  readonly generation: number;
  /** The change's token. Its adjustment stays until a snapshot covers it. */
  readonly token: number;
  /** The copy it showed, if it showed one. */
  readonly optimistic: ActivityItem | null;
  /** The server's reply, or the copy it started from when the server refused. */
  readonly settled: ActivityItem | null;
  /** The server's count snapshot afterwards; `null` keeps it. */
  readonly unread: ActivityUnreadCount | null;
  readonly requestSequence?: number;
}

/**
 * A request ended: its badge adjustment stays until all adjustments have snapshot coverage.
 * `settled` replaces the optimistic copy while that's still shown. If an event replaced it
 * meanwhile, `settled` counts only as a server copy, so an older one changes nothing.
 */
export function endActivityChange(state: State, end: ActivityChangeEnd): State {
  if (end.generation !== state.activity.generation) {
    return state;
  }

  const unread = acceptedCount(state.activity, end.unread);

  const pending =
    end.settled !== null
      ? confirmedUnread(
          state.activity,
          unread,
          [end.settled],
          undefined,
          end.unread?.unreadRevision,
        )
      : state.activity.pendingUnread;

  const heldChange = pending[end.token];

  const change =
    heldChange !== undefined && end.unread !== null && end.settled !== null
      ? {
          ...heldChange,
          serverItem: observedItem(heldChange, end.settled, end.unread.unreadRevision),
        }
      : heldChange;

  const removed = change?.removed ?? false;
  const { [end.token]: _done, ...others } = pending;
  let pendingUnread = others;
  const coveredAtRevision = end.unread?.unreadRevision ?? change?.coveredAtRevision ?? null;

  if (change !== undefined && coveredAtRevision !== null && change.delta !== 0) {
    pendingUnread = {
      ...others,
      [end.token]: {
        ...change,
        settled: true,
        coveredAtRevision: Math.min(
          change.coveredAtRevision ?? coveredAtRevision,
          coveredAtRevision,
        ),
      },
    };
  }

  let activity: ActivitySlice = state.activity;
  const rawSettled = change?.serverItem?.item ?? end.settled;

  const rawSettledRevision =
    change?.serverItem?.revision ??
    end.unread?.unreadRevision ??
    (end.unread === null ? (change?.beforeRevision ?? null) : null);

  const reconciledSettled =
    rawSettled === null ? null : reconcileWithReadWatermarks(state, rawSettled, rawSettledRevision);

  if (
    reconciledSettled !== null &&
    !removed &&
    !isRemovedThread(state, reconciledSettled.item.source.threadId)
  ) {
    const settled = reconciledSettled.item;
    const settledRevision = reconciledSettled.revision;
    const id = settled.id;
    const stillShown = end.optimistic !== null && activity.items[id] === end.optimistic;

    if (stillShown) {
      activity = settleShownItem(activity, settled, settledRevision);
    } else {
      activity = serverCopy(activity, settled, settledRevision);
    }
  }

  return withActivity(state, withCounts(activity, unread, pendingUnread, end.requestSequence));
}

/** Whether any inbox item is unread (badge count or a loaded muted-room unread item). */
export function hasUnreadActivity(state: State): boolean {
  return (
    (state.activity.unreadCount ?? 0) > 0 ||
    Object.values(state.activity.items).some(
      (item) => item.state === "unread" && !activityIsIgnored(state, item),
    )
  );
}

/**
 * Whether bulk "Mark all as read" should be offered on the rail: stays enabled on a cold Inbox
 * cache (so unread items in muted rooms can be cleared without opening `/activity` first) until
 * an unfiltered unread fetch or a completed bulk read establishes nothing is unread.
 */
export function canMarkAllActivityRead(state: State): boolean {
  if (hasUnreadActivity(state)) {
    return true;
  }

  const activity = state.activity;

  if (activity.pendingAllRead !== null) {
    return false;
  }

  const allUnread = activity.lists[activityListKey("all", "unread")];

  const knownEmptyList =
    allUnread !== undefined &&
    allUnread.status === "ready" &&
    !allUnread.stale &&
    allUnread.ids.every((id) => {
      const item = activity.items[id];

      return item !== undefined && activityIsIgnored(state, item);
    }) &&
    allUnread.nextCursor === null;

  const knownClearedByAllRead =
    activity.allReadWatermark !== null &&
    activity.serverUnread !== null &&
    activity.serverUnreadGeneration === activity.generation &&
    activity.allReadWatermark.revision >= activity.serverUnread.unreadRevision;

  return !(knownEmptyList || knownClearedByAllRead);
}

/** Marks loaded `:read` lists stale so switching to Read loads newly read items from the server. */
function staleReadLists(lists: ActivitySlice["lists"]): ActivitySlice["lists"] {
  return eachPaged(lists, (list, key) => {
    const parsed = parseListKey(key);

    return parsed?.status === "read" && list.status === "ready" ? pagedStale(list) : list;
  });
}

interface WatermarkApplication {
  readonly activity: ActivitySlice;
  readonly updated: readonly ActivityItem[];
}

/**
 * Applies a committed bulk (`targetIds === null`) or targeted (`targetIds !== null`) read
 * watermark across every currently held eligible item and clears covered unread list cursors.
 */
function applyReadWatermarkToHeldItems(
  state: State,
  initialActivity: ActivitySlice,
  targetIds: ReadonlySet<number> | null,
  watermark: ReadWatermark,
): WatermarkApplication {
  let activity = initialActivity;
  const updated: ActivityItem[] = [];
  const pendingByItem = new Map<number, PendingUnread>();

  for (const change of Object.values(activity.pendingUnread)) {
    pendingByItem.set(change.itemId, change);
  }

  for (const item of Object.values(activity.items)) {
    if (targetIds !== null && !targetIds.has(item.id)) {
      continue;
    }

    const optimisticAllRead = activity.pendingAllRead?.optimistic[item.id] === item;
    const pendingChange = pendingByItem.get(item.id);
    const showingPending = pendingChange !== undefined && pendingChange.optimistic === item;

    const base = optimisticAllRead
      ? (activity.pendingAllRead?.before[item.id] ?? item)
      : showingPending
        ? (pendingChange.serverItem?.item ?? pendingChange.before)
        : item;

    if (targetIds === null && !eligibleForAllReadAt(state, base, watermark.revision)) {
      continue;
    }

    const targetedPendingUnread =
      targetIds !== null && showingPending && pendingChange.optimistic.state === "unread";

    if (base.state !== "unread" && !targetedPendingUnread) {
      continue;
    }

    const itemRev = activity.itemRevisions[item.id];

    if (itemRev !== undefined && itemRev > watermark.revision) {
      continue;
    }

    const version = activity.versions[item.id];

    if (
      itemRev === undefined &&
      !optimisticAllRead &&
      version !== undefined &&
      newerThan(version, watermark.readAt)
    ) {
      continue;
    }

    const nextUpdatedAt = newerThan(watermark.readAt, base.updatedAt)
      ? watermark.readAt
      : base.updatedAt;

    const nextItem: ActivityItem = {
      ...base,
      state: "read",
      readAt: targetedPendingUnread ? watermark.readAt : (base.readAt ?? watermark.readAt),
      handledAt: null,
      updatedAt: nextUpdatedAt,
    };

    updated.push(nextItem);

    const nextVersions = { ...activity.versions, [item.id]: nextUpdatedAt };

    const nextItemRevisions = {
      ...activity.itemRevisions,
      [item.id]: Math.max(itemRev ?? -1, watermark.revision),
    };

    // Preserve an optimistic "handled" row while recording the confirmed "read" baseline for
    // rollback; otherwise display the confirmed "read" item (including superseding an in-flight
    // "unread" when an explicit targeted read arrived at a higher revision).
    if (!showingPending || pendingChange.optimistic.state !== "handled") {
      activity = {
        ...showItem(activity, nextItem),
        versions: nextVersions,
        itemRevisions: nextItemRevisions,
      };
    } else {
      activity = {
        ...activity,
        versions: nextVersions,
        itemRevisions: nextItemRevisions,
      };
    }
  }

  if (targetIds === null) {
    const hasIgnored = mayHaveIgnoredReminders(state);

    activity = {
      ...activity,
      lists: eachPaged(activity.lists, (list, key) => {
        const parsed = parseListKey(key);
        const listRev = activity.listRevisions[key];

        if (parsed?.status !== "unread") {
          return list;
        }

        const keepsReminders = hasIgnored && (parsed.tab === "all" || parsed.tab === "reminders");

        if (keepsReminders) {
          return list.status === "ready" &&
            list.nextCursor !== null &&
            (listRev === undefined || listRev < watermark.revision)
            ? pagedStale(list)
            : list;
        }

        if (list.nextCursor !== null && (listRev === undefined || listRev <= watermark.revision)) {
          return { ...list, nextCursor: null };
        }

        return list;
      }),
    };
  }

  return { activity, updated };
}

/**
 * Bulk read from the server (`activity.read`): either every accessible unread item (`itemIds` is
 * `null`), or the specific message items cleared by a room or thread read.
 */
export function applyActivityRead(state: State, read: ActivityItemsRead): State {
  let activity = state.activity;
  const targetIds = read.itemIds === null ? null : new Set(read.itemIds);
  const watermark: ReadWatermark = { revision: read.readRevision, readAt: read.readAt };
  let missedLoaded = read.itemIds === null;

  if (read.itemIds === null) {
    activity = {
      ...activity,
      allReadWatermark: maxWatermark(activity.allReadWatermark, watermark),
    };
  } else if (read.itemIds.length > 0) {
    const readItemWatermarks = { ...activity.readItemWatermarks };

    for (const id of read.itemIds) {
      readItemWatermarks[id] = maxWatermark(readItemWatermarks[id], watermark);

      if (activity.items[id] === undefined) {
        missedLoaded = true;
      }
    }

    activity = { ...activity, readItemWatermarks };
  }

  const applied = applyReadWatermarkToHeldItems(state, activity, targetIds, watermark);

  activity = applied.activity;

  if (missedLoaded) {
    activity = { ...activity, lists: staleReadLists(activity.lists) };
  }

  const pendingUnread = confirmedUnread(
    state.activity,
    read,
    applied.updated,
    undefined,
    read.readRevision,
  );

  let pendingAllRead = activity.pendingAllRead;

  if (
    read.itemIds === null &&
    pendingAllRead !== null &&
    acceptedCount(state.activity, read) !== null &&
    (pendingAllRead.revision === null || read.unreadRevision >= pendingAllRead.revision)
  ) {
    pendingAllRead = {
      ...pendingAllRead,
      coveredAtRevision: Math.min(
        pendingAllRead.coveredAtRevision ?? Infinity,
        read.unreadRevision,
      ),
    };
  }

  return withActivity(state, withCounts(activity, read, pendingUnread, undefined, pendingAllRead));
}

/** Optimistically marks every loaded eligible unread activity item read and clears the badge. */
export function showActivityAllRead(state: State, token: number, now: string): State {
  let activity = state.activity;
  const before: Record<number, ActivityItem> = {};
  const beforeRevisions: Record<number, number | undefined> = {};
  const optimistic: Record<number, ActivityItem> = {};
  const cursors: Record<string, Cursor | null> = {};
  const cursorRevisions: Record<string, number | undefined> = {};
  const cursorPageSeq: Record<string, number> = {};
  const hasIgnored = mayHaveIgnoredReminders(state);

  for (const item of Object.values(activity.items)) {
    if (item.state !== "unread" || activityIsIgnored(state, item)) {
      continue;
    }

    const after = nextActivityItem(item, "read", now);

    if (after !== item) {
      before[item.id] = item;
      beforeRevisions[item.id] = activity.itemRevisions[item.id];
      optimistic[item.id] = after;
      activity = showItem(activity, after);
    }
  }

  const lists = eachPaged(activity.lists, (list, key) => {
    const parsed = parseListKey(key);

    if (parsed?.status === "unread") {
      cursors[key] = list.nextCursor;
      cursorRevisions[key] = activity.listRevisions[key];
      cursorPageSeq[key] = activity.listPageSeq[key] ?? 0;

      const keepsReminders = hasIgnored && (parsed.tab === "all" || parsed.tab === "reminders");

      return keepsReminders || list.nextCursor === null ? list : { ...list, nextCursor: null };
    }

    return list;
  });

  const pendingAllRead: PendingAllRead = {
    token,
    revision:
      activity.serverUnreadGeneration === activity.generation
        ? (activity.serverUnread?.unreadRevision ?? null)
        : null,
    coveredAtRevision: null,
    settled: false,
    before,
    beforeRevisions,
    optimistic,
    cursors,
    cursorRevisions,
    cursorPageSeq,
  };

  return withActivity(
    state,
    withCounts({ ...activity, lists }, null, activity.pendingUnread, undefined, pendingAllRead),
  );
}

export interface ActivityAllReadEnd {
  readonly generation: number;
  readonly token: number;
  readonly unread: ActivityUnreadCount | null;
  readonly requestSequence?: number;
}

/** Restores any optimistic bulk-read rows still shown (e.g. failure or mid-flight ignore). */
function restoreOptimisticAllReadRows(
  state: State,
  initialActivity: ActivitySlice,
  pending: PendingAllRead,
): ActivitySlice {
  let activity = initialActivity;

  for (const [idStr, optimistic] of Object.entries(pending.optimistic)) {
    const id = Number(idStr);
    const before = pending.before[id];

    if (before !== undefined && activity.items[id] === optimistic) {
      const restored = reconcileWithReadWatermarks(
        state,
        before,
        pending.beforeRevisions[id] ?? null,
      );

      activity =
        restored.item === before
          ? showItem(activity, before)
          : settleShownItem(activity, restored.item, restored.revision);
    }
  }

  return activity;
}

/** Settles an in-flight `markAllRead`: confirms on success, or rolls back untouched items on failure. */
export function endActivityAllRead(state: State, end: ActivityAllReadEnd): State {
  if (end.generation !== state.activity.generation) {
    return state;
  }

  let activity = state.activity;
  const pending = activity.pendingAllRead?.token === end.token ? activity.pendingAllRead : null;

  if (end.unread === null) {
    if (pending !== null) {
      activity = restoreOptimisticAllReadRows(state, activity, pending);

      activity = {
        ...activity,
        lists: eachPaged(activity.lists, (list, key) => {
          const savedCursor = pending.cursors[key];
          const savedRev = pending.cursorRevisions[key];
          const savedSeq = pending.cursorPageSeq[key];

          const supersededByRead =
            activity.allReadWatermark !== null &&
            (savedRev === undefined || savedRev <= activity.allReadWatermark.revision);

          const supersededByPage =
            activity.listRevisions[key] !== savedRev ||
            (savedSeq !== undefined && (activity.listPageSeq[key] ?? 0) !== savedSeq);

          return savedCursor !== undefined &&
            list.nextCursor === null &&
            !supersededByRead &&
            !supersededByPage
            ? { ...list, nextCursor: savedCursor }
            : list;
        }),
      };
    }

    return withActivity(
      state,
      withCounts(
        activity,
        null,
        activity.pendingUnread,
        undefined,
        pending === null ? activity.pendingAllRead : null,
      ),
    );
  }

  const serverReadAt = normalizeServerIso(end.unread.evaluatedAt);

  const serverWatermark: ReadWatermark = {
    revision: end.unread.unreadRevision,
    readAt: serverReadAt,
  };

  activity = {
    ...activity,
    allReadWatermark: maxWatermark(activity.allReadWatermark, serverWatermark),
  };

  const stateWithWatermark = withActivity(state, activity);

  // Settle every currently held eligible row (including pages landed while the POST was in
  // flight) and clear covered unread cursors with the server timestamp and revision.
  const applied = applyReadWatermarkToHeldItems(
    stateWithWatermark,
    activity,
    null,
    serverWatermark,
  );

  activity = {
    ...applied.activity,
    lists: staleReadLists(applied.activity.lists),
  };

  // Any row captured before the POST that is still showing our optimistic "read" copy (for
  // instance, a saved reminder whose author was ignored while the POST was in flight) must be
  // restored to its pre-optimistic state rather than left optimistically read.
  if (pending !== null) {
    activity = restoreOptimisticAllReadRows(stateWithWatermark, activity, pending);

    if (mayHaveIgnoredReminders(stateWithWatermark)) {
      activity = {
        ...activity,
        lists: eachPaged(activity.lists, (list, key) => {
          const parsed = parseListKey(key);
          const savedCursor = pending.cursors[key];
          const savedSeq = pending.cursorPageSeq[key];

          if (
            parsed?.status === "unread" &&
            (parsed.tab === "all" || parsed.tab === "reminders") &&
            savedCursor !== undefined &&
            savedCursor !== null &&
            list.nextCursor === null &&
            savedSeq !== undefined &&
            (activity.listPageSeq[key] ?? 0) === savedSeq
          ) {
            return pagedStale({ ...list, nextCursor: savedCursor });
          }

          return list;
        }),
      };
    }
  }

  const pendingUnread = confirmedUnread(
    state.activity,
    end.unread,
    applied.updated,
    undefined,
    end.unread.unreadRevision,
  );

  const nextPendingAllRead: PendingAllRead | null =
    pending === null
      ? activity.pendingAllRead
      : {
          ...pending,
          settled: true,
          coveredAtRevision: Math.min(
            pending.coveredAtRevision ?? end.unread.unreadRevision,
            end.unread.unreadRevision,
          ),
        };

  return withActivity(
    state,
    withCounts(activity, end.unread, pendingUnread, end.requestSequence, nextPendingAllRead),
  );
}

/**
 * Records unignore revisions when `state.ignores` changes so delayed bulk-read events or older
 * watermarks from while an author was ignored cannot mark their saved reminders read, and marks
 * loaded unread inbox lists stale so fresh server state reconciles newly visible items.
 */
export function noteActivityIgnoresChanged(
  state: State,
  previousIgnores: IgnoreSet,
  unignored?: { readonly userId: number; readonly revision: number },
): State {
  const nextUnignored = { ...state.activity.unignoredRevisions };
  let changed = false;

  const recordUnignore = (userId: number, revision: number) => {
    if ((nextUnignored[userId] ?? -1) < revision) {
      nextUnignored[userId] = revision;
      changed = true;
    }
  };

  if (unignored !== undefined) {
    recordUnignore(unignored.userId, unignored.revision);
  }

  for (const [idStr, entry] of Object.entries(previousIgnores.people)) {
    if (!entry.ignored) {
      continue;
    }

    const userId = Number(idStr);

    if (!isIgnored(state.ignores, userId, false)) {
      const rev = state.ignores.people[userId]?.revision ?? state.ignores.snapshot;

      if (rev !== null) {
        recordUnignore(userId, rev);
      }
    }
  }

  if (!changed) {
    return state;
  }

  const lists = eachPaged(state.activity.lists, (list, key) => {
    const parsed = parseListKey(key);

    return parsed?.status === "unread" && list.status === "ready" ? pagedStale(list) : list;
  });

  return withActivity(state, {
    ...state.activity,
    unignoredRevisions: nextUnignored,
    lists,
  });
}

/** An item went with its source (`activity.removed`): out of the store and every list. */
export function removeActivityItem(state: State, id: number, unread: ActivityUnreadCount): State {
  const activity = state.activity;
  const pendingUnread = confirmedUnread(activity, unread, [], id);

  if (activity.items[id] === undefined) {
    return withActivity(state, withCounts(activity, unread, pendingUnread));
  }

  const { [id]: _gone, ...items } = activity.items;
  const { [id]: _version, ...versions } = activity.versions;
  const { [id]: _itemRev, ...itemRevisions } = activity.itemRevisions;
  const { [id]: _watermark, ...readItemWatermarks } = activity.readItemWatermarks;

  return withActivity(
    state,
    withCounts(
      {
        ...activity,
        items,
        versions,
        itemRevisions,
        readItemWatermarks,
        lists: eachPaged(activity.lists, (list) => pagedWithout(list, id)),
      },
      unread,
      pendingUnread,
    ),
  );
}

/**
 * The viewer lost access to a private thread: its items leave the inbox, as the server stops
 * listing them (`ActivityItem::query_accessible`). The badge keeps its count until the engine's
 * refresh, which no longer counts them.
 */
export function forgetActivityThread(state: State, threadId: number): State {
  const activity = state.activity;

  const gone = new Set(
    Object.values(activity.items)
      .filter((item) => item.source.threadId === threadId)
      .map((item) => item.id),
  );

  if (gone.size === 0) {
    return state;
  }

  const kept = <T>(record: Readonly<Record<number, T>>) =>
    Object.fromEntries(Object.entries(record).filter(([id]) => !gone.has(Number(id))));

  return withActivity(state, {
    ...activity,
    items: kept(activity.items),
    versions: kept(activity.versions),
    lists: eachPaged(activity.lists, (list) => [...gone].reduce(pagedWithout, list)),
  });
}

/** The badge, from `GET /activity/unread_count`. */
export function setActivityUnreadCount(
  state: State,
  unread: ActivityUnreadCount,
  generation = state.activity.generation,
  requestSequence?: number,
): State {
  const activity = state.activity;

  if (generation !== activity.generation) {
    return state;
  }

  return withActivity(state, withCounts(activity, unread, activity.pendingUnread, requestSequence));
}

/** The server couldn't replay what was missed: every loaded list reloads when next shown. */
export function markActivityStale(state: State): State {
  const lists = eachPaged(state.activity.lists, pagedStale);

  return lists === state.activity.lists ? state : withActivity(state, { ...state.activity, lists });
}

/** The state the timestamps make: handled, else read, else unread. */
function derivedState(readAt: string | null, handledAt: string | null): ActivityState {
  if (handledAt !== null) {
    return "handled";
  }

  return readAt === null ? "unread" : "read";
}

/**
 * The item after `action`, as the server applies it (`PATCH /activity/:id`, `open` is `read`):
 * read sets `readAt` (a no-op on a handled item); unread clears both; handled sets `handledAt`
 * and `readAt` if unset; unhandled clears `handledAt`. A change bumps `updatedAt`, the inbox's
 * sort key (`save_state`), so the item lands at the top of its new list.
 */
export function nextActivityItem(
  item: ActivityItem,
  action: ActivityAction,
  now: string,
): ActivityItem {
  let { readAt, handledAt } = item;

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
      handledAt = null;
      break;
  }

  if (readAt === item.readAt && handledAt === item.handledAt) {
    return item;
  }

  return {
    ...item,
    readAt,
    handledAt,
    updatedAt: now,
    state: derivedState(readAt, handledAt),
  };
}

/** How the badge moves when an item goes from `before` to `after`. */
export function unreadDelta(before: ActivityItem, after: ActivityItem): number {
  const was = before.state === "unread" && !before.source.ignored ? 1 : 0;
  const is = after.state === "unread" && !after.source.ignored ? 1 : 0;

  return is - was;
}

export function activityIsIgnored(state: State, item: ActivityItem): boolean {
  return isIgnored(state.ignores, item.source.creatorId, item.source.ignored);
}

/**
 * Where opening an item leads: a message (at it, in its thread when it has one), a thread, a
 * room, the Saved or Scheduled pages, or a classic page the SPA has no screen for yet.
 */
export type ActivityDestination =
  | {
      readonly kind: "message";
      readonly roomId: number;
      readonly messageId: number;
      readonly threadId: number | null;
    }
  | { readonly kind: "thread"; readonly roomId: number; readonly threadId: number }
  | { readonly kind: "room"; readonly roomId: number }
  | { readonly kind: "scheduled" }
  | { readonly kind: "classic"; readonly path: string };

/** Where opening `item` should go, from its source's ids (see `ActivityDestination`). */
export function activityDestination(item: ActivityItem): ActivityDestination {
  const source = item.source;
  const { roomId, threadId, messageId } = source;

  switch (source.sourceType) {
    case "message":
    case "saved_item":
      if (roomId !== null && messageId !== null) {
        return { kind: "message", roomId, messageId, threadId };
      }

      break;
    case "work_thread_event":
    case "board_sla_nudge":
      if (roomId !== null && threadId !== null) {
        return { kind: "thread", roomId, threadId };
      }

      break;
    case "huddle_grant":
      if (roomId !== null) {
        return { kind: "room", roomId };
      }

      break;
    case "scheduled_message":
      return { kind: "scheduled" };
    default:
      break;
  }

  return { kind: "classic", path: source.path };
}
