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

export interface ClearMissedNotificationTarget {
  readonly roomId?: number;
  readonly activityItemId?: number;
  /** When true (e.g. `huddle_started` or item read), close only client missed notifications, preserving active server ringing pushes. */
  readonly onlyMissed?: boolean;
}

export interface RingEnvironment {
  /** The viewer is in (or joining) this room's call in this tab. */
  inCall(roomId: number): boolean;
  startRinging(): void;
  stopRinging(): void;
  /** A system notification for a hidden tab; returns its closer, or `null` if none showed. */
  notify(ring: HuddleRing): (() => void) | null;
  /** Persistent system notification left visible when a call is missed. */
  notifyMissed?(ring: HuddleRing): void;
  /** Closes persistent missed-call system notifications matching `target`, or all huddle notices when omitted. */
  clearMissedNotification?(target?: ClearMissedNotificationTarget): void;
  answer(activityItemId: number, action: "handled" | "read"): void;
  /** Goes to the room and joins its call. */
  join(roomId: number, roomName: string): void;
}

interface ActiveRing {
  readonly ring: HuddleRing;
  readonly timer: ReturnType<typeof setTimeout>;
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
  readonly #active = new Map<number, ActiveRing>();
  #endedTimer: ReturnType<typeof setTimeout> | null = null;
  #closeNotification: (() => void) | null = null;

  constructor(env: RingEnvironment) {
    this.#env = env;
  }

  received(ring: HuddleRing): void {
    if (ring.event === "started" && ring.state === "unread") {
      this.#show(ring);
    } else if (ring.event === "ended") {
      const original = this.#findActive(ring);

      if (original !== null) {
        this.#showEnded(ring, original);
      } else if (ring.activityItemId !== null && ring.state !== "unread") {
        this.#dropMissedItem(ring.activityItemId, ring.roomId);
      }
    } else if (ring.event === "missed" && ring.state === "unread") {
      const original = this.#findActive(ring);

      if (original !== null) {
        this.#markMissed(original);
      }
    } else if (ring.activityItemId !== null && ring.state !== "unread") {
      const original = this.#findActive(ring);

      if (original !== null) {
        this.#dropActive(original.roomId);

        if (ringStore.getState().ring?.roomId === original.roomId) {
          this.#hideForeground();
        }
      } else if (ringStore.getState().ring?.activityItemId === ring.activityItemId) {
        this.#hideForeground();
      }

      this.#dropMissedItem(ring.activityItemId, ring.roomId);
    }
  }

  /** The viewer's call went active in a room: a ring or missed notice for it is answered. */
  callActive(roomId: number): void {
    this.#dropActive(roomId);

    if (ringStore.getState().ring?.roomId === roomId) {
      this.#hideForeground();
    }

    this.#dropMissedRoom(roomId);
  }

  join(): void {
    const ring = ringStore.getState().ring;

    if (ring !== null) {
      this.#dropActive(ring.roomId);
    }

    this.#hideForeground();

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

    if (ring !== null) {
      this.#dropActive(ring.roomId);
    }

    this.#hideForeground();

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
    const current = ringStore.getState();

    if (current.ring !== null && current.phase === "ringing") {
      this.#dropActive(current.ring.roomId);
    }

    this.#hideForeground();
  }

  /** Hides the foreground ring or ended banner only when it belongs to `roomId`. */
  hideRoom(roomId: number): void {
    if (ringStore.getState().ring?.roomId === roomId) {
      this.hide();
    }
  }

  /** Ends any active ring and clears persistent missed-call notices (account switch, tests). */
  reset(): void {
    for (const active of this.#active.values()) {
      clearTimeout(active.timer);
    }

    this.#active.clear();
    this.#clearEndedTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;
    this.#env.clearMissedNotification?.();
    ringStore.setState({ ring: null, phase: "ringing", missed: [] });
  }

  #show(ring: HuddleRing): void {
    if (this.#env.inCall(ring.roomId)) {
      return;
    }

    this.#clearEndedTimer();
    this.#dropActive(ring.roomId);
    this.#env.clearMissedNotification?.({ roomId: ring.roomId, onlyMissed: true });

    const timer = setTimeout(() => {
      const entry = this.#active.get(ring.roomId);

      if (entry !== undefined) {
        this.#markMissed(entry.ring);
      }
    }, RING_TIMEOUT_MS);

