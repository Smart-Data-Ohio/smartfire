/**
 * When the viewer's thread memberships last changed here. A request for memberships (a room's
 * thread list, a thread's detail) takes the `membershipClock` as its mark when sent; whatever
 * changed after that mark (a `thread.read`, a mark-read, a leave, a removal) is newer than its
 * reply, which then leaves that thread's membership alone.
 */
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
