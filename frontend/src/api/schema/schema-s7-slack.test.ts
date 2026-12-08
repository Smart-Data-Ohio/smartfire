import { describe, expect, it } from "@effect/vitest";
import { Schema } from "effect";
import {
  AdminSlackChannelAction,
  AdminSlackChannelSelection,
  PersonalDmSelection,
  SaveSlackCredentials,
  SlackAdminCatalog,
  SlackCatalogChannel,
  SlackCatalogDm,
  SlackCatalogPeer,
  SlackCatalogStatus,
  SlackConnectionState,
  SlackConversationCoverage,
  SlackImportedRoom,
  SlackPersonal,
  SlackPersonalCatalog,
  SlackPlan,
  SlackRunChange,
  SlackRunList,
  SlackRunPage,
  SlackSetup,
  SlackSmartfireUser,
  SlackTimeWindow,
  StartAdminSlackImport,
  StartPersonalCatalogScan,
  StartPersonalDmImport,
  StartPersonalSlackImport,
  StartSlackCatalogScan,
  StartSlackDryRun,
  StartSlackImport,
} from "./slack.ts";

// The wire JSON below mirrors crates/api_types/src/tests_s7_slack.rs.
const run = {
  id: 12,
  kind: "workspace",
  mode: "dry_run",
  status: "running",
  title: "Workspace dry run #12",
  startedBy: "Grace",
  createdAt: "2026-10-06T12:00:00.000Z",
  startedAt: "2026-10-06T12:00:05.000Z",
  finishedAt: null,
  phase: "conversations",
  current: "#general",
  queuedBehind: false,
  windowPreset: null,
  totalConversations: 0,
  completedConversations: 0,
  importedRooms: [],
  people: { total: 9, matched: 6, placeholders: 2, deactivated: 1, bots: 0 },
  counts: null,
  apiCalls: 41,
  issuesCount: 2,
  error: null,
  active: true,
  cancellable: true,
  undoable: false,
  undoBlockedReason: null,
  planReady: false,
  catchUp: false,
  conversations: [],
} as const;

const conversation = {
  id: "C111",
  name: "general",
  kind: "Public channel",
  archived: false,
  members: 9,
  messages: 120,
  threads: 7,
  lastMessageAt: "2026-09-30T14:00:00.000Z",
  scannedFrom: null,
  dated: true,
};

const row = {
  id: 12,
  kind: "personal",
  mode: "import",
  status: "undone",
  startedBy: "Grace",
  createdAt: "2026-10-06T12:00:00.000Z",
} as const;

const roundTrips = <S extends Schema.Codec<unknown, unknown>>(schema: S, wire: S["Encoded"]) =>
  expect(Schema.encodeSync(schema)(Schema.decodeUnknownSync(schema)(wire))).toEqual(wire);

