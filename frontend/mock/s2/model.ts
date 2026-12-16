/**
 * What the mock keeps for S2 beyond the S1 rooms and messages (threads, pins, saved items,
 * stars, scheduled messages, uploaded blobs) and the pure helpers that turn it into wire DTOs.
 */

import type { Attachment } from "../../src/gen/Attachment.ts";
import type { CommandSchema } from "../../src/gen/CommandSchema.ts";
import type { DoNotDisturb } from "../../src/gen/DoNotDisturb.ts";
import type { MessageDTO } from "../../src/gen/MessageDTO.ts";
import type { MessagePage } from "../../src/gen/MessagePage.ts";
import type { OutOfOffice } from "../../src/gen/OutOfOffice.ts";
import type { Pin } from "../../src/gen/Pin.ts";
import type { SavedItem } from "../../src/gen/SavedItem.ts";
import type { ScheduledMessage } from "../../src/gen/ScheduledMessage.ts";
import type { Thread } from "../../src/gen/Thread.ts";
import type { ThreadAccessMember } from "../../src/gen/ThreadAccessMember.ts";
import type { ThreadIndicator } from "../../src/gen/ThreadIndicator.ts";
import type { ThreadMembership } from "../../src/gen/ThreadMembership.ts";
import type { ThreadStatus } from "../../src/gen/ThreadStatus.ts";
import type { ThreadVisibility } from "../../src/gen/ThreadVisibility.ts";
import type { User } from "../../src/gen/User.ts";
import { notFound, validation } from "../http.ts";
import { escapeHtml, type Mentionable, mentionsUser, renderMarkdown } from "../markdown.ts";
import { messageText } from "../s3/model.ts";
import { type WorkRecord, workFacts } from "../s4/work-model.ts";
import { type RoomRecord, VIEWER_ID, type World } from "../seed.ts";
import { mockSound } from "../sounds.ts";

/** Messages per page, as `Message::PAGE_SIZE`. */
export const PAGE_SIZE = 40;

/** `Message::SOURCE_LIMIT`. */
export const SOURCE_LIMIT = 50_000;

/** `MessagePin::MAX_PER_ROOM`. */
export const MAX_PINS_PER_ROOM = 50;

/** `ChannelThread::NAME_LIMIT`. */
export const THREAD_NAME_LIMIT = 100;

/** New threads go quiet after a day without replies. */
export const DEFAULT_AUTO_ARCHIVE_MINUTES = 1440;

/** A channel thread and the replies in it. */
export interface ThreadRecord {
  readonly id: number;
  readonly roomId: number;
  isBoard?: boolean;
  updatedAt?: string;
  /** `null` once the parent message is deleted. */
  parentMessageId: number | null;
  readonly creatorId: number;
  readonly visibility: ThreadVisibility;
  readonly accessMembers: Map<number, ThreadAccessMember>;
  name: string;
  /** `closed_at` is set. */
  closed: boolean;
  /** `locked_at` is set. */
  locked: boolean;
  lastActivityAt: string;
  autoArchiveAfterMinutes: number;
  readonly createdAt: string;
  /** The replies, ascending by id. */
  readonly messages: MessageDTO[];
  /** Everyone with a thread membership, the viewer included when they have one. */
  readonly memberIds: Set<number>;
  /** The viewer's membership; `null` when they never touched the thread. */
  viewerMembership: ThreadMembership | null;
  /** Its work columns, once anyone tracked it (s4/work-model.ts); absent for most threads. */
  work?: WorkRecord;
}

/** One stored blob: what `POST /uploads` declared and, once `PUT`, the bytes. */
export interface BlobRecord {
  readonly id: number;
  readonly signedId: string;
  /** The `/rails/active_storage/disk/:token` segment. */
  readonly token: string;
  readonly filename: string;
  readonly contentType: string;
  readonly byteSize: number;
  /** Base64 MD5, checked on `PUT`. */
  readonly checksum: string;
  bytes: Uint8Array | null;
  width: number | null;
  height: number | null;
  /** The upload URL stops working at this instant (ms). */
  readonly uploadExpiresAt: number;
}

