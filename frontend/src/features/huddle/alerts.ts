/**
 * The page's call notices and incoming rings, wired to the browser: the call store says whether
 * the viewer is in a call, the sounds play through the viewer's quiet settings, and Join goes to
 * the room (through the navigator the huddle root registers) and joins its call.
 */
import type { HuddleRing } from "../../gen/HuddleRing.ts";
import { onAccountChange, store } from "../../store/store.ts";
import { huddles } from "../../sync/huddles.ts";
import { callController } from "./call-controller.ts";
import { callStore } from "./call-store.ts";
import { CallNotices } from "./notices.ts";
import { IncomingCalls } from "./ring.ts";
import { playJoinSound, Ringer, soundsMuted } from "./sounds.ts";

/** In (or joining) this room's call: prejoin doesn't count, as in the classic notices. */
function inCall(roomId: number): boolean {
  const { roomId: callRoomId, phase } = callStore.getState();

  return (
    callRoomId === roomId &&
    (phase === "connecting" || phase === "connected" || phase === "reconnecting")
  );
}

/**
 * The hint a join starts with: a stage's role says whether to expect publishing (the token
 * decides); elsewhere there is none.
 */
export function joinHint(roomId: number): boolean | null {
  const state = store.getState();
  const row = state.sidebar.rows[roomId];

  if (row?.room.kind !== "stage") {
    return null;
  }

  const viewerId = state.me?.user.id;
  const member = state.stages[roomId]?.members.find((entry) => entry.userId === viewerId);
  const role = member?.role ?? row.membership.stageRole;

  return role !== null && role !== "listener";
}

type Navigator = (roomId: number) => Promise<void>;

let navigateTo: Navigator = async () => undefined;

/** The huddle root hands over the router's navigation. */
export function setCallNavigator(next: Navigator): void {
  navigateTo = next;
}

/** Goes to a room without joining a call (a missed-call notice's Open). */
export async function goRoom(roomId: number): Promise<void> {
  await navigateTo(roomId);
}

/** Goes to a room and joins its call (a banner's or a ring's Join). */
export async function goJoin(roomId: number, roomName: string): Promise<void> {
  await navigateTo(roomId);
  await callController.join(roomId, roomName, joinHint(roomId));
}

function notifyHidden(ring: HuddleRing): (() => void) | null {
  if (
    document.visibilityState !== "hidden" ||
    typeof Notification === "undefined" ||
    Notification.permission !== "granted"
  ) {
    return null;
  }

  try {
    const notification = new Notification(`${ring.callerName} started a huddle`, {
      body: `Join the huddle in ${ring.roomName}`,
      tag: `huddle-invitation-${ring.roomId}`,
    });

    notification.onclick = () => {
      window.focus();
      notification.close();
    };

    return () => notification.close();
  } catch {
    return null;
  }
}

function missedNotificationTag(roomId: number): string {
  return `huddle-${roomId}`;
}

const fallbackMissedNotifications = new Map<number, Notification>();

const missedNotificationGeneration = new Map<number, number>();

function serviceWorkerContainer(): ServiceWorkerContainer | null {
  return "serviceWorker" in navigator && navigator.serviceWorker !== undefined
    ? navigator.serviceWorker
    : null;
}

function bumpMissedGeneration(roomId: number): number {
  const next = (missedNotificationGeneration.get(roomId) ?? 0) + 1;

  missedNotificationGeneration.set(roomId, next);

  return next;
}

function closeFallbackMissedNotification(roomId: number): void {
  const existing = fallbackMissedNotifications.get(roomId);

  if (existing !== undefined) {
    fallbackMissedNotifications.delete(roomId);

    try {
      existing.close();
    } catch {
      // Closing an already dismissed notification is harmless.
    }
  }
}

