import { describe, expect, it } from "vitest";
import type { UserPresence } from "./model.ts";
import { applyEvents, setPresence } from "./reducers.ts";
import { initialState } from "./state.ts";

const online: UserPresence = { userId: 7, presence: "online", statusText: null };

const other: UserPresence = { userId: 8, presence: "idle", statusText: "Reading" };

describe("repeated presence heartbeats", () => {
  it("keeps the store and presence entries unchanged for an identical sync event", () => {
    const state = setPresence(initialState, [online, other]);

    const next = applyEvents(
      state,
      [{ seq: 2, topic: "user", type: "presence", data: { ...online } }],
      0,
    );

    expect(next).toBe(state);
    expect(next.presence[7]).toBe(state.presence[7]);
    expect(next.presence[8]).toBe(state.presence[8]);
  });

  it("applies a changed presence while preserving the other person's entry", () => {
    const state = setPresence(initialState, [online, other]);
    const next = setPresence(state, [{ ...online, presence: "idle" }, { ...other }]);

    expect(next.presence[7]?.presence).toBe("idle");
    expect(next.presence[8]).toBe(state.presence[8]);
  });

  it("applies status text changes even when the presence stays online", () => {
    const state = setPresence(initialState, [online]);
    const changed = { ...online, statusText: "Back at my desk" };

    expect(setPresence(state, [changed]).presence[7]).toEqual(changed);
  });

  it("ignores an older HTTP snapshot for a user whose presence changed while it was in flight", () => {
    const booted = setPresence(initialState, [
      { userId: 7, presence: "offline", statusText: null },
    ]);

    const since = booted.presenceClock;

    const live = applyEvents(
      booted,
      [{ seq: 3, topic: "user", type: "presence", data: { ...online, presence: "dnd" } }],
      0,
    );

    const afterStale = setPresence(
      live,
      [{ userId: 7, presence: "offline", statusText: null }, other],
      since,
    );

    expect(afterStale.presence[7]?.presence).toBe("dnd");
    expect(afterStale.presence[8]).toEqual(other);
  });

  it("applies a fresh HTTP snapshot when no live presence change arrived meanwhile", () => {
    const booted = setPresence(initialState, [
      { userId: 7, presence: "offline", statusText: null },
    ]);

    const since = booted.presenceClock;
    const refreshed = setPresence(booted, [online], since);

    expect(refreshed.presence[7]).toEqual(online);
  });
});
