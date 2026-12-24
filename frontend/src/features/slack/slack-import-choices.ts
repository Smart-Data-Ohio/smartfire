/**
 * The import modals' selection rules, kept apart from React: which rows start checked, what each
 * row's target is, which rows show under the filters, whether the selection can start, and the
 * request body it becomes.
 */
import type { AdminSlackChannelSelection } from "../../gen/AdminSlackChannelSelection.ts";
import type { SlackAdminCatalog } from "../../gen/SlackAdminCatalog.ts";
import type { SlackCatalogChannel } from "../../gen/SlackCatalogChannel.ts";
import type { SlackCatalogDm } from "../../gen/SlackCatalogDm.ts";
import type { SlackCatalogPeer } from "../../gen/SlackCatalogPeer.ts";
import type { SlackConversationCoverage } from "../../gen/SlackConversationCoverage.ts";
import type { SlackPersonalCatalog } from "../../gen/SlackPersonalCatalog.ts";
import type { SlackRoomTarget } from "../../gen/SlackRoomTarget.ts";
import type { SlackTimeWindow } from "../../gen/SlackTimeWindow.ts";
import type { StartAdminSlackImport } from "../../gen/StartAdminSlackImport.ts";
import type { StartPersonalDmImport } from "../../gen/StartPersonalDmImport.ts";

const MINUTE_MS = 60_000;

const HOUR_MS = 60 * MINUTE_MS;

const DAY_MS = 24 * HOUR_MS;

/** How old a completed scan may be and still be offered instead of a new one. */
export const FRESH_SCAN_MS = DAY_MS;

/** "just now", "5m ago", "3h ago", "2d ago", "3w ago", "4mo ago". */
export function shortAgo(timestamp: string, now: number): string {
  const elapsed = Math.max(0, now - Date.parse(timestamp));

  if (elapsed < MINUTE_MS) return "just now";

  if (elapsed < HOUR_MS) return `${Math.floor(elapsed / MINUTE_MS)}m ago`;

  if (elapsed < DAY_MS) return `${Math.floor(elapsed / HOUR_MS)}h ago`;

  if (elapsed < 14 * DAY_MS) return `${Math.floor(elapsed / DAY_MS)}d ago`;

  if (elapsed < 60 * DAY_MS) return `${Math.floor(elapsed / (7 * DAY_MS))}w ago`;

  return `${Math.floor(elapsed / (30 * DAY_MS))}mo ago`;
}

/** The time windows a person can pick, shortest first, with the default. */
export const TIME_WINDOWS: readonly { readonly value: SlackTimeWindow; readonly label: string }[] =
  [
    { value: "1w", label: "1 week" },
    { value: "1m", label: "1 month" },
    { value: "2m", label: "2 months" },
    { value: "3m", label: "3 months" },
    { value: "6m", label: "6 months" },
  ];

export const DEFAULT_WINDOW: SlackTimeWindow = "3m";

/** "3 months". */
export function windowLabel(window: SlackTimeWindow): string {
  return TIME_WINDOWS.find((each) => each.value === window)?.label ?? window;
}

/** "Last 3 months". */
export function windowPhrase(window: SlackTimeWindow): string {
  return `Last ${windowLabel(window)}`;
}

const WINDOW_MONTHS: Readonly<Record<Exclude<SlackTimeWindow, "1w">, number>> = {
  "1m": 1,
  "2m": 2,
  "3m": 3,
  "6m": 6,
};

/**
 * The oldest moment a window reaches back to from `now`, as the server counts it
 * (`SlackTimeWindow::oldest_timestamp`): a week is seven days, and months are UTC calendar
 * months, so the 31st falls back to the target month's last day.
 */
