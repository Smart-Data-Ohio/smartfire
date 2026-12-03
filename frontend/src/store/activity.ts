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
  readonly beforeBulkInferred: number | undefined;
  readonly version: string | undefined;
  readonly removed: boolean;
  /** A snapshot at this revision or later includes the change. */
  readonly coveredAtRevision: number | null;
  /** The latest authoritative row, including confirmations at an unchanged timestamp. */
  readonly serverItem: {
    readonly item: ActivityItem;
    readonly revision: number;
    readonly bulkInferred?: boolean;
    readonly confirmedRevision?: number | null;
  } | null;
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
  readonly beforeListIds: Readonly<Record<string, readonly number[]>>;
  readonly optimistic: Readonly<Record<number, ActivityItem>>;
  readonly cursors: Readonly<Record<string, Cursor | null>>;
  readonly cursorRevisions: Readonly<Record<string, number | undefined>>;
  readonly cursorPageSeq: Readonly<Record<string, number>>;
}

function observedItem(
  change: PendingUnread,
  item: ActivityItem,
  revision: number,
  bulkInferred = false,
  confirmedRevision: number | null = revision,
): PendingUnread["serverItem"] {
  const held = change.serverItem;

  const overridesHeldBulk =
    !bulkInferred &&
    held !== null &&
    held.bulkInferred === true &&
    overridesBulkInferred(revision, held.revision, item.state, held.confirmedRevision);

  return held === null ||
    overridesHeldBulk ||
    newerThan(item.updatedAt, held.item.updatedAt) ||
    (!newerThan(held.item.updatedAt, item.updatedAt) && revision > held.revision)
    ? { item, revision, bulkInferred, confirmedRevision }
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
  /** The newest first-page `replace` revision landed for each list (`mode === "more"` leaves it unchanged). */
  readonly listReplaceRevisions: Readonly<Record<string, number>>;
  /** Monotonic per-list page counter incremented on every landed page (even at the same revision). */
  readonly listPageSeq: Readonly<Record<string, number>>;
  /** Monotonic per-list replace counter incremented whenever a first-page replace starts or lands. */
  readonly listReplaceSeq: Readonly<Record<string, number>>;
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
  /**
   * Bulk-inferred read revisions per item: rows stamped "read" from an inbox-wide clear (rather
   * than a directly confirmed server row) yield to any authoritative server row at `>= revision`,
   * even when the untouched server row has an older `updatedAt`.
   */
  readonly bulkInferredReadRevisions: Readonly<Record<number, number>>;
  /** Exact server revision at which each user was ignored via an explicit block transition. */
  readonly ignoredRevisions: Readonly<Record<number, number>>;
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
  listReplaceRevisions: {},
  listPageSeq: {},
  listReplaceSeq: {},
  unreadCount: null,
  versions: {},
  itemRevisions: {},
  allReadWatermark: null,
  readItemWatermarks: {},
  bulkInferredReadRevisions: {},
  ignoredRevisions: {},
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
  strictRevision = false,
): watermark is ReadWatermark {
  if (watermark === null || watermark === undefined) {
    return false;
  }

  if (incomingRevision !== null) {
    return strictRevision
      ? incomingRevision < watermark.revision
      : incomingRevision <= watermark.revision;
  }

  return !newerThan(item.updatedAt, watermark.readAt);
}

interface ReconciledItem {
  readonly item: ActivityItem;
  readonly revision: number | null;
  readonly bulkInferred: boolean;
}

/** Whether `item` remains visible in inbox lists when its author is ignored (`access_sql`). */
function visibleWhenIgnored(item: ActivityItem): boolean {
  return item.source.sourceType === "saved_item";
}

/** Whether `item` can appear in inbox lists for the current ignore set. */
function visibleInActivityLists(state: State, item: ActivityItem): boolean {
  return visibleWhenIgnored(item) || !activityIsIgnored(state, item);
}

/** Whether `item` is ignored without an explicit ignore-commit revision (e.g. from `setBlocks`). */
function hasUnknownIgnoreRevision(state: State, item: ActivityItem): boolean {
  return (
    activityIsIgnored(state, item) &&
    (item.source.creatorId === null ||
      state.activity.ignoredRevisions[item.source.creatorId] === undefined)
  );
}

/**
 * Whether an inbox-wide bulk read at `readRevision` covers `item`. Evaluates ignore state at
 * `readRevision`: skips items whose author was ignored at `readRevision` (including bulk reads
 * older than a later unignore), while honoring a bulk read committed before a later ignore.
 */