    this.#active.set(ring.roomId, { ring, timer });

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
  }

  #showEnded(ring: HuddleRing, original: HuddleRing): void {
    this.#dropActive(original.roomId);

    const activityItemId = ring.activityItemId ?? original.activityItemId;

    const missedRing: HuddleRing = {
      ...original,
      activityItemId,
    };

    const endedBanner: HuddleRing = {
      ...ring,
      activityItemId,
      silent: original.silent,
    };

    const current = ringStore.getState();
    const isForeground = current.ring?.roomId === original.roomId && current.phase === "ringing";

    if (isForeground) {
      this.#clearEndedTimer();
      this.#env.stopRinging();
      this.#closeNotification?.();
      this.#closeNotification = null;

      if (ring.state === "unread") {
        if (!missedRing.silent) {
          this.#env.notifyMissed?.(missedRing);
        }

        ringStore.setState((prev) => ({
          ring: endedBanner,
          phase: "ended",
          missed: withMissed(prev.missed, missedRing),
        }));
      } else {
        ringStore.setState((prev) => ({
          ...prev,
          ring: endedBanner,
          phase: "ended",
        }));
      }

      this.#endedTimer = setTimeout(() => this.#hideForeground(), ENDED_TIMEOUT_MS);
    } else if (ring.state === "unread") {
      if (!missedRing.silent) {
        this.#env.notifyMissed?.(missedRing);
      }

      ringStore.setState((prev) => ({
        ...prev,
        missed: withMissed(prev.missed, missedRing),
      }));
    }
  }

  #markMissed(original: HuddleRing): void {
    this.#dropActive(original.roomId);

    const isForeground = ringStore.getState().ring?.roomId === original.roomId;

    if (isForeground) {
      this.#clearEndedTimer();
      this.#env.stopRinging();
      this.#closeNotification?.();
      this.#closeNotification = null;
    }

    if (!original.silent) {
      this.#env.notifyMissed?.(original);
    }

    ringStore.setState((prev) => ({
      ring: isForeground ? null : prev.ring,
      phase: isForeground ? "ringing" : prev.phase,
      missed: withMissed(prev.missed, original),
    }));
  }

  #hideForeground(): void {
    this.#clearEndedTimer();
    this.#env.stopRinging();
    this.#closeNotification?.();
    this.#closeNotification = null;
    ringStore.setState((prev) => ({ ...prev, ring: null, phase: "ringing" }));
  }

  #dropActive(roomId: number): void {
    const existing = this.#active.get(roomId);

    if (existing !== undefined) {
      clearTimeout(existing.timer);
      this.#active.delete(roomId);
    }
  }

  #dropMissedRoom(roomId: number): void {
    this.#env.clearMissedNotification?.({ roomId });

    ringStore.setState((prev) => {
      const next = withoutRoom(prev.missed, roomId);

      return next === prev.missed ? prev : { ...prev, missed: next };
    });
  }

  #dropMissedItem(activityItemId: number, roomId?: number): void {
    const matching = ringStore
      .getState()
      .missed.find((entry) => entry.activityItemId === activityItemId);

    const targetRoomId = matching?.roomId ?? roomId;

    const target: ClearMissedNotificationTarget =
      targetRoomId === undefined
        ? { activityItemId, onlyMissed: true }
        : { roomId: targetRoomId, activityItemId, onlyMissed: true };

    this.#env.clearMissedNotification?.(target);

    ringStore.setState((prev) => {
      const next = withoutItem(prev.missed, activityItemId);

      return next === prev.missed ? prev : { ...prev, missed: next };
    });
  }

  /** Matches any tracked active ring: by inbox item when present, else by room. */
  #findActive(ring: HuddleRing): HuddleRing | null {
    if (ring.activityItemId !== null) {
      for (const active of this.#active.values()) {
        if (active.ring.activityItemId === ring.activityItemId) {
          return active.ring;
        }
      }

      return null;
    }

    return this.#active.get(ring.roomId)?.ring ?? null;
  }

  #clearEndedTimer(): void {
    if (this.#endedTimer !== null) {
      clearTimeout(this.#endedTimer);
      this.#endedTimer = null;
    }
  }
}
