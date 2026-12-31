import { isShellSpaPath } from "../lib/screens.ts";

export const REQUEST_PAGE_BUILD = "smartfire:request-page-build";

export const PAGE_BUILD = "smartfire:page-build";

/**
 * A notification click asks the open app to route itself; the app answers on the sent port. A
 * `null` href asks about a page the app can't open in place, which only a page load can show.
 */
export const NAVIGATE_NOTIFICATION = "smartfire:navigate-notification";

/** A page tells the worker whether it holds a call, which loading a page over it would end. */
export const CALL_ACTIVE = "smartfire:call-active";

/** The worker tells a page that reported another build than its own that a newer one is live. */
export const UPDATE_AVAILABLE = "smartfire:update-available";

/** The worker tells open pages that the browser changed the push subscription. */
export const PUSH_SUBSCRIPTION_CHANGED = "push-subscription-changed";

/** The endpoint the browser's new push subscription replaced, when the browser named it. */
export interface PushSubscriptionChange {
  readonly replacedEndpoint: string | null;
}

/**
 * What the open app did with a notification click: opened it, refused a page load because it
 * holds a call, or left it to the worker.
 */
export type RouteOutcome = "routed" | "in-call" | "unhandled";

/** Messages cross a browser boundary; accept only the app's own entry fingerprint. */
export function pageBuildMessage(
  event: Pick<MessageEvent<unknown>, "data">,
  origin: string,
): string | null {
  const value = event.data;

  try {
    if (
      !(value instanceof Object) ||
      !("kind" in value) ||
      value.kind !== PAGE_BUILD ||
      !("page" in value) ||
      String(value.page) !== value.page
    ) {
      return null;
    }

    const url = new URL(value.page);

    return url.origin === origin && /^\/app\/assets\/[^/]+-[\w-]{8,}\.js$/.test(url.pathname)
      ? url.href
      : null;
  } catch {
    return null;
  }
}

export function requestsPageBuild(event: Pick<MessageEvent<unknown>, "data">): boolean {
  const value = event.data;

  return value instanceof Object && "kind" in value && value.kind === REQUEST_PAGE_BUILD;
}

/**
 * The path, search and hash of the shell screen a notification click asks this page to open,
 * else `null`. Sign-in and public pages under `/app/` mount without the shell: routing to one
 * in place would take the shell, and a call in it, down.
 */
export function notificationNavigateHref(
  event: Pick<MessageEvent<unknown>, "data">,
  origin: string,
): string | null {
  const value = event.data;

  try {
    if (
      !(value instanceof Object) ||
      !("kind" in value) ||
      value.kind !== NAVIGATE_NOTIFICATION ||
      !("href" in value) ||
      value.href instanceof Object ||
      String(value.href) !== value.href
    ) {
      return null;
    }

    const url = new URL(value.href, origin);

    return url.origin === origin &&
      (url.protocol === "https:" || url.protocol === "http:") &&
      isShellSpaPath(url.pathname)
      ? `${url.pathname}${url.search}${url.hash}`
      : null;
  } catch {
    return null;
  }
}

/** Whether a notification click asks this page about a destination it can't open in place. */
export function asksAboutPageLoad(event: Pick<MessageEvent<unknown>, "data">): boolean {
  const value = event.data;

  return (
    value instanceof Object &&
    "kind" in value &&
    value.kind === NAVIGATE_NOTIFICATION &&
    "href" in value &&
    value.href === null
  );
}

/** The app's answer to a notification click. Pages from before call-aware routing answer `true`. */
export function routeOutcome(event: Pick<MessageEvent<unknown>, "data">): RouteOutcome {
  const answer = event.data;

  if (answer === true || answer === "routed") {
    return "routed";
  }

  return answer === "in-call" ? "in-call" : "unhandled";
}

/** Whether a page reports that it holds a call; `null` for any other message. */
export function callActiveMessage(event: Pick<MessageEvent<unknown>, "data">): boolean | null {
  const value = event.data;

  if (
    !(value instanceof Object) ||
    !("kind" in value) ||
    value.kind !== CALL_ACTIVE ||
    !("active" in value)
  ) {
    return null;
  }

  if (value.active === true) {
    return true;
  }

  return value.active === false ? false : null;
}

/**
 * Whether the worker says a newer build is live. It can't tell newer from older, only different:
 * the page checks what the server serves before it acts on this.
 */
export function announcesNewerBuild(event: Pick<MessageEvent<unknown>, "data">): boolean {
  const value = event.data;

  return value instanceof Object && "kind" in value && value.kind === UPDATE_AVAILABLE;
}

/** The worker's word that the push subscription changed; `null` for any other message. */
export function pushSubscriptionChange(
  event: Pick<MessageEvent<unknown>, "data">,
): PushSubscriptionChange | null {
  const value = event.data;

  if (
    !(value instanceof Object) ||
    !("type" in value) ||
    value.type !== PUSH_SUBSCRIPTION_CHANGED
  ) {
    return null;
  }

  const replaced = "oldEndpoint" in value ? value.oldEndpoint : null;

  return {
    replacedEndpoint:
      !(replaced instanceof Object) && String(replaced) === replaced ? replaced : null,
  };
}
