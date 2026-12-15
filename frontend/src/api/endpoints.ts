/**
 * One function per `/api/v1` endpoint. Each returns the reply typed as its generated DTO (what the
 * store keeps); `src/gen` is the contract, so the body isn't checked field by field.
 */
import { Effect } from "effect";
import type { ChannelDirectory } from "../gen/ChannelDirectory.ts";
import type { CreateMessage } from "../gen/CreateMessage.ts";
import type { Me } from "../gen/Me.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { MessagePage } from "../gen/MessagePage.ts";
import type { OpenRoomPreview } from "../gen/OpenRoomPreview.ts";
import type { PresenceList } from "../gen/PresenceList.ts";
import type { ReadState } from "../gen/ReadState.ts";
import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { RoomJoin } from "../gen/RoomJoin.ts";
import type { RoomsRead } from "../gen/RoomsRead.ts";
import type { Sidebar } from "../gen/Sidebar.ts";
import type { UserList } from "../gen/UserList.ts";
import type { Boot } from "../store/model.ts";
import { isMessage, withReadableMessageCards } from "../sync/payloads.ts";
import { call, get, guarded, wire } from "./call.ts";
import type { ResponseDecoder } from "./client.ts";

/** `GET /boot`'s reply: the boot JSON plus a fresh CSRF token, without a reload. */
type BootReply = Boot & { readonly csrfToken: string };

/** Which page of a room's timeline: older than, newer than, or centred on a message; `null` is the newest page. */
export type PageCursor =
  | { readonly before: number }
  | { readonly after: number }
  | { readonly around: number }
  | null;

/** `GET /boot` (sign-in required): the boot JSON plus a fresh CSRF token. */
export const boot = Effect.fn("api.boot")(function* () {
  return yield* call(get("/boot"), wire<BootReply>());
});

/** `GET /me`: the signed-in person and their settings. */
export const me = Effect.fn("api.me")(function* () {
  return yield* call(get("/me"), wire<Me>());
});

/** `GET /sidebar`: every room row, categories, and the people the rows name. */
export const sidebar = Effect.fn("api.sidebar")(function* () {
  return yield* call(get("/sidebar"), wire<Sidebar>());
});

/** `GET /rooms/:id`: the room's header data and unread divider. */
export const room = Effect.fn("api.room")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}`), wire<RoomDetail>());
});

/** `GET /rooms/:id/preview`: an open room the viewer may join. No messages. */
export const openRoomPreview = Effect.fn("api.openRoomPreview")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}/preview`), wire<OpenRoomPreview>());
});

/** `POST /rooms/:id/join`: membership in an open room. `row` is null when it stays out of the sidebar. */
export const joinOpenRoom = Effect.fn("api.joinOpenRoom")(function* (roomId: number) {
  return yield* call({ method: "POST", path: `/rooms/${roomId}/join` }, wire<RoomJoin>());
});

export interface ChannelFilter {
  readonly joinableOnly: boolean;
  readonly limit: number;
}

/** `GET /rooms/browse`: a page of the open rooms, filtered by `query` when it isn't blank. */
export const browseChannels = Effect.fn("api.browseChannels")(function* (
  query: string,
  cursor: string | null,
  filter: ChannelFilter,
) {
  const params: Record<string, string> = {};

  if (query !== "") {
    params.q = query;
  }

  if (filter.joinableOnly) {
    params.joinable = "1";
  }

  params.limit = String(filter.limit);

  if (cursor !== null) {
    params.cursor = cursor;
  }

  return yield* call(get("/rooms/browse", params), wire<ChannelDirectory>());
});

export function cursorQuery(cursor: PageCursor): Readonly<Record<string, string>> | undefined {
  if (cursor === null) {
    return undefined;
  }

  if ("before" in cursor) {
    return { before: String(cursor.before) };
  }

  if ("after" in cursor) {
    return { after: String(cursor.after) };
  }

  return { around: String(cursor.around) };
}

/** `GET /rooms/:id/messages`: 40 root messages, oldest first. */
export const messages = Effect.fn("api.messages")(function* (roomId: number, cursor: PageCursor) {
  return yield* call(get(`/rooms/${roomId}/messages`, cursorQuery(cursor)), wire<MessagePage>());
});

const isMessageReply = guarded(isMessage, "message reply");

/**
 * A send's reply, checked whole: the outbox settles its pending row by this message's
 * `clientMessageId`, so a body that isn't a message (`{}`, an error object under a 200) fails
 * the send rather than leaving it sending. Its unreadable cards are dropped, as a sync event's are.
 */
export const sentMessage: ResponseDecoder<MessageDTO> = (json) =>
  Effect.map(isMessageReply(json), withReadableMessageCards);

/** `POST /rooms/:id/messages`: idempotent on `clientMessageId`. */
export const createMessage = Effect.fn("api.createMessage")(function* (
  roomId: number,
  body: CreateMessage,
) {
  return yield* call({ method: "POST", path: `/rooms/${roomId}/messages`, body }, sentMessage);
});

/** `POST /rooms/:id/read`: the room is read up to its newest message. */
export const markRead = Effect.fn("api.markRead")(function* (roomId: number) {
  return yield* call({ method: "POST", path: `/rooms/${roomId}/read` }, wire<ReadState>());
});

/** `POST /rooms/read`: explicitly mark rooms read (root, threads, and message inbox items). */
export const markRoomsRead = Effect.fn("api.markRoomsRead")(function* (roomIds: readonly number[]) {
  return yield* call({ method: "POST", path: "/rooms/read", body: { roomIds } }, wire<RoomsRead>());
});

/** `DELETE /rooms/:id/read`: unread from `messageId` on. */
export const markUnread = Effect.fn("api.markUnread")(function* (
  roomId: number,
  messageId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/rooms/${roomId}/read`, body: { messageId } },
    wire<ReadState>(),
  );
});

/** `GET /users?ids=`: the named people. */
export const users = Effect.fn("api.users")(function* (ids: readonly number[]) {
  return yield* call(get("/users", { ids: ids.join(",") }), wire<UserList>());
});

/** `GET /presence?ids=`: the named people's presence and status lines. */
export const presence = Effect.fn("api.presence")(function* (ids: readonly number[]) {
  return yield* call(get("/presence", { ids: ids.join(",") }), wire<PresenceList>());
});
