/**
 * The Slack importer (S7): the classic setup, run and personal import pages' twin under
 * `/admin/slack/*`, `/slack/imports/*` and `/slack/connection`, kept per world so `reset()` starts
 * it over. The Slack app starts set up and the viewer connected, with one completed workspace dry
 * run and one completed channel import (#announcements). Runs don't talk to Slack: each read of an
 * active run moves it one step on (queued, then running, then finished), and each read of a
 * running catalog scan checks half its conversations, so the modals' polling sees progress. A
 * finished import makes its rooms and covers its conversations; undoing it takes both back.
 */
import type { ApiError } from "../../src/gen/ApiError.ts";
import type { SlackAdminCatalog } from "../../src/gen/SlackAdminCatalog.ts";
import type { SlackCatalogChannel } from "../../src/gen/SlackCatalogChannel.ts";
import type { SlackCatalogDm } from "../../src/gen/SlackCatalogDm.ts";
import type { SlackCatalogStatus } from "../../src/gen/SlackCatalogStatus.ts";
import type { SlackConnectionState } from "../../src/gen/SlackConnectionState.ts";
import type { SlackConversation } from "../../src/gen/SlackConversation.ts";
import type { SlackConversationCoverage } from "../../src/gen/SlackConversationCoverage.ts";
import type { SlackImportedRoom } from "../../src/gen/SlackImportedRoom.ts";
import type { SlackIssue } from "../../src/gen/SlackIssue.ts";
import type { SlackPersonalCatalog } from "../../src/gen/SlackPersonalCatalog.ts";
import type { SlackRoomTarget } from "../../src/gen/SlackRoomTarget.ts";
import type { SlackRun } from "../../src/gen/SlackRun.ts";
import type { SlackRunKind } from "../../src/gen/SlackRunKind.ts";
import type { SlackRunMode } from "../../src/gen/SlackRunMode.ts";
import type { SlackRunRow } from "../../src/gen/SlackRunRow.ts";
import type { SlackRunStatus } from "../../src/gen/SlackRunStatus.ts";
import type { SlackSetup } from "../../src/gen/SlackSetup.ts";
import type { SlackSmartfireUser } from "../../src/gen/SlackSmartfireUser.ts";
import type { SlackTimeWindow } from "../../src/gen/SlackTimeWindow.ts";
import { HttpError, notFound, ok } from "../http.ts";
import {
  field,
  intField,
  isNumber,
  isRecord,
  type Json,
  stringArrayField,
  stringField,
} from "../json.ts";
import { ROOM_IDS, type RoomRecord, timestamp, USER_IDS, VIEWER_ID, type World } from "../seed.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";

const ADMIN_CONNECT = "/slack/oauth/start?return_to=%2Faccount%2Fslack_import";

const PERSONAL_CONNECT = "/slack/oauth/start?return_to=%2Fslack%2Fimports";

const MANIFEST = `display_information:
  name: Smartfire import
oauth_config:
  redirect_urls:
    - http://127.0.0.1/slack/oauth/callback
  scopes:
    user:
      - channels:history
      - channels:read
      - groups:history
      - users:read`;

/** A last message `days` before now, so the plan's past-year rule stays true as time passes. */
const daysAgo = (days: number) => new Date(Date.now() - days * 86_400_000).toISOString();

/** What a workspace dry run finds; `leads` has been quiet for two years. */
const WORKSPACE_CONVERSATIONS: readonly SlackConversation[] = [
  {
    id: "C100",
    name: "general",
    kind: "Public channel",
    archived: false,
    members: 12,
    messages: 340,
    threads: 22,
    lastMessageAt: daysAgo(1),
    scannedFrom: null,
    dated: true,
  },
  {
    id: "C200",
    name: "design",
    kind: "Public channel",
    archived: false,
    members: 5,
    messages: 88,
    threads: 4,
    lastMessageAt: daysAgo(380),
    scannedFrom: null,
    dated: true,
  },
  {
    id: "G300",
    name: "leads",
    kind: "Private channel",
    archived: true,
    members: 3,
    messages: 12,
    threads: 0,
    lastMessageAt: daysAgo(730),
    scannedFrom: null,
    dated: true,
  },
];

/** What a person's preview finds. */
const PERSONAL_CONVERSATIONS: readonly SlackConversation[] = [
  {
    id: "DSELF",
    name: "your notes",
    kind: "Direct message",
    archived: false,
    members: 1,
    messages: 3,
    threads: 0,
    lastMessageAt: daysAgo(2),
    scannedFrom: null,
    dated: true,
  },
  {
    id: "D100",
    name: "Grace",
    kind: "Direct message",
    archived: false,
    members: 2,
    messages: 41,
    threads: 1,
    lastMessageAt: daysAgo(4),
    scannedFrom: null,
    dated: true,
  },
  {
    id: "M200",
    name: "grace, alan, you",
    kind: "Group DM",
    archived: false,
    members: 3,
    messages: 9,
    threads: 0,
    lastMessageAt: daysAgo(30),
    scannedFrom: null,
    dated: true,
  },
];

const SAMPLES = [
  {
    conversation: "general",
    slackText: "*Ship it* today",
    html: "<p><strong>Ship it</strong> today</p>",
  },
];

/** A channel the admin catalog scan finds: what Slack says, before coverage and defaults. */
interface ScannedChannel {
  readonly id: string;
  readonly name: string;
  readonly isPrivate: boolean;
  readonly numMembers: number | null;
  readonly lastMessageAt: string;
}

/**
 * The active channels a workspace scan finds. #general and #announcements match open rooms by
 * name, so they default to Merge; #leadership is private, so it defaults to Create.
 */
