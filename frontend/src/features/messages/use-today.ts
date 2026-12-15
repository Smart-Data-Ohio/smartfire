import { useSyncExternalStore } from "react";

const listeners = new Set<() => void>();

let timer: number | undefined;

/** The start of the local day `millis` falls in. */
function startOfDay(millis: number): number {
  const date = new Date(millis);

  date.setHours(0, 0, 0, 0);

  return date.getTime();
}

/** Milliseconds until the next local midnight, from `now`. */
function untilTomorrow(now: number): number {
  const tomorrow = new Date(startOfDay(now));

  tomorrow.setDate(tomorrow.getDate() + 1);

  return tomorrow.getTime() - now;
}

function notify() {
  for (const listener of listeners) {
    listener();
  }
}

/** Wakes at the next midnight; a throttled or suspended timer is caught up on focus. */
function schedule() {
  window.clearTimeout(timer);
  timer = window.setTimeout(
    () => {
      notify();
      schedule();
    },
    untilTomorrow(Date.now()) + 1,
  );
}

function onReturn() {
  notify();
  schedule();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);

  if (listeners.size === 1) {
    schedule();
    document.addEventListener("visibilitychange", onReturn);
    window.addEventListener("focus", onReturn);
  }

  return () => {
    listeners.delete(listener);

    if (listeners.size === 0) {
      window.clearTimeout(timer);
      timer = undefined;
      document.removeEventListener("visibilitychange", onReturn);
      window.removeEventListener("focus", onReturn);
    }
  };
}

const snapshot = () => startOfDay(Date.now());

/**
 * The start of the current local day, which changes only at midnight: enough for "Today" and
 * "Yesterday" labels, without rebuilding what they're derived from on every render.
 */
export function useToday(): number {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}
