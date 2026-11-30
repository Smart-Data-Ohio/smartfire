import { afterEach, describe, expect, it } from "vitest";
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import {
  activeImport,
  adminFlow,
  adminOpening,
  cachedScan,
  personalFlow,
  personalOpening,
  personalStepKey,
  RESUME_KEY,
  rememberResume,
  staleScan,
  takeResume,
} from "./slack-import-flow.ts";

const NOW = Date.parse("2026-11-30T12:00:00Z");

const adminCatalog = (overrides: Partial<SlackAdminCatalog> = {}): SlackAdminCatalog => ({
  scanId: 7,
  status: "completed",
  includePrivate: true,
  activeCount: 1,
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
  activeCount: 1,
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

  it("ignores a person's own active DM import", () => {
    const personal = { id: 5, kind: "personal", mode: "import", status: "running" } as const;

    expect(activeImport(personal, "workspace")).toBeNull();
    expect(activeImport(personal, "personal")).toBe(5);
    expect(adminOpening(personal)).toEqual({ step: "loading", next: "scope" });
  });

  it("keeps a cancelled scan cancelled when a delayed running answer arrives", () => {
    const scanning = adminFlow(adminOpening(null), {
      type: "catalog",
      catalog: adminCatalog({ status: "running", scanId: 8 }),
    });

    const cancelled = adminFlow(scanning, {
      type: "catalog",
      catalog: adminCatalog({ status: "cancelled", scanId: 8 }),
    });

    expect(cancelled.step).toBe("scope");
    expect(
      adminFlow(cancelled, {
        type: "catalog",
        catalog: adminCatalog({ status: "running", scanId: 8 }),
      }),
    ).toBe(cancelled);
  });

  it("ignores answers from an earlier scan", () => {
    const select = adminFlow(
      { step: "loading", next: "select" },
      { type: "catalog", catalog: adminCatalog({ scanId: 9 }) },
    );

    expect(
      adminFlow(select, {
        type: "catalog",
        catalog: adminCatalog({ status: "running", scanId: 8 }),
      }),
    ).toBe(select);
    expect(adminFlow(select, { type: "catalog", catalog: adminCatalog({ scanId: 8 }) })).toBe(
      select,
    );
    // A newer scan still moves the flow on.
    expect(
      adminFlow(select, {
        type: "catalog",
        catalog: adminCatalog({ status: "running", scanId: 10 }),
      }).step,
    ).toBe("scanning");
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

  it("ignores an active workspace import", () => {
    const workspace = { id: 6, kind: "workspace", mode: "import", status: "running" } as const;

    expect(activeImport(workspace, "personal")).toBeNull();
    expect(personalOpening(page({ activeRun: workspace }), personalCatalog(), NOW)).toBe("catalog");
  });

  it("rejects a delayed running answer after a stop, and answers from earlier scans", () => {
    const scanning = personalFlow(
      { step: "loading", next: "scope" },
      { type: "catalog", catalog: personalCatalog({ status: "running", scanId: 5 }) },
    );

    const stopped = personalFlow(scanning, {
      type: "catalog",
      catalog: personalCatalog({ status: "cancelled", scanId: 5 }),
    });

    expect(stopped.step).toBe("stopped");
    expect(
      personalFlow(stopped, {
        type: "catalog",
        catalog: personalCatalog({ status: "running", scanId: 5 }),
      }),
    ).toBe(stopped);
    expect(
      personalFlow(stopped, { type: "catalog", catalog: personalCatalog({ scanId: 4 }) }),
    ).toBe(stopped);
    expect(
      personalFlow(stopped, {
        type: "catalog",
        catalog: personalCatalog({ status: "running", scanId: 6 }),
      }).step,
    ).toBe("scanning");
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
      catalog: personalCatalog({ status: "cancelled", scanId: 5 }),
    });

    expect(stopped.step).toBe("stopped");
    expect(personalStepKey(stopped)).toBe("scanning");
    expect(personalStepKey({ step: "loading", next: "select" })).toBe("select");
  });
});

describe("stale scan answers", () => {
  it("are earlier scans, or running after the same scan settled", () => {
    const seen = { scanId: 4, status: "completed" };

    expect(staleScan(null, { scanId: 1, status: "running" })).toBe(false);
    expect(staleScan(seen, { scanId: 3, status: "completed" })).toBe(true);
    expect(staleScan(seen, { scanId: 4, status: "running" })).toBe(true);
    expect(staleScan({ scanId: 4, status: "failed" }, { scanId: 4, status: "running" })).toBe(true);
    expect(staleScan(seen, { scanId: 4, status: "completed" })).toBe(false);
    expect(staleScan({ scanId: 4, status: "running" }, { scanId: 4, status: "running" })).toBe(
      false,
    );
    expect(staleScan(seen, { scanId: 5, status: "running" })).toBe(false);
    expect(staleScan({ scanId: null, status: "idle" }, { scanId: 1, status: "running" })).toBe(
      false,
    );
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
