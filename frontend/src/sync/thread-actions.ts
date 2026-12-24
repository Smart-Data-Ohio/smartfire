/**
 * Threads as Effect programs: open one in the pane (subscribe, header, newest replies), page
 * through its replies, start one, rename/close/lock it, follow it and mark it read, and list a
 * room's threads.
 */
import { Effect, Result } from "effect";
import { ThreadAccess } from "../api/errors.ts";
import * as api from "../api/thread-endpoints.ts";
import type { CreateMessage } from "../gen/CreateMessage.ts";
import type { CreateThread } from "../gen/CreateThread.ts";
import type { ThreadAccessRefusal } from "../gen/ThreadAccessRefusal.ts";
import type { ThreadFilter } from "../gen/ThreadFilter.ts";
import type { ThreadInvolvement } from "../gen/ThreadInvolvement.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import type { ThreadVisibility } from "../gen/ThreadVisibility.ts";
import type { UpdateThread } from "../gen/UpdateThread.ts";
import { uuid7 } from "../lib/uuid7.ts";
import { mutations, store } from "../store/store.ts";
import { setThreadUnread } from "../store/threads.ts";
import { firstPages } from "./pages.ts";
import { paneProblem, refetchThread, settled, settledDetail } from "./settle.ts";
import {
  beginThreadLoad,
  finishThreadLoad,
  isGoneFocus,
  isLatestThreadLoad,
  loadThreadHeader,
  openAtNewest,
} from "./thread-loads.ts";
import { Topics } from "./topics.ts";
import { Typing } from "./typing.ts";

export const threadTopic = (threadId: number) => `thread:${threadId}`;

export { UNSETTLED } from "./settle.ts";

/**
 * Loads the thread's header and its newest replies (or those around `focusMessageId`, a reply's
 * permalink) into the pane. Errors land in the store.
 */
const loadPane = Effect.fnUntraced(function* (threadId: number, focusMessageId: number | null) {
  const load = beginThreadLoad(threadId, focusMessageId);

  mutations.setThreadPaneLoading(threadId);
  mutations.setThreadPageLoading(threadId, "newer");
  mutations.setThreadPageReplacing(threadId);

  const [detail, page] = yield* Effect.all(
    [
      loadThreadHeader(threadId, load),
      Effect.result(
        api.threadMessages(threadId, focusMessageId === null ? null : { around: focusMessageId }),
      ),
    ],
    { concurrency: 2 },
  ).pipe(
    // Interrupted before the window lands. A later load owns the flag, so only this one clears it.
    Effect.onInterrupt(() =>
      Effect.sync(() => {
        if (isLatestThreadLoad(threadId, load)) {
          mutations.clearThreadPageLoading(threadId, "replace");
        }
      }),
    ),
  );

  // A newer load (a resync, or another Try again) decides what the pane shows.
  if (!isLatestThreadLoad(threadId, load)) {
    return;
  }

  const problem = paneProblem(detail);

  if (problem !== null) {
    mutations.setThreadPaneError(threadId, problem);
    mutations.setThreadPageFailed(threadId);

    return;
  }

  if (Result.isSuccess(page)) {
    mutations.applyThreadPage(threadId, page.success, "replace");
    // Only now is a permalink's reply in view; until then a later load still opens around it.
    finishThreadLoad(threadId, load);
  } else if (focusMessageId !== null && isGoneFocus(page.failure)) {
    yield* openAtNewest(threadId, load);
  } else {
    mutations.setThreadPageFailed(threadId);
  }
});

/**
 * The room a thread lives in, for a link that names only the thread: the store's copy when it
 * holds the thread, else the server's (`GET /threads/:id`, which 404s unless the viewer can see it).
 */
export const locate = Effect.fn("threads.locate")(function* (threadId: number) {
  const held = store.getState().threads[threadId];

  if (held !== undefined) return held.roomId;

  return (yield* api.thread(threadId)).thread.roomId;
});

