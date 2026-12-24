/** Reducers for threads: records, the viewer's memberships, panes, lists and indicators. */
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import type { ThreadIndicatorChanged } from "../gen/ThreadIndicatorChanged.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import { forgetActivityThread, markActivityStale } from "./activity.ts";
import { boardThreadChanged, mergeSteps, removeBoardPost } from "./boards.ts";
import { reconcileMessage } from "./cards.ts";
import { conversationKey } from "./conversations.ts";
import {
  installMemberships,
  type MembershipRead,
  noteMembershipChanges,
} from "./membership-changes.ts";
import { setSavedMark } from "./message-extras.ts";
import type { RoomKind, Thread, ThreadFilter, ThreadMembership } from "./model.ts";
import { mergeUserList } from "./ordering.ts";
import { dropSavedForMessage, markSavedStale } from "./saved-list.ts";
import { forgetScheduledThread, markScheduledStale } from "./scheduled.ts";
import type { State } from "./state.ts";

function matches(state: State, filter: ThreadFilter, thread: Thread): boolean {
  return filter === "following"
    ? state.threadMemberships[thread.id]?.involvement === "everything"
    : filter === "all" || thread.status === filter;
}

/** Most recently active first, then newest. */
export function byActivity(threads: State["threads"]) {
  return (left: number, right: number): number => {
    const a = threads[left];
    const b = threads[right];

    if (a === undefined || b === undefined) {
      return 0;
    }

    if (a.lastActivityAt !== b.lastActivityAt) {
      return a.lastActivityAt < b.lastActivityAt ? 1 : -1;
    }

    return b.id - a.id;
  };
}

/** A thread record (from `thread.created`, `thread.updated` or a reply): into the map and lists. */
export function upsertThread(state: State, thread: Thread): State {
  if (state.removedThreads[thread.id] !== undefined) {
    return state;
  }

  state = boardThreadChanged(state, thread);
  const threads = { ...state.threads, [thread.id]: thread };
  const list = state.roomThreads[thread.roomId];

  if (list === undefined) {
    return { ...state, threads };
  }

  const others = list.ids.filter((id) => id !== thread.id);

  const ids = matches(state, list.filter, thread)
    ? [...others, thread.id].sort(byActivity(threads))
    : others;

  return {
    ...state,
    threads,
    roomThreads: { ...state.roomThreads, [thread.roomId]: { ...list, ids } },
  };
}

/**
 * The thread may have been removed after a request sent at `since` (the `removalCount` then), so
 * its reply mustn't bring it back: its removal is newer, or a removal that may be its own has been
 * forgotten and the thread isn't held now.
 */
export function removedSince(state: State, threadId: number, since: number): boolean {
  const removed = state.removedThreads[threadId];

  if (removed !== undefined) {
    return removed > since;
  }

  return uncertainSince(state, threadId, since);
}

/**
 * A reply to a request sent at `since` can't tell whether `threadId` was removed meanwhile: no
 * removal of it is remembered, but removals after `since` have been forgotten and it isn't held.
 * The reducers drop such a thread; the actions ask again first (see `settled`), since a fresh
 * request's `since` is past every forgotten removal.
 */
export function uncertainSince(state: State, threadId: number, since: number): boolean {
  return (
    state.removedThreads[threadId] === undefined &&
    since < state.forgottenRemoval &&
    state.threads[threadId] === undefined
  );
}

/** Forgets that `threadId` was removed: a reply to a request sent after the removal showed it. */
export function revive(state: State, threadId: number, since: number): State {
  const removed = state.removedThreads[threadId];

  if (removed === undefined || removed > since) {
    return state;
  }

  const { [threadId]: _lifted, ...removedThreads } = state.removedThreads;

  return { ...state, removedThreads };
}

/** The most removals remembered; older ones only count through `forgottenRemoval`. */
export const MAX_REMOVED_THREADS = 500;

