import { describe, expect, it } from "vitest";
import { SCREENS } from "./lib/screens.ts";
import { router } from "./router.tsx";

/** `pattern` with its parameters filled with 7, 8, 9 in order. */
function sample(pattern: string): string {
  let next = 7;

  return pattern.replace(/:[a-z_]+/g, () => String(next++));
}

/** Whether the router has a route for the SPA URL `path` (a leaf route, not a not-found). */
function routed(path: string): boolean {
  // The router matches below its `/app/` basepath.
  const matches = router.matchRoutes(path.replace(/^\/app/, ""), {});

  const leaf = matches.at(-1)?.routeId;

  // Unmatched paths stop at the root, or at the pathless shell (its not-found fallback).
  return leaf !== undefined && leaf !== "__root__" && leaf !== "/shell";
}

/** Parameter names and an index route's trailing slash do not distinguish screen patterns. */
function routePattern(pattern: string): string {
  return pattern.replace(/[$:][A-Za-z_][A-Za-z_0-9]*/g, ":id").replace(/\/$/, "");
}

describe("the screen map and the router", () => {
  it("routes every ported screen, and none the SPA forwards to classic", () => {
    for (const screen of SCREENS) {
      expect(routed(sample(screen.spa)), screen.spa).toBe(screen.ported);
    }
  });

  it("maps every public router route back to a ported classic page", () => {
    const mapped = new Set(
      SCREENS.filter((screen) => screen.ported).map((screen) => routePattern(screen.spa)),
    );

    // These are SPA-only tools, without a classic page of their own. Classic has no agent
    // profile page (only /agents/:id/approvals and /agents/:id/events), so the profile is one.
    // The profile and the workspace also have a phone page each, pushed from the section list
    // their root shows there; the root itself maps to the classic page.
    const internal = new Set([
      "/app/_kitchen-sink",
      "/app/r/:id/t/new",
      "/app/agents/:id",
      "/app/settings/profile",
      "/app/admin/workspace",
      // Private invites are new with the SPA; classic only had the shared join link.
      "/app/admin/invites",
      // File templates are administered only in the SPA.
      "/app/admin/templates",
      // The voice soundboard is new with the SPA; classic had no soundboard.
      "/app/admin/sounds",
      // So are stickers; classic had none.
      "/app/admin/stickers",
      // The server guide (Discord's) is new with the SPA; classic had no guide page.
      "/app/guide",
      // Ignoring people (Discord's) is new with the SPA; classic had no ignore list.
      "/app/settings/ignored",
      // Personal agents (Connect an agent) are new with the SPA; classic had no such page.
      "/app/settings/agents",
      "/app/agents/new",
      // Where a Google confirmation started from the SPA's dialog comes back; no page of its own.
      "/app/sudo/continue",
      // The full-page confirmation; the retained /sudo/new keeps serving its own page until the
      // server's gate sends pages here.
      "/app/sudo/new",
      // The signed-out pages are outside the signed-in screen map; their retained URLs keep
      // serving the retained pages until a later slice makes these canonical.
      "/app/session/new",
      "/app/two_factor/challenge",
      "/app/session/transfers/:id",
      "/app/passwords/new",
      "/app/passwords/:id",
      "/app/email_addresses/confirm/:id",
      "/app/join/:id",
      "/app/invite/:id",
      "/app/first_run",
      // Two-step setup: outside the signed-in screen map, like the signed-out pages.
      "/app/two_factor/setup",
      // So are About, Privacy and Terms, for anyone; /about, /privacy and /terms stay retained.
      "/app/about",
      "/app/privacy",
      "/app/terms",
      // Connecting an app as an agent (OAuth) is new with the SPA: its approval page, and the
      // error page for a request the server can't hand back (public, like About).
      "/app/oauth/consent/:id",
      "/app/oauth/error",
    ]);

    for (const route of Object.values(router.routesById)) {
      if (route.id === "__root__" || route.id === "/shell") {
        continue;
      }

      const path = routePattern(`/app${route.fullPath}`);

      expect(mapped.has(path) || internal.has(path), path).toBe(true);
    }
  });
});