describe("S7 Slack schemas", () => {
  it("round-trip the setup page and its writes", () => {
    roundTrips(SlackSetup, {
      clientId: "123.456",
      configured: true,
      configuredBy: "Grace",
      teamName: "Acme",
      teamKnown: true,
      connection: { state: "rejected", reason: "token_revoked" },
      activeRun: { id: 12, kind: "workspace", mode: "dry_run", status: "queued" },
      otherImportActive: true,
      manifest: "display_information: …",
      connectPath: "/slack/oauth/start?return_to=%2Faccount%2Fslack_import",
    });
    roundTrips(SlackConnectionState, { state: "none" });
    roundTrips(SaveSlackCredentials, { clientId: "123.456", clientSecret: null });
  });

  it("round-trip the run lists", () => {
    roundTrips(SlackRunList, { runs: [row] });
    roundTrips(SlackPersonal, {
      teamKnown: true,
      connection: { state: "connected" },
      connectPath: "/slack/oauth/start?return_to=%2Fslack%2Fimports",
      runs: [row],
      activeRun: null,
    });
  });

  it("round-trip a run and its issues", () => {
    roundTrips(SlackRunPage, {
      run: {
        ...run,
        counts: {
          roomsCreated: 2,
          roomsMerged: 1,
          messages: 300,
          replies: 40,
          threads: 8,
          reactions: 12,
          pins: 1,
          filesLinked: 3,
          skipped: 0,
        },
        conversations: [conversation],
      },
      issues: [{ level: "warning", slackRef: "C111", message: "No access" }],
      nextPage: 2,
    });
    roundTrips(SlackRunChange, { run, notice: "Dry run started." });
  });

  it("round-trip the plan and the starts", () => {
    roundTrips(SlackPlan, {
      runId: 12,
      conversations: [{ conversation, target: "4" }],
      rooms: [{ id: 4, name: "General", kind: "open" }],
      samples: [{ conversation: "general", slackText: "*hi*", html: "<p><strong>hi</strong></p>" }],
      defaultOldest: "2026-09-22",
      scannedFrom: "2025-01-01T00:00:00.000Z",
      scannedUntil: null,
      startedAt: "2026-09-30T15:00:00.000Z",
    });
    roundTrips(StartSlackDryRun, { includePrivate: true, oldest: "2026-01-01", latest: null });
    roundTrips(StartSlackImport, {
      conversationIds: ["C111"],
      roomTargets: { C111: "new" },
      preset: "test",
      oldest: null,
      latest: null,
    });
    roundTrips(StartPersonalSlackImport, {
      mode: "import",
      dryRunId: 12,
      conversationIds: ["D111"],
    });
  });

  it("round-trip the catalogs and the modal starts", () => {
    const coverage = {
      roomId: 4,
      roomName: "general",
      action: "merge",
      windowPreset: "6m",
      oldestAt: "2026-04-01T00:00:00.000Z",
      newestAt: "2026-09-30T14:00:00.000Z",
      importedBy: "Grace",
      importedBySelf: false,
      importedAt: "2026-10-01T09:00:00.000Z",
      runId: 12,
    } as const;

    const channel = {
      id: "C111",
      name: "general",
      isPrivate: false,
      numMembers: 9,
      lastMessageAt: "2026-09-30T14:00:00.000Z",
      defaultAction: "merge",
      defaultMergeRoomId: 4,
      lockedRoomId: 4,
      lockedRoomName: "general",
      coverage,
    };

    const peer = {
      slackUserId: "U2",
      name: "Alan",
      email: "alan@example.com",
      suggestedUserId: 14,
      matchSource: "verified",
      verified: true,
    };

    const dm = {
      id: "D1",
      name: "Alan",
      kind: "im",
      selfDm: false,
      lastMessageAt: "2026-09-29T10:00:00.000Z",
      peers: [peer],
      coverage: null,
    };

    const user = { id: 14, name: "Alan", email: null, avatarUrl: "/users/14/avatar" };

    const progress = {
      scanId: 5,
      status: "completed",
      activeCount: 31,
      checkedCount: 40,
      totalCount: 40,
      skippedEmpty: 6,
      skippedStale: 3,
      error: null,
      startedAt: "2026-10-01T09:00:00.000Z",
      finishedAt: "2026-10-01T09:01:00.000Z",
    } as const;

    roundTrips(SlackTimeWindow, "3m");
    roundTrips(SlackCatalogStatus, "running");
    roundTrips(SlackConversationCoverage, coverage);
    roundTrips(SlackCatalogChannel, {
      ...channel,
      numMembers: null,
      lockedRoomId: null,
      lockedRoomName: null,
      coverage: null,
    });
    roundTrips(SlackAdminCatalog, {
      ...progress,
      includePrivate: true,
      channels: [channel],
      rooms: [{ id: 4, name: "general", kind: "open" }],
    });
    roundTrips(SlackAdminCatalog, {
      ...progress,
      scanId: null,
      status: "idle",
      includePrivate: true,
      startedAt: null,
      finishedAt: null,
      channels: [],
      rooms: [],
    });
    roundTrips(StartSlackCatalogScan, { includePrivate: false, refresh: true });
    roundTrips(AdminSlackChannelAction, { action: "create", name: "Archive" });
    roundTrips(AdminSlackChannelSelection, { conversationId: "C2", action: "merge", roomId: 14 });
    roundTrips(StartAdminSlackImport, {
      scanId: 5,
      includePrivate: false,
      channels: [
        { conversationId: "C1", action: "create", name: "Archive" },
        { conversationId: "C2", action: "merge", roomId: 14, allowOpenRoom: true },
      ],
    });
    roundTrips(SlackCatalogPeer, {
      ...peer,
      email: null,
      suggestedUserId: null,
      matchSource: null,
      verified: false,
    });
    roundTrips(SlackCatalogDm, { ...dm, coverage });
    roundTrips(SlackSmartfireUser, user);
    roundTrips(SlackPersonalCatalog, { ...progress, conversations: [dm], users: [user] });
    roundTrips(StartPersonalCatalogScan, { refresh: false });
    roundTrips(PersonalDmSelection, { conversationId: "D1", userMappings: { U2: 14 } });
    roundTrips(StartPersonalDmImport, {
      window: "3m",
      conversations: [{ conversationId: "D1", userMappings: { U2: 14 } }],
    });
    roundTrips(SlackImportedRoom, {
      conversationId: "D1",
      roomId: 30,
      roomName: "Alan",
      action: "merge",
      direct: true,
    });
  });

  it("refuse a target with neither a name nor a room", () => {
    expect(() =>
      Schema.decodeUnknownSync(AdminSlackChannelAction)({ action: "merge", name: "x" }),
    ).toThrow();
    expect(() => Schema.decodeUnknownSync(SlackTimeWindow)("1y")).toThrow();
  });

  it("refuse an unknown run status", () => {
    expect(() =>
      Schema.decodeUnknownSync(SlackRunList)({ runs: [{ ...row, status: "paused" }] }),
    ).toThrow();
  });
});
