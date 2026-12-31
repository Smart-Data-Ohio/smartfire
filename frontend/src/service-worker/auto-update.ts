/**
 * Moves a tab onto a newer build by reloading it at a moment that costs its person nothing: the
 * tab is hidden or has sat untouched, and it holds no call, no unsent message, no upload, no
 * unsaved text, no open dialog and nothing playing. An update that can't find such a moment is
 * offered as a reload by hand instead.
 */

import { activePhase, callStore } from "../features/huddle/call-store.ts";
import { stashActivity } from "../lib/auto-reload-activity.ts";
import { store } from "../store/store.ts";
import {
  announceAppUpdate,
  type BuildProbeResult,
  probeBuildEntry,
  reloadForUpdate,
  withdrawAppUpdate,
} from "./update-required.ts";

/** A visible tab reloads onto a newer build once nobody has touched it for this long. */
export const AUTO_RELOAD_IDLE_MS = 60_000;

/** An update that has waited this long for a safe moment is offered as a reload by hand. */
export const UPDATE_BANNER_DELAY_MS = 120_000;

/** How often a waiting update looks again at what only the document can tell it. */
const RECHECK_MS = 10_000;

/** No automatic reload follows another this soon, whatever the build. */
const RELOAD_SPACING_MS = 60_000;

/** A reload that left the tab on the old build isn't repeated for the same build this soon. */
const SAME_BUILD_RETRY_MS = 600_000;

const GUARD_KEY = "smartfire:auto-reload";

const EDITABLE = '[contenteditable]:not([contenteditable="false"])';

/** Input types that hold a choice or a query, which a reload costs nothing to lose. */
const NOT_WRITING = new Set([
  "button",
  "checkbox",
  "color",
  "file",
  "hidden",
  "image",
  "radio",
  "range",
  "reset",
  "search",
  "submit",
]);

export interface AutoUpdater {
  /** The server confirmed a newer build; `target` is the entry it serves. */
  note(target: string): void;
  /** Holds reloads off until the returned release is called. */
  block(): () => void;
  /** How many of those holds are open. */
  blockers(): number;
  /** Starts watching the tab for a safe moment. Returns how to stop. */
  watch(): () => void;
}

/** The build the tab last reloaded for, and when. */
interface LastReload {
  readonly target: string;
  readonly at: number;
}

function lastReload(): LastReload | null {
  const raw = sessionStorage.getItem(GUARD_KEY);

  if (raw === null) {
    return null;
  }

  try {
    const value: unknown = JSON.parse(raw);

    if (
      value instanceof Object &&
      "target" in value &&
      "at" in value &&
      !(value.target instanceof Object) &&
      String(value.target) === value.target &&
      Number.isFinite(value.at)
    ) {
      return { target: value.target, at: Number(value.at) };
    }
  } catch {
    // Something else wrote here; the next reload overwrites it.
  }

  return null;
}

/**
 * Records the reload about to happen. Refuses one that would loop: the tab just reloaded, or it
 * already reloaded for this build and is still on the old one. A tab that can't remember its
 * reloads never makes one.
 */
function recordReload(target: string, now: number): boolean {
  try {
    const last = lastReload();

    if (last !== null) {
      const age = now - last.at;

      if (age < RELOAD_SPACING_MS || (last.target === target && age < SAME_BUILD_RETRY_MS)) {
        return false;
      }
    }

    sessionStorage.setItem(GUARD_KEY, JSON.stringify({ target, at: now }));

    return true;
  } catch {
    return false;
  }
}

/** The field an input event wrote in, when a reload would lose what it holds. */
function writtenField(target: EventTarget | null): Element | null {
  if (!(target instanceof Element) || target.closest("[data-keeps-draft]") !== null) {
    return null;
  }

  if (target instanceof HTMLTextAreaElement) {
    return target;
  }

  if (target instanceof HTMLInputElement) {
    return NOT_WRITING.has(target.type) ? null : target;
  }

  return target.closest(EDITABLE);
}

function holdsText(field: Element): boolean {
  if (!field.isConnected) {
    return false;
  }

  const text =
    field instanceof HTMLTextAreaElement || field instanceof HTMLInputElement
      ? field.value
      : field.textContent;

  return text.trim() !== "";
}

function somethingPlays(): boolean {
  for (const media of document.querySelectorAll<HTMLMediaElement>("audio, video")) {
    if (!media.paused && !media.ended) {
      return true;
    }
  }

  return false;
}

/**
 * `confirm` asks the server, right before a reload, which build it serves now. The build the tab
 * heard about can be minutes old by the time a safe moment comes: the server may be restarting,
 * rolled back, or on a later build still. Without `confirm` the build noted is taken as served.
 */