const CATALOG_CHANNELS: readonly ScannedChannel[] = [
  { id: "C100", name: "general", isPrivate: false, numMembers: 12, lastMessageAt: daysAgo(1) },
  { id: "C210", name: "design-crit", isPrivate: false, numMembers: 6, lastMessageAt: daysAgo(2) },
  { id: "G300", name: "leadership", isPrivate: true, numMembers: 4, lastMessageAt: daysAgo(5) },
  {
    id: "C400",
    name: "announcements",
    isPrivate: false,
    numMembers: 20,
    lastMessageAt: daysAgo(12),
  },
];

/** What a workspace scan skips: no messages ever, or none in 6 months (public, private). */
const CATALOG_SKIPPED = { empty: [2, 1], stale: [5, 2] } as const;

/** A Slack person in a DM, and who they are in Smartfire when the scan could tell. */
interface ScannedPeer {
  readonly slackUserId: string;
  readonly name: string;
  readonly email: string | null;
  readonly userId: number | null;
}

interface ScannedDm {
  readonly id: string;
  readonly kind: "im" | "mpim";
  readonly selfDm: boolean;
  readonly lastMessageAt: string;
  readonly peers: readonly ScannedPeer[];
}

/**
 * The active DMs a person's scan finds: notes to self, a matched 1:1 (Grace), an unmatched one
 * (a contractor), a group DM with one matched and one unmatched member, and a 1:1 with Maya that
 * Maya has already imported.
 */
const CATALOG_DMS: readonly ScannedDm[] = [
  { id: "DSELF", kind: "im", selfDm: true, lastMessageAt: daysAgo(2), peers: [] },
  {
    id: "D100",
    kind: "im",
    selfDm: false,
    lastMessageAt: daysAgo(0.2),
    peers: [
      {
        slackUserId: "U08",
        name: "Grace Adeyemi",
        email: "grace@smartdata.example",
        userId: USER_IDS.grace,
      },
    ],
  },
  {
    id: "D200",
    kind: "im",
    selfDm: false,
    lastMessageAt: daysAgo(6),
    peers: [
      { slackUserId: "U50", name: "Morgan Lee", email: "morgan@contractor.example", userId: null },
    ],
  },
  {
    id: "M300",
    kind: "mpim",
    selfDm: false,
    lastMessageAt: daysAgo(10),
    peers: [
      {
        slackUserId: "U03",
        name: "Jonah Lindqvist",
        email: "jonah@smartdata.example",
        userId: USER_IDS.jonah,
      },
      { slackUserId: "U51", name: "Alex Kim", email: "alex@vendor.example", userId: null },
    ],
  },
  {
    id: "D400",
    kind: "im",
    selfDm: false,
    lastMessageAt: daysAgo(3),
    peers: [
      {
        slackUserId: "U02",
        name: "Maya Okafor",
        email: "maya@smartdata.example",
        userId: USER_IDS.maya,
      },
    ],
  },
];

/** What a person's scan skips. */
const DM_SKIPPED = { empty: 3, stale: 4 } as const;

/** Maya's earlier import of her DM with the viewer, which the viewer's catalog shows as covered. */
const COWORKER_COVERAGE = new Map<string, SlackConversationCoverage>([
  [
    "D400",
    {
      roomId: ROOM_IDS.dmMaya,
      roomName: "Maya Okafor",
      action: "merge",
      windowPreset: "3m",
      oldestAt: daysAgo(92),
      newestAt: daysAgo(3),
      importedBy: "Maya Okafor",
      importedBySelf: false,
      importedAt: daysAgo(3),
      runId: 900,
    },
  ],
]);

const TIME_WINDOWS: readonly SlackTimeWindow[] = ["1w", "1m", "2m", "3m", "6m"];

const WINDOW_DAYS: Readonly<Record<SlackTimeWindow, number>> = {
  "1w": 7,
  "1m": 30,
  "2m": 61,
  "3m": 92,
  "6m": 183,
};

/** Where a modal import puts one conversation. */
interface ImportTarget {
  readonly conversationId: string;
  readonly name: string;
  readonly action: "create" | "merge";
  /** The room merged into, or the room made once the import finishes. */
  roomId: number | null;
  /** A new channel room's kind, or null for a DM. */
  readonly roomKind: "open" | "closed" | null;
  /** A DM's members, the viewer first. */
  readonly memberIds: readonly number[];
}

/** A catalog scan's progress. */
interface Scan {
  scanId: number | null;
  status: SlackCatalogStatus;
  includePrivate: boolean;
  checked: number;
  total: number;
  startedAt: string | null;
  finishedAt: string | null;
}

const idleScan = (): Scan => ({
  scanId: null,
  status: "idle",
  includePrivate: true,
  checked: 0,
  total: 0,
  startedAt: null,
  finishedAt: null,
});

interface RunRecord {
  id: number;
  kind: SlackRunKind;
  mode: SlackRunMode;
  status: SlackRunStatus;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  conversations: readonly SlackConversation[];
  /** A test import's oldest day, which rules out a catch-up. */
  oldest: string | null;
  /** How many issues it recorded. */
  issues: number;
  /** A modal import's time window (channel imports always take 6 months). */
  windowPreset: SlackTimeWindow | null;
  /** A modal import's rooms, by conversation; empty for the older dry-run imports. */
  targets: ImportTarget[];
  /** The rooms the import made, which undoing it removes. */
  madeRoomIds: number[];
}

interface State {
  clientId: string | null;
  secretSaved: boolean;
  configuredBy: string | null;
  teamName: string | null;
  connection: SlackConnectionState;
  runs: Map<number, RunRecord>;
  nextId: number;
  adminScan: Scan;
  personalScan: Scan;
  nextScanId: number;
}

const VALIDATION: ApiError["_tag"] = "Validation";

