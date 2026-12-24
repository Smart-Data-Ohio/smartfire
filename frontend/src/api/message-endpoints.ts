/**
 * The S2 message actions: edit, delete, reactions and boosts, pins, saves, forwards, and the
 * direct-upload start. Each types the reply as its generated DTO (see endpoints.ts).
 */
import { Effect } from "effect";
import type { CreateForwards } from "../gen/CreateForwards.ts";
import type { CreateUpload } from "../gen/CreateUpload.ts";
import type { DirectUpload } from "../gen/DirectUpload.ts";
import type { ForwardDestinationList } from "../gen/ForwardDestinationList.ts";
import type { ForwardResult } from "../gen/ForwardResult.ts";
import type { MessageDTO } from "../gen/MessageDTO.ts";
import type { MessageReactions } from "../gen/MessageReactions.ts";
import type { MessageRead } from "../gen/MessageRead.ts";
import type { MessageSource } from "../gen/MessageSource.ts";
import type { PinList } from "../gen/PinList.ts";
import type { PinState } from "../gen/PinState.ts";
import type { SavedItem } from "../gen/SavedItem.ts";
import type { UpdateMessage } from "../gen/UpdateMessage.ts";
import { call, get, noContent, wire } from "./call.ts";

/**
 * `GET /messages/:id`: one message the viewer can reach, with its conversation (a forward's
 * origin). `NotFound` means it's out of reach: show "Forwarded" only.
 */
export const readMessage = Effect.fn("api.readMessage")(function* (messageId: number) {
  return yield* call(get(`/messages/${messageId}`), wire<MessageRead>());
});

/** `PATCH /messages/:id`: the creator's edit; answers the updated message. */
export const updateMessage = Effect.fn("api.updateMessage")(function* (
  messageId: number,
  body: UpdateMessage,
) {
  return yield* call({ method: "PATCH", path: `/messages/${messageId}`, body }, wire<MessageDTO>());
});

/** `GET /messages/:id/source`: the Markdown the edit box starts from. */
export const messageSource = Effect.fn("api.messageSource")(function* (messageId: number) {
  return yield* call(get(`/messages/${messageId}/source`), wire<MessageSource>());
});

/** `DELETE /messages/:id` (204); the `message.removed` event follows. */
export const deleteMessage = Effect.fn("api.deleteMessage")(function* (messageId: number) {
  return yield* call({ method: "DELETE", path: `/messages/${messageId}` }, noContent);
});

/** `POST /messages/:id/boosts`: a reaction toggles the viewer's; other text boosts. */
export const react = Effect.fn("api.react")(function* (messageId: number, content: string) {
  return yield* call(
    { method: "POST", path: `/messages/${messageId}/boosts`, body: { content } },
    wire<MessageReactions>(),
  );
});

/** `DELETE /messages/:id/boosts/:boostId`: the booster takes a boost back. */
export const deleteBoost = Effect.fn("api.deleteBoost")(function* (
  messageId: number,
  boostId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/messages/${messageId}/boosts/${boostId}` },
    wire<MessageReactions>(),
  );
});

/** `POST` (pin) or `DELETE` (unpin) `/messages/:id/pin`. */
export const setPinned = Effect.fn("api.setPinned")(function* (messageId: number, pinned: boolean) {
  return yield* call(
    { method: pinned ? "POST" : "DELETE", path: `/messages/${messageId}/pin` },
    wire<PinState>(),
  );
});

/** `GET /rooms/:id/pins`: newest first, with the messages and their authors. */
export const pins = Effect.fn("api.pins")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}/pins`), wire<PinList>());
});

/** `POST /saved`: save a message for later, optionally with a reminder. */
export const saveMessage = Effect.fn("api.saveMessage")(function* (
  messageId: number,
  remindAt: string | null,
) {
  return yield* call(
    { method: "POST", path: "/saved", body: { messageId, remindAt } },
    wire<SavedItem>(),
  );
});

/** `DELETE /saved/:id` (204). */
export const unsave = Effect.fn("api.unsave")(function* (savedItemId: number) {
  return yield* call({ method: "DELETE", path: `/saved/${savedItemId}` }, noContent);
});

/** What the forward picker asks for beyond its first answer. */
export interface ForwardSearch {
  /** Only rooms and threads whose name contains it (a matching room keeps all its threads). */
  readonly query?: string;
  /** Only this room, with its threads after `before`. */
  readonly roomId?: number;
  readonly before?: string;
}

/** `GET /forward_destinations`: rooms (and their open threads) the viewer may forward to. */
export const forwardDestinations = Effect.fn("api.forwardDestinations")(function* ({
  query = "",
  roomId,
  before,
}: ForwardSearch) {
  const search: Record<string, string> = {};

  if (query !== "") search.query = query;

  if (roomId !== undefined) search.roomId = `${roomId}`;

  if (before !== undefined) search.before = before;

  return yield* call(get("/forward_destinations", search), wire<ForwardDestinationList>());
});

/** `POST /messages/:id/forwards`: one copy per destination, in order. */
export const forward = Effect.fn("api.forward")(function* (
  messageId: number,
  body: CreateForwards,
) {
  return yield* call(
    {
      method: "POST",
      path: `/messages/${messageId}/forwards`,
      body,
    },
    wire<ForwardResult>(),
  );
});

/** `POST /uploads`: starts a direct upload; `PUT` the bytes to `uploadUrl` next. */
export const createUpload = Effect.fn("api.createUpload")(function* (body: CreateUpload) {
  return yield* call(
    {
      method: "POST",
      path: "/uploads",
      body,
    },
    wire<DirectUpload>(),
  );
});
