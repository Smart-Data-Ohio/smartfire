/**
 * The room create and settings forms' logic: which channel types a person may pick, how a
 * draft becomes the API's `CreateRoom` / `UpdateRoom`, and how a picked emoji or icon becomes the
 * room's `iconName`. Pure, so it is tested apart from the dialogs.
 */
import type { CreateRoom } from "../../gen/CreateRoom.ts";
import type { PostingMode } from "../../gen/PostingMode.ts";
import type { RoomForm } from "../../gen/RoomForm.ts";
import type { RoomKind } from "../../gen/RoomKind.ts";
import type { UpdateRoom } from "../../gen/UpdateRoom.ts";
import type { EmojiData } from "../../lib/emoji/data.ts";
import type { IconName } from "../../ui/icons/icon.tsx";

/** A room kind the create dialog makes (direct rooms come from New message). */
export type ManagedKind = Exclude<RoomKind, "direct">;

/** What the create dialog offers: one text channel (public or private) and the call kinds. */
export type Channel = "text" | "voice" | "stage";

export interface ChannelOption {
  readonly channel: Channel;
  readonly title: string;
  readonly blurb: string;
  readonly icon: IconName;
}

export const CHANNEL_OPTIONS: readonly ChannelOption[] = [
  {
    channel: "text",
    title: "Text channel",
    blurb: "Messages, threads, files and pins",
    icon: "hash",
  },
  {
    channel: "voice",
    title: "Voice channel",
    blurb: "Drop in to talk or share a screen",
    icon: "volume",
  },
  {
    channel: "stage",
    title: "Stage",
    blurb: "Hosts speak while everyone listens",
    icon: "radio",
  },
];

/** The classic page names for the new-room routes (`/app/rooms/new/<slug>`). */
export const NEW_ROOM_SLUGS = ["open", "closed", "voice", "stage"] as const;

export type NewRoomSlug = (typeof NEW_ROOM_SLUGS)[number];

export function channelOf(kind: RoomKind): Channel {
  return kind === "open" || kind === "closed" || kind === "direct" ? "text" : kind;
}

export function kindOf(channel: Channel, isPrivate: boolean): ManagedKind {
  if (channel === "text") {
    return isPrivate ? "closed" : "open";
  }

  return channel;
}

/** The channels `allowed` (the form's `allowedTypes`) lets the viewer create, in display order. */
export function availableChannels(allowed: readonly RoomKind[]): readonly Channel[] {
  const set = new Set(allowed);

  return CHANNEL_OPTIONS.flatMap(({ channel }) =>
    (channel === "text" ? set.has("open") || set.has("closed") : set.has(channel)) ? [channel] : [],
  );
}

/** Whether `allowed` lets a text channel be public and private (so the switch is shown). */
export function privacyChoice(allowed: readonly RoomKind[]): "both" | "open" | "closed" {
  const open = allowed.includes("open");
  const closed = allowed.includes("closed");

  if (open && closed) return "both";

  return open ? "open" : "closed";
}

/** Whether the kind has a dedicated member-management step/tab (public channels are open to join). */
export function hasMemberList(kind: RoomKind): boolean {
  return kind !== "open" && kind !== "direct";
}

/**
 * The voice bitrates a room may target, in bits per second (`VOICE_BITRATES` in
 * crates/db/src/models/room.rs). They are the target the microphone encodes at, not a promise
 * every device reaches it.
 */
export const VOICE_BITRATES = [48_000, 64_000, 96_000, 128_000, 256_000, 384_000] as const;

/** What a room without its own voice bitrate (`null`) gets: LiveKit's 48 kbps music preset. */
export const DEFAULT_VOICE_BITRATE = 48_000;

/** Whether a room's settings offer a voice bitrate: every kind that holds calls. */
export function hasVoiceBitrate(kind: RoomKind): boolean {
  return kind !== "direct";
}

/** A bitrate as people read it: `96 kbps`. */
export function kbps(bitrate: number): string {
  return `${Math.round(bitrate / 1000)} kbps`;
}

