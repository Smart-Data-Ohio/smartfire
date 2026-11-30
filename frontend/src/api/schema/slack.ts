import { Schema } from "effect";
import type { AdminSlackChannelAction as GeneratedAdminSlackChannelAction } from "../../gen/AdminSlackChannelAction.ts";
import type { AdminSlackChannelSelection as GeneratedAdminSlackChannelSelection } from "../../gen/AdminSlackChannelSelection.ts";
import type { PersonalDmSelection as GeneratedPersonalDmSelection } from "../../gen/PersonalDmSelection.ts";
import type { SaveSlackCredentials as GeneratedSaveSlackCredentials } from "../../gen/SaveSlackCredentials.ts";
import type { SlackAdminCatalog as GeneratedSlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackCatalogChannel as GeneratedSlackCatalogChannel } from "../../gen/SlackCatalogChannel.ts";
import type { SlackCatalogDm as GeneratedSlackCatalogDm } from "../../gen/SlackCatalogDm.ts";
import type { SlackCatalogPeer as GeneratedSlackCatalogPeer } from "../../gen/SlackCatalogPeer.ts";
import type { SlackCatalogStatus as GeneratedSlackCatalogStatus } from "../../gen/SlackCatalogStatus.ts";
import type { SlackConnectionState as GeneratedSlackConnectionState } from "../../gen/SlackConnectionState.ts";
import type { SlackConversation as GeneratedSlackConversation } from "../../gen/SlackConversation.ts";
import type { SlackConversationCoverage as GeneratedSlackConversationCoverage } from "../../gen/SlackConversationCoverage.ts";
import type { SlackCounts as GeneratedSlackCounts } from "../../gen/SlackCounts.ts";
import type { SlackDisconnected as GeneratedSlackDisconnected } from "../../gen/SlackDisconnected.ts";
import type { SlackImportedRoom as GeneratedSlackImportedRoom } from "../../gen/SlackImportedRoom.ts";
import type { SlackIssue as GeneratedSlackIssue } from "../../gen/SlackIssue.ts";
import type { SlackPeople as GeneratedSlackPeople } from "../../gen/SlackPeople.ts";
import type { SlackPersonal as GeneratedSlackPersonal } from "../../gen/SlackPersonal.ts";
import type { SlackPersonalCatalog as GeneratedSlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { SlackPlan as GeneratedSlackPlan } from "../../gen/SlackPlan.ts";
import type { SlackPlanConversation as GeneratedSlackPlanConversation } from "../../gen/SlackPlanConversation.ts";
import type { SlackPreset as GeneratedSlackPreset } from "../../gen/SlackPreset.ts";
import type { SlackRoomTarget as GeneratedSlackRoomTarget } from "../../gen/SlackRoomTarget.ts";
import type { SlackRun as GeneratedSlackRun } from "../../gen/SlackRun.ts";
import type { SlackRunChange as GeneratedSlackRunChange } from "../../gen/SlackRunChange.ts";
import type { SlackRunKind as GeneratedSlackRunKind } from "../../gen/SlackRunKind.ts";
import type { SlackRunList as GeneratedSlackRunList } from "../../gen/SlackRunList.ts";
import type { SlackRunMode as GeneratedSlackRunMode } from "../../gen/SlackRunMode.ts";
import type { SlackRunPage as GeneratedSlackRunPage } from "../../gen/SlackRunPage.ts";
import type { SlackRunRow as GeneratedSlackRunRow } from "../../gen/SlackRunRow.ts";
import type { SlackRunStatus as GeneratedSlackRunStatus } from "../../gen/SlackRunStatus.ts";
import type { SlackRunSummary as GeneratedSlackRunSummary } from "../../gen/SlackRunSummary.ts";
import type { SlackSample as GeneratedSlackSample } from "../../gen/SlackSample.ts";
import type { SlackSetup as GeneratedSlackSetup } from "../../gen/SlackSetup.ts";
import type { SlackSetupChange as GeneratedSlackSetupChange } from "../../gen/SlackSetupChange.ts";
import type { SlackSmartfireUser as GeneratedSlackSmartfireUser } from "../../gen/SlackSmartfireUser.ts";
import type { SlackTimeWindow as GeneratedSlackTimeWindow } from "../../gen/SlackTimeWindow.ts";
import type { StartAdminSlackImport as GeneratedStartAdminSlackImport } from "../../gen/StartAdminSlackImport.ts";
import type { StartPersonalCatalogScan as GeneratedStartPersonalCatalogScan } from "../../gen/StartPersonalCatalogScan.ts";
import type { StartPersonalDmImport as GeneratedStartPersonalDmImport } from "../../gen/StartPersonalDmImport.ts";
import type { StartPersonalSlackImport as GeneratedStartPersonalSlackImport } from "../../gen/StartPersonalSlackImport.ts";
import type { StartSlackCatalogScan as GeneratedStartSlackCatalogScan } from "../../gen/StartSlackCatalogScan.ts";
import type { StartSlackDryRun as GeneratedStartSlackDryRun } from "../../gen/StartSlackDryRun.ts";
import type { StartSlackImport as GeneratedStartSlackImport } from "../../gen/StartSlackImport.ts";
import { RoomId, SlackRunId, UserId } from "./ids.ts";
import type { Assert, Pinned } from "./pin.ts";
import { Timestamp } from "./time.ts";

/** A Slack account's connection: none, working, or rejected by Slack (with its reason). */
export const SlackConnectionState = Schema.Union([
  Schema.Struct({ state: Schema.Literal("none") }),
  Schema.Struct({ state: Schema.Literal("connected") }),
  Schema.Struct({ state: Schema.Literal("rejected"), reason: Schema.NullOr(Schema.String) }),
]);

export type SlackConnectionStatePin = Assert<
  Pinned<typeof SlackConnectionState, GeneratedSlackConnectionState>
>;

/** A whole-workspace run or a person's own. */
export const SlackRunKind = Schema.Literals(["workspace", "personal"]);

export type SlackRunKindPin = Assert<Pinned<typeof SlackRunKind, GeneratedSlackRunKind>>;

/** A dry run (a preview, for a person) reads Slack only; an import writes. */
export const SlackRunMode = Schema.Literals(["dry_run", "import"]);

export type SlackRunModePin = Assert<Pinned<typeof SlackRunMode, GeneratedSlackRunMode>>;

/** Where a run stands. */
export const SlackRunStatus = Schema.Literals([
  "queued",
  "running",
  "undoing",
  "completed",
  "failed",
  "cancelled",
  "undone",
]);

export type SlackRunStatusPin = Assert<Pinned<typeof SlackRunStatus, GeneratedSlackRunStatus>>;

/** A test import (recent days, for a look) or the full history. */
export const SlackPreset = Schema.Literals(["test", "full"]);

export type SlackPresetPin = Assert<Pinned<typeof SlackPreset, GeneratedSlackPreset>>;

/** The active run, as the setup page names it. */
export const SlackRunSummary = Schema.Struct({
  id: SlackRunId,
  kind: SlackRunKind,
  mode: SlackRunMode,
  status: SlackRunStatus,
});

export type SlackRunSummaryPin = Assert<Pinned<typeof SlackRunSummary, GeneratedSlackRunSummary>>;

/** `GET /admin/slack`: the setup page. */
export const SlackSetup = Schema.Struct({
  clientId: Schema.NullOr(Schema.String),
  configured: Schema.Boolean,
  configuredBy: Schema.NullOr(Schema.String),
  teamName: Schema.NullOr(Schema.String),
  teamKnown: Schema.Boolean,
  connection: SlackConnectionState,
  activeRun: Schema.NullOr(SlackRunSummary),
  otherImportActive: Schema.Boolean,
  manifest: Schema.String,
  connectPath: Schema.String,
});

export type SlackSetupPin = Assert<Pinned<typeof SlackSetup, GeneratedSlackSetup>>;

/** `PUT /admin/slack`: a blank or `null` secret keeps the saved one. */
export const SaveSlackCredentials = Schema.Struct({
  clientId: Schema.String,
  clientSecret: Schema.NullOr(Schema.String),
});

export type SaveSlackCredentialsPin = Assert<
  Pinned<typeof SaveSlackCredentials, GeneratedSaveSlackCredentials>
>;

/** A setup write's answer: the page afterwards and the classic notice. */
export const SlackSetupChange = Schema.Struct({ setup: SlackSetup, notice: Schema.String });

export type SlackSetupChangePin = Assert<
  Pinned<typeof SlackSetupChange, GeneratedSlackSetupChange>
>;

/** `DELETE /slack/connection`. */
export const SlackDisconnected = Schema.Struct({ notice: Schema.String });

export type SlackDisconnectedPin = Assert<
  Pinned<typeof SlackDisconnected, GeneratedSlackDisconnected>
>;

/** One run on a list. */
export const SlackRunRow = Schema.Struct({
  id: SlackRunId,
  kind: SlackRunKind,
  mode: SlackRunMode,
  status: SlackRunStatus,
  startedBy: Schema.String,
  createdAt: Timestamp,
});

export type SlackRunRowPin = Assert<Pinned<typeof SlackRunRow, GeneratedSlackRunRow>>;

/** `GET /admin/slack/runs`, newest first. */
export const SlackRunList = Schema.Struct({ runs: Schema.Array(SlackRunRow) });

export type SlackRunListPin = Assert<Pinned<typeof SlackRunList, GeneratedSlackRunList>>;

/** `GET /slack/imports`: the person's connection and their own runs. */
export const SlackPersonal = Schema.Struct({
  teamKnown: Schema.Boolean,
  connection: SlackConnectionState,
  connectPath: Schema.String,
  runs: Schema.Array(SlackRunRow),
  activeRun: Schema.NullOr(SlackRunSummary),
});

export type SlackPersonalPin = Assert<Pinned<typeof SlackPersonal, GeneratedSlackPersonal>>;

/** How the Slack people matched. */
export const SlackPeople = Schema.Struct({
  total: Schema.Int,
  matched: Schema.Int,
  placeholders: Schema.Int,
  deactivated: Schema.Int,
  bots: Schema.Int,
});

export type SlackPeoplePin = Assert<Pinned<typeof SlackPeople, GeneratedSlackPeople>>;

/** What a run wrote (or would write). */
export const SlackCounts = Schema.Struct({
  roomsCreated: Schema.Int,
  roomsMerged: Schema.Int,
  messages: Schema.Int,
  replies: Schema.Int,
  threads: Schema.Int,
  reactions: Schema.Int,
  pins: Schema.Int,
  filesLinked: Schema.Int,
  skipped: Schema.Int,
});

export type SlackCountsPin = Assert<Pinned<typeof SlackCounts, GeneratedSlackCounts>>;

/** A conversation a dry run found. */
export const SlackConversation = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  kind: Schema.String,
  archived: Schema.Boolean,
  members: Schema.Int,
  messages: Schema.Int,
  threads: Schema.Int,
  lastMessageAt: Schema.NullOr(Timestamp),
  scannedFrom: Schema.NullOr(Timestamp),
  dated: Schema.Boolean,
});

