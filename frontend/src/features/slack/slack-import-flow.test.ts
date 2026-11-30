import { afterEach, describe, expect, it } from "vitest";
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import {
  adminFlow,
  adminOpening,
  cachedScan,
  personalFlow,
  personalOpening,
  personalStepKey,
  RESUME_KEY,
  rememberResume,
  takeResume,
} from "./slack-import-flow.ts";

const NOW = Date.parse("2026-11-30T12:00:00Z");

const adminCatalog = (overrides: Partial<SlackAdminCatalog> = {}): SlackAdminCatalog => ({
  scanId: 7,
  status: "completed",
  includePrivate: true,
  checkedCount: 1,
  totalCount: 1,
  skippedEmpty: 0,
  skippedStale: 0,
  error: null,
  startedAt: "2026-11-30T11:00:00Z",
  finishedAt: "2026-11-30T11:01:00Z",
  channels: [
    {
      id: "C1",
      name: "general",
      isPrivate: false,
      numMembers: 3,
      lastMessageAt: "2026-11-29T12:00:00Z",
      defaultAction: "create",
      defaultMergeRoomId: null,
      lockedRoomId: null,
      lockedRoomName: null,
      coverage: null,
    },
  ],
  rooms: [],
  ...overrides,
});

const personalCatalog = (overrides: Partial<SlackPersonalCatalog> = {}): SlackPersonalCatalog => ({
  scanId: 3,
  status: "completed",
  checkedCount: 1,
  totalCount: 1,
  skippedEmpty: 0,
  skippedStale: 0,
  error: null,
  startedAt: "2026-11-30T11:00:00Z",
  finishedAt: "2026-11-30T11:01:00Z",
  conversations: [],
  users: [],
  ...overrides,
});

const page = (overrides: Partial<SlackPersonal> = {}): SlackPersonal => ({
  activeRun: null,
  teamKnown: true,
  connection: { state: "connected" },
  connectPath: "/slack/oauth/start",
  runs: [],
  ...overrides,
});

describe("the admin import flow", () => {
  it("opens on an active import, or loads the catalog for step 1", () => {
    expect(adminOpening(null)).toEqual({ step: "loading", next: "scope" });
    expect(adminOpening({ id: 4, kind: "workspace", mode: "import", status: "running" })).toEqual({
      step: "importing",
      runId: 4,
    });
    // An old dry run isn't the modal's to show.
    expect(adminOpening({ id: 4, kind: "workspace", mode: "dry_run", status: "running" })).toEqual({
      step: "loading",
      next: "scope",
    });
  });

  it("goes from scope through scanning to select, and back", () => {
    const opening = adminOpening(null);
    const scope = adminFlow(opening, { type: "catalog", catalog: adminCatalog() });

    expect(scope.step).toBe("scope");

    const scanning = adminFlow(scope, {
      type: "catalog",
      catalog: adminCatalog({ status: "running", scanId: 8 }),
    });

    expect(scanning.step).toBe("scanning");

    const select = adminFlow(scanning, { type: "catalog", catalog: adminCatalog({ scanId: 8 }) });

    expect(select).toMatchObject({ step: "select", choices: { C1: { checked: true } } });
    expect(adminFlow(select, { type: "back" }).step).toBe("scope");
    expect(adminFlow(scope, { type: "continue" }).step).toBe("select");
  });

  it("keeps the choices while the same scan is read again", () => {
    const select = adminFlow(
      { step: "loading", next: "select" },
      { type: "catalog", catalog: adminCatalog() },
    );

    const unchecked = adminFlow(select, {
      type: "choices",
      choices: {
        C1: { checked: false, action: "create", name: "general", roomId: null, locked: false },
      },
    });

    expect(adminFlow(unchecked, { type: "catalog", catalog: adminCatalog() })).toMatchObject({
      choices: { C1: { checked: false } },
    });
  });

  it("stays on the import once started, and loads again for more", () => {
    const importing = adminFlow(adminOpening(null), { type: "started", runId: 9 });

    expect(adminFlow(importing, { type: "catalog", catalog: adminCatalog() })).toBe(importing);
    expect(adminFlow(importing, { type: "more" })).toEqual({ step: "loading", next: "select" });
  });

  it("offers a recent scan of the same channel types", () => {
    expect(cachedScan(adminCatalog(), true, NOW)).toBe(true);
    expect(cachedScan(adminCatalog(), false, NOW)).toBe(false);
    expect(cachedScan(adminCatalog({ scanId: null }), true, NOW)).toBe(false);
  });
});

describe("the personal import flow", () => {
  it("opens where the person stands", () => {
    expect(personalOpening(page(), personalCatalog(), NOW)).toBe("catalog");
    expect(
      personalOpening(page(), personalCatalog({ finishedAt: "2026-11-01T00:00:00Z" }), NOW),
    ).toBe("scan");
    expect(personalOpening(page({ connection: { state: "none" } }), null, NOW)).toBe("connect");
    expect(
      personalOpening(
        page({ activeRun: { id: 2, kind: "personal", mode: "import", status: "queued" } }),
        null,
        NOW,
      ),
    ).toBe("importing");
  });

  it("defaults to three months, keeps a picked window across reads, and stops on a cancel", () => {
    const select = personalFlow(
      { step: "loading", next: "scope" },
      { type: "catalog", catalog: personalCatalog() },
    );

    expect(select).toMatchObject({ step: "select", window: "3m" });

    const month = personalFlow(select, { type: "window", window: "1m" });

    const rescanned = personalFlow(month, {
      type: "catalog",
      catalog: personalCatalog({ scanId: 4 }),
    });

    expect(rescanned).toMatchObject({ step: "select", window: "1m" });

    const stopped = personalFlow(rescanned, {
      type: "catalog",
      catalog: personalCatalog({ status: "cancelled" }),
    });

    expect(stopped.step).toBe("stopped");
    expect(personalStepKey(stopped)).toBe("scanning");
    expect(personalStepKey({ step: "loading", next: "select" })).toBe("select");
  });
});

describe("resuming a modal after Slack's sign-in", () => {
  afterEach(() => sessionStorage.clear());

  it("reopens only the modal it was remembered for, once", () => {
    rememberResume("personal");

    expect(takeResume("admin")).toBe(false);
    expect(sessionStorage.getItem(RESUME_KEY)).toBe("personal");
    expect(takeResume("personal")).toBe(true);
    expect(takeResume("personal")).toBe(false);
  });
});