/** A `message_pins` row with the room it counts against. */
export interface PinRecord {
  readonly roomId: number;
  readonly pin: Pin;
}

/** An agent command registered in a room (`agent_slash_commands`). */
export interface AgentCommand {
  readonly name: string;
  readonly description: string | null;
  readonly agentName: string;
  readonly optionSchema?: CommandSchema;
}

/** The S2 part of the world, mutated in place by the S2 modules. */
export interface S2World {
  readonly threads: Map<number, ThreadRecord>;
  nextThreadId: number;
  /** By message id. */
  readonly pins: Map<number, PinRecord>;
  /** The viewer's saved items, by message id. */
  readonly saved: Map<number, SavedItem>;
  nextSavedId: number;
  /** People the viewer starred. */
  readonly stars: Set<number>;
  /** People the viewer lets through Do Not Disturb (`dnd_allowed_users`, apart from the stars). */
  readonly dndAllowed: Set<number>;
  readonly scheduled: Map<number, ScheduledMessage>;
  nextScheduledId: number;
  /** By signed id. */
  readonly blobs: Map<string, BlobRecord>;
  readonly notificationSoundUploads: Set<string>;
  nextBlobId: number;
  nextAttachmentId: number;
  readonly legacyAttachmentIds: Set<number>;
  nextBoostId: number;
  nextRoomId: number;
  nextMembershipId: number;
  /** By room id. */
  readonly agentCommands: Map<number, readonly AgentCommand[]>;
  /** The room-scoped `clientMessageId` index (`Message::find_duplicate`). */
  readonly sentByClientId: Map<string, MessageDTO>;
  /** The viewer's Do Not Disturb, as `/dnd` leaves it. */
  doNotDisturb: DoNotDisturb;
  /** The viewer's out of office, as `/ooo` leaves it. */
  outOfOffice: OutOfOffice | null;
  /** People the viewer ignores (`user_blocks`), with when they started. */
  readonly ignored: Map<number, string>;
  /** The viewer's `activity_revision`, which every ignore change moves. */
  ignoreRevision: number;
}

/** A fresh, empty S2 world. */
export function emptyS2World(): S2World {
  return {
    threads: new Map(),
    nextThreadId: 1,
    pins: new Map(),
    saved: new Map(),
    nextSavedId: 1,
    stars: new Set(),
    dndAllowed: new Set(),
    scheduled: new Map(),
    nextScheduledId: 1,
    blobs: new Map(),
    notificationSoundUploads: new Set(),
    nextBlobId: 1,
    nextAttachmentId: 1,
    legacyAttachmentIds: new Set(),
    nextBoostId: 1,
    nextRoomId: 100,
    nextMembershipId: 1000,
    agentCommands: new Map(),
    sentByClientId: new Map(),
    doNotDisturb: { enabled: false, until: null },
    outOfOffice: null,
    ignored: new Map(),
    ignoreRevision: 0,
  };
}

/** Where a forwarded message came from. */
export interface ForwardOrigin {
  readonly messageId: number;
  readonly at: string;
  readonly note: string | null;
  /** The frozen copy of the source's body. */
  readonly bodyHtml: string;
}

/** Everything needed to make a message, before it has an id. */
export interface MessageDraft {
  readonly sticker?: MessageDTO["sticker"];
  readonly creatorId: number;
  readonly markdown: string;
  readonly clientMessageId: string;
  readonly replyToMessageId: number | null;
  readonly streaming: boolean;
  readonly attachment: Attachment | null;
  /** A grouped message's files, in order (`attachment` is the first); absent on the legacy path. */
  readonly attachments?: readonly Attachment[];
  readonly action: boolean;
  readonly systemNote: boolean;
  readonly forward: ForwardOrigin | null;
  readonly cards?: MessageDTO["cards"];
  /** Set when a room webhook posts it (mock/s8/channel-webhooks.ts). */
  readonly webhook?: MessageDTO["webhook"];
}

