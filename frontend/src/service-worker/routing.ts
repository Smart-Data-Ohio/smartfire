import { FILES_PATH, OAUTH_NAVIGATION_PATHS } from "./policy.ts";
import type { WorkerBuild } from "./runtime.ts";

type WorkerRequest =
  | { readonly requestMethod: "GET"; readonly requestMode: "navigate" }
  | { readonly requestMethod: "GET"; readonly urlPattern: string };

export interface NetworkRoute {
  readonly condition: { readonly not: { readonly or: readonly WorkerRequest[] } };
  readonly source: "network";
}

export interface NavigationNetworkRoute {
  readonly condition: {
    readonly requestMethod: "GET";
    readonly requestMode: "navigate";
    readonly urlPattern: string;
  };
  readonly source: "network";
}

export type StaticRoute = NavigationNetworkRoute | NetworkRoute;

interface RoutingInstallEvent extends Event {
  addRoutes?(route: StaticRoute | readonly StaticRoute[]): Promise<void>;
}

/** OAuth start and callback navigations bypass the worker completely so state is never intercepted. */
export function oauthNetworkRoutes(origin: string): readonly NavigationNetworkRoute[] {
  const patterns = [
    // `{.:format}?` also matches the routes' optional Rails format suffix (`.json`).
    ...OAUTH_NAVIGATION_PATHS.map((path) => `${new URL(path, origin).href}{.:format}?`),
    `${new URL("/oauth/", origin).href}*`,
  ];

  return patterns.map((urlPattern) => ({
    condition: { requestMethod: "GET", requestMode: "navigate", urlPattern },
    source: "network",
  }));
}

/** Opening or downloading an uploaded file bypasses the worker, so the browser does all of it. */
export function fileNetworkRoute(origin: string): NavigationNetworkRoute {
  return {
    condition: {
      requestMethod: "GET",
      requestMode: "navigate",
      urlPattern: `${new URL(FILES_PATH, origin).href}*`,
    },
    source: "network",
  };
}

/** Pass-through requests reach the network without waking the worker during a script swap. */
export function networkRoute(origin: string, build: WorkerBuild): NetworkRoute {
  const classicAssets = new URL("/assets/", origin).href;
  const offline = new URL(build.offline, origin).href;
  const spaAssets = new URL(".", new URL(build.page, origin)).href;
  const patterns = new Set([`${classicAssets}*`, `${spaAssets}*`, offline]);

  // The build's precache lives under assets/ plus offline.html. Preserve any future entries
  // outside those paths without adding one condition for every emitted chunk.
  for (const path of build.precache) {
    const url = new URL(path, origin).href;

    if (!url.startsWith(classicAssets) && !url.startsWith(spaAssets) && url !== offline) {
      patterns.add(url);
    }
  }

  const handled: WorkerRequest[] = [{ requestMethod: "GET", requestMode: "navigate" }];

  for (const urlPattern of patterns) {
    handled.push({ requestMethod: "GET", urlPattern });
  }

  return { condition: { not: { or: handled } }, source: "network" };
}

/** All static routes in evaluation order: OAuth and file bypasses first, then the general pass-through. */
export function staticRoutes(origin: string, build: WorkerBuild): readonly StaticRoute[] {
  return [...oauthNetworkRoutes(origin), fileNetworkRoute(origin), networkRoute(origin, build)];
}

/** addRoutes must be called synchronously during install, before its first awaited work. */
export async function installNetworkRoute(
  event: RoutingInstallEvent,
  origin: string,
  build: WorkerBuild,
): Promise<void> {
  if (event.addRoutes === undefined) {
    return;
  }

  try {
    await event.addRoutes(staticRoutes(origin, build));
  } catch {
    // Older implementations expose addRoutes but reject not/or; keep the fetch handler.
  }
}