function eligibleForAllReadAt(state: State, item: ActivityItem, readRevision: number): boolean {
  const creatorId = item.source.creatorId;

  if (creatorId === null) {
    return !activityIsIgnored(state, item);
  }

  const unignoredRev = state.activity.unignoredRevisions[creatorId];

  if (activityIsIgnored(state, item)) {
    const ignoredAt = state.activity.ignoredRevisions[creatorId];

    // If the explicit ignore commit happened strictly after `readRevision` (and the row wasn't
    // already stamped ignored nor before a later unignore), the author was not yet ignored at
    // `readRevision`, so the server's bulk clear did mark the item read.
    if (
      ignoredAt !== undefined &&
      readRevision < ignoredAt &&
      item.source.ignored !== true &&
      (unignoredRev === undefined || readRevision >= unignoredRev)
    ) {
      return true;
    }

    return false;
  }

  const entry = state.ignores.people[creatorId];

  if (entry !== undefined && !entry.ignored && readRevision < entry.revision) {
    return false;
  }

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
      (item) =>
        item.state === "unread" && visibleWhenIgnored(item) && activityIsIgnored(state, item),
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
    return { item, revision: incomingRevision, bulkInferred: false };
  }

  let covering: ReadWatermark | null = null;
  let fromBulk = false;

  if (
    activity.allReadWatermark !== null &&
    eligibleForAllReadAt(state, item, activity.allReadWatermark.revision) &&
    watermarkCovers(activity.allReadWatermark, item, incomingRevision, true)
  ) {
    covering = activity.allReadWatermark;
    fromBulk = true;
  }

  const itemWatermark = activity.readItemWatermarks[item.id];

  if (watermarkCovers(itemWatermark, item, incomingRevision)) {
    const nextCovering = maxWatermark(covering, itemWatermark);

    if (covering === null || itemWatermark.revision >= covering.revision) {
      fromBulk = false;
    }

    covering = nextCovering;
  }

  if (covering === null) {
    return { item, revision: incomingRevision, bulkInferred: false };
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
    bulkInferred: fromBulk,
  };
}

/**
 * Whether an authoritative server row at `incomingRevision` supersedes a bulk-inferred read row
 * (even when the untouched server row keeps an older `updatedAt`). A bulk read only touches
 * unread rows, so a server-confirmed `"handled"` row newer than `confirmedRevision` also beats a
 * later bulk-inferred `"read"`.
 */
function overridesBulkInferred(
  incomingRevision: number | null,
  inferredRevision: number | undefined,
  incomingState?: ActivityState,
  confirmedRevision?: number | null,
): boolean {
  if (incomingRevision === null || inferredRevision === undefined) {
    return false;
  }

  if (incomingRevision >= inferredRevision) {
    return true;
  }

  return (
    incomingState === "handled" &&
    (confirmedRevision === undefined ||
      confirmedRevision === null ||
      incomingRevision > confirmedRevision)
  );
}