/** The thread's detail (`GET /threads/:id`), for a resolver that needs more than its room. */
export const read = Effect.fn("threads.read")(function* (threadId: number) {
  return yield* api.thread(threadId);
});

/** Subscribes to the thread, then loads its header and newest replies (or those around a reply). */
export const open = Effect.fn("threads.open")(function* (
  threadId: number,
  focusMessageId: number | null = null,
) {
  const topics = yield* Topics;

  yield* topics.acquire(threadTopic(threadId));
  yield* loadPane(threadId, focusMessageId);
});

/** Loads an open pane again after an error, resubscribing in case access was denied. */
export const reload = Effect.fn("threads.reload")(function* (
  threadId: number,
  focusMessageId: number | null = null,
) {
  if (store.getState().threadPanes[threadId]?.status === "error") {
    const topics = yield* Topics;

    yield* topics.forgetRejected(threadTopic(threadId));
  }

  yield* loadPane(threadId, focusMessageId);
});

/** Leaves the pane: releases the topic and stops typing there. */
export const close = Effect.fn("threads.close")(function* (threadId: number) {
  const topics = yield* Topics;
  const typing = yield* Typing;

  yield* typing.set(threadTopic(threadId), false);
  yield* topics.release(threadTopic(threadId));
});

const loadPage = Effect.fnUntraced(function* (threadId: number, direction: "older" | "newer") {
  const timeline = store.getState().threadTimelines[threadId];

  if (timeline === undefined) {
    return;
  }

  const from = direction === "older" ? timeline.before : timeline.after;
  const busy = direction === "older" ? timeline.loadingOlder : timeline.loadingNewer;

  if (from === null || busy) {
    return;
  }

  // A replace bumps this id. A late page, error, or interrupt is dropped once it no longer matches.
  const request = mutations.setThreadPageLoading(threadId, direction);

  yield* api
    .threadMessages(threadId, direction === "older" ? { before: from } : { after: from })
    .pipe(
      Effect.tap((page) =>
        Effect.sync(() => mutations.applyThreadPage(threadId, page, direction, request)),
      ),
      Effect.catch(() =>
        Effect.sync(() => mutations.setThreadPageFailed(threadId, direction, request)),
      ),
      Effect.onInterrupt(() =>
        Effect.sync(() => mutations.clearThreadPageLoading(threadId, direction, request)),
      ),
    );
});

/** The replies before the loaded window. */
export const loadOlder = Effect.fn("threads.loadOlder")(function* (threadId: number) {
  yield* loadPage(threadId, "older");
});

/** The replies after the loaded window. */
export const loadNewer = Effect.fn("threads.loadNewer")(function* (threadId: number) {
  yield* loadPage(threadId, "newer");
});

/** The first reply of a new thread. Drive ids are sent only when the composer attached some. */
function threadMessage(
  options: {
    readonly attachmentSignedId?: string | null;
    readonly attachmentSignedIds?: readonly string[];
    readonly attachmentSpoilers?: readonly boolean[];
    readonly clientMessageId?: string;
    readonly driveFileIds?: readonly string[];
    readonly gifSlug?: string | undefined;
    readonly stickerId?: number | null;
  },
  markdown: string,
) {
  const message: CreateMessage = {
    clientMessageId: options.clientMessageId ?? uuid7(Date.now()),
    markdownSource: markdown,
    replyToMessageId: null,
    replyNotifyAuthor: null,
    attachmentSignedId: options.attachmentSignedId ?? null,
  };

  if (options.attachmentSpoilers !== undefined) {
    // The server counts a GIF as one file and wants one flag per file, the GIF last: flags
    // covering only the uploads gain the GIF's (never a spoiler). No flags at all stay out,
    // which the server also fills with `false`.
    const uploads =
      (options.attachmentSignedIds?.length ?? 0) +
      (options.attachmentSignedId == null || options.attachmentSignedId === "" ? 0 : 1);

    message.attachmentSpoilers =
      options.gifSlug !== undefined && options.attachmentSpoilers.length === uploads
        ? [...options.attachmentSpoilers, false]
        : [...options.attachmentSpoilers];
  }

  const attachmentSignedIds = options.attachmentSignedIds;

  if (attachmentSignedIds !== undefined && attachmentSignedIds.length > 0) {
    message.attachmentSignedIds = [...attachmentSignedIds];
  }

  const driveFileIds = options.driveFileIds;

  if (driveFileIds !== undefined && driveFileIds.length > 0) {
    message.driveFileIds = [...driveFileIds];
  }

  if (options.gifSlug !== undefined) {
    message.gifSlug = options.gifSlug;
  }

  if (options.stickerId != null) message.stickerId = options.stickerId;

  return message;
}