export type SlackConversationPin = Assert<
  Pinned<typeof SlackConversation, GeneratedSlackConversation>
>;

/** How far back a modal import reads: a week to six months. */
export const SlackTimeWindow = Schema.Literals(["1w", "1m", "2m", "3m", "6m"]);

export type SlackTimeWindowPin = Assert<Pinned<typeof SlackTimeWindow, GeneratedSlackTimeWindow>>;

/** A Smartfire room a modal import wrote into, for the summary's links. */
export const SlackImportedRoom = Schema.Struct({
  conversationId: Schema.String,
  roomId: RoomId,
  roomName: Schema.String,
  action: Schema.String,
  direct: Schema.Boolean,
});

export type SlackImportedRoomPin = Assert<
  Pinned<typeof SlackImportedRoom, GeneratedSlackImportedRoom>
>;

/** `GET .../runs/:id/status`: one run's progress, polled while it is active. */
export const SlackRun = Schema.Struct({
  id: SlackRunId,
  kind: SlackRunKind,
  mode: SlackRunMode,
  status: SlackRunStatus,
  title: Schema.String,
  startedBy: Schema.String,
  createdAt: Timestamp,
  startedAt: Schema.NullOr(Timestamp),
  finishedAt: Schema.NullOr(Timestamp),
  phase: Schema.NullOr(Schema.String),
  current: Schema.NullOr(Schema.String),
  queuedBehind: Schema.Boolean,
  people: Schema.NullOr(SlackPeople),
  counts: Schema.NullOr(SlackCounts),
  apiCalls: Schema.NullOr(Schema.Int),
  issuesCount: Schema.Int,
  error: Schema.NullOr(Schema.String),
  active: Schema.Boolean,
  cancellable: Schema.Boolean,
  undoable: Schema.Boolean,
  undoBlockedReason: Schema.NullOr(Schema.String),
  planReady: Schema.Boolean,
  catchUp: Schema.Boolean,
  conversations: Schema.Array(SlackConversation),
  windowPreset: Schema.NullOr(SlackTimeWindow),
  totalConversations: Schema.Int,
  completedConversations: Schema.Int,
  importedRooms: Schema.Array(SlackImportedRoom),
});

