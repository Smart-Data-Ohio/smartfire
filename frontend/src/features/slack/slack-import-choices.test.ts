import { describe, expect, it } from "vitest";
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackCatalogChannel } from "../../gen/SlackCatalogChannel.ts";
import type { SlackCatalogDm } from "../../gen/SlackCatalogDm.ts";
import type { SlackConversationCoverage } from "../../gen/SlackConversationCoverage.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import {
  adminImportBody,
  channelShown,
  channelSummary,
  channelSummaryLine,
  checkChannels,
  checkDm,
  checkDms,
  coverageLabel,
  DEFAULT_CHANNEL_FILTER,
  DEFAULT_DM_FILTER,
  dmInWindow,
  dmProblem,
  dmShown,
  dmTitle,
  exposesPrivate,
  freshScan,
  initialChannelChoices,
  initialDmChoices,
  lockedRoom,
  mapPeer,
  nameMatch,
  personalImportBody,
  selectedDms,
  shortAgo,
  takenUserIds,
  unprovenPeers,
  verifiedMatch,
  windowCutoffMs,
  windowLabel,
  windowPhrase,
} from "./slack-import-choices.ts";

const NOW = Date.parse("2026-11-30T12:00:00Z");

const coverage: SlackConversationCoverage = {
  roomId: 5,
  roomName: "announcements",
  action: "merge",
  windowPreset: "3m",
  oldestAt: "2026-08-30T12:00:00Z",
  newestAt: "2026-11-28T12:00:00Z",
  importedBy: "Maya Okafor",
  importedBySelf: false,
  importedAt: "2026-11-28T12:00:00Z",
  runId: 4,
};

const channel = (overrides: Partial<SlackCatalogChannel>): SlackCatalogChannel => ({
  id: "C1",
  name: "general",
  isPrivate: false,
  numMembers: 12,
  lastMessageAt: "2026-11-29T12:00:00Z",
  defaultAction: "create",
  defaultMergeRoomId: null,
  lockedRoomId: null,
  lockedRoomName: null,
  coverage: null,
  ...overrides,
});

const CHANNELS = [
  channel({ id: "C1", name: "general", defaultAction: "merge", defaultMergeRoomId: 1 }),
  channel({ id: "G2", name: "leadership", isPrivate: true }),
  channel({ id: "C3", name: "announcements", defaultAction: "merge", coverage }),
];

const adminCatalog: SlackAdminCatalog = {
  scanId: 7,
  status: "completed",
  includePrivate: true,
  activeCount: 1,
  checkedCount: 3,
  totalCount: 3,
  skippedEmpty: 0,
  skippedStale: 0,
  error: null,
  startedAt: "2026-11-30T11:00:00Z",
  finishedAt: "2026-11-30T11:01:00Z",
  channels: CHANNELS,
  rooms: [{ id: 1, name: "general", kind: "open" }],
};

/** An Open and a Closed room to merge into. */
const ROOMS = [
  { id: 1, name: "general", kind: "open" },
  { id: 2, name: "leads", kind: "closed" },
];

const peer = (slackUserId: string, suggestedUserId: number | null) => ({
  slackUserId,
  name: `Person ${slackUserId}`,
  email: `${slackUserId.toLowerCase()}@example.com`,
  suggestedUserId,
  matchSource: suggestedUserId === null ? null : "verified",
  verified: suggestedUserId !== null,
});

const dm = (overrides: Partial<SlackCatalogDm>): SlackCatalogDm => ({
  id: "D1",
  name: "Person U1",
  kind: "im",
  selfDm: false,
  lastMessageAt: "2026-11-29T12:00:00Z",
  peers: [],
  coverage: null,
  ...overrides,
});

const DMS = [
  dm({ id: "DSELF", name: "Notes to self", selfDm: true }),
  dm({ id: "D1", peers: [peer("U1", 8)] }),
  dm({ id: "D2", peers: [peer("U2", null)] }),
  dm({ id: "M3", kind: "mpim", peers: [peer("U3", 3), peer("U4", null)] }),
  dm({ id: "D4", peers: [peer("U5", 2)], coverage }),
];

