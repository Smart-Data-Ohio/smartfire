import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HuddleRing } from "../../gen/HuddleRing.ts";
import { ENDED_TIMEOUT_MS, IncomingCalls, RING_TIMEOUT_MS, ringStore } from "./ring.ts";

function ring(change: Partial<HuddleRing> = {}): HuddleRing {
  return {
    activityItemId: 41,
    event: "started",
    state: "unread",
    roomId: 5,
    roomName: "Maya Okafor",
    callerName: "Maya Okafor",
    silent: false,
    ...change,
  };
}

let log: string[] = [];

let callRoom: number | null = null;

const calls = new IncomingCalls({
  inCall: (roomId) => roomId === callRoom,
  startRinging: () => log.push("ring"),
  stopRinging: () => log.push("stop"),
  notify: () => {
    log.push("notify");

    return () => log.push("close");
  },
  notifyMissed: (entry) => log.push(`notifyMissed ${entry.callerName}`),
  answer: (id, action) => log.push(`answer ${id} ${action}`),
  join: (roomId) => log.push(`join ${roomId}`),
});

beforeEach(() => {
  vi.useFakeTimers();
  calls.reset();
  log = [];
  callRoom = null;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("an incoming call", () => {
  it("rings and notifies, and Join answers the item and joins", () => {
    calls.received(ring());

    expect(ringStore.getState().ring?.callerName).toBe("Maya Okafor");
    expect(log).toEqual(["ring", "notify"]);

    calls.join();
    expect(ringStore.getState().ring).toBeNull();
    expect(log).toContain("answer 41 handled");
    expect(log.at(-1)).toBe("join 5");
  });

  it("Dismiss marks the item read", () => {
    calls.received(ring());
    calls.dismiss();

    expect(log).toContain("answer 41 read");
    expect(log).not.toContain("join 5");
  });

  it("a ring without an item answers nothing", () => {
    calls.received(ring({ activityItemId: null }));
    calls.dismiss();

    expect(log.some((entry) => entry.startsWith("answer"))).toBe(false);
  });

  it("a silent ring shows without a sound", () => {
    calls.received(ring({ silent: true }));

    expect(ringStore.getState().ring).not.toBeNull();
    expect(log).toEqual(["stop"]);
  });

  it("never rings for the call the viewer is in", () => {
    callRoom = 5;
    calls.received(ring());

    expect(ringStore.getState().ring).toBeNull();
  });

  it("ignores read or handled news as a new ring", () => {
    calls.received(ring({ state: "read" }));

    expect(ringStore.getState().ring).toBeNull();
  });

  it("stops by itself after 45 seconds", () => {
    calls.received(ring());
    vi.advanceTimersByTime(RING_TIMEOUT_MS);

    expect(ringStore.getState().ring).toBeNull();
    expect(log).toContain("stop");
  });

  it("says the caller left, then goes", () => {
    calls.received(ring());
    calls.received(ring({ event: "ended", state: "read" }));

    expect(ringStore.getState().phase).toBe("ended");

    vi.advanceTimersByTime(ENDED_TIMEOUT_MS);
    expect(ringStore.getState().ring).toBeNull();
  });

  it("an ended event for another ring changes nothing", () => {
    calls.received(ring());
    calls.received(ring({ event: "ended", activityItemId: 99 }));

    expect(ringStore.getState().phase).toBe("ringing");
  });

  it("matches a ring without an item by room", () => {
    calls.received(ring({ activityItemId: null }));
    calls.received(ring({ event: "ended", activityItemId: null, roomId: 6 }));
    expect(ringStore.getState().phase).toBe("ringing");

    calls.received(ring({ event: "ended", activityItemId: null }));
    expect(ringStore.getState().phase).toBe("ended");
  });

  it("hides when the item is answered elsewhere, or the viewer joins the call", () => {
    calls.received(ring());
    calls.received(ring({ event: "missed", state: "handled" }));
    expect(ringStore.getState().ring).toBeNull();
    expect(ringStore.getState().missed).toEqual([]);
    expect(log).not.toContain("notifyMissed Maya Okafor");

    calls.received(ring());
    calls.callActive(5);
    expect(ringStore.getState().ring).toBeNull();
    expect(ringStore.getState().missed).toEqual([]);
    expect(log).not.toContain("notifyMissed Maya Okafor");
  });

  it("keeps a persistent missed-call notification and notice when a ring times out after 45s", () => {
    calls.received(ring());
    vi.advanceTimersByTime(RING_TIMEOUT_MS);

    expect(ringStore.getState().ring).toBeNull();
    expect(log).toContain("notifyMissed Maya Okafor");
    expect(ringStore.getState().missed).toHaveLength(1);
    expect(ringStore.getState().missed[0]?.callerName).toBe("Maya Okafor");
  });

  it("keeps a persistent missed-call notification and notice after caller hangs up early", () => {
    calls.received(ring());
    calls.received(ring({ event: "ended", state: "unread" }));

    expect(ringStore.getState().phase).toBe("ended");
    expect(log).toContain("notifyMissed Maya Okafor");
    expect(ringStore.getState().missed).toHaveLength(1);

    vi.advanceTimersByTime(ENDED_TIMEOUT_MS);
    expect(ringStore.getState().ring).toBeNull();
    expect(ringStore.getState().missed).toHaveLength(1);
    expect(ringStore.getState().missed[0]?.callerName).toBe("Maya Okafor");
  });

  it("records a missed call when the server sends an unread missed transition while ringing", () => {
    calls.received(ring());
    calls.received(ring({ event: "missed", state: "unread" }));

    expect(ringStore.getState().ring).toBeNull();
    expect(log).toContain("notifyMissed Maya Okafor");
    expect(ringStore.getState().missed).toHaveLength(1);
    expect(ringStore.getState().missed[0]?.callerName).toBe("Maya Okafor");
  });

  it("does not emit a missed-call notification when joined or explicitly dismissed", () => {
    calls.received(ring());
    calls.join();
    expect(log).not.toContain("notifyMissed Maya Okafor");
    expect(ringStore.getState().missed).toEqual([]);

    calls.received(ring());
    calls.dismiss();
    expect(log).not.toContain("notifyMissed Maya Okafor");
    expect(ringStore.getState().missed).toEqual([]);
  });

  it("clears a missed notice when dismissed, read elsewhere, or the viewer joins that call", () => {
    calls.received(ring());
    vi.advanceTimersByTime(RING_TIMEOUT_MS);
    expect(ringStore.getState().missed).toHaveLength(1);

    calls.dismissMissed(5);
    expect(ringStore.getState().missed).toEqual([]);
    expect(log).toContain("answer 41 read");

    calls.received(ring({ activityItemId: 42, roomId: 6 }));
    vi.advanceTimersByTime(RING_TIMEOUT_MS);
    expect(ringStore.getState().missed).toHaveLength(1);

    calls.received(ring({ activityItemId: 42, roomId: 6, event: "missed", state: "read" }));
    expect(ringStore.getState().missed).toEqual([]);

    calls.received(ring({ activityItemId: 43, roomId: 7 }));
    vi.advanceTimersByTime(RING_TIMEOUT_MS);
    calls.callActive(7);
    expect(ringStore.getState().missed).toEqual([]);
  });

  it("preserves the original caller for missed text when another participant leaves a group DM last", () => {
    calls.received(ring({ roomId: 5, roomName: "Alice and Bob", callerName: "Alice" }));
    calls.received(
      ring({
        roomId: 5,
        roomName: "Alice and Bob",
        event: "ended",
        state: "unread",
        callerName: "Bob",
      }),
    );

    expect(ringStore.getState().phase).toBe("ended");
    expect(ringStore.getState().ring?.callerName).toBe("Bob");
    expect(ringStore.getState().missed).toHaveLength(1);
    expect(ringStore.getState().missed[0]?.callerName).toBe("Alice");
    expect(log).toContain("notifyMissed Alice");
    expect(log).not.toContain("notifyMissed Bob");
  });

  it("keeps a displaced concurrent ring tracked until it ends or times out", () => {
    calls.received(ring({ activityItemId: 41, roomId: 5, roomName: "Alice", callerName: "Alice" }));
    calls.received(ring({ activityItemId: 42, roomId: 6, roomName: "Bob", callerName: "Bob" }));

    expect(ringStore.getState().ring?.roomId).toBe(6);

    calls.received(
      ring({
        activityItemId: 41,
        roomId: 5,
        roomName: "Alice",
        callerName: "Alice",
        event: "ended",
        state: "unread",
      }),
    );

    expect(ringStore.getState().ring?.roomId).toBe(6);
    expect(ringStore.getState().phase).toBe("ringing");
    expect(ringStore.getState().missed.map((entry) => entry.callerName)).toEqual(["Alice"]);
    expect(log).toContain("notifyMissed Alice");

    // A second displaced ring also times out after 45s without losing its missed notice.
    calls.received(ring({ activityItemId: 43, roomId: 7, roomName: "Cara", callerName: "Cara" }));
    vi.advanceTimersByTime(RING_TIMEOUT_MS);
    expect(ringStore.getState().missed.map((entry) => entry.callerName)).toContain("Bob");
    expect(ringStore.getState().missed.map((entry) => entry.callerName)).toContain("Cara");
  });
});