/** Who may post in a room, in the order the selector lists them. */
export const POSTING_OPTIONS: readonly { readonly value: PostingMode; readonly label: string }[] = [
  { value: "normal", label: "Everyone" },
  { value: "human_only", label: "Humans only" },
  { value: "agent_only", label: "Agents only" },
  { value: "admin_only", label: "Admins only" },
];

/** The fields a person edits. `name` as typed; `iconName` normalised, `null` for none. */
export interface RoomDraft {
  readonly name: string;
  readonly iconName: string | null;
  readonly userIds: readonly number[];
  /** Creation only for public channels; when true, grant membership to every active user. */
  readonly addEveryone?: boolean;
  /** Settings only; creation starts without a topic. */
  readonly topic?: string;
  /** Settings only, in bits per second; `null` is the default. Absent leaves it alone. */
  readonly voiceBitrate?: number | null;
  /** Settings only; `null` means no limit. Absent leaves it alone. */
  readonly voiceUserLimit?: number | null;
  /** Absent means everyone on create, and leaves it alone in settings. */
  readonly postingMode?: PostingMode;
}

/** A blank name takes the kind's default (the form's `name`), as the classic form pre-fills. */
function nameOrDefault(name: string, fallback: string | null): string | null {
  const trimmed = name.trim();

  return trimmed === "" ? fallback : trimmed;
}

/** What every kind of new room is asked for. */
interface CreateBase {
  readonly clientRoomId: string;
  readonly name: string | null;
  readonly iconName: string | null;
  postingMode?: PostingMode;
}

export function createBody(
  kind: ManagedKind,
  draft: RoomDraft,
  defaultName: string | null,
  clientRoomId: string,
): CreateRoom {
  const name = nameOrDefault(draft.name, defaultName);
  const userIds = [...new Set(draft.userIds)];
  const { iconName, postingMode } = draft;

  const base: CreateBase = { clientRoomId, name, iconName };

  if (postingMode !== undefined && postingMode !== "normal") base.postingMode = postingMode;

  switch (kind) {
    case "open":
      if (draft.addEveryone === true) {
        return { type: "open", ...base, addEveryone: true };
      }

      return userIds.length > 0 ? { type: "open", ...base, userIds } : { type: "open", ...base };
    case "closed":
      return { type: "closed", ...base, userIds };
    case "voice":
      return { type: "voice", ...base, userIds };
    case "stage":
      return { type: "stage", ...base, userIds };
  }
}

/** Whether `draft` holds a different set of people from `saved` (order and repeats aside). */
function membersChanged(saved: readonly number[], draft: readonly number[]): boolean {
  const before = new Set(saved);
  const after = new Set(draft);

  return before.size !== after.size || [...after].some((id) => !before.has(id));
}

/**
 * The PATCH for `draft` against the loaded `form`: unchanged attributes are left out (so a legacy
 * icon the server no longer knows stays writable). The member list, the full set, goes only when
 * it changed or the room changes type: someone who left while the form was open isn't put back
 * by a rename.
 */
export function updateBody(form: RoomForm, kind: ManagedKind, draft: RoomDraft): UpdateRoom {
  const name = draft.name.trim();
  const nameChange = name === (form.name ?? "") ? {} : { name: name === "" ? null : name };
  const iconChange = draft.iconName === form.iconName ? {} : { iconName: draft.iconName };
  const topic = draft.topic?.trim();

  const topicChange =
    topic === undefined || topic === (form.topic ?? "")
      ? {}
      : { topic: topic === "" ? null : topic };

  const bitrateChange =
    draft.voiceBitrate === undefined || draft.voiceBitrate === form.voiceBitrate
      ? {}
      : { voiceBitrate: draft.voiceBitrate };

  const limitChange =
    draft.voiceUserLimit === undefined || draft.voiceUserLimit === form.voiceUserLimit
      ? {}
      : { voiceUserLimit: draft.voiceUserLimit };

  const postingChange =
    draft.postingMode === undefined || draft.postingMode === form.postingMode
      ? {}
      : { postingMode: draft.postingMode };

  const changes = {
    ...nameChange,
    ...iconChange,
    ...topicChange,
    ...bitrateChange,
    ...limitChange,
    ...postingChange,
  };

  const members =
    kind !== form.type || membersChanged(form.userIds, draft.userIds)
      ? { ...changes, userIds: [...new Set(draft.userIds)] }
      : changes;

  switch (kind) {
    case "open":
      return { type: "open", ...changes };
    case "closed":
      return { type: "closed", ...members };
    case "voice":
      return { type: "voice", ...members };
    case "stage":
      return { type: "stage", ...members };
  }
}

