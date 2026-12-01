/**
 * An incoming huddle, as the classic `huddle_invitation_controller.js` rings it: a banner
 * ("Maya started a huddle", Join and Dismiss) and a ring unless the server says `silent`, plus a
 * system notification when the tab is hidden and permission was already granted. It never rings
 * for a call the viewer is in. A ring stops by itself after 45 seconds (the server's missed-call
 * wait); "ended" for the ring on screen turns it into "Maya left the huddle" for five seconds;
 * any other news about the same inbox item (answered in another tab) hides it. Joining marks the
 * item handled and dismissing marks it read, when there is an item.
 */
import { createStore } from "zustand/vanilla";
import type { HuddleRing } from "../../gen/HuddleRing.ts";

export const RING_TIMEOUT_MS = 45_000;

export const ENDED_TIMEOUT_MS = 5000;

export interface RingState {
  readonly ring: HuddleRing | null;
  /** `ringing` shows Join and Dismiss; `ended` says the caller left. */
  readonly phase: "ringing" | "ended";
  /**
   * Unanswered calls that timed out or ended before the viewer answered or dismissed them.
   * Persists until the viewer opens, dismisses, joins that room's call, or reads the item.
   */
  readonly missed: readonly HuddleRing[];
}

export const ringStore = createStore<RingState>()(() => ({
  ring: null,
  phase: "ringing",
  missed: [],
}));

export interface RingEnvironment {
  /** The viewer is in (or joining) this room's call in this tab. */
  inCall(roomId: number): boolean;
  startRinging(): void;
  stopRinging(): void;
  /** A system notification for a hidden tab; returns its closer, or `null` if none showed. */
  notify(ring: HuddleRing): (() => void) | null;
  /** Persistent system notification left visible when a call is missed. */
  notifyMissed?(ring: HuddleRing): void;
  answer(activityItemId: number, action: "handled" | "read"): void;
  /** Goes to the room and joins its call. */
  join(roomId: number, roomName: string): void;
}

function withoutRoom(list: readonly HuddleRing[], roomId: number): readonly HuddleRing[] {
  return list.some((entry) => entry.roomId === roomId)
    ? list.filter((entry) => entry.roomId !== roomId)
    : list;
}

function withoutItem(list: readonly HuddleRing[], activityItemId: number): readonly HuddleRing[] {
  return list.some((entry) => entry.activityItemId === activityItemId)
    ? list.filter((entry) => entry.activityItemId !== activityItemId)
    : list;
}

function withMissed(list: readonly HuddleRing[], entry: HuddleRing): readonly HuddleRing[] {
  const rest = list.filter(
    (held) =>
      held.roomId !== entry.roomId &&
      (entry.activityItemId === null || held.activityItemId !== entry.activityItemId),
  );

  return [entry, ...rest];
}

export class IncomingCalls {
  readonly #env: RingEnvironment;
  #timer: ReturnType<typeof setTimeout> | null = null;
  #closeNotification: (() => void) | null = null;

  constructor(env: RingEnvironment) {
    this.#env = env;
  }

  received(ring: HuddleRing): void {
    const current = ringStore.getState();

    if (ring.event === "started" && ring.state === "unread") {
      this.#show(ring);
    } else if (ring.event === "ended" && this.#matches(ring)) {
      this.#showEnded(ring);
    } else if (ring.event === "missed" && ring.state === "unread" && this.#matches(ring)) {
      this.#markMissed(current.ring ?? ring);
    } else if (ring.activityItemId !== null && ring.state !== "unread") {
      if (current.ring?.activityItemId === ring.activityItemId) {
        this.hide();
      }

      this.#dropMissedItem(ring.activityItemId);
    }
  }

  /** The viewer's call went active in a room: a ring or missed notice for it is answered. */
  callActive(roomId: number): void {
    if (ringStore.getState().ring?.roomId === roomId) {
      this.hide();
    }

    this.#dropMissedRoom(roomId);
  }