function showFallbackMissedNotification(
  ring: HuddleRing,
  title: string,
  options: NotificationOptions,
): void {
  try {
    const notification = new Notification(title, options);

    fallbackMissedNotifications.set(ring.roomId, notification);

    notification.onclose = () => {
      if (fallbackMissedNotifications.get(ring.roomId) === notification) {
        fallbackMissedNotifications.delete(ring.roomId);
      }
    };

    notification.onclick = () => {
      window.focus();
      incomingCalls.dismissMissed(ring.roomId);
      incomingCalls.hideRoom(ring.roomId);
      void navigateTo(ring.roomId);
      notification.close();
    };
  } catch {
    // Notification construction can throw when permission is revoked mid-session.
  }
}

/**
 * Replaces the ringing OS notification with a persistent missed-huddle notice whenever the user
 * isn't actively focused on this tab, preferring the service worker registration so the notice
 * survives page suspension and matches the server push tag.
 */
export function notifyMissedCall(ring: HuddleRing): void {
  if (
    (document.visibilityState === "visible" && document.hasFocus()) ||
    typeof Notification === "undefined" ||
    Notification.permission !== "granted"
  ) {
    return;
  }

  const generation = bumpMissedGeneration(ring.roomId);

  closeFallbackMissedNotification(ring.roomId);

  const title = `Missed huddle from ${ring.callerName}`;

  const options: NotificationOptions = {
    body: `In ${ring.roomName}`,
    tag: missedNotificationTag(ring.roomId),
    data: { path: `/rooms/${ring.roomId}` },
  };

  const sw = serviceWorkerContainer();

  if (sw !== null) {
    void sw
      .getRegistration(window.location.origin)
      .then((registration) => {
        if (missedNotificationGeneration.get(ring.roomId) !== generation) {
          return;
        }

        if (registration !== undefined) {
          return registration.showNotification(title, options);
        }

        showFallbackMissedNotification(ring, title, options);

        return undefined;
      })
      .catch(() => {
        if (missedNotificationGeneration.get(ring.roomId) === generation) {
          showFallbackMissedNotification(ring, title, options);
        }
      });

    return;
  }

  showFallbackMissedNotification(ring, title, options);
}

/**
 * Closes any persistent missed-huddle notification for `roomId`, or every huddle notification when
 * `roomId` is omitted (account change / reset).
 */
export function clearMissedNotification(roomId?: number): void {
  const sw = serviceWorkerContainer();

  if (roomId !== undefined) {
    bumpMissedGeneration(roomId);
    closeFallbackMissedNotification(roomId);

    if (sw !== null) {
      const tag = missedNotificationTag(roomId);

      void sw
        .getRegistration(window.location.origin)
        .then((registration) => registration?.getNotifications({ tag }))
        .then((list) => {
          for (const item of list ?? []) {
            item.close();
          }
        })
        .catch(() => undefined);
    }

    return;
  }

  for (const id of [...missedNotificationGeneration.keys()]) {
    bumpMissedGeneration(id);
  }

  for (const id of [...fallbackMissedNotifications.keys()]) {
    closeFallbackMissedNotification(id);
  }

  if (sw !== null) {
    void sw
      .getRegistration(window.location.origin)
      .then((registration) => registration?.getNotifications())
      .then((list) => {
        for (const item of list ?? []) {
          if (item.tag.startsWith("huddle-")) {
            item.close();
          }
        }
      })
      .catch(() => undefined);
  }
}

const ringer = new Ringer();

export const callNotices = new CallNotices({
  inCall,
  playJoinSound: () => {
    if (!soundsMuted(store.getState().me, new Date())) {
      playJoinSound();
    }
  },
});

export const incomingCalls = new IncomingCalls({
  inCall,
  startRinging: () => ringer.start(),
  stopRinging: () => ringer.stop(),
  notify: notifyHidden,
  notifyMissed: notifyMissedCall,
  clearMissedNotification,
  answer: (activityItemId, action) => {
    void huddles.answerRing(activityItemId, action);
  },
  join: (roomId, roomName) => {
    void goJoin(roomId, roomName);
  },
});

// The ring and the call notices end with the page's account, as the call does.
onAccountChange("huddle-alerts", () => {
  callNotices.reset();
  incomingCalls.reset();
});