const personalCatalog: SlackPersonalCatalog = {
  scanId: 3,
  status: "completed",
  activeCount: 1,
  checkedCount: 5,
  totalCount: 5,
  skippedEmpty: 0,
  skippedStale: 0,
  error: null,
  startedAt: "2026-11-30T11:00:00Z",
  finishedAt: "2026-11-30T11:01:00Z",
  conversations: DMS,
  users: [],
};

/** One entry of a record or list the fixtures above are known to hold. */
function at<T>(values: Readonly<Record<string, T>> | readonly T[], key: string | number): T {
  const value = Object.entries(values).find(([each]) => each === String(key))?.[1];

  if (value === undefined) throw new Error(`No fixture at ${key}`);

  return value;
}

/** The ids of the rows a predicate keeps, in order. */
const idsWhere = <T extends { readonly id: string }>(
  rows: readonly T[],
  keep: (row: T) => boolean,
) => rows.flatMap((row) => (keep(row) ? [row.id] : []));

describe("the import modals' wording", () => {
  it("say how long ago, and over what window", () => {
    expect(shortAgo("2026-11-30T11:59:30Z", NOW)).toBe("just now");
    expect(shortAgo("2026-11-30T09:00:00Z", NOW)).toBe("3h ago");
    expect(shortAgo("2026-11-20T12:00:00Z", NOW)).toBe("10d ago");
    expect(shortAgo("2026-07-30T12:00:00Z", NOW)).toBe("4mo ago");
    expect(windowPhrase("3m")).toBe("Last 3 months");
    expect(coverageLabel(coverage)).toBe("Imported · 3 months · by Maya Okafor");
    expect(coverageLabel({ ...coverage, importedBySelf: true })).toBe("Imported · 3 months");
  });

  it("offer a completed scan for a day", () => {
    expect(freshScan(adminCatalog, NOW)).toBe(true);
    expect(freshScan(adminCatalog, NOW + 24 * 3_600_000)).toBe(false);
    expect(freshScan({ ...adminCatalog, status: "cancelled" }, NOW)).toBe(false);
  });
});