export type SlackRunPin = Assert<Pinned<typeof SlackRun, GeneratedSlackRun>>;

/** A problem a run recorded. */
export const SlackIssue = Schema.Struct({
  level: Schema.String,
  slackRef: Schema.NullOr(Schema.String),
  message: Schema.String,
});

export type SlackIssuePin = Assert<Pinned<typeof SlackIssue, GeneratedSlackIssue>>;

/** `GET /admin/slack/runs/:id?page=`: the run and a page of its issues. */
export const SlackRunPage = Schema.Struct({
  run: SlackRun,
  issues: Schema.Array(SlackIssue),
  nextPage: Schema.NullOr(Schema.Int),
});

export type SlackRunPagePin = Assert<Pinned<typeof SlackRunPage, GeneratedSlackRunPage>>;

/** A run write's answer: the run afterwards and the classic notice. */
export const SlackRunChange = Schema.Struct({ run: SlackRun, notice: Schema.String });

export type SlackRunChangePin = Assert<Pinned<typeof SlackRunChange, GeneratedSlackRunChange>>;

/** A conversation on the plan and the target the classic form preselects. */
export const SlackPlanConversation = Schema.Struct({
  conversation: SlackConversation,
  target: Schema.String,
});

export type SlackPlanConversationPin = Assert<
  Pinned<typeof SlackPlanConversation, GeneratedSlackPlanConversation>
