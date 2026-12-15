import { describe, expect, it } from "vitest";
import { userFixture } from "../api/testing.ts";
import { reconcileAgentBadges } from "./agents.ts";
import { mergeUsers } from "./reducers.ts";
import { pruneTouches, touchRows } from "./row-touches.ts";
import { settleWith } from "./settle.ts";
import { initialState, type State } from "./state.ts";

/** The store's settle over the real steps, counting how often each one runs. */
function counted(oldest: () => number | undefined) {
  const runs = { prune: 0, badges: 0 };

  const settle = settleWith(
    {
      pruneTouches: (state, ticket) => {
        runs.prune += 1;

        return pruneTouches(state, ticket);
      },
      reconcileAgentBadges: (state) => {
        runs.badges += 1;

        return reconcileAgentBadges(state);
      },
    },
    oldest,
  );

  return { runs, settle };
}

describe("settling a change", () => {
  it("checks agent badges only when the people or the agents' statuses change", () => {
    const { runs, settle } = counted(() => undefined);
    let state = settle(mergeUsers(initialState, [userFixture(1), userFixture(2)]));

    expect(runs.badges).toBe(1);

    // Changes elsewhere in the store don't scan every person again.
    const unrelated = (held: State): State => ({
      ...held,
      sidebar: { ...held.sidebar, status: "loading" },
    });

    state = settle(unrelated(state));
    state = settle(unrelated(state));
    expect(runs.badges).toBe(1);

    state = settle(mergeUsers(state, [userFixture(3)]));
    expect(runs.badges).toBe(2);
    expect(Object.keys(state.users)).toHaveLength(3);
  });

  it("prunes row touches only when they or the oldest request in flight moved", () => {
    let oldest: number | undefined;
    const { runs, settle } = counted(() => oldest);
    let state = settle(initialState);

    state = settle({ ...state, sidebar: { ...state.sidebar, status: "loading" } });
    expect(runs.prune).toBe(1);

    // A request in flight: a touch after its ticket is kept, and pruned once it settles.
    oldest = state.rowTouches.clock;
    state = settle(touchRows(state, [7]));
    expect(runs.prune).toBe(2);
    expect(state.rowTouches.at[7]).toBeDefined();

    state = settle({ ...state, sidebar: { ...state.sidebar, status: "ready" } });
    expect(runs.prune).toBe(2);

    oldest = undefined;
    state = settle(state);
    expect(runs.prune).toBe(3);
    expect(state.rowTouches.at[7]).toBeUndefined();
  });
});