function tombstone(state: State, threadId: number): Partial<State> {
  const count = state.removalCount + 1;
  const entries = Object.entries({ ...state.removedThreads, [threadId]: count });

  if (entries.length <= MAX_REMOVED_THREADS) {
    return { removedThreads: Object.fromEntries(entries), removalCount: count };
  }

  const newest = entries.sort(([, a], [, b]) => b - a);
  const dropped = newest.slice(MAX_REMOVED_THREADS);

  return {
    removedThreads: Object.fromEntries(newest.slice(0, MAX_REMOVED_THREADS)),
    removalCount: count,
    forgottenRemoval: Math.max(state.forgottenRemoval, ...dropped.map(([, removal]) => removal)),
  };
}

/** What an open pane says once its thread is deleted. */
export const THREAD_DELETED = "This thread was deleted.";

/** What an open pane says once the viewer's access to a private thread is gone. */
export const THREAD_ACCESS_LOST = "You no longer have access to this private thread.";

/**
 * A moderator deleted the thread, or (`accessLost`, a `thread.removed` on the viewer's own `user`
 * topic) the viewer was removed from a private one or left it: it leaves the lists, its pane says
 * which, the indicator goes.
 */
export function removeThread(
  state: State,
  threadId: number,
  roomId: number,
  accessLost = false,
): State {
  return accessLost
    ? dropThread(forgetThreadContent(state, threadId, roomId), threadId, roomId, THREAD_ACCESS_LOST)
    : dropThread(state, threadId, roomId, THREAD_DELETED);
}

/**
 * What the viewer could read of a private thread they lost, wherever the store keeps it: its
 * replies and their window, the viewer's following and unread mark, its inbox items, saved replies,
 * its name for cross-room lists, who was typing there, and what the viewer's scheduled replies
 * there quote. The server stops listing all of it, so nothing of the thread stays on screen. The
 * viewer's own replies still on their way, and their scheduled text, stay.
 */
function forgetThreadContent(state: State, threadId: number, roomId: number): State {
  const replies = Object.values(state.messages).filter((message) => message.threadId === threadId);

  const unsaved = replies.reduce(
    (held, { id }) => setSavedMark(dropSavedForMessage(held, id), id, null),
    forgetScheduledThread(forgetActivityThread(state, threadId), threadId),
  );

  const gone = new Set(replies.map(({ id }) => id));
  const { [threadId]: _timeline, ...threadTimelines } = unsaved.threadTimelines;
  const { [threadId]: _membership, ...threadMemberships } = unsaved.threadMemberships;
  const { [threadId]: _readAt, ...membershipReadAt } = unsaved.membershipReadAt;
  const nameKey = conversationKey(roomId, threadId);
  const { [nameKey]: _name, ...conversationNames } = unsaved.conversationNames;
  const { [`thread:${threadId}`]: _typists, ...typing } = unsaved.typing;

  return noteMembershipChanges(
    {
      ...unsaved,
      messages: Object.fromEntries(
        Object.entries(unsaved.messages).filter(([id]) => !gone.has(Number(id))),
      ),
      threadTimelines,
      threadMemberships,
      membershipReadAt,
      conversationNames,
      typing,
    },
    [threadId],
  );
}

