/**
 * The viewer's memberships in a room's active threads, fetched when the room opens. Without them
 * the store can't tell a followed thread from a stranger's, and reply indicators couldn't show the
 * unread dot on threads that went unread before the room opened (a later `thread.unread` brings a
 * membership the store lacks). The Threads pane's own list (`roomThreads`) is left alone.
 */
import { Effect } from "effect";
import * as api from "../api/thread-endpoints.ts";
import type { ThreadList } from "../gen/ThreadList.ts";
import { installMemberships, type MembershipRead } from "../store/membership-changes.ts";
import { mergeUserList } from "../store/ordering.ts";
import type { State } from "../store/state.ts";
import { store } from "../store/store.ts";
import { uncertainSince } from "../store/threads.ts";
import { captureWorkRead } from "../store/work.ts";

/**
 * Adds what the store doesn't know yet: thread records it lacks (a held record may be newer) and
 * memberships it has never seen (a held one came from the pane or an event, so it's fresher).
 * `since` is the `removalCount` when the list was asked for, so a thread removed since stays out;
 * `read` is when it was asked for, so a membership that changed since (a `thread.read` for one the
 * store didn't hold) stays out too, as the list's is older (see `installMemberships`).
 */
export function mergeThreadSummaries(
  state: State,
  list: ThreadList,
  since: number,
  read: MembershipRead,
): State {
  const known = list.threads.filter(
    ({ thread }) =>
      state.removedThreads[thread.id] === undefined && !uncertainSince(state, thread.id, since),
  );

  const fresh = known.filter((summary) => state.threads[summary.thread.id] === undefined);

  const installed = installMemberships(
    state,
    known
      .filter(({ thread }) => !(thread.id in state.threadMemberships))
      .map(({ thread, membership }) => [thread.id, membership] as const),
    read,
  );

  if (fresh.length === 0 && installed === state) {
    return state;
  }

  return {
    ...installed,
    users: mergeUserList(state.users, list.users),
    threads: {
      ...state.threads,
      ...Object.fromEntries(fresh.map((summary) => [summary.thread.id, summary.thread])),
    },
  };
}

/** Loads the room's active threads and merges the viewer's memberships; failures are quiet. */
export const prefetchMemberships = Effect.fn("threads.prefetchMemberships")(function* (
  roomId: number,
) {
  const read = captureWorkRead(store.getState());

  yield* api.threads(roomId, "active").pipe(
    Effect.tap((list) =>
      Effect.sync(() =>
        store.setState((state) => mergeThreadSummaries(state, list, read.since, read), true),
      ),
    ),
    Effect.catch((error) => Effect.logDebug("thread prefetch failed", error.message)),
  );
});
