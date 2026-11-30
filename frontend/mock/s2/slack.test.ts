import { Schema } from "effect";
import { describe, expect, it } from "vitest";
import {
  SlackAdminCatalog as SlackAdminCatalogSchema,
  SlackDisconnected as SlackDisconnectedSchema,
  SlackPersonalCatalog as SlackPersonalCatalogSchema,
  SlackPersonal as SlackPersonalSchema,
  SlackPlan as SlackPlanSchema,
  SlackRunChange as SlackRunChangeSchema,
  SlackRunList as SlackRunListSchema,
  SlackRunPage as SlackRunPageSchema,
  SlackRun as SlackRunSchema,
  SlackSetupChange as SlackSetupChangeSchema,
  SlackSetup as SlackSetupSchema,
} from "../../src/api/schema/slack.ts";
import type { SlackAdminCatalog } from "../../src/gen/SlackAdminCatalog.ts";
import type { SlackPersonal } from "../../src/gen/SlackPersonal.ts";
import type { SlackPersonalCatalog } from "../../src/gen/SlackPersonalCatalog.ts";
import type { SlackPlan } from "../../src/gen/SlackPlan.ts";
import type { SlackRun } from "../../src/gen/SlackRun.ts";
import type { SlackRunChange } from "../../src/gen/SlackRunChange.ts";
import type { SlackRunList } from "../../src/gen/SlackRunList.ts";
import type { SlackRunPage } from "../../src/gen/SlackRunPage.ts";
import type { SlackSetup } from "../../src/gen/SlackSetup.ts";
import type { SlackSetupChange } from "../../src/gen/SlackSetupChange.ts";
import type { Json } from "../json.ts";
import type { MockServer } from "../server.ts";
import { errorOf, expectStatus, get, harness, send } from "./testing.ts";

const API = "/api/v1";

/** Starts a run and checks the reply's shape. */
async function started(
  server: MockServer,
  path: string,
  body: Json,
  notice: string,
): Promise<SlackRun> {
  const change = await expectStatus<SlackRunChange>(server, "POST", `${API}${path}`, body, 200);

  Schema.decodeUnknownSync(SlackRunChangeSchema)(change);
  expect(change.notice).toBe(notice);

  return change.run;
}

/** Expects the classic alert as a 422. */
async function refused(server: MockServer, method: string, path: string, body: Json) {
  const json = await expectStatus<Json>(server, method, `${API}${path}`, body, 422);

  return errorOf(json);
}

/** Reads an active run's status until it settles, returning each status seen. */
async function settle(server: MockServer, path: string): Promise<string[]> {
  const seen: string[] = [];

  for (let read = 0; read < 5; read += 1) {
    const run = await get<SlackRun>(server, `${API}${path}`);

    Schema.decodeUnknownSync(SlackRunSchema)(run);
    seen.push(run.status);

    if (!run.active) break;
  }

  return seen;
}