/** Out of the lists, the board and work; an open pane says `gone`; a tombstone keeps it out. */
function dropThread(state: State, threadId: number, roomId: number, gone: string): State {
  const thread = state.threads[threadId];
  const { [threadId]: _gone, ...threads } = state.threads;
  const list = state.roomThreads[roomId];
  const parentId = thread?.parentMessageId ?? null;
  const parent = parentId === null ? undefined : state.messages[parentId];
  const { [threadId]: _detail, ...details } = state.work.details;
  const { [threadId]: _facts, ...heldFacts } = state.work.heldFacts;
  const { [threadId]: _overlay, ...overlays } = state.work.overlays;

  return {
    ...removeBoardPost(state, roomId, threadId),
    ...tombstone(state, threadId),
    work: {
      ...state.work,
      details,
      heldFacts,
      overlays,
      lists: Object.fromEntries(
        Object.entries(state.work.lists).map(([filter, list]) => [
          filter,
          { ...list, rows: list.rows.filter(({ thread }) => thread.id !== threadId) },
        ]),
      ),
    },
    threads,
    // Only a pane someone opened says so; others aren't kept for every removal.
    threadPanes:
      state.threadPanes[threadId] === undefined
        ? state.threadPanes
        : {
            ...state.threadPanes,
            [threadId]: {
              status: "error",
              error: gone,
              permissions: null,
              work: null,
              workFacts: null,
            },
          },
    roomThreads:
      list === undefined
        ? state.roomThreads
        : {
            ...state.roomThreads,
            [roomId]: { ...list, ids: list.ids.filter((id) => id !== threadId) },
          },
    messages:
      parent === undefined
        ? state.messages
        : { ...state.messages, [parent.id]: { ...parent, thread: null } },
  };
}

/**
 * A private thread's `thread.updated` on the viewer's own `user` topic: the server sends those only
 * to people who can read it at the time, so after a removal it means the viewer was added back. The
 * tombstone lifts, so the update lands in the lists, and a pane that said access was lost shows as
 * loading while the engine loads it again. The inbox lists the loss redacted (scheduled replies'
 * quotes and sendability, saved replies, inbox items) reload when next shown, as only the server
 * can give those back.
 */
export function regainThread(state: State, thread: Thread): State {
  if (thread.visibility !== "private" || state.removedThreads[thread.id] === undefined) {
    return state;
  }

  const { [thread.id]: _lifted, ...removedThreads } = state.removedThreads;
  const pane = state.threadPanes[thread.id];
  const lists = markScheduledStale(markSavedStale(markActivityStale(state)));

  return {
    ...lists,
    removedThreads,
    threadPanes:
      pane === undefined || pane.error !== THREAD_ACCESS_LOST
        ? state.threadPanes
        : { ...state.threadPanes, [thread.id]: { ...pane, status: "loading", error: null } },
  };
}

/** The parent message's reply summary changed. */
export function setThreadIndicator(state: State, change: ThreadIndicatorChanged): State {
  const parent = state.messages[change.parentMessageId];

  if (parent === undefined) {
    return state;
  }

  return {
    ...state,
    messages: { ...state.messages, [parent.id]: { ...parent, thread: change.thread } },
  };
}

/**
 * The viewer's membership went unread (`unreadAt`) or read (`null`). An unknown membership stays
 * unknown, but the change is noted: a list or detail asked for before it must not bring back the
 * unread mark a read cleared.
 */
export function setThreadUnread(state: State, threadId: number, unreadAt: string | null): State {
  const membership = state.threadMemberships[threadId];
  const noted = noteMembershipChanges(state, [threadId]);

  if (membership == null || membership.unreadAt === unreadAt) {
    return noted;
  }

  return {
    ...noted,
    threadMemberships: { ...state.threadMemberships, [threadId]: { ...membership, unreadAt } },
  };
}

/**
 * A reply made the thread unread for the viewer. The server sends this only to members, so a
 * thread the store holds no membership for yet is one the viewer was enrolled in without hearing
 * of it (`thread.created` goes to the whole room): `everything` in a direct room, which follows
 * its threads, else `mentions`, as a mention brought them in. The engine then asks the server for
 * the real membership (see `thread-membership-sync.ts`). A known `null` stays until the server
 * answers: it may be a leave that an unread sent before it mustn't undo, or a membership gained
 * elsewhere (a join in another tab) that the store never heard of. The unread is still noted, so
 * an answer already on its way, asked for before it, is asked for again.
 */