describe("the admin modal's channel choices", () => {
  it("start from the scan: merge where suggested, imported ones unchecked and locked", () => {
    const choices = initialChannelChoices(CHANNELS, adminCatalog.rooms);

    expect(choices.C1).toEqual({
      checked: true,
      action: "merge",
      name: "general",
      roomId: 1,
      locked: false,
    });
    expect(choices.G2).toMatchObject({ checked: true, action: "create", roomId: null });
    expect(choices.C3).toMatchObject({ checked: false, action: "merge", roomId: 5, locked: true });
  });

  it("lock a channel tied to a room without coverage, and keep it checked to catch up", () => {
    // Imported before the catalog, partly imported, or undone with its room kept.
    const tied = channel({
      id: "C9",
      name: "ops",
      defaultAction: "create",
      lockedRoomId: 11,
      lockedRoomName: "ops-room",
    });

    expect(initialChannelChoices([tied], []).C9).toEqual({
      checked: true,
      action: "merge",
      name: "ops",
      roomId: 11,
      locked: true,
    });
    expect(lockedRoom(tied)).toEqual({ id: 11, name: "ops-room" });
    expect(channelShown(tied, DEFAULT_CHANNEL_FILTER)).toBe(true);
    expect(lockedRoom(at(CHANNELS, 2))).toEqual({ id: 5, name: "announcements" });
    expect(lockedRoom(at(CHANNELS, 0))).toBeNull();
  });

  it("hide imported channels until asked, and filter by type and name", () => {
    const shown = (filter = DEFAULT_CHANNEL_FILTER) =>
      idsWhere(CHANNELS, (each) => channelShown(each, filter));

    expect(shown()).toEqual(["C1", "G2"]);
    expect(shown({ ...DEFAULT_CHANNEL_FILTER, showImported: true })).toEqual(["C1", "G2", "C3"]);
    expect(shown({ ...DEFAULT_CHANNEL_FILTER, type: "private" })).toEqual(["G2"]);
    expect(shown({ ...DEFAULT_CHANNEL_FILTER, query: "#lead" })).toEqual(["G2"]);
  });

  it("summarize the selection and refuse a nameless new room", () => {
    const choices = initialChannelChoices(CHANNELS, adminCatalog.rooms);

    expect(channelSummaryLine(channelSummary(CHANNELS, choices, false))).toBe(
      "2 channels selected (1 new, 1 merged)",
    );

    const nameless = { ...choices, G2: { ...at(choices, "G2"), name: "  " } };

    expect(channelSummary(CHANNELS, nameless, false).invalid).toBe(1);
    expect(adminImportBody(adminCatalog, nameless, false)).toBeNull();
  });

  it("start a private channel headed into an Open room unchecked, and warn about it", () => {
    // Tied to an Open room by an earlier import whose coverage was undone.
    const intoOpen = channel({
      id: "G5",
      name: "secret",
      isPrivate: true,
      lockedRoomId: 1,
      lockedRoomName: "general",
    });

    const intoClosed = channel({ id: "G6", name: "quiet", isPrivate: true, lockedRoomId: 2 });
    const publicIntoOpen = channel({ id: "C7", name: "news", lockedRoomId: 1 });
    const choices = initialChannelChoices([intoOpen, intoClosed, publicIntoOpen], ROOMS);

    expect(choices.G5).toMatchObject({ checked: false, action: "merge", roomId: 1, locked: true });
    expect(exposesPrivate(intoOpen, at(choices, "G5"), ROOMS)).toBe(true);
    expect(choices.G6).toMatchObject({ checked: true, locked: true });
    expect(exposesPrivate(intoClosed, at(choices, "G6"), ROOMS)).toBe(false);
    expect(choices.C7?.checked).toBe(true);
    expect(exposesPrivate(publicIntoOpen, at(choices, "C7"), ROOMS)).toBe(false);
  });

  it("leave an unchecked private channel headed into an Open room out of Select all", () => {
    const left = channel({ id: "G5", name: "secret", isPrivate: true, lockedRoomId: 1 });
    const ticked = channel({ id: "G6", name: "board", isPrivate: true, lockedRoomId: 1 });
    const open = channel({ id: "C7", name: "news" });
    const channels = [left, ticked, open];
    const catalog = { ...adminCatalog, channels, rooms: ROOMS };
    const ids = channels.map((each) => each.id);
    const start = initialChannelChoices(channels, ROOMS);

    // The administrator ticks G6 by hand after its warning, then clears and selects everything.
    const touched = { ...start, G6: { ...at(start, "G6"), checked: true } };
    const all = checkChannels(channels, ROOMS, touched, ids, true);
    const none = checkChannels(channels, ROOMS, all, ids, false);

    expect(all.G5?.checked).toBe(false);
    expect(all.G6?.checked).toBe(true);
    expect(all.C7?.checked).toBe(true);
    expect(adminImportBody(catalog, all, false)?.channels).toEqual([
      { conversationId: "G6", action: "merge", roomId: 1, allowOpenRoom: true },
      { conversationId: "C7", action: "create", name: "news" },
    ]);
    expect(Object.values(none).some((choice) => choice.checked)).toBe(false);
    // Select all after Select none leaves both warned channels for the administrator.
    expect(checkChannels(channels, ROOMS, none, ids, true).G6?.checked).toBe(false);
  });

  it("confirm the Open room only for a private channel merged into one", () => {
    const secret = channel({ id: "G2", name: "leadership", isPrivate: true });
    const catalog = { ...adminCatalog, channels: [secret], rooms: ROOMS };
    const choices = initialChannelChoices([secret], ROOMS);

    const merge = (roomId: number) => ({
      ...choices,
      G2: { ...at(choices, "G2"), action: "merge" as const, roomId },
    });

    expect(adminImportBody(catalog, merge(2), false)?.channels).toEqual([
      { conversationId: "G2", action: "merge", roomId: 2, allowOpenRoom: false },
    ]);
    expect(adminImportBody(catalog, merge(1), false)?.channels).toEqual([
      { conversationId: "G2", action: "merge", roomId: 1, allowOpenRoom: true },
    ]);
  });

  it("become the import request", () => {
    const choices = initialChannelChoices(CHANNELS, adminCatalog.rooms);
    const renamed = { ...choices, G2: { ...at(choices, "G2"), name: " leaders " } };

    expect(adminImportBody(adminCatalog, renamed, false)).toEqual({
      scanId: 7,
      includePrivate: true,
      channels: [
        { conversationId: "C1", action: "merge", roomId: 1 },
        { conversationId: "G2", action: "create", name: "leaders" },
      ],
    });
  });
});