/** Issues a run page shows at a time, as the classic page pages them. */
const ISSUES_PER_PAGE = 50;

/** The issues a finished workspace dry run recorded: two pages' worth. */
const DRY_RUN_ISSUES = 60;

/**
 * The issues a live workspace dry run has recorded at each step: they pile up while it runs, so
 * the pages grow under the person reading them (queued, running, completed).
 */
const LIVE_DRY_RUN_ISSUES = { queued: 60, running: 110, completed: 160 } as const;

/**
 * A page of a run's issues in the order they were recorded (`ORDER BY id`), as the classic page's
 * `?page=N` shows them: new issues land on the last page.
 */
function issuesPage(record: RunRecord, raw: string | null) {
  const asked = Number(raw ?? "1");
  const page = Number.isSafeInteger(asked) && asked > 0 ? asked : 1;
  const from = (page - 1) * ISSUES_PER_PAGE + 1;
  const to = Math.min(page * ISSUES_PER_PAGE, record.issues);
  const issues: SlackIssue[] = [];

  for (let n = from; n <= to; n += 1) {
    issues.push({
      level: n % 10 === 0 ? "error" : "warning",
      slackRef: `F${1000 + n}`,
      message: `File ${n} wasn't imported (files stay in Slack).`,
    });
  }

  return { issues, nextPage: page * ISSUES_PER_PAGE < record.issues ? page + 1 : null };
}

/** The classic page's alert, a 422 naming no field. */
const refusal = (message: string): HttpError =>
  new HttpError(422, { _tag: VALIDATION, message, fields: {} });

const ACTIVE: readonly SlackRunStatus[] = ["queued", "running", "undoing"];

const isActive = (record: RunRecord) => ACTIVE.includes(record.status);

function initialState(now: number): State {
  const at = timestamp(now - 3_600_000);
  const earlier = timestamp(now - 2 * 86_400_000);

  return {
    clientId: "1234.5678",
    secretSaved: true,
    configuredBy: null,
    teamName: "Acme",
    connection: { state: "connected" },
    runs: new Map([
      [
        1,
        {
          id: 1,
          kind: "workspace",
          mode: "dry_run",
          status: "completed",
          createdAt: at,
          startedAt: at,
          finishedAt: at,
          conversations: WORKSPACE_CONVERSATIONS,
          oldest: null,
          issues: DRY_RUN_ISSUES,
          windowPreset: null,
          targets: [],
          madeRoomIds: [],
        },
      ],
      [
        2,
        {
          id: 2,
          kind: "workspace",
          mode: "import",
          status: "completed",
          createdAt: earlier,
          startedAt: earlier,
          finishedAt: earlier,
          conversations: [scannedConversation("C400", "announcements", 20)],
          oldest: null,
          issues: 0,
          windowPreset: "6m",
          targets: [
            {
              conversationId: "C400",
              name: "announcements",
              action: "merge",
              roomId: ROOM_IDS.announcements,
              roomKind: null,
              memberIds: [],
            },
          ],
          madeRoomIds: [],
        },
      ],
    ]),
    nextId: 3,
    adminScan: idleScan(),
    personalScan: idleScan(),
    nextScanId: 1,
  };
}

/** A conversation as a run records it, for the modal imports' runs. */
function scannedConversation(id: string, name: string, members: number): SlackConversation {
  return {
    id,
    name,
    kind: id.startsWith("D") || id.startsWith("M") ? "Direct message" : "Public channel",
    archived: false,
    members,
    messages: 0,
    threads: 0,
    lastMessageAt: null,
    scannedFrom: null,
    dated: true,
  };
}

/** The Slack importer module. */
export interface SlackModule {
  readonly routes: readonly Route[];
}

/**
 * Creates the Slack importer module. `requireSudo` throws `SudoRequired` while the password
 * confirmation has lapsed (the admin module's switch).
 */