export function receiveThreadUnread(
  state: State,
  threadId: number,
  roomId: number,
  unreadAt: string,
): State {
  const held = state.threadMemberships[threadId];

  if (held === null) {
    return noteMembershipChanges(state, [threadId]);
  }

  if (held !== undefined) {
    return setThreadUnread(state, threadId, unreadAt);
  }

  if (state.removedThreads[threadId] !== undefined) {
    return state;
  }

  const membership: ThreadMembership = {
    threadId,
    involvement: roomKindOf(state, roomId) === "direct" ? "everything" : "mentions",
    unreadAt,
    joinedAt: unreadAt,
  };

  return setThreadMembership(state, threadId, membership);
}

/** The room's kind as far as the store knows it: its sidebar row, its loaded page or a list. */
function roomKindOf(state: State, roomId: number): RoomKind | null {
  return (
    state.sidebar.rows[roomId]?.room.kind ??
    state.rooms[roomId]?.detail?.room.kind ??
    state.conversationNames[conversationKey(roomId, null)]?.roomKind ??
    null
  );
}

/**
 * The server's membership for a thread whose `thread.unread` the store couldn't place, from a
 * request sent at `since` (the `removalCount`) and `read`. It replaces the held one unless the
 * thread was removed since, its membership changed here since (a leave, a read), or a reply asked
 * for later already installed one: those are newer than the answer.
 */
export function reconcileThreadMembership(
  state: State,
  threadId: number,
  membership: ThreadMembership | null,
  since: number,
  read: MembershipRead,
): State {
  if (removedSince(state, threadId, since)) {
    return state;
  }

  return installMemberships(state, [[threadId, membership]], read);
}

/** The viewer joined, changed involvement or left (`null`), here or as a write's reply says. */
export function setThreadMembership(
  state: State,
  threadId: number,
  membership: ThreadMembership | null,
): State {
  return {
    ...noteMembershipChanges(state, [threadId]),
    threadMemberships: { ...state.threadMemberships, [threadId]: membership },
  };
}

export function setThreadPaneLoading(state: State, threadId: number): State {
  const pane = state.threadPanes[threadId];

  return {
    ...state,
    threadPanes: {
      ...state.threadPanes,
      [threadId]: {
        status: "loading",
        error: null,
        permissions: pane?.permissions ?? null,
        work: pane?.work ?? null,
        workFacts: pane?.workFacts ?? null,
      },
    },
  };
}

/** A failed load's error; a remembered `thread.removed` wins over whatever the load says. */
export function setThreadPaneError(state: State, threadId: number, error: string): State {
  const pane = state.threadPanes[threadId];

  return {
    ...state,
    threadPanes: {
      ...state.threadPanes,
      [threadId]: {
        status: "error",
        error:
          state.removedThreads[threadId] === undefined
            ? error
            : pane?.error === THREAD_ACCESS_LOST
              ? THREAD_ACCESS_LOST
              : THREAD_DELETED,
        permissions: pane?.permissions ?? null,
        work: pane?.work ?? null,
        workFacts: pane?.workFacts ?? null,
      },
    },
  };
}

/**
 * `GET /threads/:id` (or a write that answers the thread) landed: the record, the viewer's
 * membership, the parent and permissions. `since` is the `removalCount` when the request was
 * sent: a reply to a request sent after the thread's removal lifts it; an older one is dropped.
 * The membership goes in as `installMemberships` says for `read`, when the request was sent.
 * Agent steps merge with the ones held, by `updatedAt`, since `agent.steps` may be newer.
 */
export function loadThreadDetail(
  state: State,
  detail: ThreadDetail,
  since = state.removalCount,
  read?: MembershipRead,
): State {
  const threadId = detail.thread.id;

  if (removedSince(state, threadId, since)) {
    return state;
  }

  const revived = revive(state, threadId, since);
  const parent = detail.parentMessage;
  const held = parent === null ? undefined : state.messages[parent.id];
  const next = upsertThread(revived, detail.thread);
  const heldWork = state.threadPanes[threadId]?.work;

  const work =
    detail.work === null || heldWork == null
      ? detail.work
      : { ...detail.work, steps: mergeSteps(heldWork.steps, detail.work.steps) };

  const kept = parent === null ? undefined : reconcileMessage(held, parent, true);

  return {
    ...installMemberships(next, [[threadId, detail.membership]], read),
    users: mergeUserList(next.users, detail.users),
    messages:
      kept === undefined || kept === held ? next.messages : { ...next.messages, [kept.id]: kept },
    threadPanes: {
      ...next.threadPanes,
      [threadId]: {
        status: "ready",
        error: null,
        permissions: detail.permissions,
        work,
        workFacts: detail.thread.work,
      },
    },
  };
}