describe("the mock's Slack import pages", () => {
  it("answer the contract's shapes", async () => {
    const { server } = harness();
    const setup = await get<SlackSetup>(server, `${API}/admin/slack`);

    Schema.decodeUnknownSync(SlackSetupSchema)(setup);
    expect(setup.configured).toBe(true);
    expect(setup.connection.state).toBe("connected");

    const runs = await get<SlackRunList>(server, `${API}/admin/slack/runs`);

    Schema.decodeUnknownSync(SlackRunListSchema)(runs);
    expect(runs.runs.map((run) => run.id)).toEqual([2, 1]);

    Schema.decodeUnknownSync(SlackRunPageSchema)(
      await get<SlackRunPage>(server, `${API}/admin/slack/runs/1`),
    );

    const plan = await get<SlackPlan>(server, `${API}/admin/slack/runs/1/plan`);

    Schema.decodeUnknownSync(SlackPlanSchema)(plan);
    expect(plan.conversations.map((row) => row.conversation.id)).toEqual(["C100", "C200", "G300"]);

    Schema.decodeUnknownSync(SlackPersonalSchema)(
      await get<SlackPersonal>(server, `${API}/slack/imports`),
    );
  });

  it("move a dry run on with each status read", async () => {
    const { server } = harness();

    const run = await started(
      server,
      "/admin/slack/runs",
      { includePrivate: true, oldest: null, latest: null },
      "Dry run started.",
    );

    expect(run.status).toBe("queued");
    expect(await settle(server, `/admin/slack/runs/${run.id}/status`)).toEqual([
      "running",
      "completed",
    ]);
  });

  it("refuse a second run while one is active", async () => {
    const { server } = harness();
    const body = { includePrivate: true, oldest: null, latest: null };

    await started(server, "/admin/slack/runs", body, "Dry run started.");

    expect(await refused(server, "POST", "/admin/slack/runs", body)).toEqual({
      tag: "Validation",
      message: "Another import is already running. Wait for it to finish.",
    });
  });

  it("import the checked conversations, then undo it", async () => {
    const { server } = harness();

    const body = (ids: string[]) => ({
      conversationIds: ids,
      roomTargets: {},
      preset: "full",
      oldest: null,
      latest: null,
    });

    expect((await refused(server, "POST", "/admin/slack/runs/1/import", body([]))).message).toBe(
      "Check at least one conversation to import.",
    );

    const run = await started(
      server,
      "/admin/slack/runs/1/import",
      body(["C100"]),
      "Full import started.",
    );

    await settle(server, `/admin/slack/runs/${run.id}/status`);

    const done = await get<SlackRun>(server, `${API}/admin/slack/runs/${run.id}/status`);

    expect(done.undoable).toBe(true);
    expect(done.catchUp).toBe(true);

    await started(server, `/admin/slack/runs/${run.id}/undo`, null, "Undo started.");
    expect(await settle(server, `/admin/slack/runs/${run.id}/status`)).toEqual(["undone"]);
  });

  it("block an undo behind a later import of the same conversations", async () => {
    const { server } = harness();

    const body = {
      conversationIds: ["C100"],
      roomTargets: {},
      preset: "full",
      oldest: null,
      latest: null,
    };

    const first = await started(server, "/admin/slack/runs/1/import", body, "Full import started.");

    await settle(server, `/admin/slack/runs/${first.id}/status`);

    const later = await started(
      server,
      `/admin/slack/runs/${first.id}/catch_up`,
      null,
      "Catch-up import started.",
    );

    await settle(server, `/admin/slack/runs/${later.id}/status`);

    const blocked = await get<SlackRun>(server, `${API}/admin/slack/runs/${first.id}/status`);
    const reason = `A later import (#${later.id}) also imported some of these conversations; undo that one first.`;

    expect(blocked.undoable).toBe(false);
    expect(blocked.undoBlockedReason).toBe(reason);
    expect(
      (await refused(server, "POST", `/admin/slack/runs/${first.id}/undo`, null)).message,
    ).toBe(reason);
  });

  it("guard the credentials with the password confirmation", async () => {
    const { server } = harness();

    await send(server, "POST", "/__mock/lapse-sudo", { on: true });

    const lapsed = await expectStatus<Json>(
      server,
      "PUT",
      `${API}/admin/slack`,
      { clientId: "9", clientSecret: null },
      403,
    );

    expect(errorOf(lapsed).tag).toBe("SudoRequired");

    await send(server, "POST", "/__mock/lapse-sudo", { on: false });

    const change = await expectStatus<SlackSetupChange>(
      server,
      "PUT",
      `${API}/admin/slack`,
      { clientId: "9", clientSecret: null },
      200,
    );

    Schema.decodeUnknownSync(SlackSetupChangeSchema)(change);
    expect(change.setup.clientId).toBe("9");
  });

  it("preview and import a person's own conversations", async () => {
    const { server } = harness();

    const preview = await started(
      server,
      "/slack/imports",
      { mode: "dry_run", dryRunId: null, conversationIds: [] },
      "Preview started.",
    );

    await settle(server, `/slack/imports/${preview.id}`);

    const done = await get<SlackRun>(server, `${API}/slack/imports/${preview.id}`);

    expect(done.conversations.map((each) => each.id)).toEqual(["DSELF", "D100", "M200"]);

    const imported = await started(
      server,
      "/slack/imports",
      { mode: "import", dryRunId: preview.id, conversationIds: ["D100"] },
      "Import started.",
    );

    expect(imported.kind).toBe("personal");
    // The workspace run is the administrator's, not the person's.
    expect((await send(server, "GET", `${API}/slack/imports/1`)).status).toBe(404);

    const disconnected = await expectStatus<Json>(
      server,
      "DELETE",
      `${API}/slack/connection`,
      null,
      422,
    );

    expect(errorOf(disconnected).message).toBe("Finish or cancel your running Slack import first.");

    await settle(server, `/slack/imports/${imported.id}`);
    Schema.decodeUnknownSync(SlackDisconnectedSchema)(
      await expectStatus<Json>(server, "DELETE", `${API}/slack/connection`, null, 200),
    );
  });
});