>;

/** A room a conversation can merge into. */
export const SlackRoomTarget = Schema.Struct({
  id: RoomId,
  name: Schema.String,
  kind: Schema.String,
});

export type SlackRoomTargetPin = Assert<Pinned<typeof SlackRoomTarget, GeneratedSlackRoomTarget>>;

/** A sample message, as Slack wrote it and as Smartfire will show it. */
export const SlackSample = Schema.Struct({
  conversation: Schema.String,
  slackText: Schema.String,
  html: Schema.String,
});

export type SlackSamplePin = Assert<Pinned<typeof SlackSample, GeneratedSlackSample>>;

/** `GET /admin/slack/runs/:id/plan`: a completed dry run's plan. */
export const SlackPlan = Schema.Struct({
  runId: SlackRunId,
  conversations: Schema.Array(SlackPlanConversation),
  rooms: Schema.Array(SlackRoomTarget),
  samples: Schema.Array(SlackSample),
  defaultOldest: Schema.String,
  scannedFrom: Schema.NullOr(Timestamp),
  scannedUntil: Schema.NullOr(Timestamp),
  startedAt: Schema.NullOr(Timestamp),
});

export type SlackPlanPin = Assert<Pinned<typeof SlackPlan, GeneratedSlackPlan>>;

/** `POST /admin/slack/runs`: the days are `YYYY-MM-DD` in the viewer's zone. */
export const StartSlackDryRun = Schema.Struct({
  includePrivate: Schema.Boolean,
  oldest: Schema.NullOr(Schema.String),
  latest: Schema.NullOr(Schema.String),
});

export type StartSlackDryRunPin = Assert<
  Pinned<typeof StartSlackDryRun, GeneratedStartSlackDryRun>
>;

/** `POST /admin/slack/runs/:id/import`. */
export const StartSlackImport = Schema.Struct({
  conversationIds: Schema.Array(Schema.String),
  roomTargets: Schema.Record(Schema.String, Schema.String),
  preset: SlackPreset,
  oldest: Schema.NullOr(Schema.String),
  latest: Schema.NullOr(Schema.String),
});