export function windowCutoffMs(window: SlackTimeWindow, now: number): number {
  if (window === "1w") return now - 7 * DAY_MS;

  const at = new Date(now);
  const year = at.getUTCFullYear();
  const month = at.getUTCMonth() - WINDOW_MONTHS[window];
  const lastDay = new Date(Date.UTC(year, month + 1, 0)).getUTCDate();

  return Date.UTC(
    year,
    month,
    Math.min(at.getUTCDate(), lastDay),
    at.getUTCHours(),
    at.getUTCMinutes(),
    at.getUTCSeconds(),
    at.getUTCMilliseconds(),
  );
}

/** A completed scan finished within FRESH_SCAN_MS of `now`. */
export function freshScan(
  catalog: { readonly status: string; readonly finishedAt: string | null },
  now: number,
): boolean {
  return (
    catalog.status === "completed" &&
    catalog.finishedAt !== null &&
    now - Date.parse(catalog.finishedAt) < FRESH_SCAN_MS
  );
}

/** How far a scan got, 0 to 1 (0 before Slack says how many there are). */
export function scanFraction(catalog: {
  readonly checkedCount: number;
  readonly totalCount: number;
}): number {
  return catalog.totalCount === 0 ? 0 : Math.min(1, catalog.checkedCount / catalog.totalCount);
}

/** "Imported · 3 months · by Alice" (or without the name when it was the viewer). */
export function coverageLabel(coverage: SlackConversationCoverage): string {
  const window = TIME_WINDOWS.find((each) => each.value === coverage.windowPreset)?.label;
  const parts = ["Imported", window, coverage.importedBySelf ? null : `by ${coverage.importedBy}`];

  return parts.filter((part) => part != null).join(" · ");
}

/** "1 channel" / "3 channels". */
export function plural(count: number, one: string, many = `${one}s`): string {
  return `${count} ${count === 1 ? one : many}`;
}

// ── Admin: channels ─────────────────────────────────────────────────────────────────────────

/**
 * A channel row's choice. Both drafts stay while the toggle flips, so going back to "Create new"
 * keeps the edited name. A channel an earlier import brought in catches up into that room only
 * (`locked`): the server refuses any other target for it. That includes channels imported before
 * the catalog existed, partly imported ones, and ones whose import was undone but whose room
 * stays tied to the channel (`lockedRoomId` without coverage): those stay listed and checked.
 */
export interface ChannelChoice {
  readonly checked: boolean;
  readonly action: "create" | "merge";
  readonly name: string;
  readonly roomId: number | null;
  readonly locked: boolean;
}

export type ChannelChoices = Readonly<Record<string, ChannelChoice>>;

/** The room a channel is tied to by an earlier import, if any. */
export function lockedRoom(channel: SlackCatalogChannel): {
  readonly id: number;
  readonly name: string;
} | null {
  if (channel.lockedRoomId !== null) {
    return {
      id: channel.lockedRoomId,
      name: channel.lockedRoomName ?? channel.coverage?.roomName ?? "",
    };
  }

  return channel.coverage === null
    ? null
    : { id: channel.coverage.roomId, name: channel.coverage.roomName };
}

/** Whether a channel's choice merges a private channel into an Open room, exposing its messages. */
export function exposesPrivate(
  channel: SlackCatalogChannel,
  choice: ChannelChoice,
  rooms: readonly SlackRoomTarget[],
): boolean {
  return (
    channel.isPrivate && choice.action === "merge" && roomKind(rooms, choice.roomId) === "open"
  );
}

function roomKind(rooms: readonly SlackRoomTarget[], roomId: number | null): string | null {
  return rooms.find((room) => room.id === roomId)?.kind ?? null;
}

/**
 * Starts every channel from the scan's suggestion: uncovered ones checked. A private channel
 * headed into an Open room starts unchecked, so the administrator checks it after its warning.
 */
