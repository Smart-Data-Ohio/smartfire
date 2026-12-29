/**
 * Which reply's memberships the store keeps. Two things make a reply's membership older than the
 * store's:
 *
 * - A change here after it was asked for: a `thread.read` or `thread.unread`, a mark-read, a
 *   follow or leave, a removal. Each of those advances the `membershipClock`, and a request takes
 *   the clock as its mark when sent (`ThreadRead.mark`).
 * - Another reply installed first that was asked for later. Each reply records the order its
 *   request was sent in (`ThreadRead.at`) per thread, so an older one landing after it is dropped.
 *
 * Replies themselves don't advance the clock: two requests sent with nothing changing in between
 * share a mark, and whichever landed first would otherwise drop the other.
 */
import { nextObservation } from "../lib/request-observation.ts";
import type { ThreadMembership } from "./model.ts";
import type { State } from "./state.ts";

/** When a request for memberships was sent: the `membershipClock` then, and its send order. */
export interface MembershipRead {
  readonly mark: number;
  readonly at: number;
}

export interface ThreadRead extends MembershipRead {
  readonly since: number;
}

export function captureThreadRead(state: State): ThreadRead {
  return { at: nextObservation(), since: state.removalCount, mark: state.membershipClock };
}

/** Records that the memberships of `threadIds` changed here now, held or not. */
export function noteMembershipChanges(state: State, threadIds: Iterable<number>): State {
  const ids = [...threadIds];

  if (ids.length === 0) {
    return state;
  }

  const clock = state.membershipClock + 1;

  return {
    ...state,
    membershipClock: clock,
    membershipChanges: {
      ...state.membershipChanges,
      ...Object.fromEntries(ids.map((id) => [id, clock])),
    },
  };
}

/** The thread's membership changed here after a request marked `mark` was sent. */
export function membershipChangedSince(state: State, threadId: number, mark: number): boolean {
  return (state.membershipChanges[threadId] ?? 0) > mark;
}

/** Nothing here and no reply asked for later replaced the thread's membership since `read`. */
export function membershipCurrent(state: State, threadId: number, read: MembershipRead): boolean {
  return (
    !membershipChangedSince(state, threadId, read.mark) &&
    (state.membershipReadAt[threadId] ?? 0) <= read.at
  );
}

/**
 * Installs a reply's memberships, except those that `membershipCurrent` says are older than the
 * store's. Without a `read` (a reply whose send wasn't recorded) every one is installed, as if
 * asked for now.
 */
export function installMemberships(
  state: State,
  memberships: readonly (readonly [number, ThreadMembership | null])[],
  read: MembershipRead | undefined,
): State {
  const fresh =
    read === undefined
      ? memberships
      : memberships.filter(([threadId]) => membershipCurrent(state, threadId, read));

  if (fresh.length === 0) {
    return state;
  }

  const at = read?.at ?? nextObservation();

  return {
    ...state,
    threadMemberships: { ...state.threadMemberships, ...Object.fromEntries(fresh) },
    membershipReadAt: {
      ...state.membershipReadAt,
      ...Object.fromEntries(fresh.map(([threadId]) => [threadId, at])),
    },
  };
}