  join(): void {
    const ring = ringStore.getState().ring;

    this.hide();

    if (ring === null) {
      return;
    }

    this.#dropMissedRoom(ring.roomId);

    if (ring.activityItemId !== null) {
      this.#env.answer(ring.activityItemId, "handled");
    }

    this.#env.join(ring.roomId, ring.roomName);
  }

  dismiss(): void {
    const ring = ringStore.getState().ring;

    this.hide();

    if (ring !== null) {
      this.#dropMissedRoom(ring.roomId);
    }

    if (ring?.activityItemId !== null && ring?.activityItemId !== undefined) {
      this.#env.answer(ring.activityItemId, "read");
    }
  }

  /** Dismisses one persistent missed-call notice and marks its inbox item read when present. */
  dismissMissed(roomId: number): void {
    const entry = ringStore.getState().missed.find((held) => held.roomId === roomId);

    this.#dropMissedRoom(roomId);

    if (entry?.activityItemId !== null && entry?.activityItemId !== undefined) {
      this.#env.answer(entry.activityItemId, "read");
    }
  }

  hide(): void {
    this.#clearTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;
    ringStore.setState((prev) => ({ ...prev, ring: null, phase: "ringing" }));
  }

  /** Ends any active ring and clears persistent missed-call notices (account switch, tests). */
  reset(): void {
    this.#clearTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;
    ringStore.setState({ ring: null, phase: "ringing", missed: [] });
  }

  #show(ring: HuddleRing): void {
    if (this.#env.inCall(ring.roomId)) {
      return;
    }

    ringStore.setState((prev) => ({
      ring,
      phase: "ringing",
      missed: withoutRoom(prev.missed, ring.roomId),
    }));
    this.#closeNotification?.();
    this.#closeNotification = null;

    if (ring.silent) {
      this.#env.stopRinging();
    } else {
      this.#env.startRinging();
      this.#closeNotification = this.#env.notify(ring);
    }

    this.#clearTimer();
    this.#timer = setTimeout(() => {
      const shown = ringStore.getState().ring;

      if (shown !== null) {
        this.#markMissed(shown);
      }
    }, RING_TIMEOUT_MS);
  }

  #showEnded(ring: HuddleRing): void {
    this.#clearTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;

    const shown = ringStore.getState().ring;

    const endedRing: HuddleRing = {
      ...ring,
      activityItemId: ring.activityItemId ?? shown?.activityItemId ?? null,
      silent: shown?.silent ?? ring.silent,
    };

    if (ring.state === "unread") {
      if (!endedRing.silent) {
        this.#env.notifyMissed?.(endedRing);
      }

      ringStore.setState((prev) => ({
        ring: endedRing,
        phase: "ended",
        missed: withMissed(prev.missed, endedRing),
      }));
    } else {
      ringStore.setState((prev) => ({
        ...prev,
        ring: endedRing,
        phase: "ended",
      }));
    }

    this.#timer = setTimeout(() => this.hide(), ENDED_TIMEOUT_MS);
  }

  #markMissed(ring: HuddleRing): void {
    this.#clearTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;

    if (!ring.silent) {
      this.#env.notifyMissed?.(ring);
    }

    ringStore.setState((prev) => ({
      ring: null,
      phase: "ringing",
      missed: withMissed(prev.missed, ring),
    }));
  }

  #dropMissedRoom(roomId: number): void {
    ringStore.setState((prev) => {
      const next = withoutRoom(prev.missed, roomId);

      return next === prev.missed ? prev : { ...prev, missed: next };
    });
  }

  #dropMissedItem(activityItemId: number): void {
    ringStore.setState((prev) => {
      const next = withoutItem(prev.missed, activityItemId);

      return next === prev.missed ? prev : { ...prev, missed: next };
    });
  }

  /** By inbox item when there is one, by room for rings without an item. */
  #matches(ring: HuddleRing): boolean {
    const shown = ringStore.getState().ring;

    if (shown === null) {
      return false;
    }

    if (ring.activityItemId !== null) {
      return ring.activityItemId === shown.activityItemId;
    }

    return ring.roomId === shown.roomId;
  }

  #clearTimer(): void {
    if (this.#timer !== null) {
      clearTimeout(this.#timer);
      this.#timer = null;
    }
  }
}