export type StartSlackImportPin = Assert<
  Pinned<typeof StartSlackImport, GeneratedStartSlackImport>
>;

/** `POST /slack/imports`: a preview, or an import of a completed preview's checked conversations. */
export const StartPersonalSlackImport = Schema.Struct({
  mode: SlackRunMode,
  dryRunId: Schema.NullOr(Schema.Int),
  conversationIds: Schema.Array(Schema.String),
});

export type StartPersonalSlackImportPin = Assert<
  Pinned<typeof StartPersonalSlackImport, GeneratedStartPersonalSlackImport>
>;

/** Where a catalog scan stands; `idle` before the first one. */
export const SlackCatalogStatus = Schema.Literals([
  "idle",
  "running",
  "completed",
  "failed",
  "cancelled",
]);

export type SlackCatalogStatusPin = Assert<
  Pinned<typeof SlackCatalogStatus, GeneratedSlackCatalogStatus>
>;

/** What an earlier import already brought over for a conversation, and where it went. */
export const SlackConversationCoverage = Schema.Struct({
  roomId: RoomId,
  roomName: Schema.String,
  action: Schema.String,
  windowPreset: SlackTimeWindow,
  oldestAt: Timestamp,
  newestAt: Timestamp,
  importedBy: Schema.String,
  importedBySelf: Schema.Boolean,
  importedAt: Timestamp,
  runId: SlackRunId,
});

export type SlackConversationCoveragePin = Assert<
  Pinned<typeof SlackConversationCoverage, GeneratedSlackConversationCoverage>
>;

/** An active channel a workspace scan found, with the target it suggests. */
export const SlackCatalogChannel = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  isPrivate: Schema.Boolean,
  numMembers: Schema.NullOr(Schema.Int),
  lastMessageAt: Timestamp,
  defaultAction: Schema.String,
  defaultMergeRoomId: Schema.NullOr(RoomId),
  lockedRoomId: Schema.NullOr(RoomId),
  lockedRoomName: Schema.NullOr(Schema.String),
  coverage: Schema.NullOr(SlackConversationCoverage),
});

export type SlackCatalogChannelPin = Assert<
  Pinned<typeof SlackCatalogChannel, GeneratedSlackCatalogChannel>
>;

/** `GET /admin/slack/catalog`: the administrator's latest channel scan and the rooms to merge into. */
export const SlackAdminCatalog = Schema.Struct({
  scanId: Schema.NullOr(Schema.Int),
  status: SlackCatalogStatus,
  includePrivate: Schema.Boolean,
  activeCount: Schema.Int,
  checkedCount: Schema.Int,
  totalCount: Schema.Int,
  skippedEmpty: Schema.Int,
  skippedStale: Schema.Int,
  error: Schema.NullOr(Schema.String),
  startedAt: Schema.NullOr(Timestamp),
  finishedAt: Schema.NullOr(Timestamp),
  channels: Schema.Array(SlackCatalogChannel),
  rooms: Schema.Array(SlackRoomTarget),
});

export type SlackAdminCatalogPin = Assert<
  Pinned<typeof SlackAdminCatalog, GeneratedSlackAdminCatalog>
>;

/** `POST /admin/slack/catalog/scan`. */
export const StartSlackCatalogScan = Schema.Struct({
  includePrivate: Schema.Boolean,
  refresh: Schema.Boolean,
});

export type StartSlackCatalogScanPin = Assert<
  Pinned<typeof StartSlackCatalogScan, GeneratedStartSlackCatalogScan>
>;

const CreateRoom = Schema.Struct({ action: Schema.Literal("create"), name: Schema.String });

const MergeIntoRoom = Schema.Struct({
  action: Schema.Literal("merge"),
  roomId: RoomId,
  allowOpenRoom: Schema.optionalKey(Schema.Boolean),
});

/** A channel's target: a new room with this name, or an existing room. */
export const AdminSlackChannelAction = Schema.Union([CreateRoom, MergeIntoRoom]);

export type AdminSlackChannelActionPin = Assert<
  Pinned<typeof AdminSlackChannelAction, GeneratedAdminSlackChannelAction>
>;

