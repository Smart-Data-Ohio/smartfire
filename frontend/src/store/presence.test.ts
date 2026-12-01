import { describe, expect, it } from "vitest";
import { meFixture } from "../api/testing.ts";
import type { UserPresence } from "./model.ts";
import { applyEvents, beginPresenceRead, setConnection, setPresence } from "./reducers.ts";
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

    const reading = beginPresenceRead(booted);
    const readGen = reading.presenceClock;

    const live = applyEvents(
      reading,
      [{ seq: 3, topic: "user", type: "presence", data: { ...online, presence: "dnd" } }],
      0,
    );

    const afterStale = setPresence(
      live,
      [{ userId: 7, presence: "offline", statusText: null }, other],
      readGen,
    );

    expect(afterStale.presence[7]?.presence).toBe("dnd");
    expect(afterStale.presence[8]).toEqual(other);
  });

  it("applies a fresh HTTP snapshot when no live presence change arrived meanwhile", () => {
    const booted = setPresence(initialState, [
      { userId: 7, presence: "offline", statusText: null },
    ]);

    const reading = beginPresenceRead(booted);
    const refreshed = setPresence(reading, [online], reading.presenceClock);

    expect(refreshed.presence[7]).toEqual(online);
  });

  it("ignores an older HTTP offline read after an identical live online heartbeat arrived", () => {
    const booted = setPresence(initialState, [online]);
    const reading = beginPresenceRead(booted);
    const readGen = reading.presenceClock;

    const live = applyEvents(
      reading,
      [{ seq: 3, topic: "user", type: "presence", data: { ...online } }],
      0,
    );

    expect(live.presence).toBe(reading.presence);
    expect(live.presence[7]).toBe(reading.presence[7]);

    const afterStale = setPresence(
      live,
      [{ userId: 7, presence: "offline", statusText: null }],
      readGen,
    );

    expect(afterStale.presence[7]?.presence).toBe("online");
  });

  it("lets a newer overlapping HTTP snapshot land even when an older HTTP read arrived first", () => {
    const booted = setPresence(initialState, [
      { userId: 7, presence: "offline", statusText: null },
    ]);

    const startedRead1 = beginPresenceRead(booted);
    const read1 = startedRead1.presenceClock;
    const startedRead2 = beginPresenceRead(startedRead1);
    const read2 = startedRead2.presenceClock;

    const afterRead1 = setPresence(
      startedRead2,
      [{ userId: 7, presence: "idle", statusText: null }],
      read1,
    );

    const afterRead2 = setPresence(afterRead1, [online], read2);

    expect(afterRead2.presence[7]).toEqual(online);

    // And in reverse order, an older read arriving after a newer read cannot overwrite it.
    const reverseRead2 = setPresence(startedRead2, [online], read2);

    const reverseRead1 = setPresence(
      reverseRead2,
      [{ userId: 7, presence: "offline", statusText: null }],
      read1,
    );

    expect(reverseRead1.presence[7]).toEqual(online);
  });

  it("drops self presence on disconnect and blocks pre-disconnect HTTP reads from restoring it", () => {
    const booted = setPresence(
      {
        ...initialState,
        connection: "online",
        me: { ...meFixture, user: { ...meFixture.user, id: 7 } },
      },
      [online, other],
    );

    const reading = beginPresenceRead(booted);
    const readGen = reading.presenceClock;
    const disconnected = setConnection(reading, "offline");

    expect(disconnected.presence[7]).toBeUndefined();
    expect(disconnected.presence[8]).toEqual(other);

    const afterStale = setPresence(disconnected, [online], readGen);

    expect(afterStale.presence[7]).toBeUndefined();
  });

  it("ignores HTTP self-presence snapshots started while disconnected while still applying others", () => {
    const disconnected = {
      ...initialState,
      connection: "reconnecting" as const,
      me: { ...meFixture, user: { ...meFixture.user, id: 7 } },
    };

    const reading = beginPresenceRead(disconnected);
    const next = setPresence(reading, [online, other], reading.presenceClock);

    expect(next.presence[7]).toBeUndefined();
    expect(next.presence[8]).toEqual(other);
  });

  it("preserves exact store identity across alternating identical live heartbeats when no HTTP read started", () => {
    const state1 = setPresence(initialState, [online]);
    const state2 = setPresence(state1, [other]);

    const next = applyEvents(
      state2,
      [{ seq: 4, topic: "user", type: "presence", data: { ...online } }],
      0,
    );

    expect(next).toBe(state2);
  });
});