describe("the personal modal's DM choices", () => {
  it("check matched, unimported DMs and leave the rest for the person", () => {
    const choices = initialDmChoices(DMS);

    expect(choices.DSELF?.checked).toBe(true);
    expect(choices.D1).toEqual({ checked: true, mappings: { U1: 8 }, confirmed: [] });
    expect(choices.D2).toEqual({ checked: false, mappings: { U2: null }, confirmed: [] });
    // A group DM with one match is importable with the people matched so far.
    expect(choices.M3).toEqual({ checked: true, mappings: { U3: 3, U4: null }, confirmed: [] });
    expect(choices.D4?.checked).toBe(false);
  });

  it("start a DM matched only by display name unchecked, its suggestion picked", () => {
    const byName = { ...peer("U7", 4), matchSource: "name", verified: false };
    const byEmail = { ...peer("U8", 5), matchSource: "email", verified: false };
    const named = dm({ id: "D7", peers: [byName] });
    const group = dm({ id: "M8", kind: "mpim", peers: [byEmail, byName] });
    const emailed = dm({ id: "D8", peers: [byEmail] });
    const choices = initialDmChoices([named, group, emailed]);

    expect(nameMatch(byName)).toBe(true);
    expect(nameMatch(byEmail)).toBe(false);
    expect(choices.D7).toEqual({ checked: false, mappings: { U7: 4 }, confirmed: [] });
    expect(choices.M8).toEqual({ checked: false, mappings: { U8: 5, U7: 4 }, confirmed: [] });
    expect(choices.D8).toEqual({ checked: true, mappings: { U8: 5 }, confirmed: [] });
    // Confirming is one click: the row is importable as it stands.
    expect(dmProblem(named, at(choices, "D7"))).toBeNull();
  });

  it("count a match as proven only when the scan confirmed that same person", () => {
    const byName = { ...peer("U1", 1), matchSource: "name", verified: false };
    const byEmail = { ...peer("U2", 2), matchSource: "email", verified: false };
    const group = dm({ kind: "mpim", peers: [byName, byEmail, peer("U3", 3), peer("U4", null)] });

    const unproven = (mappings: Record<string, number | null>) =>
      unprovenPeers(group, { checked: true, mappings, confirmed: ["U1"] }).map(
        (each) => each.slackUserId,
      );

    expect(unproven({ U1: 1, U2: 2, U3: 3, U4: null })).toEqual(["U1"]);
    expect(unproven({ U1: null, U2: 9, U3: 3, U4: 4 })).toEqual(["U2", "U4"]);
  });

  it("lock a match their Slack sign-in verified", () => {
    expect(verifiedMatch(peer("U1", 8))).toBe(true);
    expect(verifiedMatch({ ...peer("U1", 8), verified: false })).toBe(false);
    expect(verifiedMatch({ ...peer("U1", null), verified: true })).toBe(false);
  });

  it("refuse a group DM that maps two people to one member", () => {
    const group = at(DMS, 3);
    const choices = initialDmChoices(DMS);
    const twice = mapPeer(group, at(choices, "M3"), "U4", 3);

    expect(dmProblem(group, twice)).toBe("Each person must map to a different Smartfire account");
    expect(twice.checked).toBe(false);
    expect(takenUserIds(twice, "U4")).toEqual(new Set([3]));
    expect(takenUserIds(twice, "U3")).toEqual(new Set([3]));
    expect(
      personalImportBody(personalCatalog, { ...choices, M3: twice }, false, "1m", NOW),
    ).toEqual({
      window: "1m",
      conversations: [
        { conversationId: "DSELF", userMappings: {} },
        { conversationId: "D1", userMappings: { U1: 8 } },
      ],
    });

    // Picking someone else clears the problem and checks the row again.
    const fixed = mapPeer(group, twice, "U4", 6);

    expect(dmProblem(group, fixed)).toBeNull();
    expect(fixed.checked).toBe(true);
    expect(takenUserIds(fixed, "U4")).toEqual(new Set([3]));
  });

  it("leave a group DM unchecked when fixing one person leaves another's name match unconfirmed", () => {
    const guessed = { ...peer("U1", 7), matchSource: "name", verified: false };
    const group = dm({ id: "M9", kind: "mpim", peers: [guessed, peer("U2", 7)] });
    const catalog = { ...personalCatalog, conversations: [group] };
    const start = at(initialDmChoices([group]), "M9");

    expect(dmProblem(group, start)).toBe("Each person must map to a different Smartfire account");

    // Moving Peer 2 to someone else clears the problem but vouches for nobody else.
    const fixed = mapPeer(group, start, "U2", 8);

    expect(fixed).toEqual({ checked: false, mappings: { U1: 7, U2: 8 }, confirmed: ["U2"] });
    expect(personalImportBody(catalog, { M9: fixed }, false, "1m", NOW)).toBeNull();
    // Even a checked row can't submit a guess nobody confirmed.
    expect(
      personalImportBody(catalog, { M9: { ...fixed, checked: true } }, false, "1m", NOW),
    ).toBeNull();

    // Confirming Peer 1 by picking it, then checking the row, submits both.
    const confirmed = mapPeer(group, fixed, "U1", 7);

    expect(confirmed.confirmed).toEqual(["U2", "U1"]);
    expect(
      personalImportBody(catalog, { M9: checkDm(group, confirmed, true) }, false, "1m", NOW),
    ).toEqual({
      window: "1m",
      conversations: [{ conversationId: "M9", userMappings: { U1: 7, U2: 8 } }],
    });
    // Checking the row by hand confirms everyone it shows.
    expect(
      personalImportBody(catalog, { M9: checkDm(group, fixed, true) }, false, "1m", NOW),
    ).toEqual({
      window: "1m",
      conversations: [{ conversationId: "M9", userMappings: { U1: 7, U2: 8 } }],
    });
  });

  it("check a DM once its person is matched, and uncheck it when cleared", () => {
    const choices = initialDmChoices(DMS);
    const unmatched = at(DMS, 2);
    const matched = mapPeer(unmatched, at(choices, "D2"), "U2", 6);

    expect(matched).toEqual({ checked: true, mappings: { U2: 6 }, confirmed: ["U2"] });
    expect(mapPeer(unmatched, matched, "U2", null).checked).toBe(false);
  });

  it("check only importable DMs when selecting all", () => {
    const none = checkDms(DMS, initialDmChoices(DMS), ["DSELF", "D1", "D2", "M3"], false);
    const all = checkDms(DMS, none, ["DSELF", "D1", "D2", "M3"], true);

    expect(Object.values(none).some((choice) => choice.checked)).toBe(false);
    expect(Object.entries(all).flatMap(([id, choice]) => (choice.checked ? [id] : []))).toEqual([
      "DSELF",
      "D1",
      "M3",
    ]);
  });

  it("leave a DM resting on an unconfirmed name match unchecked when selecting all matched", () => {
    const byName = (id: string, userId: number) => ({
      ...peer(id, userId),
      matchSource: "name",
      verified: false,
    });

    const byEmail = { ...peer("U8", 5), matchSource: "email", verified: false };
    const self = dm({ id: "DSELF", selfDm: true });
    const verified = dm({ id: "D1", peers: [peer("U1", 8)] });
    const emailed = dm({ id: "D8", peers: [byEmail] });
    const guessed = dm({ id: "D7", peers: [byName("U7", 4)] });
    const picked = dm({ id: "D9", peers: [byName("U9", 6)] });
    const ticked = dm({ id: "D10", peers: [byName("U10", 7)] });
    const conversations = [self, verified, emailed, guessed, picked, ticked];
    const ids = conversations.map((each) => each.id);
    const start = initialDmChoices(conversations);

    // The person picks D9's match themselves, and ticks D10 after reading its name match.
    const touched = {
      ...start,
      D9: mapPeer(picked, mapPeer(picked, at(start, "D9"), "U9", null), "U9", 6),
      D10: checkDm(ticked, at(start, "D10"), true),
    };

    const none = checkDms(conversations, touched, ids, false);
    const all = checkDms(conversations, none, ids, true);

    expect(Object.entries(all).flatMap(([id, choice]) => (choice.checked ? [id] : []))).toEqual([
      "DSELF",
      "D1",
      "D8",
      "D9",
      "D10",
    ]);
    expect(all.D7).toEqual({ checked: false, mappings: { U7: 4 }, confirmed: [] });
  });

  it("name and search DMs, hiding ones already imported", () => {
    expect(dmTitle(at(DMS, 0))).toBe("Notes to self");
    expect(dmTitle(at(DMS, 3))).toBe("Person U3, Person U4");
    expect(idsWhere(DMS, (each) => dmShown(each, DEFAULT_DM_FILTER, "3m", NOW))).toEqual([
      "DSELF",
      "D1",
      "D2",
      "M3",
    ]);
    expect(
      idsWhere(DMS, (each) => dmShown(each, { query: "u2@", showImported: true }, "3m", NOW)),
    ).toEqual(["D2"]);
  });

  it("become the import request with only the people matched", () => {
    expect(personalImportBody(personalCatalog, initialDmChoices(DMS), false, "1m", NOW)).toEqual({
      window: "1m",
      conversations: [
        { conversationId: "DSELF", userMappings: {} },
        { conversationId: "D1", userMappings: { U1: 8 } },
        { conversationId: "M3", userMappings: { U3: 3 } },
      ],
    });
  });
});

