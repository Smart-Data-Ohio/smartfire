/**
 * Joins and leaves aren't published, so a membership gained elsewhere (a join in another tab, a
 * direct room's enrollment) reaches this tab only as a `thread.unread`. When the store holds no
 * membership for the thread, or holds `null` (a leave here, or a list's "not a member"), it can't
 * tell such an unread from one sent before a leave here, so it asks the server for the viewer's
 * membership. A leave, read or removal here while the answer is on its way is newer than the
 * answer, and so is a membership from a reply asked for after it, so neither is replaced (see
 * `reconcileThreadMembership`).
 */
import { Effect } from "effect";
import { membershipChangedSince } from "../store/membership-changes.ts";
import type { SyncEvent } from "../store/model.ts";
import type { State } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { removedSince } from "../store/threads.ts";
import { captureWorkRead } from "../store/work.ts";
import { refetchThread } from "./settle.ts";

/** How many answers are asked for while changes here keep overtaking them. */
export const MAX_RECONCILE_ATTEMPTS = 3;

/** Threads whose membership is being asked for. */
const asking = new Set<number>();

/**
 * The threads a batch's `thread.unread` events left unplaced: the store held no membership or a
 * `null` one before the batch, and they weren't removed.
 */
export function unreadsToReconcile(
  before: State,
  after: State,
  events: readonly SyncEvent[],
): number[] {
  const ids = new Set<number>();

  for (const event of events) {
    if (event.type !== "thread.unread" || event.data.refreshOnly) {
      continue;
    }

    const { threadId } = event.data;

    if (
      before.threadMemberships[threadId] == null &&
      after.removedThreads[threadId] === undefined
    ) {
      ids.add(threadId);
    }
  }

  return [...ids];
}

/**
 * Asks for the viewer's membership in `threadId` and installs it, unless something here overtook
 * the answer. A change the server already made (an event, a join or leave's reply) means asking
 * again gets a fresher answer; a read here is marked at once and sent after, so asking again could
 * beat it to the server, and the read stands. A 404 (removed, or out of reach) changes nothing.
 */
export const reconcileMembership = Effect.fn("threads.reconcileMembership")(function* (
  threadId: number,
) {
  if (asking.has(threadId)) {
    return;
  }

  asking.add(threadId);

  yield* askUntilPlaced(threadId).pipe(Effect.ensuring(Effect.sync(() => asking.delete(threadId))));
});

const askUntilPlaced = Effect.fnUntraced(function* (threadId: number) {
  for (let attempt = 1; attempt <= MAX_RECONCILE_ATTEMPTS; attempt += 1) {
    const read = captureWorkRead(store.getState());
    const detail = yield* refetchThread(threadId);
    const state = store.getState();

    if (detail === null || removedSince(state, threadId, read.since)) {
      return;
    }

    // Only a change here makes the answer stale enough to ask again; another reply's membership
    // doesn't (the newer of the two stays).
    if (!membershipChangedSince(state, threadId, read.mark)) {
      mutations.reconcileThreadMembership(threadId, detail.membership, read);

      return;
    }

    const held = state.threadMemberships[threadId];

    if (held != null && held.unreadAt === null) {
      return;
    }
  }
});
