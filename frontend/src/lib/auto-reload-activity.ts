/**
 * When the person last used this tab, carried across an automatic reload. Loading the app
 * normally counts as using it; a reload the app did by itself must not, or a desktop left open
 * overnight would turn active and the server would hold back the phone's notifications.
 */

const KEY = "smartfire:auto-reload-activity";

/**
 * How long after a reload its stash still counts: long enough for the next page to connect, even
 * through a deploy that keeps the server away for minutes.
 */
export const ACTIVITY_STASH_MS = 300_000;

/** What an automatic reload left behind; `null` for a tab nobody had used. */
export interface StashedActivity {
  readonly lastInputAt: number | null;
}

let lastInputAt: number | null = null;

/** Presence records here when the tab was last used, so a reload can carry it over. */
export function noteLastInput(at: number | null): void {
  lastInputAt = at;
}

/** Leaves the last input for the page an automatic reload is about to load. */
export function stashActivity(now: number): void {
  try {
    sessionStorage.setItem(KEY, JSON.stringify({ savedAt: now, lastInputAt }));
  } catch {
    // Without storage the next page counts as opened by its person, as before.
  }
}

function parse(raw: string, now: number): StashedActivity | null {
  const value: unknown = JSON.parse(raw);

  if (
    !(value instanceof Object) ||
    !("savedAt" in value) ||
    !("lastInputAt" in value) ||
    !Number.isFinite(value.savedAt)
  ) {
    return null;
  }

  const age = now - Number(value.savedAt);

  if (age < 0 || age > ACTIVITY_STASH_MS) {
    return null;
  }

  if (value.lastInputAt === null) {
    return { lastInputAt: null };
  }

  return Number.isFinite(value.lastInputAt) ? { lastInputAt: Number(value.lastInputAt) } : null;
}

/**
 * What the automatic reload that loaded this page stashed, or `null` when the page was opened
 * some other way. The stash is used once: a later reload by hand starts fresh.
 */
export function takeStashedActivity(now: number): StashedActivity | null {
  try {
    const raw = sessionStorage.getItem(KEY);

    if (raw === null) {
      return null;
    }

    sessionStorage.removeItem(KEY);

    return parse(raw, now);
  } catch {
    return null;
  }
}
