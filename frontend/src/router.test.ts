import { describe, expect, it } from "vitest";
import { parseBoardSearch } from "./lib/board-search.ts";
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
      // The room-scoped handoff dialog and link form are where the classic pages' resolvers land.
      "/app/r/:id/t/:id/handoff",
      "/app/r/:id/t/:id/links",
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

describe("board route search", () => {
  it("keeps valid board search and drops invalid values", () => {
    expect(parseBoardSearch({ view: "board", status: "all", owner: 7, tag: "api" })).toEqual({
      view: "board",
      status: "all",
      owner: "7",
      tag: "api",
    });
    expect(parseBoardSearch({ view: "other", status: "blocked", owner: [], tag: false })).toEqual(
      {},
    );
  });

  it("inherits board search on posts/new, threads and ordinary room child routes", () => {
    for (const path of [
      "/r/900/posts/new",
      "/r/900/t/42",
      "/r/900/t/42/handoff",
      "/r/900/t/42/links",
      "/r/900/files",
      "/r/900/automations",
      "/r/900/m/123",
    ]) {
      const leaf = router
        .matchRoutes(path, { view: "board", status: "all", owner: "me", tag: "api", m: 123 })
        .at(-1);

      expect(leaf?.search).toMatchObject({ view: "board", status: "all", owner: "me", tag: "api" });

      if (path.startsWith("/r/900/t/42")) expect(leaf?.search).toHaveProperty("m", 123);
    }

    expect(
      router.matchRoutes("/r/900/t/new", { parent: 123, status: "open" }).at(-1)?.search,
    ).toMatchObject({ parent: 123, status: "open" });
  });
});

describe("handoff routes", () => {
  it("opens the handoff dialog over the thread pane", () => {
    const matches = router.matchRoutes("/r/900/t/42/handoff", {});

    expect(matches.at(-1)?.routeId).toBe("/shell/r/$roomId/t/$threadId/handoff");
    expect(matches.at(-1)?.params).toMatchObject({ roomId: 900, threadId: 42 });
    // The thread stays matched under the dialog, so its pane stays open.
    expect(matches.map((match) => match.routeId)).toContain("/shell/r/$roomId/t/$threadId");
  });

  it("resolves a bare handoff link, and only for a thread id", () => {
    const matches = router.matchRoutes("/t/42/handoff", {});

    expect(matches.at(-1)?.routeId).toBe("/shell/t/$threadId/handoff");
    expect(matches.at(-1)?.params).toMatchObject({ threadId: 42 });
    // A malformed id fails the params parse: the page is not found, nothing is fetched.
    expect(router.matchRoutes("/t/abc/handoff", {}).at(-1)?.paramsError).toBeTruthy();
  });

  it("opens a post's link form over its thread pane", () => {
    const matches = router.matchRoutes("/r/900/t/42/links", {});

    expect(matches.at(-1)?.routeId).toBe("/shell/r/$roomId/t/$threadId/links");
    expect(matches.at(-1)?.params).toMatchObject({ roomId: 900, threadId: 42 });
    expect(matches.map((match) => match.routeId)).toContain("/shell/r/$roomId/t/$threadId");
  });

  it("resolves a bare links link, and only for a thread id", () => {
    const matches = router.matchRoutes("/t/42/links", {});

    expect(matches.at(-1)?.routeId).toBe("/shell/t/$threadId/links");
    expect(matches.at(-1)?.params).toMatchObject({ threadId: 42 });
    expect(router.matchRoutes("/t/abc/links", {}).at(-1)?.paramsError).toBeTruthy();
  });
});