/** One checked channel and its target. */
export const AdminSlackChannelSelection = Schema.Union([
  Schema.Struct({ conversationId: Schema.String, ...CreateRoom.fields }),
  Schema.Struct({ conversationId: Schema.String, ...MergeIntoRoom.fields }),
]);

export type AdminSlackChannelSelectionPin = Assert<
  Pinned<typeof AdminSlackChannelSelection, GeneratedAdminSlackChannelSelection>
>;

/** `POST /admin/slack/imports`: the checked channels of a completed scan. */
export const StartAdminSlackImport = Schema.Struct({
  scanId: Schema.Int,
  includePrivate: Schema.Boolean,
  channels: Schema.Array(AdminSlackChannelSelection),
});

export type StartAdminSlackImportPin = Assert<
  Pinned<typeof StartAdminSlackImport, GeneratedStartAdminSlackImport>
>;

/** Someone else in a DM, and the Smartfire member they most likely are. */
export const SlackCatalogPeer = Schema.Struct({
  slackUserId: Schema.String,
  name: Schema.String,
  email: Schema.NullOr(Schema.String),
  suggestedUserId: Schema.NullOr(UserId),
  matchSource: Schema.NullOr(Schema.String),
  verified: Schema.Boolean,
});

export type SlackCatalogPeerPin = Assert<
  Pinned<typeof SlackCatalogPeer, GeneratedSlackCatalogPeer>
>;

/** An active DM, group DM or notes-to-self a personal scan found. */
export const SlackCatalogDm = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  kind: Schema.String,
  selfDm: Schema.Boolean,
  lastMessageAt: Timestamp,
  peers: Schema.Array(SlackCatalogPeer),
  coverage: Schema.NullOr(SlackConversationCoverage),
});

export type SlackCatalogDmPin = Assert<Pinned<typeof SlackCatalogDm, GeneratedSlackCatalogDm>>;

/** A Smartfire member a Slack person can be matched to. */
export const SlackSmartfireUser = Schema.Struct({
  id: UserId,
  name: Schema.String,
  email: Schema.NullOr(Schema.String),
  avatarUrl: Schema.String,
});

export type SlackSmartfireUserPin = Assert<
  Pinned<typeof SlackSmartfireUser, GeneratedSlackSmartfireUser>
>;

/** `GET /slack/catalog`: the person's latest DM scan and the members to match people to. */
export const SlackPersonalCatalog = Schema.Struct({
  scanId: Schema.NullOr(Schema.Int),
  status: SlackCatalogStatus,
  activeCount: Schema.Int,
  checkedCount: Schema.Int,
  totalCount: Schema.Int,
  skippedEmpty: Schema.Int,
  skippedStale: Schema.Int,
  error: Schema.NullOr(Schema.String),
  startedAt: Schema.NullOr(Timestamp),
  finishedAt: Schema.NullOr(Timestamp),
  conversations: Schema.Array(SlackCatalogDm),
  users: Schema.Array(SlackSmartfireUser),
});

export type SlackPersonalCatalogPin = Assert<
  Pinned<typeof SlackPersonalCatalog, GeneratedSlackPersonalCatalog>
>;

/** `POST /slack/catalog/scan`. */
export const StartPersonalCatalogScan = Schema.Struct({ refresh: Schema.Boolean });

export type StartPersonalCatalogScanPin = Assert<
  Pinned<typeof StartPersonalCatalogScan, GeneratedStartPersonalCatalogScan>
>;

/** One checked DM, with each Slack participant's Smartfire member (keyed by Slack user id). */
export const PersonalDmSelection = Schema.Struct({
  conversationId: Schema.String,
  userMappings: Schema.Record(Schema.String, UserId),
});

export type PersonalDmSelectionPin = Assert<
  Pinned<typeof PersonalDmSelection, GeneratedPersonalDmSelection>
>;

/** `POST /slack/imports/start`: the checked DMs of a completed scan, over one time window. */
export const StartPersonalDmImport = Schema.Struct({
  window: SlackTimeWindow,
  conversations: Schema.Array(PersonalDmSelection),
});

export type StartPersonalDmImportPin = Assert<
  Pinned<typeof StartPersonalDmImport, GeneratedStartPersonalDmImport>
>;