/** A plain draft: no reply, attachment or forward. */
export function plainDraft(
  creatorId: number,
  markdown: string,
  clientMessageId: string,
): MessageDraft {
  return {
    creatorId,
    markdown,
    clientMessageId,
    replyToMessageId: null,
    streaming: false,
    attachment: null,
    action: false,
    systemNote: false,
    forward: null,
  };
}

/** An attachment row has its own id even when two messages share a blob. */
export function newAttachment(world: S2World, file: Attachment, legacy: boolean): Attachment {
  const id = world.nextAttachmentId++;

  if (legacy) world.legacyAttachmentIds.add(id);

  return { ...file, id };
}

export function withNewFileIds(world: S2World, draft: MessageDraft): MessageDraft {
  if (draft.attachments !== undefined) {
    const attachments = draft.attachments.map((file) => newAttachment(world, file, false));

    return { ...draft, attachment: attachments[0] ?? null, attachments };
  }

  return draft.attachment === null
    ? draft
    : { ...draft, attachment: newAttachment(world, draft.attachment, true) };
}

/** The wire DTO for a new message. */
export function buildMessage(
  id: number,
  roomId: number,
  threadId: number | null,
  draft: MessageDraft,
  createdAt: string,
  people: readonly Mentionable[],
): MessageDTO {
  const message: MessageDTO = {
    id,
    roomId,
    threadId,
    creatorId: draft.creatorId,
    clientMessageId: draft.clientMessageId,
    sound: draft.attachment === null ? mockSound(draft.markdown) : null,
    bodyHtml: draft.systemNote
      ? escapeHtml(draft.markdown)
      : (draft.forward?.bodyHtml ?? renderMarkdown(draft.markdown, people)),
    // A system note's body is plain escaped text with no Markdown behind it.
    markdownSource: draft.systemNote ? null : draft.markdown,
    systemNote: draft.systemNote,
    action: draft.action,
    streaming: draft.streaming,
    embedsSuppressed: false,
    embeds: null,
    webhook: draft.webhook ?? null,
    replyToMessageId: draft.replyToMessageId,
    forwardedFromMessageId: draft.forward?.messageId ?? null,
    forwardedAt: draft.forward?.at ?? null,
    forwardNote: draft.forward?.note ?? null,
    editedAt: null,
    attachment: draft.attachment,
    reactions: [],
    boosts: [],
    pinned: false,
    thread: null,
    poll: null,
    cards: draft.cards ?? [],
    cardsAsOf: createdAt,
    steps: [],
    createdAt,
    updatedAt: createdAt,
    published: false,
    announcementCopy: false,
    announcementSource: null,
  };

  if (draft.sticker !== undefined) message.sticker = draft.sticker;

  return draft.attachments === undefined
    ? message
    : { ...message, attachments: [...draft.attachments] };
}

/** RFC 3339 with milliseconds and `Z`. */
export function iso(ms: number): string {
  return new Date(ms).toISOString();
}

/** `touch`: now, or a millisecond past the previous stamp, whichever is later. */
export function touched(now: number, previous: string): string {
  return iso(Math.max(now, Date.parse(previous) + 1));
}

/** `ChannelThread#status_in_room`. */
export function threadStatus(thread: ThreadRecord, now: number): ThreadStatus {
  if (thread.locked) return "locked";

  const archiveAt = Date.parse(thread.lastActivityAt) + thread.autoArchiveAfterMinutes * 60_000;

  return thread.closed || (!thread.isBoard && archiveAt <= now) ? "closed" : "active";
}

/** Replies that count: not system notes, not still streaming. */
export function countedReplies(thread: ThreadRecord): MessageDTO[] {
  return thread.messages.filter((message) => !message.systemNote && !message.streaming);
}

/** Access grants do not depend on notification membership. */
export function canAccessThread(world: World, thread: ThreadRecord, userId = VIEWER_ID): boolean {
  const user = world.users.get(userId);

  return (
    user?.status === "active" &&
    (world.rooms.get(thread.roomId)?.memberIds.includes(userId) ?? false) &&
    (thread.visibility === "public" ||
      user.role === "administrator" ||
      thread.accessMembers.has(userId))
  );
}

