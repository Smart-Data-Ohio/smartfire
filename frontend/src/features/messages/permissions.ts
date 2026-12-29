import type { PostingMode } from "../../gen/PostingMode.ts";
import type { ThreadStatus } from "../../gen/ThreadStatus.ts";
import type { UserRole } from "../../gen/UserRole.ts";
import type { MessageDTO, RoomKind } from "../../store/model.ts";
import type { State } from "../../store/state.ts";

export function roomPostingMode(state: State, roomId: number): PostingMode | undefined {
  return (state.rooms[roomId]?.detail?.room ?? state.sidebar.rows[roomId]?.room)?.postingMode;
}

export function postingRefusal(
  mode: PostingMode | undefined,
  role: UserRole | null,
): string | null {
  switch (mode) {
    case "agent_only":
      return "Only agents can post in this channel.";
    case "admin_only":
      // Before the viewer's role is known, the server is left to refuse.
      return role === null || role === "administrator"
        ? null
        : "Only administrators can post in this channel.";
    case "human_only":
    case "normal":
    case undefined:
      return null;
  }
}

/** Who's looking, and where the message sits: what the permission rules need. */
export interface MessageContext {
  readonly viewerId: number | null;
  readonly viewerRole: UserRole | null;
  /** The room's kind, when its detail is loaded. */
  readonly roomKind: RoomKind | null;
  readonly postingMode?: PostingMode | undefined;
  /** The status of the thread a reply sits in; `null` on the root timeline or when unknown. */
  readonly threadStatus: ThreadStatus | null;
  /** Whether the message's room is an announcement room, when the store knows. */
  readonly announcement?: boolean;
}

/** What the viewer may do with one message. */
export interface MessagePermissions {
  readonly edit: boolean;
  readonly remove: boolean;
  readonly pin: boolean;
  readonly save: boolean;
  readonly react: boolean;
  readonly forward: boolean;
  /** Quote it in the composer as an inline reply (classic's Reply), never a note or in a locked thread. */
  readonly reply: boolean;
  /** Start or open a thread from it (root messages, direct rooms included). */
  readonly thread: boolean;
  /** Mark the room unread from it (root timeline only). */
  readonly markUnread: boolean;
  /** Post a message in this room that starts a conversation from it. */
  readonly spinOff: boolean;
  /** Creating a Fizzy card also posts its link in this room. */
  readonly fizzy: boolean;
  /**
   * Publish it to the rooms following its announcement room: the author's or an administrator's,
   * never a system note, a message still streaming, or a copy published from elsewhere.
   */
  readonly publish: boolean;
}

/**
 * The contract's rules (`MessageDTO` docs, `messages#ensure_can_edit` / `ensure_can_delete`):
 * edit is the creator's, never on a system note, never in a locked thread; delete is the
 * creator's or an administrator's, never on a system note; pin, save, react and forward are for
 * any human member. Publishing (`announcements#publish`) is the author's or an administrator's,
 * in an announcement room, for a finished message that isn't a system note or a delivered copy.
 * Bots never act through this UI.
 */
export function messagePermissions(
  message: MessageDTO,
  context: MessageContext,
): MessagePermissions {
  const human = context.viewerId !== null && context.viewerRole !== "bot";
  const own = human && message.creatorId === context.viewerId;
  const admin = human && context.viewerRole === "administrator";
  const note = message.systemNote;
  const locked = message.threadId !== null && context.threadStatus === "locked";
  const root = message.threadId === null;
  const canPost = human && postingRefusal(context.postingMode, context.viewerRole) === null;

  return {
    edit: canPost && own && !note && !locked,
    remove: (own || admin) && !note,
    pin: human,
    save: human,
    react: human,
    forward: human && !note,
    reply: canPost && !note && !locked,
    thread: human && !note && (message.thread !== null || (root && canPost)),
    markUnread: human && root,
    spinOff: canPost && !note,
    fizzy: canPost && !note,
    publish:
      (own || admin) &&
      !note &&
      !message.streaming &&
      context.announcement === true &&
      // A copy is never published again. Its source can be hidden from the viewer, so the
      // server's mark decides, not whether the source is shown.
      message.announcementCopy !== true &&
      message.announcementSource == null,
  };
}