/**
 * Membership after the server added or removed people (the GitHub bot, on subscribe and on the
 * last unsubscribe). Local edits stay: someone the viewer added remains, someone they removed
 * stays removed, and only the server's own delta is applied.
 */
export function reconcileMembers(
  draftIds: readonly number[],
  before: readonly number[],
  after: readonly number[],
): number[] {
  const beforeIds = new Set(before);
  const afterIds = new Set(after);
  const removed = new Set<number>();

  for (const id of before) {
    if (!afterIds.has(id)) removed.add(id);
  }

  const next: number[] = [];

  for (const id of draftIds) {
    if (!removed.has(id) && !next.includes(id)) next.push(id);
  }

  for (const id of after) {
    if (!beforeIds.has(id) && !next.includes(id)) next.push(id);
  }

  return next;
}

/** Whether `draft` differs from what `form` loaded with. */
export function isDirty(form: RoomForm, kind: RoomKind, draft: RoomDraft): boolean {
  if (kind !== form.type) return true;

  if (draft.name.trim() !== (form.name ?? "")) return true;

  if (draft.iconName !== form.iconName) return true;

  if (draft.topic !== undefined && draft.topic.trim() !== (form.topic ?? "")) return true;

  if (draft.voiceBitrate !== undefined && draft.voiceBitrate !== form.voiceBitrate) return true;

  if (draft.voiceUserLimit !== undefined && draft.voiceUserLimit !== form.voiceUserLimit)
    return true;

  if (draft.postingMode !== undefined && draft.postingMode !== form.postingMode) return true;

  return hasMemberList(kind) && membersChanged(form.userIds, draft.userIds);
}

/**
 * A picked emoji or icon as the room's `iconName`: `:name:` loses its colons; an emoji character
 * becomes its first shortcode. `null` when the character has no shortcode the server knows.
 */
export function iconNameFor(content: string, emoji: EmojiData | null): string | null {
  const shortcode = /^:([a-z0-9_+-]+):$/.exec(content);

  if (shortcode?.[1] !== undefined) {
    return shortcode[1];
  }

  return emoji?.byChar.get(content)?.aliases[0] ?? null;
}

/** What a room's `iconName` draws as: an emoji character, an icon image, or nothing known. */
export type RoomIconLook =
  | { readonly kind: "emoji"; readonly char: string; readonly title: string }
  | { readonly kind: "image"; readonly url: string; readonly title: string }
  | { readonly kind: "none" };

export interface IconSource {
  readonly content: string;
  readonly title: string;
  readonly imageUrl: string | null;
}

export function roomIconLook(
  iconName: string | null,
  emoji: EmojiData | null,
  custom: readonly IconSource[],
): RoomIconLook {
  if (iconName === null || iconName === "") {
    return { kind: "none" };
  }

  const image = custom.find((icon) => icon.content === `:${iconName}:`);

  if (image?.imageUrl !== null && image?.imageUrl !== undefined) {
    return { kind: "image", url: image.imageUrl, title: image.title };
  }

  const entry = emoji?.byAlias.get(iconName);

  return entry === undefined
    ? { kind: "none" }
    : { kind: "emoji", char: entry.char, title: entry.name };
}

/** The room names the dialogs show in their titles: `#general`, or the name alone for calls. */
export function roomLabel(kind: RoomKind, name: string): string {
  return kind === "open" || kind === "closed" ? `#${name}` : name;
}

const LEAVE_NOUNS = {
  open: "channel",
  closed: "channel",
  voice: "voice channel",
  stage: "stage",
} as const satisfies Record<ManagedKind, string>;

/**
 * What leaving calls a room that isn't a DM ("Leave channel", "Leave this voice channel"); a DM is
 * left as a group.
 */
export function leaveNoun(kind: ManagedKind): string {
  return LEAVE_NOUNS[kind];
}
