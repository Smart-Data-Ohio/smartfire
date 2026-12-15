import { describe, expect, it } from "vitest";
import type { IntegrationsHealth } from "../src/gen/IntegrationsHealth.ts";
import type { SearchResults } from "../src/gen/SearchResults.ts";
import type { Settings } from "../src/gen/Settings.ts";
import type { Workspace } from "../src/gen/Workspace.ts";
import { isIntegrationsHealth, isSearchResults, isSettings, isWorkspace } from "./contract.ts";
import type { Json } from "./json.ts";
import { get, harness } from "./s2/testing.ts";

/** The mock's own replies, which pass the contract, for the tests to break one field of. */
async function replies() {
  const { server } = harness();

  return {
    workspace: await get<Workspace>(server, "/api/v1/admin/workspace"),
    health: await get<IntegrationsHealth>(server, "/api/v1/admin/integrations_health"),
    settings: await get<Settings>(server, "/api/v1/settings"),
    search: await get<SearchResults>(server, "/api/v1/search?q=launch"),
  };
}

const withGithub = (settings: Settings, github: Json) => ({
  ...settings,
  integrations: { ...settings.integrations, github },
});

describe("the contract's guards", () => {
  it("pass the mock's replies", async () => {
    const { workspace, health, settings, search } = await replies();

    expect(isWorkspace(workspace)).toBe(true);
    expect(isIntegrationsHealth(health)).toBe(true);
    expect(isSettings(settings)).toBe(true);
    expect(isSearchResults(search)).toBe(true);
  });

  it("reject an AFK policy without its fields", async () => {
    const { workspace } = await replies();

    expect(isWorkspace({ ...workspace, afkPolicy: {} })).toBe(false);
    expect(isWorkspace({ ...workspace, afkPolicy: { roomId: null, timeoutMinutes: 5 } })).toBe(
      true,
    );
  });

  it("reject a health issue without its fields", async () => {
    const { health } = await replies();

    expect(
      isIntegrationsHealth({ ...health, github: { ...health.github, disconnected: [{}] } }),
    ).toBe(false);
    expect(
      isIntegrationsHealth({
        ...health,
        github: { ...health.github, disconnected: [{ subject: "octocat", detail: "revoked" }] },
      }),
    ).toBe(true);
  });

  it("reject a connected GitHub integration without its fields", async () => {
    const { settings } = await replies();

    expect(isSettings(withGithub(settings, { state: "connected" }))).toBe(false);
    expect(isSettings(withGithub(settings, { state: "rejected" }))).toBe(false);
    expect(
      isSettings(
        withGithub(settings, {
          state: "connected",
          name: "octocat",
          workspace: null,
          appToken: false,
        }),
      ),
    ).toBe(true);
    // A state a newer server adds passes on its tag; the settings screen falls back on it.
    expect(isSettings(withGithub(settings, { state: "suspended" }))).toBe(true);
  });

  it("reject a search section row without its fields", async () => {
    const { search } = await replies();

    const row = {
      id: 3,
      roomId: 12,
      roomKind: "open",
      title: "Launch",
      time: "2026-12-15T00:00:00Z",
      workStatus: null,
      cancelled: false,
    };

    expect(isSearchResults({ ...search, sections: [{ kind: "events", rows: [{}] }] })).toBe(false);
    expect(isSearchResults({ ...search, sections: [{ kind: "events", rows: [row] }] })).toBe(true);
  });
});