describe("The DM time window", () => {
  const iso = (window: Parameters<typeof windowCutoffMs>[0], now: string) =>
    new Date(windowCutoffMs(window, Date.parse(now))).toISOString();

  it("reach back a week in days and months by the UTC calendar, as the server does", () => {
    expect(iso("1w", "2026-11-30T12:00:00.000Z")).toBe("2026-11-23T12:00:00.000Z");
    expect(iso("1m", "2026-11-30T12:00:00.000Z")).toBe("2026-10-30T12:00:00.000Z");
    expect(iso("2m", "2026-11-30T12:00:00.000Z")).toBe("2026-09-30T12:00:00.000Z");
    expect(iso("3m", "2026-11-30T12:00:00.000Z")).toBe("2026-08-30T12:00:00.000Z");
    expect(iso("6m", "2026-11-30T12:00:00.000Z")).toBe("2026-05-30T12:00:00.000Z");
    expect(iso("6m", "2026-02-15T00:00:00.000Z")).toBe("2025-08-15T00:00:00.000Z");
  });

  it("fall back to the target month's last day from a month end, keeping the time of day", () => {
    expect(iso("6m", "2026-08-31T12:34:56.789Z")).toBe("2026-02-28T12:34:56.789Z");
    expect(iso("1m", "2026-03-31T23:59:59.999Z")).toBe("2026-02-28T23:59:59.999Z");
    expect(iso("2m", "2028-04-30T01:02:03.000Z")).toBe("2028-02-29T01:02:03.000Z");
    expect(iso("3m", "2026-05-31T08:00:00.000Z")).toBe("2026-02-28T08:00:00.000Z");
    expect(iso("1m", "2027-01-31T00:00:00.000Z")).toBe("2026-12-31T00:00:00.000Z");
  });

  it("name each window", () => {
    expect(windowLabel("1w")).toBe("1 week");
    expect(windowLabel("1m")).toBe("1 month");
    expect(windowLabel("2m")).toBe("2 months");
    expect(windowLabel("3m")).toBe("3 months");
    expect(windowLabel("6m")).toBe("6 months");
  });

  it("keep a DM whose last message falls on the cutoff or has no readable time", () => {
    const cutoff = new Date(windowCutoffMs("3m", NOW)).toISOString();

    expect(dmInWindow(dm({ lastMessageAt: cutoff }), "3m", NOW)).toBe(true);
    expect(
      dmInWindow(dm({ lastMessageAt: new Date(Date.parse(cutoff) - 1).toISOString() }), "3m", NOW),
    ).toBe(false);
    expect(dmInWindow(dm({ lastMessageAt: "" }), "1w", NOW)).toBe(true);
  });

  it("keep a DM in the 1-week window when its qualifying parent is inside 1 week, and hide it when outside", () => {
    const marchNow = Date.parse("2026-03-02T16:00:00.000Z");

    const inside = dm({
      id: "DMIXED",
      peers: [peer("U6", 9)],
      lastMessageAt: "2026-03-01T10:00:00.000Z",
    });

    const split = dm({
      id: "DSPLIT",
      peers: [peer("U7", 10)],
      lastMessageAt: "2026-02-18T10:00:00.000Z",
    });

    const conversations = [inside, split];
    const catalog = { ...personalCatalog, conversations };
    const start = initialDmChoices(conversations);

    expect(dmShown(inside, DEFAULT_DM_FILTER, "1w", marchNow)).toBe(true);
    expect(dmShown(split, DEFAULT_DM_FILTER, "1w", marchNow)).toBe(false);
    expect(selectedDms(conversations, start, false, "1w", marchNow).map((each) => each.id)).toEqual(
      ["DMIXED"],
    );
    expect(personalImportBody(catalog, start, false, "1w", marchNow)).toEqual({
      window: "1w",
      conversations: [{ conversationId: "DMIXED", userMappings: { U6: 9 } }],
    });
    expect(dmShown(split, DEFAULT_DM_FILTER, "1m", marchNow)).toBe(true);
    expect(
      personalImportBody(catalog, start, false, "1m", marchNow)?.conversations.map(
        (each) => each.conversationId,
      ),
    ).toEqual(["DMIXED", "DSPLIT"]);
  });

  it("leave out DMs quiet since the window's start, and bring them back with their choices", () => {
    // Four months quiet: inside the scan's 6 months, outside the default 3.
    const older = dm({ id: "D5", peers: [peer("U6", 9)], lastMessageAt: "2026-07-30T12:00:00Z" });
    const conversations = [...DMS, older];
    const catalog = { ...personalCatalog, conversations };
    const start = initialDmChoices(conversations);

    expect(start.D5).toEqual({ checked: true, mappings: { U6: 9 }, confirmed: [] });
    expect(idsWhere(conversations, (each) => dmShown(each, DEFAULT_DM_FILTER, "3m", NOW))).toEqual([
      "DSELF",
      "D1",
      "D2",
      "M3",
    ]);
    expect(selectedDms(conversations, start, false, "3m", NOW).map((each) => each.id)).toEqual([
      "DSELF",
      "D1",
      "M3",
    ]);
    expect(
      personalImportBody(catalog, start, false, "3m", NOW)?.conversations.map(
        (each) => each.conversationId,
      ),
    ).toEqual(["DSELF", "D1", "M3"]);

    // A pick made at 6 months survives a trip to 3 months and back.
    const repicked = { ...start, D5: mapPeer(older, at(start, "D5"), "U6", 11) };

    expect(
      selectedDms(conversations, repicked, false, "3m", NOW).map((each) => each.id),
    ).not.toContain("D5");
    expect(dmShown(older, DEFAULT_DM_FILTER, "6m", NOW)).toBe(true);
    expect(personalImportBody(catalog, repicked, false, "6m", NOW)).toEqual({
      window: "6m",
      conversations: [
        { conversationId: "DSELF", userMappings: {} },
        { conversationId: "D1", userMappings: { U1: 8 } },
        { conversationId: "M3", userMappings: { U3: 3 } },
        { conversationId: "D5", userMappings: { U6: 11 } },
      ],
    });
  });
});
