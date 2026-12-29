import type { ThreadDetail } from "../../gen/ThreadDetail.ts";
/** Message, thread and summary fixtures for the threads and panes tests. */
import type { MessageDTO, Thread, ThreadMembership } from "../../store/model.ts";

export function messageFixture(id: number, extra: Partial<MessageDTO> = {}): MessageDTO {
  const createdAt = "2026-10-06T09:00:00.000Z";

  return {
    id,
    roomId: 4,
    threadId: null,
    creatorId: 2,
    clientMessageId: `client-${id}`,
    sound: null,
    bodyHtml: `<p>Message ${id}</p>`,
    markdownSource: `Message ${id}`,
    systemNote: false,
    action: false,
    streaming: false,
    embedsSuppressed: false,
    embeds: null,
    webhook: null,
    replyToMessageId: null,
    forwardedFromMessageId: null,
    forwardedAt: null,
    forwardNote: null,
    editedAt: null,
    attachment: null,
    reactions: [],
    boosts: [],
    pinned: false,
    thread: null,
    poll: null,
    cards: [],
    cardsAsOf: createdAt,
    steps: [],
    createdAt,
    updatedAt: createdAt,
    ...extra,
  };
}

export function threadFixture(id: number, extra: Partial<Thread> = {}): Thread {
  return {
    id,
    roomId: 4,
    parentMessageId: id * 10,
    creatorId: 2,
    name: `Thread ${id}`,
    status: "active",
    replyCount: 1,
    lastActivityAt: "2026-10-06T09:00:00.000Z",
    autoArchiveAfterMinutes: 1440,
    visibility: "public",
    createdAt: "2026-10-06T08:00:00.000Z",
    ...extra,
  };
}

export function membershipFixture(
  threadId: number,
  extra: Partial<ThreadMembership> = {},
): ThreadMembership {
  return {
    threadId,
    involvement: "mentions",
    unreadAt: null,
    joinedAt: "2026-10-06T08:00:00.000Z",
    ...extra,
  };
}

export function threadDetailFixture(id: number): ThreadDetail {
  return {
    thread: threadFixture(id),
    membership: null,
    parentMessage: null,
    permissions: {
      canRename: true,
      canClose: true,
      canReopen: false,
      canLock: true,
      canUnlock: false,
      canDelete: true,
    },
    users: [],
  };
}