export function setThreadListLoading(state: State, roomId: number, filter: ThreadFilter): State {
  const list = state.roomThreads[roomId];
  const held = list?.filter === filter ? list : { ids: [], pages: 0, nextCursor: null };

  return {
    ...state,
    roomThreads: {
      ...state.roomThreads,
      [roomId]: {
        filter,
        ids: held.ids,
        status: "loading",
        pages: held.pages,
        nextCursor: held.nextCursor,
        more: "idle",
      },
    },
  };
}

/** The page after `before` is on its way, or failed; not if the list has moved on meanwhile. */
export function setThreadListMore(
  state: State,
  roomId: number,
  filter: ThreadFilter,
  before: string,
  more: "loading" | "failed",
): State {
  const list = state.roomThreads[roomId];

  if (list === undefined || list.filter !== filter || list.nextCursor !== before) {
    return state;
  }

  return { ...state, roomThreads: { ...state.roomThreads, [roomId]: { ...list, more } } };
}

export function setThreadListFailed(state: State, roomId: number, filter: ThreadFilter): State {
  const list = state.roomThreads[roomId];

  // A failure for a filter the pane has since left says nothing about the current one.
  if (list === undefined || list.filter !== filter) {
    return state;
  }

  return {
    ...state,
    roomThreads: { ...state.roomThreads, [roomId]: { ...list, status: "error" } },
  };
}

/**
 * `GET /rooms/:id/threads` landed for `filter`. `since` is the `removalCount` when it was sent: a
 * thread removed after that stays out, and one it shows that was removed before is back. The
 * memberships go in as `installMemberships` says for `read`, when the request was sent. With
 * `before`, it's the page after that cursor, and joins the list if that's still its next one.
 */
export function loadThreadList(
  state: State,
  roomId: number,
  filter: ThreadFilter,
  page: ThreadList,
  since: number,
  read?: MembershipRead,
  before: string | null = null,
): State {
  const list = {
    ...page,
    threads: page.threads.filter(({ thread }) => !removedSince(state, thread.id, since)),
  };

  state = list.threads.reduce((revived, { thread }) => revive(revived, thread.id, since), state);
  const current = state.roomThreads[roomId];

  // A response for a filter the pane has since left (an earlier tab answering late) still
  // teaches us its threads, but mustn't replace the current tab's list. Nor does a next page
  // join a list that is being read again: the reload would drop it.
  const stale =
    (current !== undefined && current.filter !== filter) ||
    (before !== null && (current?.status !== "ready" || current.nextCursor !== before));

  const threads = {
    ...state.threads,
    ...Object.fromEntries(list.threads.map((summary) => [summary.thread.id, summary.thread])),
  };

  const ids = list.threads.map((summary) => summary.thread.id);

  return {
    ...installMemberships(
      state,
      list.threads.map(({ thread, membership }) => [thread.id, membership] as const),
      read,
    ),
    users: mergeUserList(state.users, list.users),
    threads,
    roomThreads: stale
      ? state.roomThreads
      : {
          ...state.roomThreads,
          [roomId]: {
            filter,
            ids:
              before === null
                ? ids
                : [...new Set([...(current?.ids ?? []), ...ids])].sort(byActivity(threads)),
            status: "ready",
            pages: before === null ? 1 : (current?.pages ?? 0) + 1,
            nextCursor: list.nextCursor,
            more: "idle",
          },
        },
  };
}