export function autoUpdater(
  reload: () => void,
  announce: () => void,
  confirm?: () => Promise<BuildProbeResult>,
  withdraw?: () => void,
): AutoUpdater {
  let pending: string | null = null;
  let since = 0;
  let lastUse = Date.now();
  // Real interaction only (excludes `focus`, which fires right after `visibilitychange` on arrival).
  let lastInput = lastUse;
  let blockers = 0;
  let watching = false;
  let announced = false;
  // Either ends the wait for `pending`: the page is leaving, or the reload would loop.
  let reloading = false;
  let refused = false;
  // One question to the server at a time, however often the tab looks while it is out.
  let confirmingReload = false;
  let timer: ReturnType<typeof setInterval> | undefined;
  const written = new Set<Element>();

  const offer = (): void => {
    if (!announced) {
      announced = true;
      announce();
    }
  };

  const unsavedText = (): boolean => {
    for (const field of written) {
      if (!holdsText(field)) {
        written.delete(field);
      }
    }

    return written.size > 0;
  };

  const wouldInterrupt = (): boolean =>
    !navigator.onLine ||
    activePhase(callStore.getState().phase) ||
    Object.keys(store.getState().pending).length > 0 ||
    blockers > 0 ||
    document.querySelector("dialog[open]") !== null ||
    unsavedText() ||
    somethingPlays();

  const disarm = (): void => {
    clearInterval(timer);
    timer = undefined;
  };

  const offerIfOverdue = (now: number): void => {
    if (now - since >= UPDATE_BANNER_DELAY_MS) {
      offer();
    }
  };

  const leave = (target: string, now: number): void => {
    disarm();

    if (!recordReload(target, now)) {
      refused = true;
      offer();

      return;
    }

    reloading = true;
    stashActivity(now);
    reload();
  };

  /**
   * Acts on what the server said it serves. The answer took a while, so the moment is checked
   * again: `inputBefore` is when the person last interacted as the question went out.
   */
  const settle = (result: BuildProbeResult, inputBefore: number): void => {
    if (!watching || pending === null || reloading || refused) {
      return;
    }

    const now = Date.now();

    if (result.status === "same") {
      // The server is back on the build this tab runs: there is nothing to move onto.
      pending = null;
      disarm();

      if (announced) {
        announced = false;
        withdraw?.();
      }

      return;
    }

    if (result.status === "failed") {
      // A reload now could land on an error page. The next look asks again.
      offerIfOverdue(now);

      return;
    }

    pending = result.entry;

    const untouched = document.visibilityState === "hidden" || lastInput === inputBefore;

    if (untouched && !wouldInterrupt()) {
      leave(result.entry, now);
    } else {
      offerIfOverdue(now);
    }
  };

  const go = (target: string, now: number): void => {
    if (confirm === undefined) {
      leave(target, now);

      return;
    }

    if (confirmingReload) {
      return;
    }

    const inputBefore = lastInput;

    confirmingReload = true;

    // Inside a promise, so a `confirm` that throws counts as no answer too.
    void new Promise<BuildProbeResult>((resolve) => {
      resolve(confirm());
    })
      .catch((): BuildProbeResult => ({ status: "failed" }))
      .then((result) => {
        confirmingReload = false;
        settle(result, inputBefore);
      });
  };

  /** `arrived`: the person just came back to the tab and hasn't touched it yet. */
  const consider = (arrived = false): void => {
    if (!watching || pending === null || reloading || refused) {
      return;
    }

    const now = Date.now();

    const quiet =
      arrived || document.visibilityState === "hidden" || now - lastUse >= AUTO_RELOAD_IDLE_MS;

    if (quiet && !wouldInterrupt()) {
      go(pending, now);
    } else {
      offerIfOverdue(now);
    }
  };

  const arm = (): void => {
    if (watching && pending !== null && !reloading && !refused && timer === undefined) {
      timer = setInterval(consider, RECHECK_MS);
    }
  };

  return {
    note(target) {
      if (reloading || target === pending) {
        return;
      }

      if (pending === null) {
        since = Date.now();
      }

      pending = target;
      refused = false;
      arm();
      consider();
    },

    block() {
      let held = true;

      blockers += 1;

      return () => {
        if (held) {
          held = false;
          blockers -= 1;
          consider();
        }
      };
    },

    blockers: () => blockers,

    watch() {
      const focused = (): void => {
        lastUse = Date.now();
      };

      const used = (): void => {
        const now = Date.now();

        lastUse = now;
        lastInput = now;
      };

      const typed = (event: Event): void => {
        const field = writtenField(event.target);

        used();

        if (field !== null) {
          for (const existing of written) {
            if (!existing.isConnected) {
              written.delete(existing);
            }
          }

          written.add(field);
        }
      };

      const shown = (): void => consider(document.visibilityState === "visible");
      const again = (): void => consider();
      const stopCall = callStore.subscribe(again);

      const stopStore = store.subscribe((state, previous) => {
        if (state.pending !== previous.pending) {
          consider();
        }
      });

      document.addEventListener("pointerdown", used, true);
      document.addEventListener("keydown", used, true);
      document.addEventListener("wheel", used, { capture: true, passive: true });
      document.addEventListener("input", typed, true);
      document.addEventListener("visibilitychange", shown);
      window.addEventListener("focus", focused);
      window.addEventListener("online", again);
      watching = true;
      arm();
      consider();

      return () => {
        watching = false;
        disarm();
        stopCall();
        stopStore();
        document.removeEventListener("pointerdown", used, true);
        document.removeEventListener("keydown", used, true);
        document.removeEventListener("wheel", used, true);
        document.removeEventListener("input", typed, true);
        document.removeEventListener("visibilitychange", shown);
        window.removeEventListener("focus", focused);
        window.removeEventListener("online", again);
      };
    },
  };
}

const updater = autoUpdater(
  reloadForUpdate,
  announceAppUpdate,
  () => probeBuildEntry(),
  withdrawAppUpdate,
);

/** Tells the tab the server confirmed a newer build, served from the entry `target`. */
export const noteUpdateAvailable = updater.note;

/**
 * Holds automatic reloads off while something a reload would lose is under way, such as an upload
 * or an unsaved edit. Call the returned release when it ends.
 */
export const acquireAutoReloadBlocker = updater.block;

/** How many of those holds are open. */
export const autoReloadBlockers = updater.blockers;

/** Starts reloading this tab onto newer builds at safe moments. Returns how to stop. */
export const watchAutoUpdate = updater.watch;