/** Drops `id` from `bulkInferredReadRevisions` if present. */
function withoutBulkInferred(
  inferred: ActivitySlice["bulkInferredReadRevisions"],
  id: number,
): ActivitySlice["bulkInferredReadRevisions"] {
  if (inferred[id] === undefined) {
    return inferred;
  }

  const { [id]: _cleared, ...rest } = inferred;

  return rest;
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
  bulkInferred: boolean | ReadonlySet<number> = false,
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

              const isBulkCandidate =
                bulkInferred === true || (bulkInferred !== false && bulkInferred.has(candidate.id));

              const overridesBulk =
                !isBulkCandidate &&
                overridesBulkInferred(
                  rowRevision,
                  activity.bulkInferredReadRevisions[candidate.id],
                  candidate.state,
                  heldRev,
                );

              const newerOrEqualByTime =
                overridesBulk ||
                ((change.version === undefined ||
                  !newerThan(change.version, candidate.updatedAt)) &&
                  (version === undefined || !newerThan(version, candidate.updatedAt)));

              const notOlderByRevision =
                overridesBulk ||
                ((change.beforeRevision === undefined || rowRevision >= change.beforeRevision) &&
                  (heldRev === undefined || rowRevision >= heldRev));

              return candidate.id === change.itemId && newerOrEqualByTime && notOlderByRevision;
            })
          : undefined;

      const confirmed =
        countCovered && item !== undefined && (item.state === "unread") === change.unread;

      const isBulkItem =
        item !== undefined &&
        (bulkInferred === true || (bulkInferred !== false && bulkInferred.has(item.id)));

      const confirmedItemRevision =
        item === undefined || rowRevision === null
          ? null
          : isBulkItem
            ? (change.serverItem?.confirmedRevision ??
              change.beforeRevision ??
              activity.itemRevisions[item.id] ??
              null)
            : rowRevision;

      const serverItem =
        item === undefined || rowRevision === null
          ? change.serverItem
          : observedItem(change, item, rowRevision, isBulkItem, confirmedItemRevision);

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
      const fromBefore = change.serverItem === null;

      const isBulk =
        change.serverItem?.bulkInferred === true ||
        (fromBefore && change.beforeBulkInferred !== undefined);

      const revision =
        change.serverItem?.revision ??
        (fromBefore ? (change.beforeBulkInferred ?? change.beforeRevision ?? null) : null);

      const confirmedRev = isBulk
        ? (change.serverItem?.confirmedRevision ?? change.beforeRevision ?? null)
        : revision;

      activity = settleShownItem(state, activity, item, revision, isBulk, confirmedRev);
    }
  }

  const pendingAllRead = activity.pendingAllRead;

  if (pendingAllRead !== null) {
    for (const [id, optimistic] of Object.entries(pendingAllRead.optimistic)) {
      const before = pendingAllRead.before[Number(id)];

      if (before !== undefined && activity.items[Number(id)] === optimistic) {
        activity = settleShownItem(
          state,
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
    listReplaceRevisions: newEpoch ? {} : activity.listReplaceRevisions,
    listPageSeq: newEpoch ? {} : activity.listPageSeq,
    listReplaceSeq: newEpoch ? {} : activity.listReplaceSeq,
    allReadWatermark: newEpoch ? null : activity.allReadWatermark,
    readItemWatermarks: newEpoch ? {} : activity.readItemWatermarks,
    bulkInferredReadRevisions: newEpoch ? {} : activity.bulkInferredReadRevisions,
    ignoredRevisions: newEpoch ? {} : activity.ignoredRevisions,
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
  const updated = updateList(state, tab, status, more ? pagedLoadingMore : pagedLoading);

  if (more) {
    return updated;
  }

  const key = activityListKey(tab, status);

  return withActivity(updated, {
    ...updated.activity,
    listReplaceSeq: {
      ...updated.activity.listReplaceSeq,
      [key]: (updated.activity.listReplaceSeq[key] ?? 0) + 1,
    },
  });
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
  /** The list's `listReplaceSeq` when the load started; prevents stale continuations after replace. */
  readonly replaceSeq?: number;
  /** The state's `removalCount` when the load started. */
  readonly removals: number;
}

/** What a load of `tab` in `status` started from; pass it back to `landActivityPage`. */
export function activityLoadStart(
  state: State,
  tab: ActivityTab,
  status: ActivityState,
): ActivityLoadStart {
  const key = activityListKey(tab, status);

  return {
    generation: activityListOf(state, tab, status).generation,
    activityGeneration: state.activity.generation,
    replaceSeq: state.activity.listReplaceSeq[key] ?? 0,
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

  const key = activityListKey(tab, status);
  const existingList = activityListOf(state, tab, status);
  const heldListRev = state.activity.listRevisions[key];
  const currentReplaceSeq = state.activity.listReplaceSeq[key] ?? 0;

  const obsoleteMore =
    mode === "more" &&
    (!pagedCurrent(existingList, start.generation) ||
      (start.replaceSeq !== undefined && start.replaceSeq !== currentReplaceSeq) ||
      (heldListRev !== undefined && listed.unreadRevision < heldListRev));

  if (obsoleteMore) {
    const sameLoad =
      pagedCurrent(existingList, start.generation) &&
      (start.replaceSeq === undefined || start.replaceSeq === currentReplaceSeq);

    if (!sameLoad || !existingList.loadingMore) {
      return state;
    }

    return withActivity(state, {
      ...state.activity,
      lists: {
        ...state.activity.lists,
        [key]: { ...existingList, loadingMore: false },
      },
    });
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

  const reconciledPage = page.items.map((raw) => ({
    raw,
    reconciled: reconcileWithReadWatermarks(state, raw, page.unreadRevision),
  }));

  const bulkInferredPageIds = new Set(
    reconciledPage
      .filter((entry) => entry.reconciled.bulkInferred)
      .map((entry) => entry.reconciled.item.id),
  );

  const counted = withCounts(
    state.activity,
    page,
    confirmedUnread(
      state.activity,
      acceptedCount(state.activity, page),
      reconciledPage.map((entry) => entry.reconciled.item),
      undefined,
      page.unreadRevision,
      bulkInferredPageIds,
    ),
    start.requestSequence,
  );

  if (!pagedCurrent(existingList, start.generation)) {
    return withActivity(state, counted);
  }

  const items = { ...state.activity.items };
  const versions = { ...state.activity.versions };
  const itemRevisions = { ...state.activity.itemRevisions };
  const changedItems: ActivityItem[] = [];
  let readItemWatermarks = state.activity.readItemWatermarks;
  let bulkInferredReadRevisions = state.activity.bulkInferredReadRevisions;

  for (const { raw, reconciled: entry } of reconciledPage) {
    const item = entry.item;
    const heldRev = itemRevisions[item.id];

    const acceptedByBulkOverride =
      !entry.bulkInferred &&
      overridesBulkInferred(
        page.unreadRevision,
        bulkInferredReadRevisions[item.id],
        item.state,
        heldRev,
      );

    const olderThanHeldRevision = heldRev !== undefined && page.unreadRevision < heldRev;

    const acceptedByRawVersion =
      !olderThanHeldRevision &&
      newerServerCopy(raw.updatedAt, page.unreadRevision, versions[item.id], heldRev);

    if (acceptedByBulkOverride || acceptedByRawVersion) {
      const previous = items[item.id];

      items[item.id] = item;
      versions[item.id] = item.updatedAt;

      bulkInferredReadRevisions = nextBulkInferredRevisions(
        bulkInferredReadRevisions,
        item.id,
        entry.revision,
        entry.bulkInferred,
        item.state,
      );

      const placementUnchanged =
        previous !== undefined &&
        previous.state === item.state &&
        previous.eventType === item.eventType &&
        previous.updatedAt === item.updatedAt;

      if (!placementUnchanged) {
        changedItems.push(item);
      }

      const recordedRevision = entry.bulkInferred ? page.unreadRevision : entry.revision;

      if (recordedRevision !== null) {
        itemRevisions[item.id] = Math.max(itemRevisions[item.id] ?? -1, recordedRevision);
      }

      if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
        const { [item.id]: _cleared, ...rest } = readItemWatermarks;

        readItemWatermarks = rest;
      }
    }
  }

  // Only a page strictly older than the bulk clear is superseded; a fresh page fetched at the
  // clear's own revision can still hold unread ignored-author reminders with a valid nextCursor.
  const staleByAllRead =
    status === "unread" &&
    state.activity.allReadWatermark !== null &&
    page.unreadRevision < state.activity.allReadWatermark.revision;

  const olderWindow = heldListRev !== undefined && page.unreadRevision < heldListRev;
  const olderReplaceWindow = mode === "replace" && olderWindow;

  const pageIds = reconciledPage
    .filter((entry) => {
      const held = items[entry.reconciled.item.id] ?? entry.reconciled.item;

      return (
        visibleInActivityLists(state, held) &&
        held.state === status &&
        inActivityTab(tab, held.eventType)
      );
    })
    .map((entry) => entry.reconciled.item.id);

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
          visibleInActivityLists(state, held) &&
          held.state === status &&
          inActivityTab(tab, held.eventType)
        ) {
          seen.add(id);
          extras.push(id);
        }
      }
    }

    for (const held of Object.values(items)) {
      const heldRev = Math.max(
        itemRevisions[held.id] ?? -1,
        bulkInferredReadRevisions[held.id] ?? -1,
      );

      if (
        !seen.has(held.id) &&
        heldRev > page.unreadRevision &&
        visibleInActivityLists(state, held) &&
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

  const hasSurvivingUnread = status === "unread" && pageIds.length > 0;
  const blocksUnknown = state.ignores.snapshot === null;

  const staleBySurvivingOrUnknownReminders =
    staleByAllRead &&
    page.nextCursor !== null &&
    (tab === "all" || tab === "reminders") &&
    (hasSurvivingUnread || mayHaveIgnoredReminders(state) || blocksUnknown);

  const staleByUnignore = Object.values(state.activity.unignoredRevisions).some(
    (rev) => rev > page.unreadRevision,
  );

  const cursor: Cursor | null = olderWindow
    ? existingList.nextCursor
    : staleByAllRead
      ? hasSurvivingUnread
        ? page.nextCursor
        : null
      : page.nextCursor;

  const nextListRev = olderWindow
    ? heldListRev
    : staleByAllRead && state.activity.allReadWatermark !== null
      ? Math.max(page.unreadRevision, state.activity.allReadWatermark.revision)
      : Math.max(heldListRev ?? -1, page.unreadRevision);

  // Only advance the cursor-change sequence when this page's cursor is actually accepted (not
  // when an obsolete older-revision page keeps the current/hidden cursor).
  const acceptedPageCursor = !olderWindow && !staleByAllRead;

  const landed = pagedLanded(existingList, landedIds, cursor, mode, start.generation);

  const needsStaleReload =
    removedMeanwhile || staleBySurvivingOrUnknownReminders || staleByUnignore;

  let nextLists: ActivitySlice["lists"] = {
    ...state.activity.lists,
    [key]: needsStaleReload ? pagedStale(landed) : outdated ? pagedOutdated(landed) : landed,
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

      const destReplaceRev = state.activity.listReplaceRevisions[listKey];

      if (destReplaceRev !== undefined && destReplaceRev > page.unreadRevision) {
        return list;
      }

      let updatedList = list;

      for (const changed of changedItems) {
        const belongs =
          visibleInActivityLists(state, changed) &&
          changed.state === parsed.status &&
          inActivityTab(parsed.tab, changed.eventType);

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
      listReplaceRevisions:
        mode === "replace"
          ? {
              ...state.activity.listReplaceRevisions,
              [key]: Math.max(state.activity.listReplaceRevisions[key] ?? -1, page.unreadRevision),
            }
          : state.activity.listReplaceRevisions,
      listPageSeq: acceptedPageCursor
        ? {
            ...state.activity.listPageSeq,
            [key]: (state.activity.listPageSeq[key] ?? 0) + 1,
          }
        : state.activity.listPageSeq,
      listReplaceSeq:
        mode === "replace"
          ? {
              ...state.activity.listReplaceSeq,
              [key]: currentReplaceSeq + 1,
            }
          : state.activity.listReplaceSeq,
      readItemWatermarks,
      bulkInferredReadRevisions,
      lists: nextLists,
    },
  };
}

/** `item` shown: stored, and moved into or out of every loaded list. */
function showItem(
  state: State,
  activity: ActivitySlice,
  item: ActivityItem,
  skipUnreadAfterRevision?: number,
): ActivitySlice {
  const items = { ...activity.items, [item.id]: item };
  const order = activityOrder(items);

  const lists = eachPaged(activity.lists, (list, key) => {
    const parsed = parseListKey(key);

    if (parsed === null) {
      return list;
    }

    const belongs =
      visibleInActivityLists(state, item) &&
      item.state === parsed.status &&
      inActivityTab(parsed.tab, item.eventType);

    if (
      skipUnreadAfterRevision !== undefined &&
      parsed.status === "unread" &&
      belongs &&
      (activity.listReplaceRevisions[key] ?? -1) > skipUnreadAfterRevision
    ) {
      return list;
    }

    return pagedPlaced(list, item.id, belongs, order);
  });

  return { ...activity, items, lists };
}

/** Updates `bulkInferredReadRevisions` for an incoming or reconciled row. */
function nextBulkInferredRevisions(
  inferred: ActivitySlice["bulkInferredReadRevisions"],
  id: number,
  revision: number | null,
  bulkInferred: boolean,
  itemState?: ActivityState,
): ActivitySlice["bulkInferredReadRevisions"] {
  if (bulkInferred) {
    return revision === null
      ? inferred
      : { ...inferred, [id]: Math.max(inferred[id] ?? -1, revision) };
  }

  return inferred[id] === undefined ||
    revision === null ||
    revision >= inferred[id] ||
    itemState === "handled"
    ? withoutBulkInferred(inferred, id)
    : inferred;
}

/** A server copy: shown when newer than the newest server copy seen, else only recorded. */
function serverCopy(
  state: State,
  activity: ActivitySlice,
  item: ActivityItem,
  revision: number | null = null,
  bulkInferred = false,
  confirmedRevision: number | null = revision,
  rawUpdatedAt: string = item.updatedAt,
): ActivitySlice {
  const heldRev = activity.itemRevisions[item.id];
  const compareRevision = bulkInferred ? confirmedRevision : revision;

  const acceptedByBulkOverride =
    !bulkInferred &&
    overridesBulkInferred(
      compareRevision,
      activity.bulkInferredReadRevisions[item.id],
      item.state,
      heldRev,
    );

  const olderThanHeldRevision =
    compareRevision !== null && heldRev !== undefined && compareRevision < heldRev;

  const acceptedByRawVersion =
    !olderThanHeldRevision &&
    newerServerCopy(rawUpdatedAt, compareRevision, activity.versions[item.id], heldRev);

  if (!acceptedByBulkOverride && !acceptedByRawVersion) {
    return activity;
  }

  let readItemWatermarks = activity.readItemWatermarks;

  if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
    const { [item.id]: _cleared, ...rest } = readItemWatermarks;

    readItemWatermarks = rest;
  }

  const recordedRevision = bulkInferred ? confirmedRevision : revision;

  const itemRevisions =
    recordedRevision === null
      ? activity.itemRevisions
      : {
          ...activity.itemRevisions,
          [item.id]: Math.max(activity.itemRevisions[item.id] ?? -1, recordedRevision),
        };

  return {
    ...showItem(state, activity, item),
    versions: { ...activity.versions, [item.id]: item.updatedAt },
    itemRevisions,
    readItemWatermarks,
    bulkInferredReadRevisions: nextBulkInferredRevisions(
      activity.bulkInferredReadRevisions,
      item.id,
      revision,
      bulkInferred,
      item.state,
    ),
  };
}

/** Settles a held optimistic row without lowering its recorded server timestamp. */
function settleShownItem(
  state: State,
  activity: ActivitySlice,
  item: ActivityItem,
  revision: number | null = null,
  bulkInferred = false,
  confirmedRevision: number | null = revision,
  skipUnreadAfterRevision?: number,
): ActivitySlice {
  const held = activity.versions[item.id];

  const replacesSyntheticBulk =
    !bulkInferred &&
    overridesBulkInferred(
      revision,
      activity.bulkInferredReadRevisions[item.id],
      item.state,
      activity.itemRevisions[item.id],
    );

  const version =
    replacesSyntheticBulk || held === undefined || newerThan(item.updatedAt, held)
      ? item.updatedAt
      : held;

  let readItemWatermarks = activity.readItemWatermarks;

  if (item.state === "unread" && readItemWatermarks[item.id] !== undefined) {
    const { [item.id]: _cleared, ...rest } = readItemWatermarks;

    readItemWatermarks = rest;
  }

  const recordedRevision = bulkInferred ? confirmedRevision : revision;

  const itemRevisions =
    recordedRevision === null
      ? activity.itemRevisions
      : {
          ...activity.itemRevisions,
          [item.id]: Math.max(activity.itemRevisions[item.id] ?? -1, recordedRevision),
        };

  return {
    ...showItem(state, activity, item, skipUnreadAfterRevision),
    versions: { ...activity.versions, [item.id]: version },
    itemRevisions,
    readItemWatermarks,
    bulkInferredReadRevisions: nextBulkInferredRevisions(
      activity.bulkInferredReadRevisions,
      item.id,
      revision,
      bulkInferred,
      item.state,
    ),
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
  const incomingRevision = unread?.unreadRevision ?? null;
  const reconciled = reconcileWithReadWatermarks(state, item, incomingRevision);

  const next = withCounts(
    // A reply about a thread removed meanwhile (a change sent before) doesn't bring it back.
    isRemovedThread(state, reconciled.item.source.threadId)
      ? state.activity
      : serverCopy(
          state,
          state.activity,
          reconciled.item,
          reconciled.revision,
          reconciled.bulkInferred,
          incomingRevision,
          item.updatedAt,
        ),
    unread,
    confirmedUnread(
      state.activity,
      unread,
      [reconciled.item],
      undefined,
      incomingRevision ?? reconciled.revision ?? undefined,
      reconciled.bulkInferred,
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
  const shown = showItem(state, state.activity, item);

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
        beforeBulkInferred: state.activity.bulkInferredReadRevisions[item.id],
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
  const fromBefore = change !== undefined && change.serverItem === null && end.unread === null;

  const serverBulkInferred =
    change?.serverItem?.bulkInferred === true ||
    (fromBefore && change.beforeBulkInferred !== undefined);

  const rawSettledRevision =
    change?.serverItem?.revision ??
    end.unread?.unreadRevision ??
    (end.unread === null ? (change?.beforeBulkInferred ?? change?.beforeRevision ?? null) : null);

  const serverConfirmedRevision = serverBulkInferred
    ? (change?.serverItem?.confirmedRevision ?? change?.beforeRevision ?? null)
    : rawSettledRevision;

  const reconciledSettled =
    rawSettled === null ? null : reconcileWithReadWatermarks(state, rawSettled, rawSettledRevision);

  if (
    reconciledSettled !== null &&
    !removed &&
    !isRemovedThread(state, reconciledSettled.item.source.threadId)
  ) {
    const settled = reconciledSettled.item;
    const settledRevision = reconciledSettled.revision;
    const settledBulkInferred = serverBulkInferred || reconciledSettled.bulkInferred;

    const settledConfirmedRevision = serverBulkInferred
      ? serverConfirmedRevision
      : reconciledSettled.bulkInferred
        ? rawSettledRevision
        : reconciledSettled.revision;

    const id = settled.id;
    const stillShown = end.optimistic !== null && activity.items[id] === end.optimistic;

    if (stillShown) {
      activity = settleShownItem(
        state,
        activity,
        settled,
        settledRevision,
        settledBulkInferred,
        settledConfirmedRevision,
      );
    } else {
      activity = serverCopy(
        state,
        activity,
        settled,
        settledRevision,
        settledBulkInferred,
        settledConfirmedRevision,
        rawSettled?.updatedAt ?? settled.updatedAt,
      );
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
  let unknownIgnoreReminder = false;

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
      if (
        base.state === "unread" &&
        visibleWhenIgnored(base) &&
        hasUnknownIgnoreRevision(state, base)
      ) {
        unknownIgnoreReminder = true;
      }

      continue;
    }

    const targetedPendingUnread =
      targetIds !== null && showingPending && pendingChange.optimistic.state === "unread";

    if (base.state !== "unread" && !targetedPendingUnread) {
      continue;
    }

    const itemRev = activity.itemRevisions[item.id];

    if (
      itemRev !== undefined &&
      (targetIds === null ? itemRev >= watermark.revision : itemRev > watermark.revision)
    ) {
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

    const nextItemRevisions =
      targetIds === null
        ? activity.itemRevisions
        : {
            ...activity.itemRevisions,
            [item.id]: Math.max(itemRev ?? -1, watermark.revision),
          };

    const nextBulkInferred =
      targetIds === null
        ? {
            ...activity.bulkInferredReadRevisions,
            [item.id]: Math.max(
              activity.bulkInferredReadRevisions[item.id] ?? -1,
              watermark.revision,
            ),
          }
        : withoutBulkInferred(activity.bulkInferredReadRevisions, item.id);

    // Preserve an optimistic "handled" row while recording the confirmed "read" baseline for
    // rollback; otherwise display the confirmed "read" item (including superseding an in-flight
    // "unread" when an explicit targeted read arrived at a higher revision).
    if (!showingPending || pendingChange.optimistic.state !== "handled") {
      activity = {
        ...showItem(state, activity, nextItem),
        versions: nextVersions,
        itemRevisions: nextItemRevisions,
        bulkInferredReadRevisions: nextBulkInferred,
      };
    } else {
      activity = {
        ...activity,
        versions: nextVersions,
        itemRevisions: nextItemRevisions,
        bulkInferredReadRevisions: nextBulkInferred,
      };
    }
  }

  if (targetIds === null) {
    const hasIgnored = mayHaveIgnoredReminders(state);
    const blocksUnknown = state.ignores.snapshot === null;

    activity = {
      ...activity,
      lists: eachPaged(activity.lists, (list, key) => {
        const parsed = parseListKey(key);
        const listRev = activity.listRevisions[key];

        if (parsed?.status !== "unread") {
          return list;
        }

        const isReminderTab = parsed.tab === "all" || parsed.tab === "reminders";
        const keepsReminders = hasIgnored && isReminderTab;

        if (keepsReminders) {
          if (unknownIgnoreReminder && (listRev === undefined || listRev < watermark.revision)) {
            return pagedStale(list);
          }

          return list.status === "ready" &&
            list.nextCursor !== null &&
            (listRev === undefined || listRev < watermark.revision)
            ? pagedStale(list)
            : list;
        }

        if (list.nextCursor !== null && (listRev === undefined || listRev < watermark.revision)) {
          const cleared = { ...list, nextCursor: null };

          return blocksUnknown && isReminderTab ? pagedStale(cleared) : cleared;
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
    read.itemIds === null,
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
  const beforeListIds: Record<string, readonly number[]> = {};
  const optimistic: Record<number, ActivityItem> = {};
  const cursors: Record<string, Cursor | null> = {};
  const cursorRevisions: Record<string, number | undefined> = {};
  const cursorPageSeq: Record<string, number> = {};
  const hasIgnored = mayHaveIgnoredReminders(state);

  for (const [key, list] of Object.entries(activity.lists)) {
    if (parseListKey(key)?.status === "unread" && list.status === "ready") {
      beforeListIds[key] = list.ids;
    }
  }

  for (const item of Object.values(activity.items)) {
    if (item.state !== "unread" || activityIsIgnored(state, item)) {
      continue;
    }

    const after = nextActivityItem(item, "read", now);

    if (after !== item) {
      before[item.id] = item;
      beforeRevisions[item.id] = activity.itemRevisions[item.id];
      optimistic[item.id] = after;
      activity = showItem(state, activity, after);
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
    beforeListIds,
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

/**
 * Restores any optimistic bulk-read rows still shown (e.g. failure or mid-flight ignore), and
 * re-includes restored tail rows in untouched unread windows so `pagedPlaced` cannot drop them.
 * On a committed bulk clear (`committedRevision !== undefined`), never reinserts into unread lists
 * whose authoritative revision is already newer, and marks older unread lists stale when an
 * ignored author's transition revision is unknown (e.g. learned from `setBlocks`).
 */
function restoreOptimisticAllReadRows(
  state: State,
  initialActivity: ActivitySlice,
  pending: PendingAllRead,
  committedRevision?: number,
): ActivitySlice {
  let activity = initialActivity;
  const restoredUnreadIds = new Set<number>();
  const unknownIgnoreUnreadIds = new Set<number>();

  for (const [idStr, optimistic] of Object.entries(pending.optimistic)) {
    const id = Number(idStr);
    const before = pending.before[id];

    if (before !== undefined && activity.items[id] === optimistic) {
      const beforeRev = pending.beforeRevisions[id] ?? null;
      const restored = reconcileWithReadWatermarks(state, before, beforeRev);
      const skipUnreadAfter = committedRevision ?? beforeRev ?? undefined;

      activity =
        restored.item === before
          ? showItem(state, activity, before, skipUnreadAfter)
          : settleShownItem(
              state,
              activity,
              restored.item,
              restored.revision,
              restored.bulkInferred,
              beforeRev,
              skipUnreadAfter,
            );

      if (restored.item.state === "unread" && visibleInActivityLists(state, restored.item)) {
        restoredUnreadIds.add(id);

        if (committedRevision !== undefined && hasUnknownIgnoreRevision(state, restored.item)) {
          unknownIgnoreUnreadIds.add(id);
        }
      }
    }
  }

  if (restoredUnreadIds.size === 0) {
    return activity;
  }

  const order = activityOrder(activity.items);

  return {
    ...activity,
    lists: eachPaged(activity.lists, (list, key) => {
      const parsed = parseListKey(key);

      if (parsed?.status !== "unread" || list.status !== "ready") {
        return list;
      }

      const listRev = activity.listRevisions[key];
      const replaceRev = activity.listReplaceRevisions[key];

      if (
        committedRevision !== undefined &&
        replaceRev !== undefined &&
        replaceRev > committedRevision
      ) {
        return list;
      }

      const savedIds = pending.beforeListIds[key];
      const savedRev = pending.cursorRevisions[key];
      const savedSeq = pending.cursorPageSeq[key];

      const windowChanged =
        savedIds === undefined ||
        listRev !== savedRev ||
        (savedSeq !== undefined && (activity.listPageSeq[key] ?? 0) !== savedSeq);

      let nextList = list;

      if (!windowChanged) {
        const present = new Set(list.ids);

        const missing = savedIds.filter((id) => {
          if (present.has(id) || !restoredUnreadIds.has(id)) {
            return false;
          }

          const item = activity.items[id];

          return (
            item !== undefined &&
            visibleInActivityLists(state, item) &&
            item.state === "unread" &&
            inActivityTab(parsed.tab, item.eventType)
          );
        });

        if (missing.length > 0) {
          nextList = { ...list, ids: [...list.ids, ...missing].sort(order) };
        }
      } else if (committedRevision === undefined) {
        const present = new Set(list.ids);

        const omittedRestored = [...restoredUnreadIds].some((id) => {
          if (present.has(id)) {
            return false;
          }

          const beforeRev = pending.beforeRevisions[id];

          if (replaceRev !== undefined && beforeRev !== undefined && replaceRev > beforeRev) {
            return false;
          }

          const item = activity.items[id];

          return (
            item !== undefined &&
            visibleInActivityLists(state, item) &&
            item.state === "unread" &&
            inActivityTab(parsed.tab, item.eventType)
          );
        });

        if (omittedRestored) {
          return pagedStale(nextList);
        }
      }

      if (committedRevision !== undefined && unknownIgnoreUnreadIds.size > 0) {
        const needsServerRefresh = [...unknownIgnoreUnreadIds].some((id) => {
          const item = activity.items[id];

          return item !== undefined && inActivityTab(parsed.tab, item.eventType);
        });

        if (needsServerRefresh) {
          return pagedStale(nextList);
        }
      }

      return nextList;
    }),
  };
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
            (savedRev === undefined || savedRev < activity.allReadWatermark.revision);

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
  // restored to its pre-optimistic state rather than left optimistically read. Ordinary ignored
  // mentions are restored in `items` without reinserting them into unread lists (`access_sql`).
  if (pending !== null) {
    activity = restoreOptimisticAllReadRows(
      stateWithWatermark,
      activity,
      pending,
      serverWatermark.revision,
    );

    const hasIgnored = mayHaveIgnoredReminders(stateWithWatermark);
    const blocksUnknown = stateWithWatermark.ignores.snapshot === null;

    if (hasIgnored || blocksUnknown) {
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
            return hasIgnored ? pagedStale({ ...list, nextCursor: savedCursor }) : pagedStale(list);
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
    true,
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
 * Reconciles activity state when `state.ignores` changes:
 * - tracks explicit ignore revisions so a later ignore never undoes an earlier bulk clear;
 * - tracks unignore revisions so stale bulk-read events/watermarks never clear unignored reminders;
 * - strips newly ignored non-saved items from loaded lists (`access_sql`);
 * - marks all non-idle lists (unread, read, handled — including in-flight `loading` lists) stale
 *   on unignore, and marks unread `all`/`reminders` lists stale whenever a newly ignored user is
 *   revealed after a bulk clear or on a delayed pre-clear ignore.
 */
export function noteActivityIgnoresChanged(
  state: State,
  previousIgnores: IgnoreSet,
  explicitChange?: {
    readonly userId: number;
    readonly ignored: boolean;
    readonly revision: number;
  },
): State {
  let nextIgnored: ActivitySlice["ignoredRevisions"] = state.activity.ignoredRevisions;
  const nextUnignored = { ...state.activity.unignoredRevisions };
  let ignoredChanged = false;
  let unignoredChanged = false;
  let becameIgnored = false;
  let delayedPreClearIgnore = false;

  const recordUnignore = (userId: number, revision: number) => {
    if ((nextUnignored[userId] ?? -1) < revision) {
      nextUnignored[userId] = revision;
      unignoredChanged = true;
    }

    if (nextIgnored[userId] !== undefined && nextIgnored[userId] <= revision) {
      const { [userId]: _retired, ...rest } = nextIgnored;

      nextIgnored = rest;
      ignoredChanged = true;
    }
  };

  if (explicitChange !== undefined) {
    if (explicitChange.ignored) {
      if (!isIgnored(previousIgnores, explicitChange.userId, false)) {
        nextIgnored = { ...nextIgnored, [explicitChange.userId]: explicitChange.revision };
        ignoredChanged = true;
        becameIgnored = true;
      }

      if (
        state.activity.allReadWatermark !== null &&
        explicitChange.revision <= state.activity.allReadWatermark.revision
      ) {
        delayedPreClearIgnore = true;
      }
    } else {
      recordUnignore(explicitChange.userId, explicitChange.revision);
    }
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

  for (const [idStr, entry] of Object.entries(state.ignores.people)) {
    if (entry.ignored && !isIgnored(previousIgnores, Number(idStr), false)) {
      becameIgnored = true;
    }
  }

  const newlyIgnoredAfterBulkClear = becameIgnored && state.activity.allReadWatermark !== null;

  let lists = state.activity.lists;

  if (becameIgnored) {
    const hiddenIds = Object.values(state.activity.items)
      .filter((item) => !visibleInActivityLists(state, item))
      .map((item) => item.id);

    if (hiddenIds.length > 0) {
      lists = eachPaged(lists, (list) => hiddenIds.reduce(pagedWithout, list));
    }
  }

  if (unignoredChanged || newlyIgnoredAfterBulkClear || delayedPreClearIgnore) {
    lists = eachPaged(lists, (list, key) => {
      const parsed = parseListKey(key);

      if (parsed === null) {
        return list;
      }

      if (unignoredChanged) {
        return pagedStale(list);
      }

      if (parsed.status === "unread" && (parsed.tab === "all" || parsed.tab === "reminders")) {
        return pagedStale(list);
      }

      return list;
    });
  }

  if (!ignoredChanged && !unignoredChanged && lists === state.activity.lists) {
    return state;
  }

  return withActivity(state, {
    ...state.activity,
    ignoredRevisions: ignoredChanged ? nextIgnored : state.activity.ignoredRevisions,
    unignoredRevisions: unignoredChanged ? nextUnignored : state.activity.unignoredRevisions,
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
  const bulkInferredReadRevisions = withoutBulkInferred(activity.bulkInferredReadRevisions, id);

  return withActivity(
    state,
    withCounts(
      {
        ...activity,
        items,
        versions,
        itemRevisions,
        readItemWatermarks,
        bulkInferredReadRevisions,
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
    itemRevisions: kept(activity.itemRevisions),
    readItemWatermarks: kept(activity.readItemWatermarks),
    bulkInferredReadRevisions: kept(activity.bulkInferredReadRevisions),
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
    case "agent_approval":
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