export function createSlack(ctx: S2Context, requireSudo: () => void): SlackModule {
  let state: State | null = null;
  let stateWorld: World | null = null;

  const current = (): State => {
    const world = ctx.world();

    if (state === null || stateWorld !== world) {
      state = initialState(ctx.now());
      stateWorld = world;
    }

    return state;
  };

  const viewerName = () => ctx.world().users.get(VIEWER_ID)?.name ?? "You";

  const configured = (s: State) => s.clientId !== null && s.secretSaved;

  const activeRun = () => [...current().runs.values()].find(isActive) ?? null;

  const setup = (): SlackSetup => {
    const s = current();
    const active = activeRun();
    const workspaceActive = active?.kind === "workspace" ? active : null;

    return {
      clientId: s.clientId,
      configured: configured(s),
      configuredBy: s.configuredBy,
      teamName: s.teamName,
      teamKnown: s.teamName !== null,
      connection: s.connection,
      activeRun:
        workspaceActive === null
          ? null
          : {
              id: workspaceActive.id,
              kind: workspaceActive.kind,
              mode: workspaceActive.mode,
              status: workspaceActive.status,
            },
      otherImportActive: active !== null && active.kind !== "workspace",
      manifest: MANIFEST,
      connectPath: ADMIN_CONNECT,
    };
  };

  const finished = (record: RunRecord) =>
    record.status === "completed" || record.status === "failed" || record.status === "cancelled";

  /**
   * Why an import can't be undone yet, in the classic page's words: a later import of some of the
   * same conversations comes off first, and nothing else may be running.
   */
  const undoBlocked = (record: RunRecord): string | null => {
    if (record.mode !== "import" || !finished(record)) return null;

    const mine = new Set(record.conversations.map((each) => each.id));

    const later = [...current().runs.values()].find(
      (other) =>
        other.id > record.id &&
        other.mode === "import" &&
        other.status !== "undone" &&
        other.conversations.some((each) => mine.has(each.id)),
    );

    if (later !== undefined) {
      return `A later import (#${later.id}) also imported some of these conversations; undo that one first.`;
    }

    return activeRun() === null
      ? null
      : "Another import is queued or running. Wait for it to finish, then undo.";
  };

  /** The conversation a running import is on: the one halfway through its list. */
  const currentName = (record: RunRecord): string => {
    const at = record.conversations[Math.floor(record.conversations.length / 2)];
    const name = at?.name ?? "general";

    return record.kind === "workspace" ? `#${name}` : name;
  };

  const importedRooms = (record: RunRecord): SlackImportedRoom[] =>
    record.targets.flatMap((target) =>
      target.roomId === null
        ? []
        : [
            {
              conversationId: target.conversationId,
              roomId: target.roomId,
              roomName: target.name,
              action: target.action,
              direct: target.roomKind === null,
            },
          ],
    );

  const wire = (record: RunRecord): SlackRun => {
    const done = record.status === "completed" || record.status === "undone";
    const kind = record.kind === "workspace" ? "Workspace" : "Personal";
    const importing = record.mode === "import";

    return {
      id: record.id,
      kind: record.kind,
      mode: record.mode,
      status: record.status,
      title: `${kind} ${record.mode.replace("_", " ")} #${record.id}`,
      startedBy: viewerName(),
      createdAt: record.createdAt,
      startedAt: record.startedAt,
      finishedAt: record.finishedAt,
      phase: record.status === "running" ? "conversations" : null,
      current: record.status === "running" ? currentName(record) : null,
      queuedBehind: false,
      windowPreset: record.windowPreset,
      totalConversations: record.conversations.length,
      completedConversations: done
        ? record.conversations.length
        : record.status === "running"
          ? Math.floor(record.conversations.length / 2)
          : 0,
      importedRooms: record.status === "completed" ? importedRooms(record) : [],
      people:
        record.status === "queued"
          ? null
          : { total: 14, matched: 11, placeholders: 2, deactivated: 1, bots: 0 },
      counts:
        done && importing
          ? {
              roomsCreated: 2,
              roomsMerged: 1,
              messages: 428,
              replies: 61,
              threads: 26,
              reactions: 90,
              pins: 3,
              // Imports leave files in Slack.
              filesLinked: 0,
              skipped: 0,
            }
          : null,
      apiCalls: record.status === "queued" ? null : 57,
      issuesCount: record.issues,
      error: null,
      active: isActive(record),
      cancellable: record.status === "queued" || record.status === "running",
      undoable: importing && finished(record) && undoBlocked(record) === null,
      undoBlockedReason: undoBlocked(record),
      planReady:
        record.kind === "workspace" && record.mode === "dry_run" && record.status === "completed",
      catchUp:
        record.kind === "workspace" &&
        importing &&
        record.status === "completed" &&
        record.oldest === null,
      conversations:
        record.kind === "personal" && record.mode === "dry_run" && record.status === "completed"
          ? [...record.conversations]
          : [],
    };
  };

  const row = (record: RunRecord): SlackRunRow => ({
    id: record.id,
    kind: record.kind,
    mode: record.mode,
    status: record.status,
    startedBy: viewerName(),
    createdAt: record.createdAt,
  });

  const sameMembers = (record: RoomRecord, memberIds: readonly number[]) =>
    record.memberIds.length === memberIds.length &&
    memberIds.every((id) => record.memberIds.includes(id));

  /** The viewer's direct room with exactly these members (just the viewer: notes to self). */
  const directRoom = (memberIds: readonly number[]): RoomRecord | null =>
    [...ctx.world().rooms.values()].find(
      (record) => record.room.kind === "direct" && sameMembers(record, memberIds),
    ) ?? null;

  const makeRoom = (
    kind: "open" | "closed" | "direct",
    name: string | null,
    memberIds: number[],
  ) => {
    const world = ctx.world();
    const id = world.nextRoomId++;
    const createdAt = timestamp(ctx.now());

    world.rooms.set(id, {
      room: {
        id,
        kind,
        name,
        iconName: null,
        creatorId: VIEWER_ID,
        createdAt,
        updatedAt: createdAt,
        topic: null,
        voiceBitrate: null,
        voiceUserLimit: null,
      },
      memberIds,
      membership: {
        id: world.nextMembershipId++,
        roomId: id,
        userId: VIEWER_ID,
        involvement: "everything",
        unreadAt: null,
        lastReadMessageId: null,
        roomCategoryId: null,
        favoritePosition: null,
        stageRole: null,
      },
      messages: [],
      mentionCount: 0,
    });

    return id;
  };

  /** A finished modal import makes the rooms it creates (a DM's, unless it already exists). */
  const makeRooms = (record: RunRecord) => {
    for (const target of record.targets) {
      if (target.roomId !== null) continue;

      const existing = target.roomKind === null ? directRoom(target.memberIds) : null;

      if (existing !== null) {
        target.roomId = existing.room.id;
        continue;
      }

      target.roomId =
        target.roomKind === null
          ? makeRoom("direct", null, [...target.memberIds])
          : makeRoom(target.roomKind, target.name, [VIEWER_ID]);
      record.madeRoomIds.push(target.roomId);
    }
  };

  const removeRooms = (record: RunRecord) => {
    for (const id of record.madeRoomIds) ctx.world().rooms.delete(id);

    record.madeRoomIds = [];
  };

  /** An active run moves one step on each time it's read; a dry run's issues pile up as it goes. */
  const advance = (record: RunRecord) => {
    const at = timestamp(ctx.now());
    const live = record.kind === "workspace" && record.mode === "dry_run";

    if (record.status === "queued") {
      record.status = "running";
      record.startedAt = at;
      record.issues = live ? LIVE_DRY_RUN_ISSUES.running : record.issues;
    } else if (record.status === "running") {
      record.status = "completed";
      record.finishedAt = at;
      record.issues = live ? LIVE_DRY_RUN_ISSUES.completed : record.issues;
      makeRooms(record);
    } else if (record.status === "undoing") {
      record.status = "undone";
      record.finishedAt = at;
      removeRooms(record);
    }
  };

  const runOr404 = (id: number, admin: boolean): RunRecord => {
    const found = current().runs.get(id);

    if (found === undefined || (!admin && found.kind !== "personal")) throw notFound();

    return found;
  };

  const start = (
    kind: SlackRunKind,
    mode: SlackRunMode,
    conversations: readonly SlackConversation[],
    oldest: string | null,
  ): RunRecord => {
    const s = current();

    const record: RunRecord = {
      id: s.nextId,
      kind,
      mode,
      status: "queued",
      createdAt: timestamp(ctx.now()),
      startedAt: null,
      finishedAt: null,
      conversations,
      oldest,
      // A workspace dry run finds files it won't import; the other runs record none.
      issues: kind === "workspace" && mode === "dry_run" ? LIVE_DRY_RUN_ISSUES.queued : 0,
      windowPreset: null,
      targets: [],
      madeRoomIds: [],
    };

    s.nextId += 1;
    s.runs.set(record.id, record);

    return record;
  };

  const blocker = (personal: boolean) => {
    const s = current();

    if (s.teamName === null && personal) {
      return "An administrator needs to set up Slack import first.";
    }

    if (s.connection.state !== "connected") return "Connect your Slack account first.";

    if (activeRun() !== null) {
      return personal
        ? "You already have an import running. Wait for it to finish."
        : "Another import is already running. Wait for it to finish.";
    }

    return null;
  };

  const started = (record: RunRecord, notice: string) => ok({ run: wire(record), notice });

  const selection = (body: Json | undefined, from: readonly SlackConversation[], what: string) => {
    const ids = (stringArrayField(body, "conversationIds") ?? []).filter((id) => id.trim() !== "");

    if (ids.length === 0) throw refusal("Check at least one conversation to import.");

    const picked = from.filter((each) => ids.includes(each.id));

    if (picked.length === 0) throw refusal(`Those conversations are not in the ${what}.`);

    return picked;
  };

  const change = (id: number, admin: boolean, undo: boolean) => {
    const record = runOr404(id, admin);
    const view = wire(record);

    if (undo) {
      if (!view.undoable) throw refusal(view.undoBlockedReason ?? "That run cannot be undone.");

      record.status = "undoing";

      return started(record, "Undo started.");
    }

    if (!view.cancellable) throw refusal("That run already finished.");

    record.status = "cancelled";
    record.finishedAt = timestamp(ctx.now());

    return started(record, "Import cancelled.");
  };

  // ── The import modals' catalogs ──────────────────────────────────────────────────────────

  /** The latest finished import that covers a conversation, and where it went. */
  const coverage = (conversationId: string): SlackConversationCoverage | null => {
    const covering = [...current().runs.values()]
      .filter((record) => record.mode === "import" && record.status === "completed")
      .sort((a, b) => b.id - a.id);

    for (const record of covering) {
      const target = record.targets.find((each) => each.conversationId === conversationId);

      if (target === undefined || target.roomId === null) continue;

      const finishedAt = record.finishedAt ?? record.createdAt;
      const days = WINDOW_DAYS[record.windowPreset ?? "6m"];

      return {
        roomId: target.roomId,
        roomName: target.name,
        action: target.action,
        windowPreset: record.windowPreset ?? "6m",
        oldestAt: timestamp(Date.parse(finishedAt) - days * 86_400_000),
        newestAt: finishedAt,
        importedBy: viewerName(),
        importedBySelf: true,
        importedAt: finishedAt,
        runId: record.id,
      };
    }

    return COWORKER_COVERAGE.get(conversationId) ?? null;
  };

  const roomTargets = (): SlackRoomTarget[] =>
    [...ctx.world().rooms.values()].flatMap((each) =>
      each.room.kind === "open" || each.room.kind === "closed"
        ? [{ id: each.room.id, name: each.room.name ?? "", kind: each.room.kind }]
        : [],
    );

  const scannedChannels = (includePrivate: boolean) =>
    CATALOG_CHANNELS.filter((channel) => includePrivate || !channel.isPrivate);

  const catalogChannel = (channel: ScannedChannel): SlackCatalogChannel => {
    const covered = coverage(channel.id);

    const sameName = channel.isPrivate
      ? undefined
      : roomTargets().find(
          (room) => room.kind === "open" && room.name.toLowerCase() === channel.name.toLowerCase(),
        );

    const mergeInto = covered?.roomId ?? sameName?.id ?? null;

    return {
      ...channel,
      defaultAction: mergeInto === null ? "create" : "merge",
      defaultMergeRoomId: mergeInto,
      lockedRoomId: covered?.roomId ?? null,
      lockedRoomName: covered?.roomName ?? null,
      coverage: covered,
    };
  };

  /** The share of a scan's results it has found so far. */
  const found = <T>(scan: Scan, all: readonly T[]): T[] =>
    scan.status === "completed"
      ? [...all]
      : scan.total === 0
        ? []
        : all.slice(0, Math.floor((all.length * scan.checked) / scan.total));

  /** A running scan checks half its conversations each time it's read. */
  const advanceScan = (scan: Scan) => {
    if (scan.status !== "running") return;

    scan.checked = Math.min(scan.total, scan.checked + Math.ceil(scan.total / 2));

    if (scan.checked < scan.total) return;

    scan.status = "completed";
    scan.finishedAt = timestamp(ctx.now());
  };

  const adminCatalog = (): SlackAdminCatalog => {
    const scan = current().adminScan;
    const channels = found(scan, scannedChannels(scan.includePrivate));

    const skippedShare = (counts: readonly [number, number]) =>
      scan.scanId === null ? 0 : counts[0] + (scan.includePrivate ? counts[1] : 0);

    return {
      scanId: scan.scanId,
      status: scan.status,
      includePrivate: scan.includePrivate,
      activeCount: channels.length,
      checkedCount: scan.checked,
      totalCount: scan.total,
      skippedEmpty: skippedShare(CATALOG_SKIPPED.empty),
      skippedStale: skippedShare(CATALOG_SKIPPED.stale),
      error: null,
      startedAt: scan.startedAt,
      finishedAt: scan.finishedAt,
      channels: scan.status === "completed" ? channels.map(catalogChannel) : [],
      rooms: scan.status === "completed" ? roomTargets() : [],
    };
  };

  /** The members a DM's people can be matched to; as the server does, only an administrator sees their addresses. */
  const smartfireUsers = (): SlackSmartfireUser[] => {
    const admin = ctx.world().users.get(VIEWER_ID)?.role === "administrator";

    return [...ctx.world().users.values()].flatMap((user) =>
      user.id !== VIEWER_ID && user.role !== "bot" && user.status === "active"
        ? [
            {
              id: user.id,
              name: user.name,
              email: admin
                ? `${(user.name.split(" ")[0] ?? "").toLowerCase()}@smartdata.example`
                : null,
              avatarUrl: user.avatarUrl,
            },
          ]
        : [],
    );
  };

  const dmName = (dm: ScannedDm) =>
    dm.selfDm ? "Notes to self" : dm.peers.map((peer) => peer.name).join(", ");

  const catalogDm = (dm: ScannedDm): SlackCatalogDm => ({
    id: dm.id,
    name: dmName(dm),
    kind: dm.kind,
    selfDm: dm.selfDm,
    lastMessageAt: dm.lastMessageAt,
    peers: dm.peers.map((peer) => ({
      slackUserId: peer.slackUserId,
      name: peer.name,
      email: peer.email,
      suggestedUserId: peer.userId,
      matchSource: peer.userId === null ? null : "verified",
      verified: peer.userId !== null,
    })),
    coverage: coverage(dm.id),
  });

  const personalCatalog = (): SlackPersonalCatalog => {
    const scan = current().personalScan;
    const scanned = scan.scanId !== null;
    const conversations = found(scan, CATALOG_DMS);

    return {
      scanId: scan.scanId,
      status: scan.status,
      activeCount: conversations.length,
      checkedCount: scan.checked,
      totalCount: scan.total,
      skippedEmpty: scanned ? DM_SKIPPED.empty : 0,
      skippedStale: scanned ? DM_SKIPPED.stale : 0,
      error: null,
      startedAt: scan.startedAt,
      finishedAt: scan.finishedAt,
      conversations: scan.status === "completed" ? conversations.map(catalogDm) : [],
      users: scan.status === "completed" ? smartfireUsers() : [],
    };
  };

  const startScan = (scan: Scan, total: number, includePrivate: boolean) => {
    const s = current();

    if (s.connection.state !== "connected") throw refusal("Connect your Slack account first.");

    scan.scanId = s.nextScanId;
    scan.status = "running";
    scan.includePrivate = includePrivate;
    scan.checked = 0;
    scan.total = total;
    scan.startedAt = timestamp(ctx.now());
    scan.finishedAt = null;
    s.nextScanId += 1;
  };

  const cancelScan = (scan: Scan) => {
    if (scan.status !== "running") return;

    scan.status = "cancelled";
    scan.finishedAt = timestamp(ctx.now());
  };

  const completedScan = (scan: Scan, scanId: number | null) => {
    if (scan.status !== "completed" || scan.scanId !== scanId) {
      throw refusal("Scan Slack again: that scan is out of date.");
    }
  };

  /**
   * `{ conversationId, action: "create", name }` or `{ ..., action: "merge", roomId }`; a private
   * channel merges into an Open room only with `allowOpenRoom: true`, as the server requires.
   */
  const channelTarget = (entry: Json, channels: readonly SlackCatalogChannel[]): ImportTarget => {
    const conversationId = stringField(entry, "conversationId") ?? "";
    const channel = channels.find((each) => each.id === conversationId);

    if (channel === undefined) throw refusal("That channel isn't in the scan.");

    const action = field(entry, "action");

    if (action === "merge") {
      const roomId = intField(entry, "roomId");
      const room = roomTargets().find((each) => each.id === roomId);

      if (room === undefined) throw refusal(`Pick a room to merge #${channel.name} into.`);

      if (channel.isPrivate && room.kind === "open" && field(entry, "allowOpenRoom") !== true) {
        throw refusal(`#${channel.name}: confirm merging a private channel into an Open room.`);
      }

      if (channel.coverage !== null && channel.coverage.roomId !== room.id) {
        throw refusal(
          `#${channel.name} was imported into #${channel.coverage.roomName}; it catches up there.`,
        );
      }

      return {
        conversationId,
        name: room.name,
        action: "merge",
        roomId: room.id,
        roomKind: null,
        memberIds: [],
      };
    }

    if (channel.coverage !== null) {
      throw refusal(
        `#${channel.name} was imported into #${channel.coverage.roomName}; it catches up there.`,
      );
    }

    const name = (stringField(entry, "name") ?? "").trim();

    if (name === "") throw refusal(`Name the new room for #${channel.name}.`);

    return {
      conversationId,
      name,
      action: "create",
      roomId: null,
      roomKind: channel.isPrivate ? "closed" : "open",
      memberIds: [],
    };
  };

  const entries = (body: Json | undefined, key: string): Json[] => {
    const list = field(body, key);

    return Array.isArray(list) ? list : [];
  };

  const startAdminImport = (body: Json | undefined) => {
    const scan = current().adminScan;

    completedScan(scan, intField(body, "scanId"));

    const picked = entries(body, "channels");

    if (picked.length === 0) throw refusal("Pick at least one channel to import.");

    const channels = adminCatalog().channels;
    const targets = picked.map((entry) => channelTarget(entry, channels));
    const reason = blocker(false);

    if (reason !== null) throw refusal(reason);

    const record = start(
      "workspace",
      "import",
      targets.map((target) => {
        const channel = channels.find((each) => each.id === target.conversationId);

        return scannedConversation(
          target.conversationId,
          channel?.name ?? "",
          channel?.numMembers ?? 0,
        );
      }),
      null,
    );

    record.windowPreset = "6m";
    record.targets = targets;

    return started(
      record,
      `Importing ${targets.length === 1 ? "1 channel" : `${targets.length} channels`}.`,
    );
  };

  const humanIds = () => new Set(smartfireUsers().map((user) => user.id));

  const dmTarget = (entry: Json, dms: readonly SlackCatalogDm[]): ImportTarget => {
    const conversationId = stringField(entry, "conversationId") ?? "";
    const dm = dms.find((each) => each.id === conversationId);

    if (dm === undefined) throw refusal("That conversation isn't in the scan.");

    const raw = field(entry, "userMappings");
    const mappings = isRecord(raw) ? raw : {};
    const humans = humanIds();
    const mapped: number[] = [];

    for (const peer of dm.peers) {
      const userId = mappings[peer.slackUserId];

      if (userId === undefined || userId === null) continue;

      if (!isNumber(userId) || !humans.has(userId)) {
        throw refusal(`Pick someone in Smartfire for ${peer.name}.`);
      }

      mapped.push(userId);
    }

    if (!dm.selfDm && mapped.length === 0) {
      throw refusal(`Match at least one person in ${dm.name} to import it.`);
    }

    const memberIds = [VIEWER_ID, ...new Set(mapped)];
    const existing = directRoom(memberIds);

    return {
      conversationId,
      name: dm.name,
      action: existing === null ? "create" : "merge",
      roomId: existing?.room.id ?? null,
      roomKind: null,
      memberIds,
    };
  };

  const startPersonalDmImport = (body: Json | undefined) => {
    const window = stringField(body, "window");
    const preset = TIME_WINDOWS.find((each) => each === window);

    if (preset === undefined) throw refusal("Pick how far back to import.");

    completedScan(current().personalScan, current().personalScan.scanId);

    const picked = entries(body, "conversations");

    if (picked.length === 0) throw refusal("Pick at least one conversation to import.");

    const dms = personalCatalog().conversations;
    const targets = picked.map((entry) => dmTarget(entry, dms));
    const reason = blocker(true);

    if (reason !== null) throw refusal(reason);

    const record = start(
      "personal",
      "import",
      targets.map((target) =>
        scannedConversation(target.conversationId, target.name, target.memberIds.length),
      ),
      null,
    );

    record.windowPreset = preset;
    record.targets = targets;

    return started(
      record,
      `Importing ${targets.length === 1 ? "1 conversation" : `${targets.length} conversations`}.`,
    );
  };

  const runs = (personal: boolean) =>
    [...current().runs.values()]
      .filter((record) => !personal || record.kind === "personal")
      .sort((a, b) => b.id - a.id)
      .map(row);

  return {
    routes: [
      route("GET", /^\/admin\/slack$/, () => ok(setup())),
      route("PUT", /^\/admin\/slack$/, ({ body }) => {
        requireSudo();

        const s = current();
        const clientId = (stringField(body, "clientId") ?? "").trim();
        const secret = (stringField(body, "clientSecret") ?? "").trim();

        const errors = [
          ...(clientId === "" ? ["Client ID can't be blank"] : []),
          ...(secret === "" && !s.secretSaved ? ["Client secret can't be blank"] : []),
        ];

        if (errors.length > 0) throw refusal(errors.join(", "));

        s.clientId = clientId;
        s.secretSaved = true;
        s.configuredBy = viewerName();

        return ok({ setup: setup(), notice: "Slack app credentials saved." });
      }),
      route("DELETE", /^\/admin\/slack$/, () => {
        requireSudo();

        if (activeRun() !== null) throw refusal("Finish or cancel the running import first.");

        const s = current();

        s.clientId = null;
        s.secretSaved = false;
        s.configuredBy = null;
        s.teamName = null;
        s.connection = { state: "none" };

        return ok({ setup: setup(), notice: "Slack credentials removed." });
      }),
      route("GET", /^\/admin\/slack\/runs$/, () => ok({ runs: runs(false) })),
      route("GET", /^\/admin\/slack\/catalog$/, () => {
        advanceScan(current().adminScan);

        return ok(adminCatalog());
      }),
      route("POST", /^\/admin\/slack\/catalog\/scan$/, ({ body }) => {
        const includePrivate = field(body, "includePrivate") !== false;

        startScan(
          current().adminScan,
          scannedChannels(includePrivate).length +
            CATALOG_SKIPPED.empty[0] +
            CATALOG_SKIPPED.stale[0] +
            (includePrivate ? CATALOG_SKIPPED.empty[1] + CATALOG_SKIPPED.stale[1] : 0),
          includePrivate,
        );

        return ok(adminCatalog());
      }),
      route("POST", /^\/admin\/slack\/catalog\/cancel$/, () => {
        cancelScan(current().adminScan);

        return ok(adminCatalog());
      }),
      route("POST", /^\/admin\/slack\/imports$/, ({ body }) => startAdminImport(body)),
      route("POST", /^\/admin\/slack\/runs$/, () => {
        const reason = blocker(false);

        if (reason !== null) throw refusal(reason);

        return started(
          start("workspace", "dry_run", WORKSPACE_CONVERSATIONS, null),
          "Dry run started.",
        );
      }),
      route("GET", /^\/admin\/slack\/runs\/(\d+)$/, (request) => {
        const record = runOr404(firstId(request), true);

        return ok({ run: wire(record), ...issuesPage(record, request.query.get("page")) });
      }),
      route("GET", /^\/admin\/slack\/runs\/(\d+)\/status$/, (request) => {
        const record = runOr404(firstId(request), true);

        advance(record);

        return ok(wire(record));
      }),
      route("GET", /^\/admin\/slack\/runs\/(\d+)\/plan$/, (request) => {
        const record = runOr404(firstId(request), true);

        if (!wire(record).planReady) {
          throw refusal("The plan is ready when the dry run completes.");
        }

        return ok({
          runId: record.id,
          conversations: record.conversations.map((conversation) => ({
            conversation,
            target: conversation.name === "general" ? "1" : "new",
          })),
          rooms: [...ctx.world().rooms.values()].flatMap((each) =>
            each.room.kind === "open" || each.room.kind === "closed"
              ? [{ id: each.room.id, name: each.room.name ?? "", kind: each.room.kind }]
              : [],
          ),
          samples: SAMPLES,
          defaultOldest: timestamp(ctx.now() - 14 * 86_400_000).slice(0, 10),
          scannedFrom: null,
          scannedUntil: null,
          startedAt: daysAgo(30),
        });
      }),
      route("POST", /^\/admin\/slack\/runs\/(\d+)\/import$/, (request) => {
        const record = runOr404(firstId(request), true);

        if (!wire(record).planReady) throw refusal("Start from a completed dry run.");

        const picked = selection(request.body, record.conversations, "dry run");
        const reason = blocker(false);

        if (reason !== null) throw refusal(reason);

        const full = field(request.body, "preset") === "full";
        const oldest = full ? null : stringField(request.body, "oldest");

        return started(
          start("workspace", "import", picked, oldest),
          full ? "Full import started." : "Test import started.",
        );
      }),
      route("POST", /^\/admin\/slack\/runs\/(\d+)\/catch_up$/, (request) => {
        const record = runOr404(firstId(request), true);

        if (!wire(record).catchUp) {
          throw refusal("Catch-up starts from a completed full import.");
        }

        const reason = blocker(false);

        if (reason !== null) throw refusal(reason);

        return started(
          start("workspace", "import", record.conversations, null),
          "Catch-up import started.",
        );
      }),
      route("POST", /^\/admin\/slack\/runs\/(\d+)\/cancel$/, (request) =>
        change(firstId(request), true, false),
      ),
      route("POST", /^\/admin\/slack\/runs\/(\d+)\/undo$/, (request) =>
        change(firstId(request), true, true),
      ),
      route("GET", /^\/slack\/imports$/, () => {
        const s = current();
        const active = [...s.runs.values()].find((run) => run.kind === "personal" && isActive(run));

        return ok({
          activeRun: active
            ? { id: active.id, kind: active.kind, mode: active.mode, status: active.status }
            : null,
          teamKnown: s.teamName !== null,
          connection: s.connection,
          connectPath: PERSONAL_CONNECT,
          runs: runs(true),
        });
      }),
      route("POST", /^\/slack\/imports$/, ({ body }) => {
        if (field(body, "mode") !== "import") {
          const reason = blocker(true);

          if (reason !== null) throw refusal(reason);

          return started(
            start("personal", "dry_run", PERSONAL_CONVERSATIONS, null),
            "Preview started.",
          );
        }

        const preview = current().runs.get(intField(body, "dryRunId") ?? 0);

        if (
          preview === undefined ||
          preview.kind !== "personal" ||
          preview.mode !== "dry_run" ||
          preview.status !== "completed"
        ) {
          throw refusal("Run a preview first.");
        }

        const picked = selection(body, preview.conversations, "preview");
        const reason = blocker(true);

        if (reason !== null) throw refusal(reason);

        return started(start("personal", "import", picked, null), "Import started.");
      }),
      route("GET", /^\/slack\/catalog$/, () => {
        advanceScan(current().personalScan);

        return ok(personalCatalog());
      }),
      route("POST", /^\/slack\/catalog\/scan$/, () => {
        startScan(
          current().personalScan,
          CATALOG_DMS.length + DM_SKIPPED.empty + DM_SKIPPED.stale,
          false,
        );

        return ok(personalCatalog());
      }),
      route("POST", /^\/slack\/catalog\/cancel$/, () => {
        cancelScan(current().personalScan);

        return ok(personalCatalog());
      }),
      route("POST", /^\/slack\/imports\/start$/, ({ body }) => startPersonalDmImport(body)),
      route("GET", /^\/slack\/imports\/(\d+)(?:\/status)?$/, (request) => {
        const record = runOr404(firstId(request), false);

        advance(record);

        return ok(wire(record));
      }),
      route("POST", /^\/slack\/imports\/(\d+)\/cancel$/, (request) =>
        change(firstId(request), false, false),
      ),
      route("POST", /^\/slack\/imports\/(\d+)\/undo$/, (request) =>
        change(firstId(request), false, true),
      ),
      route("DELETE", /^\/slack\/connection$/, () => {
        requireSudo();

        const own = [...current().runs.values()].some(
          (record) => record.kind === "personal" && isActive(record),
        );

        if (own) throw refusal("Finish or cancel your running Slack import first.");

        current().connection = { state: "none" };

        return ok({ notice: "Slack disconnected." });
      }),
    ],
  };
}