/** Grant access before publishing a private reply or edit's mention notifications. */
export function inviteThreadMentionees(
  world: World,
  thread: ThreadRecord,
  message: MessageDTO,
  actorId: number,
  createdAt: string,
): void {
  if (
    thread.visibility !== "private" ||
    message.systemNote ||
    message.streaming ||
    !canAccessThread(world, thread, actorId)
  )
    return;

  const members = (world.rooms.get(thread.roomId)?.memberIds ?? []).flatMap((id) => {
    const user = world.users.get(id);

    return user?.status === "active" ? [user] : [];
  });

  const noteNames = [...(message.forwardNote ?? "").matchAll(/@\[([^\]\n]+)\]/g)].map(
    (match) => match[1],
  );

  for (const user of members) {
    const mentioned =
      message.forwardedFromMessageId === null
        ? mentionsUser(message.bodyHtml, user.id)
        : noteNames.includes(user.name) &&
          members.filter((candidate) => candidate.name === user.name).length === 1;

    if (mentioned && !thread.accessMembers.has(user.id)) {
      thread.accessMembers.set(user.id, { userId: user.id, addedById: actorId, createdAt });
      thread.memberIds.add(user.id);

      if (user.id === VIEWER_ID && thread.viewerMembership === null) {
        thread.viewerMembership = {
          threadId: thread.id,
          involvement: "mentions",
          unreadAt: null,
          joinedAt: createdAt,
        };
      }
    }
  }
}

export function visibleMessage(world: World, message: MessageDTO): MessageDTO {
  if (message.thread === null) return message;
  const thread = world.threads.get(message.thread.threadId);

  return thread !== undefined && canAccessThread(world, thread)
    ? message
    : { ...message, thread: null };
}

/** The thread's wire DTO. */
export function threadDto(thread: ThreadRecord, now: number): Thread {
  return {
    id: thread.id,
    roomId: thread.roomId,
    parentMessageId: thread.parentMessageId,
    creatorId: thread.creatorId,
    name: thread.name,
    status: threadStatus(thread, now),
    replyCount: countedReplies(thread).length,
    lastActivityAt: thread.lastActivityAt,
    autoArchiveAfterMinutes: thread.autoArchiveAfterMinutes,
    visibility: thread.visibility,
    createdAt: thread.createdAt,
    work: workFacts(thread.work, thread.messages.length),
  };
}

/** Up to 3 distinct authors of the newest replies, newest first. */
export function replierIds(thread: ThreadRecord): number[] {
  const ids: number[] = [];

  for (const message of countedReplies(thread).reverse()) {
    if (!ids.includes(message.creatorId)) ids.push(message.creatorId);

    if (ids.length === 3) break;
  }

  return ids;
}

/** The parent's reply indicator. */
export function indicatorOf(thread: ThreadRecord): ThreadIndicator {
  return {
    threadId: thread.id,
    replyCount: countedReplies(thread).length,
    lastReplyAt: thread.lastActivityAt,
    replierIds: replierIds(thread),
    visibility: thread.visibility,
  };
}