export function initialChannelChoices(
  channels: readonly SlackCatalogChannel[],
  rooms: readonly SlackRoomTarget[],
): ChannelChoices {
  return Object.fromEntries(
    channels.map((channel) => {
      const lockedRoomId = lockedRoom(channel)?.id ?? null;
      const roomId = lockedRoomId ?? channel.defaultMergeRoomId;
      const merge = lockedRoomId !== null || (channel.defaultAction === "merge" && roomId !== null);
      const exposes = channel.isPrivate && merge && roomKind(rooms, roomId) === "open";

      return [
        channel.id,
        {
          checked: channel.coverage === null && !exposes,
          action: merge ? "merge" : "create",
          name: channel.name,
          roomId,
          locked: lockedRoomId !== null,
        } satisfies ChannelChoice,
      ];
    }),
  );
}

export type ChannelType = "all" | "public" | "private";

export interface ChannelFilter {
  readonly query: string;
  readonly type: ChannelType;
  readonly showImported: boolean;
}

export const DEFAULT_CHANNEL_FILTER: ChannelFilter = {
  query: "",
  type: "all",
  showImported: false,
};

/** Channels already imported (a catch-up would bring their new messages). */
export function importedChannels(channels: readonly SlackCatalogChannel[]): number {
  return channels.filter((channel) => channel.coverage !== null).length;
}