/**
 * Starts a thread on `parentMessageId` with its first reply; answers the new thread's id so the
 * pane can move to it. A private thread is fixed as private from the start. Pass the same `clientMessageId` when retrying: the server answers the
 * thread the first attempt made instead of starting a second one.
 */
export const create = Effect.fn("threads.create")(function* (
  roomId: number,
  parentMessageId: number,
  markdown: string,
  options: {
    readonly name?: string | null;
    readonly attachmentSignedId?: string | null;
    readonly attachmentSignedIds?: readonly string[];
    readonly attachmentSpoilers?: readonly boolean[];
    readonly clientMessageId?: string;
    readonly driveFileIds?: readonly string[];
    readonly gifSlug?: string | undefined;
    readonly stickerId?: number | null;
    readonly visibility?: ThreadVisibility;
  } = {},
) {
  const body: CreateThread = {
    parentMessageId,
    name: options.name ?? null,
    message: threadMessage(options, markdown),
  };

  // Left out for a public thread, as the server defaults it.
  if (options.visibility === "private") {
    body.visibility = "private";
  }

  const reply = yield* settled(
    api.createThread(roomId, body),
    (previous) =>
      refetchThread(previous.detail.thread.id).pipe(
        Effect.map((detail) => (detail === null ? null : { ...previous, detail })),
      ),
    (answer) => [answer.detail.thread.id],
    (answer, since, read) => mutations.threadCreated(answer, since, read),
  );

  return reply.answer.detail.thread.id;
});

/** Renames, sets the auto-archive duration, closes, reopens, locks or unlocks it. */
export const update = Effect.fn("threads.update")(function* (threadId: number, body: UpdateThread) {
  yield* settledDetail(api.updateThread(threadId, body), (detail, since, read) =>
    mutations.loadThreadDetail(detail, since, read),
  );
});

/** Deletes it on the server; its `thread.removed` takes it out of the store and the board. */
export const remove = Effect.fn("threads.remove")(function* (threadId: number) {
  yield* api.deleteThread(threadId);
});

/** Follows (`everything`), mentions-only, or leaves (`null`). */
export const follow = Effect.fn("threads.follow")(function* (
  threadId: number,
  involvement: ThreadInvolvement | null,
) {
  const reply = yield* api.joinThread(threadId, involvement);

  mutations.setThreadMembership(threadId, reply.membership);
});

/** Marks it read here at once, then on the server. */
export const markRead = Effect.fn("threads.markRead")(function* (threadId: number) {
  const membership = store.getState().threadMemberships[threadId];

  if (membership == null || membership.unreadAt === null) {
    return;
  }

  store.setState((state) => setThreadUnread(state, threadId, null), true);

  yield* api.markThreadRead(threadId).pipe(
    Effect.tap((reply) =>
      Effect.sync(() => mutations.setThreadMembership(threadId, reply.membership)),
    ),
    Effect.catch((error) => Effect.logWarning("thread mark read failed", error.message)),
  );
});

const listedIds = (pages: readonly ThreadList[]) =>
  pages.flatMap((page) => page.threads.map(({ thread }) => thread.id));

