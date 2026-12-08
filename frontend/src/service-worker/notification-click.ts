/// <reference lib="webworker" />
import { isSpaPath, spaUrlFor } from "../lib/screens.ts";
import { NAVIGATE_NOTIFICATION } from "./messages.ts";

/** How long an open app has to take over a click before its window loads the page instead. */
const ROUTE_ACK_MS = 500;

interface NotificationTarget {
  readonly url: string;
  /** The path to route to inside an open app; `null` for a page the SPA doesn't have. */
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

  return { url: new URL(spaHref, origin).href, spaHref };
}

function showsApp(client: WindowClient): boolean {
  const url = parseUrl(client.url);

  return url !== null && isSpaPath(url.pathname);
}

/** The window to reuse: the app over other pages, then the focused, then a visible one. */
export function preferredClient(
  clients: readonly WindowClient[],
  origin: string,
): WindowClient | undefined {
  const rank = (client: WindowClient) =>
    (showsApp(client) ? 4 : 0) +
    (client.focused ? 2 : 0) +
    (client.visibilityState === "visible" ? 1 : 0);

  return clients
    .filter((client) => parseUrl(client.url)?.origin === origin)
    .sort((a, b) => rank(b) - rank(a))[0];
}

/** Whether the app open in `client` took over the click, keeping its page and live connection. */
export async function routeInPlace(client: WindowClient, href: string): Promise<boolean> {
  if (!showsApp(client)) {
    return false;
  }

  try {
    const { port1, port2 } = new MessageChannel();
    let timeout: ReturnType<typeof setTimeout> | undefined;

    try {
      return await new Promise<boolean>((resolve) => {
        timeout = setTimeout(() => resolve(false), ROUTE_ACK_MS);
        port1.onmessage = () => resolve(true);
        client.postMessage({ kind: NAVIGATE_NOTIFICATION, href }, [port2]);
      });
    } finally {
      clearTimeout(timeout);
      port1.close();
    }
  } catch {
    return false;
  }
}