/** Whether a channel shows under the filter. */
export function channelShown(channel: SlackCatalogChannel, filter: ChannelFilter): boolean {
  if (channel.coverage !== null && !filter.showImported) return false;

  if (filter.type === "public" && channel.isPrivate) return false;

  if (filter.type === "private" && !channel.isPrivate) return false;

  const query = filter.query.trim().toLowerCase().replace(/^#/, "");

  return query === "" || channel.name.toLowerCase().includes(query);
}

/** Why a checked channel can't be imported as it stands, or null when it can. */
export function channelProblem(choice: ChannelChoice): string | null {
  if (choice.action === "create" && choice.name.trim() === "") return "Name the new room";

  if (choice.action === "merge" && choice.roomId === null) return "Pick a room to merge into";

  return null;
}

/** The channels that would be imported: checked, and not hidden as already imported. */
export function selectedChannels(
  channels: readonly SlackCatalogChannel[],
  choices: ChannelChoices,
  showImported: boolean,
): readonly SlackCatalogChannel[] {
  return channels.filter(
    (channel) =>
      choices[channel.id]?.checked === true && (showImported || channel.coverage === null),
  );
}

export interface ChannelSummary {
  readonly selected: number;
  readonly created: number;
  readonly merged: number;
  readonly invalid: number;
}

export function channelSummary(
  channels: readonly SlackCatalogChannel[],
  choices: ChannelChoices,
  showImported: boolean,
): ChannelSummary {
  const picked = selectedChannels(channels, choices, showImported).flatMap((channel) => {
    const choice = choices[channel.id];

    return choice === undefined ? [] : [choice];
  });

  return {
    selected: picked.length,
    created: picked.filter((choice) => choice.action === "create").length,
    merged: picked.filter((choice) => choice.action === "merge").length,
    invalid: picked.filter((choice) => channelProblem(choice) !== null).length,
  };
}

/** "8 channels selected (5 new, 3 merged)". */
export function channelSummaryLine(summary: ChannelSummary): string {
  if (summary.selected === 0) return "No channels selected";

  const split = [
    summary.created > 0 ? `${summary.created} new` : null,
    summary.merged > 0 ? `${summary.merged} merged` : null,
  ].filter((part) => part !== null);

  return `${plural(summary.selected, "channel")} selected (${split.join(", ")})`;
}

/**
 * "Select all" checks every listed channel except an unchecked private one headed into an Open
 * room, which the administrator checks by hand after its warning; "Select none" unchecks every
 * listed channel. Unlisted channels stay as they are.
 */
export function checkChannels(
  channels: readonly SlackCatalogChannel[],
  rooms: readonly SlackRoomTarget[],
  choices: ChannelChoices,
  ids: readonly string[],
  checked: boolean,
): ChannelChoices {
  const listed = new Set(ids);
  const byId = new Map(channels.map((channel) => [channel.id, channel]));

  const next = (channel: SlackCatalogChannel | undefined, choice: ChannelChoice) =>
    checked && (choice.checked || channel === undefined || !exposesPrivate(channel, choice, rooms));

  return Object.fromEntries(
    Object.entries(choices).map(([id, choice]) => [
      id,
      listed.has(id) ? { ...choice, checked: next(byId.get(id), choice) } : choice,
    ]),
  );
}

/** The import request, or null while nothing valid is selected. */
export function adminImportBody(
  catalog: SlackAdminCatalog,
  choices: ChannelChoices,
  showImported: boolean,
): StartAdminSlackImport | null {
  if (catalog.scanId === null) return null;

  const picked = selectedChannels(catalog.channels, choices, showImported);
  const summary = channelSummary(catalog.channels, choices, showImported);

  if (picked.length === 0 || summary.invalid > 0) return null;

  return {
    scanId: catalog.scanId,
    includePrivate: catalog.includePrivate,
    channels: picked.flatMap((channel): AdminSlackChannelSelection[] => {
      const choice = choices[channel.id];

      if (choice === undefined) return [];

      if (choice.action === "merge") {
        if (choice.roomId === null) return [];

        // The administrator saw the room's kind: an Open one was confirmed past its warning, and
        // a Closed one that turns Open before the import runs is refused rather than exposed.
        return [
          channel.isPrivate
            ? {
                conversationId: channel.id,
                action: "merge",
                roomId: choice.roomId,
                allowOpenRoom: roomKind(catalog.rooms, choice.roomId) === "open",
              }
            : { conversationId: channel.id, action: "merge", roomId: choice.roomId },
        ];
      }

      return [{ conversationId: channel.id, action: "create", name: choice.name.trim() }];
    }),
  };
}

// ── Personal: DMs ───────────────────────────────────────────────────────────────────────────

/**
 * A DM row's choice: checked, each Slack participant's Smartfire member (or none), and the
 * participants whose match the person confirmed by picking it or by checking the row.
 */
export interface DmChoice {
  readonly checked: boolean;
  readonly mappings: Readonly<Record<string, number | null>>;
  readonly confirmed: readonly string[];
}

export type DmChoices = Readonly<Record<string, DmChoice>>;

/** What kind of conversation a DM row is, from the scan's fields. */
export type DmAudience = "self" | "direct" | "group";

export function dmAudience(dm: SlackCatalogDm): DmAudience {
  if (dm.selfDm) return "self";

  return dm.kind === "mpim" ? "group" : "direct";
}

/** How many of a DM's Slack participants have a Smartfire member picked. */
export function mappedPeers(choice: DmChoice): number {
  return Object.values(choice.mappings).filter((id) => id !== null).length;
}

/** Whether two Slack participants are matched to the same Smartfire member. */
function sharedTarget(choice: DmChoice): boolean {
  const picked = Object.values(choice.mappings).filter((id) => id !== null);

  return new Set(picked).size < picked.length;
}

/**
 * The Smartfire members matched to a DM's other participants, for `slackUserId`'s picker to
 * offer as taken.
 */
export function takenUserIds(choice: DmChoice, slackUserId: string): ReadonlySet<number> {
  return new Set(
    Object.entries(choice.mappings).flatMap(([other, userId]) =>
      other === slackUserId || userId === null ? [] : [userId],
    ),
  );
}

/** `dmProblem`'s answer for one Smartfire member picked for two people in a group DM. */
export const SHARED_TARGET = "Each person must map to a different Smartfire account";

/**
 * Why a DM can't be imported with these matches, or null when it can. A DM needs its other
 * person matched; a group DM at least one other person, so the room has two members or more,
 * and never one member for two people.
 */
export function dmProblem(dm: SlackCatalogDm, choice: DmChoice): string | null {
  switch (dmAudience(dm)) {
    case "self":
      return null;
    case "direct":
      return mappedPeers(choice) > 0 ? null : "Pick who this is in Smartfire to import it";
    case "group":
      if (sharedTarget(choice)) return SHARED_TARGET;

      return mappedPeers(choice) > 0 ? null : "Match at least one person in Smartfire to import";
  }
}

/** A scan's suggestion made only from a display name, which the person should confirm. */
export function nameMatch(peer: SlackCatalogPeer): boolean {
  return peer.suggestedUserId !== null && peer.matchSource === "name";
}

/** A participant whose Slack sign-in proved who they are; the server keeps that match. */
export function verifiedMatch(peer: SlackCatalogPeer): boolean {
  return peer.verified && peer.suggestedUserId !== null;
}

/**
 * People picked for a DM whose Slack identity isn't proven: only an address known to be the
 * member's or a Slack sign-in proves one. The server labels their messages with the Slack name.
 */
export function unprovenPeers(dm: SlackCatalogDm, choice: DmChoice): readonly SlackCatalogPeer[] {
  return dm.peers.filter((peer) => {
    const picked = choice.mappings[peer.slackUserId] ?? null;

    return picked !== null && (picked !== peer.suggestedUserId || nameMatch(peer));
  });
}

/** Whether a DM still rests on a display-name suggestion the person hasn't confirmed. */
export function unconfirmedNameMatch(dm: SlackCatalogDm, choice: DmChoice): boolean {
  return dm.peers.some(
    (peer) =>
      nameMatch(peer) &&
      choice.mappings[peer.slackUserId] === peer.suggestedUserId &&
      !choice.confirmed.includes(peer.slackUserId),
  );
}

/**
 * Starts every DM from the scan's matches: unimported, importable ones checked. A DM with a match
 * made only from a display name starts unchecked, its suggestion picked, for the person to confirm.
 * Every DM the scan found gets a choice, inside the window or not, so switching the window back
 * and forth keeps what the person picked.
 */
export function initialDmChoices(conversations: readonly SlackCatalogDm[]): DmChoices {
  return Object.fromEntries(
    conversations.map((dm) => {
      const mappings = Object.fromEntries(
        dm.peers.map((peer) => [peer.slackUserId, peer.suggestedUserId]),
      );

      const choice: DmChoice = { checked: false, mappings, confirmed: [] };

      const checked =
        dm.coverage === null && dmProblem(dm, choice) === null && !unconfirmedNameMatch(dm, choice);

      return [dm.id, { ...choice, checked }];
    }),
  );
}

/** Checks or unchecks one DM by hand; checking it confirms the matches it shows. */
export function checkDm(dm: SlackCatalogDm, choice: DmChoice, checked: boolean): DmChoice {
  if (!checked) return { ...choice, checked };

  return {
    ...choice,
    checked: dmProblem(dm, choice) === null,
    confirmed: dm.peers.map((peer) => peer.slackUserId),
  };
}

/** Picks (or clears) one participant's match; a DM that becomes importable gets checked. */
export function mapPeer(
  dm: SlackCatalogDm,
  choice: DmChoice,
  slackUserId: string,
  userId: number | null,
): DmChoice {
  const next = {
    ...choice,
    mappings: { ...choice.mappings, [slackUserId]: userId },
    confirmed: choice.confirmed.includes(slackUserId)
      ? choice.confirmed
      : [...choice.confirmed, slackUserId],
  };

  const importable = dmProblem(dm, next) === null;
  const becameImportable = importable && dmProblem(dm, choice) !== null;

  // Fixing one person in a group DM doesn't vouch for another's display-name guess.
  return {
    ...next,
    checked:
      importable && (choice.checked || (becameImportable && !unconfirmedNameMatch(dm, next))),
  };
}

export interface DmFilter {
  readonly query: string;
  readonly showImported: boolean;
}

export const DEFAULT_DM_FILTER: DmFilter = { query: "", showImported: false };

/** A DM's name as the list shows it: "Notes to self" for the person's own. */
export function dmTitle(dm: SlackCatalogDm): string {
  if (dm.selfDm) return "Notes to self";

  if (dm.kind === "mpim" && dm.peers.length > 0) {
    return dm.peers.map((peer) => peer.name).join(", ");
  }

  return dm.peers[0]?.name ?? dm.name;
}

/**
 * Whether a DM had a message inside the window. The scan reaches back 6 months, so a shorter
 * window leaves out the DMs quiet since its start. A DM whose last message time can't be read
 * stays in, as the server decides what it imports.
 */
export function dmInWindow(dm: SlackCatalogDm, window: SlackTimeWindow, now: number): boolean {
  const last = Date.parse(dm.lastMessageAt);

  return Number.isNaN(last) || last >= windowCutoffMs(window, now);
}

export function dmShown(
  dm: SlackCatalogDm,
  filter: DmFilter,
  window: SlackTimeWindow,
  now: number,
): boolean {
  if (!dmInWindow(dm, window, now)) return false;

  if (dm.coverage !== null && !filter.showImported) return false;

  const query = filter.query.trim().toLowerCase();

  if (query === "") return true;

  const haystack = [dmTitle(dm), dm.name, ...dm.peers.map((peer) => peer.email ?? "")]
    .join(" ")
    .toLowerCase();

  return haystack.includes(query);
}

/** DMs already imported, by the person or by someone they share it with. */
export function importedDms(conversations: readonly SlackCatalogDm[]): number {
  return conversations.filter((dm) => dm.coverage !== null).length;
}

/**
 * The DMs that would be imported: checked, importable, resting on no unconfirmed display-name
 * guess, active inside the window, and not hidden as already imported.
 */
export function selectedDms(
  conversations: readonly SlackCatalogDm[],
  choices: DmChoices,
  showImported: boolean,
  window: SlackTimeWindow,
  now: number,
): readonly SlackCatalogDm[] {
  return conversations.filter((dm) => {
    const choice = choices[dm.id];

    return (
      choice?.checked === true &&
      dmInWindow(dm, window, now) &&
      dmProblem(dm, choice) === null &&
      !unconfirmedNameMatch(dm, choice) &&
      (showImported || dm.coverage === null)
    );
  });
}

/**
 * "Select all matched" checks every listed DM that can be imported on matches the person can rely
 * on (verified, by email, or picked or confirmed by them), leaving one that rests on an
 * unconfirmed display-name guess as it is; "Select none" unchecks every listed DM.
 */
export function checkDms(
  conversations: readonly SlackCatalogDm[],
  choices: DmChoices,
  ids: readonly string[],
  checked: boolean,
): DmChoices {
  const listed = new Set(ids);
  const byId = new Map(conversations.map((dm) => [dm.id, dm]));

  const matched = (dm: SlackCatalogDm, choice: DmChoice) =>
    dmProblem(dm, choice) === null && (choice.checked || !unconfirmedNameMatch(dm, choice));

  return Object.fromEntries(
    Object.entries(choices).map(([id, choice]) => {
      const dm = byId.get(id);

      return [
        id,
        dm === undefined || !listed.has(id)
          ? choice
          : { ...choice, checked: checked && matched(dm, choice) },
      ];
    }),
  );
}

/** "5 DMs selected". */
export function dmSummaryLine(count: number): string {
  return count === 0 ? "No conversations selected" : `${plural(count, "conversation")} selected`;
}

/** The import request, or null while nothing is selected. */
export function personalImportBody(
  catalog: SlackPersonalCatalog,
  choices: DmChoices,
  showImported: boolean,
  window: SlackTimeWindow,
  now: number,
): StartPersonalDmImport | null {
  const picked = selectedDms(catalog.conversations, choices, showImported, window, now);

  if (picked.length === 0) return null;

  return {
    window,
    conversations: picked.map((dm) => {
      const mappings = choices[dm.id]?.mappings ?? {};

      return {
        conversationId: dm.id,
        userMappings: Object.fromEntries(
          Object.entries(mappings).flatMap(([slackUserId, userId]) =>
            userId === null ? [] : [[slackUserId, userId]],
          ),
        ),
      };
    }),
  };
}
