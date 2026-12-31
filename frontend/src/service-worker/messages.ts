import { isSpaPath } from "../lib/screens.ts";

export const REQUEST_PAGE_BUILD = "smartfire:request-page-build";

export const PAGE_BUILD = "smartfire:page-build";

/**
 * A notification click asks the open app to route itself; the app answers on the sent port. A
 * `null` href asks about a page the app doesn't have, which only a page load can show.
 */
export const NAVIGATE_NOTIFICATION = "smartfire:navigate-notification";

/** A page tells the worker whether it holds a call, which loading a page over it would end. */
export const CALL_ACTIVE = "smartfire:call-active";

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

/** The SPA path, search and hash a notification click asks this page to open, else `null`. */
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
      isSpaPath(url.pathname)
      ? `${url.pathname}${url.search}${url.hash}`
      : null;
  } catch {
    return null;
  }
}

/** Whether a notification click asks this page about a destination outside the app. */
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
