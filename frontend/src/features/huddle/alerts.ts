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
import { type ClearMissedNotificationTarget, IncomingCalls } from "./ring.ts";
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

const MISSED_NOTIFICATION_KIND = "huddle-missed";

function missedNotificationTag(roomId: number): string {
  return `huddle-${roomId}`;
}

interface TrackedFallbackNotification {
  readonly notification: Notification;
  readonly activityItemId: number | null;
}

const fallbackMissedNotifications = new Map<number, TrackedFallbackNotification>();

const roomClearGeneration = new Map<number, number>();

const itemClearGeneration = new Map<number, number>();

const roomNotificationQueue = new Map<number, Promise<void>>();

let globalClearQueue: Promise<void> = Promise.resolve();

function serviceWorkerContainer(): ServiceWorkerContainer | null {
  return "serviceWorker" in navigator && navigator.serviceWorker !== undefined
    ? navigator.serviceWorker
    : null;
}

function isClientMissedNotification(notification: Notification): boolean {
  return notification.data?.kind === MISSED_NOTIFICATION_KIND;
}

function matchesClearTarget(
  notification: Notification,
  target: ClearMissedNotificationTarget,
): boolean {
  if (target.onlyMissed === true && !isClientMissedNotification(notification)) {
    return false;
  }

  if (target.activityItemId !== undefined) {
    return notification.data?.activityItemId === target.activityItemId;
  }

  if (target.roomId !== undefined) {
    return (
      notification.tag === missedNotificationTag(target.roomId) ||
      notification.data?.roomId === target.roomId
    );
  }

  return notification.tag.startsWith("huddle-") || isClientMissedNotification(notification);
}

function enqueueRoomNotificationOp(roomId: number, op: () => Promise<void>): void {
  const previous = roomNotificationQueue.get(roomId) ?? Promise.resolve();

  const next = Promise.all([previous, globalClearQueue])
    .then(op)
    .catch(() => undefined);

  roomNotificationQueue.set(roomId, next);

  void next.finally(() => {
    if (roomNotificationQueue.get(roomId) === next) {
      roomNotificationQueue.delete(roomId);
    }
  });
}

function enqueueGlobalNotificationOp(op: () => Promise<void>): void {
  const pendingRooms = [...roomNotificationQueue.values()];

  const next = Promise.all([globalClearQueue, ...pendingRooms])
    .then(op)
    .catch(() => undefined);

  globalClearQueue = next;
}

function bumpRoomGeneration(roomId: number): number {
  const next = (roomClearGeneration.get(roomId) ?? 0) + 1;

  roomClearGeneration.set(roomId, next);

  return next;
}

function bumpItemGeneration(activityItemId: number): number {
  const next = (itemClearGeneration.get(activityItemId) ?? 0) + 1;

  itemClearGeneration.set(activityItemId, next);

  return next;
}

function closeFallbackMissedNotification(roomId: number, activityItemId?: number): void {
  const existing = fallbackMissedNotifications.get(roomId);

  if (existing === undefined) {
    return;
  }

  if (activityItemId !== undefined && existing.activityItemId !== activityItemId) {
    return;
  }

  fallbackMissedNotifications.delete(roomId);

  try {
    existing.notification.close();
  } catch {
    // Closing an already dismissed notification is harmless.
  }
}

function showFallbackMissedNotification(
  ring: HuddleRing,
  title: string,
  options: NotificationOptions,
): void {
  try {
    const notification = new Notification(title, options);

    fallbackMissedNotifications.set(ring.roomId, {
      notification,
      activityItemId: ring.activityItemId,
    });

    notification.onclose = () => {
      if (fallbackMissedNotifications.get(ring.roomId)?.notification === notification) {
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

  const roomGeneration = bumpRoomGeneration(ring.roomId);

  const itemGeneration =
    ring.activityItemId === null ? null : (itemClearGeneration.get(ring.activityItemId) ?? 0);

  const stillCurrent = () =>
    roomClearGeneration.get(ring.roomId) === roomGeneration &&
    (ring.activityItemId === null ||
      (itemClearGeneration.get(ring.activityItemId) ?? 0) === itemGeneration);

  closeFallbackMissedNotification(ring.roomId);

  const title = `Missed huddle from ${ring.callerName}`;

  const options: NotificationOptions = {
    body: `In ${ring.roomName}`,
    tag: missedNotificationTag(ring.roomId),
    data: {
      path: `/rooms/${ring.roomId}`,
      kind: MISSED_NOTIFICATION_KIND,
      roomId: ring.roomId,
      activityItemId: ring.activityItemId,
    },
  };

  const sw = serviceWorkerContainer();

  if (sw !== null) {
    enqueueRoomNotificationOp(ring.roomId, async () => {
      if (!stillCurrent()) {
        return;
      }

      try {
        const registration = await sw.getRegistration(window.location.origin);

        if (!stillCurrent()) {
          return;
        }

        if (registration !== undefined) {
          await registration.showNotification(title, options);

          return;
        }

        showFallbackMissedNotification(ring, title, options);
      } catch {
        if (stillCurrent()) {
          showFallbackMissedNotification(ring, title, options);
        }
      }
    });

    return;
  }

  showFallbackMissedNotification(ring, title, options);
}

/**
 * Closes persistent missed-huddle notifications matching `target`, or every huddle notification
 * when `target` is omitted (account change / reset). Serialized per room so cleanup always runs
 * after any in-flight `showNotification` settles.
 */
export function clearMissedNotification(target?: ClearMissedNotificationTarget): void {
  const sw = serviceWorkerContainer();

  if (target?.roomId !== undefined) {
    const { roomId, activityItemId } = target;

    if (activityItemId !== undefined) {
      bumpItemGeneration(activityItemId);
    } else {
      bumpRoomGeneration(roomId);
    }

    closeFallbackMissedNotification(roomId, activityItemId);

    if (sw !== null) {
      const tag = missedNotificationTag(roomId);

      enqueueRoomNotificationOp(roomId, async () => {
        const registration = await sw.getRegistration(window.location.origin);
        const list = (await registration?.getNotifications({ tag })) ?? [];

        for (const item of list) {
          if (matchesClearTarget(item, target)) {
            item.close();
          }
        }
      });
    }

    return;
  }

  if (target?.activityItemId !== undefined) {
    const { activityItemId } = target;

    bumpItemGeneration(activityItemId);

    for (const [roomId, tracked] of [...fallbackMissedNotifications.entries()]) {
      if (tracked.activityItemId === activityItemId) {
        closeFallbackMissedNotification(roomId, activityItemId);
      }
    }

    if (sw !== null) {
      enqueueGlobalNotificationOp(async () => {
        const registration = await sw.getRegistration(window.location.origin);
        const list = (await registration?.getNotifications()) ?? [];

        for (const item of list) {
          if (matchesClearTarget(item, target)) {
            item.close();
          }
        }
      });
    }

    return;
  }

  for (const id of [...roomClearGeneration.keys()]) {
    bumpRoomGeneration(id);
  }

  for (const id of [...itemClearGeneration.keys()]) {
    bumpItemGeneration(id);
  }

  for (const id of [...fallbackMissedNotifications.keys()]) {
    closeFallbackMissedNotification(id);
  }

  if (sw !== null) {
    enqueueGlobalNotificationOp(async () => {
      const registration = await sw.getRegistration(window.location.origin);
      const list = (await registration?.getNotifications()) ?? [];

      for (const item of list) {
        if (item.tag.startsWith("huddle-") || isClientMissedNotification(item)) {
          item.close();
        }
      }
    });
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