/** Reads a catalog until its scan settles, checking each read against the schema. */
async function scanned<T extends { readonly status: string }>(
  server: MockServer,
  path: string,
  decode: (input: T) => void,
): Promise<{ readonly catalog: T; readonly statuses: string[] }> {
  const statuses: string[] = [];

  for (let read = 0; read < 5; read += 1) {
    const catalog = await get<T>(server, `${API}${path}`);

    decode(catalog);
    statuses.push(catalog.status);

    if (catalog.status !== "running") return { catalog, statuses };
  }

  throw new Error(`${path} never settled: ${statuses.join(", ")}`);
}

const adminScan = async (server: MockServer, includePrivate = true) => {
  await expectStatus<SlackAdminCatalog>(
    server,
    "POST",
    `${API}/admin/slack/catalog/scan`,
    { includePrivate, refresh: true },
    200,
  );

  return scanned<SlackAdminCatalog>(
    server,
    "/admin/slack/catalog",
    Schema.decodeUnknownSync(SlackAdminCatalogSchema),
  );
};

const personalScan = async (server: MockServer) => {
  await expectStatus<SlackPersonalCatalog>(
    server,
    "POST",
    `${API}/slack/catalog/scan`,
    { refresh: false },
    200,
  );

  return scanned<SlackPersonalCatalog>(
    server,
    "/slack/catalog",
    Schema.decodeUnknownSync(SlackPersonalCatalogSchema),
  );
};

