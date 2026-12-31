/// <reference lib="webworker" />
import { isShellSpaPath, isSpaPath, spaUrlFor } from "../lib/screens.ts";
import { NAVIGATE_NOTIFICATION, type RouteOutcome, routeOutcome } from "./messages.ts";

/**
 * How long an open app has to answer a click before its window loads the page instead. A
 * background window is throttled, and can take seconds to run the handler that answers.
 */
const ROUTE_ACK_MS = 3_000;

interface NotificationTarget {
  readonly url: string;
  /**
   * The path to route to inside an open app; `null` for a page the app can't open in place. That
   * is a page the SPA doesn't have, and one under `/app/` that mounts without the signed-in
   * shell, such as two-factor setup or About: routing there would take the shell, and a call in
   * it, down.
   */
  readonly spaHref: string | null;
}

/** A payload's click path, or `null` when it has none: payloads come from older servers too. */
export function notificationPath(notification: Pick<Notification, "data">): string | null {
  const data: unknown = notification.data;

  return data instanceof Object &&
    !Array.isArray(data) &&
    "path" in data &&
    !(data.path instanceof Object) &&
    String(data.path) === data.path
    ? data.path
    : null;
}

/** `URL.parse`, which iOS before 18 doesn't have. */
function parseUrl(url: string, base?: string): URL | null {
  try {
    return new URL(url, base);
  } catch {
    return null;
  }
}

/** Opens classic push paths at their SPA URL; a missing, non-HTTP(S) or foreign path opens `/app/`. */
export function resolveNotificationTarget(path: string | null, origin: string): NotificationTarget {
  const url = path ? parseUrl(path, origin) : null;

  if (
    url === null ||
    url.origin !== origin ||
    (url.protocol !== "https:" && url.protocol !== "http:")
  ) {
    return { url: `${origin}/app/`, spaHref: "/app/" };
  }

  const spa = isSpaPath(url.pathname)
    ? `${url.pathname}${url.search}`
    : spaUrlFor(url.pathname, url.search);

  if (spa === null) {
    return { url: url.href, spaHref: null };
  }

  const spaHref = `${spa}${url.hash}`;
  const destination = new URL(spaHref, origin);

  return {
    url: destination.href,
    spaHref: isShellSpaPath(destination.pathname) ? spaHref : null,
  };
}

/** Sign-in and public pages mount without the shell, so nothing there answers a click. */
function showsShell(client: WindowClient): boolean {
  const url = parseUrl(client.url);

  return url !== null && isShellSpaPath(url.pathname);
}

/**
 * The window to reuse: the signed-in app over other pages, then the focused, then a visible one.
 * A sign-in or public page under `/app/` is one of the other pages, however focused it is: it
 * can't take the click in place, and the app in another window can.
 */
export function preferredClient(
  clients: readonly WindowClient[],
  origin: string,
): WindowClient | undefined {
  const rank = (client: WindowClient) =>
    (showsShell(client) ? 4 : 0) +
    (client.focused ? 2 : 0) +
    (client.visibilityState === "visible" ? 1 : 0);

  return clients
    .filter((client) => parseUrl(client.url)?.origin === origin)
    .sort((a, b) => rank(b) - rank(a))[0];
}

/**
 * Asks the app open in `client` to take the click, which keeps its page, live connection and
 * call. `href` is the screen to open, or `null` for a page the app can't open in place: it says
 * instead when a page load would end a call.
 */
export async function routeInPlace(
  client: WindowClient,
  href: string | null,
): Promise<RouteOutcome> {
  if (!showsShell(client)) {
    return "unhandled";
  }

  try {
    const { port1, port2 } = new MessageChannel();
    let timeout: ReturnType<typeof setTimeout> | undefined;

    try {
      return await new Promise<RouteOutcome>((resolve) => {
        timeout = setTimeout(() => resolve("unhandled"), ROUTE_ACK_MS);
        port1.onmessage = (event) => resolve(routeOutcome(event));
        client.postMessage({ kind: NAVIGATE_NOTIFICATION, href }, [port2]);
      });
    } finally {
      clearTimeout(timeout);
      port1.close();
    }
  } catch {
    return "unhandled";
  }
}