/** The first line of a message's text, for a thread's default name. */
export function defaultThreadName(parent: MessageDTO | null): string {
  const body = (parent?.markdownSource ?? "")
    .replace(/[*_`]/g, "")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/@\[([^\]]+)\]/g, "@$1");

  const text = parent === null ? body : messageText(parent, body);

  const firstLine = (text.split("\n")[0] ?? "").trim();
  const chars = [...firstLine];

  if (chars.length === 0) return "New thread";

  return chars.length > THREAD_NAME_LIMIT
    ? `${chars.slice(0, THREAD_NAME_LIMIT - 1).join("")}…`
    : firstLine;
}

/** Where a message lives. */
export interface MessageLocation {
  readonly room: RoomRecord;
  readonly thread: ThreadRecord | null;
  /** The array that holds it: the room's root timeline or the thread's replies. */
  readonly list: MessageDTO[];
  readonly index: number;
  readonly message: MessageDTO;
}

/** Finds a message anywhere in the world; `null` when there's none with that id. */
export function locate(
  world: World,
  messageId: number,
  userId = VIEWER_ID,
): MessageLocation | null {
  for (const room of world.rooms.values()) {
    const index = room.messages.findIndex((message) => message.id === messageId);
    const message = room.messages[index];

    if (message !== undefined) return { room, thread: null, list: room.messages, index, message };
  }

  for (const thread of world.threads.values()) {
    if (!canAccessThread(world, thread, userId)) continue;

    const index = thread.messages.findIndex((message) => message.id === messageId);
    const message = thread.messages[index];
    const room = world.rooms.get(thread.roomId);

    if (message !== undefined && room !== undefined) {
      return { room, thread, list: thread.messages, index, message };
    }
  }

  return null;
}

/** The message's conversation topic: `thread:<id>` for a reply, else `room:<id>`. */
export function topicOf(message: MessageDTO): string {
  return message.threadId === null ? `room:${message.roomId}` : `thread:${message.threadId}`;
}

/** The room's pin count (`MessagePin::count_for_room`). */
export function pinCount(world: World, roomId: number): number {
  let count = 0;

  for (const record of world.pins.values()) {
    if (record.roomId === roomId && locate(world, record.pin.messageId) !== null) count += 1;
  }

  return count;
}

/** Who and what a page refers to beyond its messages. */
export interface PageLookups {
  readonly usersFor: (ids: Iterable<number>) => User[];
  readonly visibleMessage?: (message: MessageDTO) => MessageDTO;
  readonly saved: ReadonlyMap<number, SavedItem>;
  /** The authors the viewer ignores: their messages come marked `ignored`, content and all. */
  readonly ignored?: ReadonlyMap<number, string>;
}

function slice(
  list: readonly MessageDTO[],
  from: number,
  to: number,
  lookups: PageLookups,
): MessagePage {
  const start = Math.max(0, from);
  const end = Math.min(list.length, to);

  const messages = list
    .slice(start, end)
    .map((message) => lookups.visibleMessage?.(message) ?? message)
    .map((message) =>
      lookups.ignored?.has(message.creatorId) === true ? { ...message, ignored: true } : message,
    );

  const oldest = messages[0];
  const newest = messages.at(-1);
  const saved = [];

  for (const message of messages) {
    const item = lookups.saved.get(message.id);

    if (item !== undefined) saved.push({ messageId: message.id, savedItemId: item.id });
  }

  return {
    messages,
    users: lookups.usersFor(messages.map((message) => message.creatorId)),
    before: oldest !== undefined && start > 0 ? oldest.id : null,
    after: newest !== undefined && end < list.length ? newest.id : null,
    saved,
  };
}

/**
 * One page of a timeline (a room's root messages or a thread's replies): `before`, `after` or
 * `around` a message on it, or the newest page.
 */
export function pageOf(
  list: readonly MessageDTO[],
  query: URLSearchParams,
  lookups: PageLookups,
): MessagePage {
  const cursors = (["before", "after", "around"] as const).filter((key) => query.has(key));

  if (cursors.length > 1) throw validation("base", "Pass at most one of before, after, around");

  const [cursor] = cursors;

  if (cursor === undefined) return slice(list, list.length - PAGE_SIZE, list.length, lookups);

  const anchorId = Number(query.get(cursor));
  const index = list.findIndex((message) => message.id === anchorId);

  if (index < 0) throw notFound("Message not found");

  switch (cursor) {
    case "before":
      return slice(list, index - PAGE_SIZE, index, lookups);
    case "after":
      return slice(list, index + 1, index + 1 + PAGE_SIZE, lookups);
    case "around":
      return slice(list, index - PAGE_SIZE, index + 1 + PAGE_SIZE, lookups);
  }
}

/** The existing room membership scope, before sidebar display preferences are applied. */
export function memberRooms(world: World, userId: number): RoomRecord[] {
  return [...world.rooms.values()].filter((record) => record.memberIds.includes(userId));
}
