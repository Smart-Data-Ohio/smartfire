/**
 * When the viewer's thread memberships last changed here. A request for memberships (a room's
 * thread list, a thread's detail, a board's listing, a membership check, a room's prefetch) takes
 * the `membershipClock` as its mark when sent (`WorkRead.mark` for the loaders that `settled`
 * runs); whatever changed after that mark (a `thread.read` or `thread.unread`, a mark-read, a
 * leave, a removal, another reply landing) is newer than its reply, which then leaves that
 * thread's membership alone.
 */
import type { ThreadMembership } from "./model.ts";
import type { State } from "./state.ts";

/** Records that the memberships of `threadIds` changed now, held or not. */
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

/** The thread's membership changed after a request marked `mark` was sent. */
export function membershipChangedSince(state: State, threadId: number, mark: number): boolean {
  return (state.membershipChanges[threadId] ?? 0) > mark;
}

/**
 * Installs a reply's memberships and notes them, except those that changed here after `mark`,
 * the `membershipClock` when its request was sent: the store's are newer. Without a mark (a
 * reply whose send wasn't recorded) every one is installed.
 */
export function installMemberships(
  state: State,
  memberships: readonly (readonly [number, ThreadMembership | null])[],
  mark: number | undefined,
): State {
  const fresh =
    mark === undefined
      ? memberships
      : memberships.filter(([threadId]) => !membershipChangedSince(state, threadId, mark));

  if (fresh.length === 0) {
    return state;
  }

  return {
    ...noteMembershipChanges(
      state,
      fresh.map(([threadId]) => threadId),
    ),
    threadMemberships: { ...state.threadMemberships, ...Object.fromEntries(fresh) },
  };
}