/** The room's threads for one filter (the Threads pane), as many pages of them as are shown. */
export const list = Effect.fn("threads.list")(function* (roomId: number, filter: ThreadFilter) {
  mutations.setThreadListLoading(roomId, filter);

  const ask = firstPages(store.getState().roomThreads[roomId]?.pages ?? 1, (before) =>
    api.threads(roomId, filter, before),
  );

  yield* settled(
    ask,
    () => ask,
    listedIds,
    (pages, since, read) => {
      let before: string | null = null;

      for (const page of pages) {
        mutations.loadThreadList(roomId, filter, page, since, read, before);
        before = page.nextCursor;
      }
    },
  ).pipe(
    Effect.tap((reply) =>
      Effect.sync(() => {
        if (reply.outcome !== "installed") {
          mutations.setThreadListFailed(roomId, filter);
        }
      }),
    ),
    Effect.catch(() => Effect.sync(() => mutations.setThreadListFailed(roomId, filter))),
  );
});

/** The next page of the Threads pane's list, if there is one and none is on its way. */
export const loadMoreThreads = Effect.fn("threads.loadMore")(function* (roomId: number) {
  const held = store.getState().roomThreads[roomId];

  if (held === undefined || held.status !== "ready" || held.more === "loading") {
    return;
  }

  const { filter, nextCursor } = held;

  if (nextCursor === null) {
    return;
  }

  mutations.setThreadListMore(roomId, filter, nextCursor, "loading");

  const ask = Effect.map(api.threads(roomId, filter, nextCursor), (page) => [page]);
  const failed = () => mutations.setThreadListMore(roomId, filter, nextCursor, "failed");

  yield* settled(
    ask,
    () => ask,
    listedIds,
    ([page], since, read) => {
      if (page !== undefined) {
        mutations.loadThreadList(roomId, filter, page, since, read, nextCursor);
      }
    },
  ).pipe(
    Effect.tap((reply) =>
      Effect.sync(() => {
        if (reply.outcome !== "installed") {
          failed();
        }
      }),
    ),
    Effect.catch(() => Effect.sync(failed)),
  );
});

/** What each private-thread refusal tells the person who tried. */
export const THREAD_ACCESS_REFUSALS: Readonly<Record<ThreadAccessRefusal, string>> = {
  notPrivate: "This thread is public, so everyone in the room can already see it.",
  inviteForbidden: "You can't invite people to this thread.",
  removeForbidden: "Only the thread's creator and admins can remove people.",
  parentRoomRequired: "Only active members of this room can be added to the thread.",
  visibilityImmutable: "A thread can't switch between public and private after it starts.",
};

/** A private-thread refusal, worded for the person; any other failure as it came. */
const explained = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.mapError(effect, (error) =>
    error instanceof ThreadAccess
      ? new ThreadAccess({ reason: error.reason, message: THREAD_ACCESS_REFUSALS[error.reason] })
      : error,
  );

/** The people a private thread is shared with; their profiles land in the store. */
export const accessMembers = Effect.fn("threads.accessMembers")(function* (threadId: number) {
  const list = yield* explained(api.threadAccessMembers(threadId));

  mutations.mergeUsers(list.users);

  return list;
});

/** Shares a private thread with someone in its room; answers the members as they are now. */
export const invite = Effect.fn("threads.invite")(function* (threadId: number, userId: number) {
  const list = yield* explained(api.addThreadAccessMember(threadId, { userId }));

  mutations.mergeUsers(list.users);

  return list;
});

/**
 * Takes someone's access to a private thread away: the viewer's own is leaving it. Their
 * `thread.removed` then takes the thread out of their lists.
 */
export const removeMember = Effect.fn("threads.removeMember")(function* (
  threadId: number,
  userId: number,
) {
  yield* explained(api.removeThreadAccessMember(threadId, userId));
});