describe("the mock's Slack import modals", () => {
  it("scan channels, defaulting an exact public name to merge and a private one to create", async () => {
    const { server } = harness();
    const before = await get<SlackAdminCatalog>(server, `${API}/admin/slack/catalog`);

    Schema.decodeUnknownSync(SlackAdminCatalogSchema)(before);
    expect(before.status).toBe("idle");

    const { catalog, statuses } = await adminScan(server);

    expect(statuses).toEqual(["running", "completed"]);

    const byId = new Map(catalog.channels.map((channel) => [channel.id, channel]));

    expect([...byId.keys()]).toEqual(["C100", "C210", "G300", "C400"]);
    expect(byId.get("C100")).toMatchObject({ defaultAction: "merge", defaultMergeRoomId: 1 });
    expect(byId.get("C210")).toMatchObject({ defaultAction: "create", defaultMergeRoomId: null });
    expect(byId.get("G300")).toMatchObject({ isPrivate: true, defaultAction: "create" });
    expect(byId.get("C400")?.coverage).toMatchObject({ roomId: 5, runId: 2 });
    expect(catalog.skippedEmpty).toBe(3);

    const publicOnly = await adminScan(server, false);

    expect(publicOnly.catalog.channels.map((channel) => channel.id)).toEqual([
      "C100",
      "C210",
      "C400",
    ]);
  });

  it("import channels, cover them once finished, and drop the coverage on undo", async () => {
    const { server } = harness();
    const { catalog } = await adminScan(server);

    expect(
      (
        await refused(server, "POST", "/admin/slack/imports", {
          scanId: catalog.scanId,
          includePrivate: true,
          channels: [{ conversationId: "G300", action: "create", name: " " }],
        })
      ).message,
    ).toBe("Name the new room for #leadership.");
    expect(
      (
        await refused(server, "POST", "/admin/slack/imports", {
          scanId: catalog.scanId,
          includePrivate: true,
          channels: [{ conversationId: "C400", action: "merge", roomId: 1 }],
        })
      ).message,
    ).toBe("#announcements was imported into #announcements; it catches up there.");

    const run = await started(
      server,
      "/admin/slack/imports",
      {
        scanId: catalog.scanId,
        includePrivate: true,
        channels: [
          { conversationId: "C100", action: "merge", roomId: 1 },
          { conversationId: "G300", action: "create", name: "leadership" },
        ],
      },
      "Importing 2 channels.",
    );

    expect(run).toMatchObject({ kind: "workspace", mode: "import", windowPreset: "6m" });
    expect(await settle(server, `/admin/slack/runs/${run.id}/status`)).toEqual([
      "running",
      "completed",
    ]);

    const done = await get<SlackRun>(server, `${API}/admin/slack/runs/${run.id}/status`);
    const made = done.importedRooms.find((room) => room.conversationId === "G300");

    expect(done.importedRooms.map((room) => [room.conversationId, room.action])).toEqual([
      ["C100", "merge"],
      ["G300", "create"],
    ]);
    expect(made?.roomId).toBeGreaterThan(11);

    const covered = await get<SlackAdminCatalog>(server, `${API}/admin/slack/catalog`);

    expect(covered.channels.find((channel) => channel.id === "G300")).toMatchObject({
      defaultAction: "merge",
      defaultMergeRoomId: made?.roomId,
      coverage: { runId: run.id, importedBySelf: true },
    });
    expect(covered.rooms.some((room) => room.id === made?.roomId)).toBe(true);

    await started(server, `/admin/slack/runs/${run.id}/undo`, null, "Undo started.");
    expect(await settle(server, `/admin/slack/runs/${run.id}/status`)).toEqual(["undone"]);

    const undone = await get<SlackAdminCatalog>(server, `${API}/admin/slack/catalog`);

    expect(undone.channels.find((channel) => channel.id === "G300")?.coverage).toBeNull();
    expect(undone.rooms.some((room) => room.id === made?.roomId)).toBe(false);
  });

  it("stop a running scan", async () => {
    const { server } = harness();

    await expectStatus<Json>(server, "POST", `${API}/slack/catalog/scan`, { refresh: true }, 200);

    const stopped = await expectStatus<SlackPersonalCatalog>(
      server,
      "POST",
      `${API}/slack/catalog/cancel`,
      null,
      200,
    );

    expect(stopped.status).toBe("cancelled");
    expect(
      (
        await refused(server, "POST", "/slack/imports/start", {
          window: "3m",
          conversations: [{ conversationId: "DSELF", userMappings: {} }],
        })
      ).message,
    ).toBe("Scan Slack again: that scan is out of date.");
  });

  it("scan a person's DMs: matched, unmatched, partly matched and a coworker's import", async () => {
    const { server } = harness();
    const { catalog } = await personalScan(server);
    const byId = new Map(catalog.conversations.map((dm) => [dm.id, dm]));

    expect([...byId.keys()]).toEqual(["DSELF", "D100", "D200", "M300", "D400"]);
    expect(byId.get("DSELF")).toMatchObject({ selfDm: true, name: "Notes to self", peers: [] });
    expect(byId.get("D100")?.peers).toMatchObject([{ suggestedUserId: 8, verified: true }]);
    expect(byId.get("D200")?.peers).toMatchObject([{ suggestedUserId: null, verified: false }]);
    expect(byId.get("M300")?.peers.map((peer) => peer.suggestedUserId)).toEqual([3, null]);
    expect(byId.get("D400")?.coverage).toMatchObject({
      importedBy: "Maya Okafor",
      importedBySelf: false,
    });
    // People to match against: active humans other than the viewer.
    expect(catalog.users.map((user) => user.id)).not.toContain(1);
    expect(catalog.users.map((user) => user.id)).not.toContain(9);
    expect(catalog.users.map((user) => user.id)).not.toContain(10);
  });

  it("import a person's DMs into direct rooms, then undo them", async () => {
    const { server } = harness();

    await personalScan(server);
    expect(
      (
        await refused(server, "POST", "/slack/imports/start", {
          window: "2y",
          conversations: [{ conversationId: "DSELF", userMappings: {} }],
        })
      ).message,
    ).toBe("Pick how far back to import.");
    expect(
      (
        await refused(server, "POST", "/slack/imports/start", {
          window: "3m",
          conversations: [{ conversationId: "D200", userMappings: {} }],
        })
      ).message,
    ).toBe("Match at least one person in Morgan Lee to import it.");
    expect(
      (
        await refused(server, "POST", "/slack/imports/start", {
          window: "3m",
          conversations: [{ conversationId: "D200", userMappings: { U50: 9 } }],
        })
      ).message,
    ).toBe("Pick someone in Smartfire for Morgan Lee.");

    const run = await started(
      server,
      "/slack/imports/start",
      {
        window: "1m",
        conversations: [
          { conversationId: "DSELF", userMappings: {} },
          { conversationId: "D100", userMappings: { U08: 8 } },
          { conversationId: "M300", userMappings: { U03: 3 } },
        ],
      },
      "Importing 3 conversations.",
    );

    expect(run).toMatchObject({ kind: "personal", windowPreset: "1m" });
    await settle(server, `/slack/imports/${run.id}`);

    const done = await get<SlackRun>(server, `${API}/slack/imports/${run.id}`);

    expect(done.importedRooms.every((room) => room.direct)).toBe(true);
    expect(done.importedRooms.map((room) => room.conversationId)).toEqual([
      "DSELF",
      "D100",
      "M300",
    ]);

    const covered = await get<SlackPersonalCatalog>(server, `${API}/slack/catalog`);

    expect(covered.conversations.find((dm) => dm.id === "D100")?.coverage).toMatchObject({
      runId: run.id,
      windowPreset: "1m",
      importedBySelf: true,
    });

    await started(server, `/slack/imports/${run.id}/undo`, null, "Undo started.");
    expect(await settle(server, `/slack/imports/${run.id}`)).toEqual(["undone"]);

    const undone = await get<SlackPersonalCatalog>(server, `${API}/slack/catalog`);

    expect(undone.conversations.find((dm) => dm.id === "D100")?.coverage).toBeNull();
  });
});

/** The files a page of issues names, in order. */
const files = (page: SlackRunPage) => page.issues.map((issue) => issue.slackRef);

describe("the mock's Slack run issues", () => {
  it("page in the order they were recorded, and grow on the last page while the run goes", async () => {
    const { server } = harness();

    const { run } = await expectStatus<SlackRunChange>(
      server,
      "POST",
      "/api/v1/admin/slack/runs",
      null,
      200,
    );

    const path = `/api/v1/admin/slack/runs/${run.id}`;
    const queued = await get<SlackRunPage>(server, path);

    expect(queued.run.issuesCount).toBe(60);
    expect(files(queued)).toHaveLength(50);
    expect(files(queued)[0]).toBe("F1001");
    expect(queued.nextPage).toBe(2);

    await get(server, `${path}/status`);
    await get(server, `${path}/status`);

    const first = await get<SlackRunPage>(server, path);
    const last = await get<SlackRunPage>(server, `${path}?page=4`);

    expect(first.run).toMatchObject({ status: "completed", issuesCount: 160 });
    expect(files(first)).toEqual(files(queued));
    expect(files(last)).toEqual(Array.from({ length: 10 }, (_, n) => `F${1151 + n}`));
    expect(last.nextPage).toBeNull();
  });
});
