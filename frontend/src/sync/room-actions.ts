import { Clock, Effect, Predicate, Result } from "effect";
import { room } from "../api/endpoints.ts";
import * as api from "../api/room-endpoints.ts";
import type { CreateChannelWebhook } from "../gen/CreateChannelWebhook.ts";
import type { CreateRoom } from "../gen/CreateRoom.ts";
import type { RoomForm } from "../gen/RoomForm.ts";
import type { RoomKind } from "../gen/RoomKind.ts";
import type { RoomMutation } from "../gen/RoomMutation.ts";
import type { SubscribeGithubRepository } from "../gen/SubscribeGithubRepository.ts";
import type { UpdateChannelWebhook } from "../gen/UpdateChannelWebhook.ts";
import type { UpdateGithubSubscription } from "../gen/UpdateGithubSubscription.ts";
import type { UpdateRoom } from "../gen/UpdateRoom.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import { detailWithRowFacts } from "../store/room-facts.ts";
import { mutations, store } from "../store/store.ts";
import { changedSince, invalidateRoom, managementEpoch, roomRevision } from "./room-refresh.ts";
import { rowTicket, withRowTicket } from "./row-ticket.ts";

const landForm = (form: RoomForm): RoomForm => {
  mutations.mergeUsers(form.users);

  return form;
};

/**
 * A room the store learned about after a write began: the write's reply is older than the store, so
 * it doesn't land. The room is read again instead: its detail (with the newer sidebar row's facts),
 * or unavailable if the viewer lost it (say another admin removed them meanwhile).
 */
const refetchSuperseded = Effect.fn("rooms.refetchSuperseded")(function* (roomId: number) {
  const revision = invalidateRoom(roomId);
  const since = managementEpoch();
  const rowsSince = yield* rowTicket;
  const started = beginRoomRequest();
  const fetched = yield* Effect.result(room(roomId));

  if (roomRevision(roomId) !== revision) {
    return;
  }

  // A resync, snapshot or management change rewrote the room while this read was on its way, so
  // the read is older than the store and is dropped. Whatever rewrote it owns the refresh: a
  // resync's own read (which must keep its revision, so this doesn't invalidate), a sync event's
  // guarded refresh, or another write's landing; a room nobody has open reloads when opened.
  if (changedSince(roomId, since)) {
    return;
  }

  if (Result.isFailure(fetched)) {
    if (Predicate.isTagged(fetched.failure, "NotFound")) {
      mutations.setRoomUnavailable(roomId, started, rowsSince);
    }

    return;
  }

  const row = store.getState().sidebar.rows[roomId];

  mutations.setRoomDetail(
    row === undefined ? fetched.success : detailWithRowFacts(fetched.success, row),
    started,
  );
}, Effect.scoped);

/**
 * Lands a create/update reply, unless a management change to the room reached the store after the
 * write began (`since`, a `managementEpoch()`): then the reply could bring back what that change
 * took away, so the room is read again instead. Its sidebar row leaves alone a row the sync path
 * changed after `rowsSince` (the write's row ticket).
 */
const landMutation = Effect.fn("rooms.landMutation")(function* (
  result: RoomMutation,
  since: number,
  rowsSince: number,
) {
  if (changedSince(result.room.id, since)) {
    yield* refetchSuperseded(result.room.id);

    return result;
  }

  // The server confirmed this reply now. A read that started while the write was in flight is older.
  const started = beginRoomRequest();

  const landed =
    result.detail === null
      ? mutations.setRoomUnavailable(result.room.id, started, rowsSince)
      : mutations.setRoomDetail(result.detail, started);

  if (!landed) {
    return result;
  }

  const viewerId = store.getState().me?.user.id ?? store.getState().boot?.user.id ?? 0;

  mutations.landReplyRows(
    result.row === null
      ? [
          {
            seq: 0,
            topic: `user:${viewerId}`,
            type: "sidebar.row.removed",
            data: { roomId: result.room.id },
          },
        ]
      : [{ seq: 0, topic: `user:${viewerId}`, type: "sidebar.row.upserted", data: result.row }],
    yield* Clock.currentTimeMillis,
    rowsSince,
  );
  invalidateRoom(result.room.id);

  return result;
});

export const newForm = Effect.fn("rooms.newForm")(function* (type: RoomKind) {
  return landForm(yield* api.newRoom(type));
});

export const editForm = Effect.fn("rooms.editForm")(function* (roomId: number) {
  return landForm(yield* api.editRoom(roomId));
});

/** `body.clientRoomId` names the attempt: sending it again returns the room it already made. */
export const create = Effect.fn("rooms.create")(function* (body: CreateRoom) {
  const since = managementEpoch();

  return yield* withRowTicket((rowsSince) =>
    api.createRoom(body).pipe(Effect.flatMap((result) => landMutation(result, since, rowsSince))),
  );
});

export const update = Effect.fn("rooms.update")(function* (roomId: number, body: UpdateRoom) {
  const since = managementEpoch();

  return yield* withRowTicket((rowsSince) =>
    api
      .updateRoom(roomId, body)
      .pipe(Effect.flatMap((result) => landMutation(result, since, rowsSince))),
  );
});

/** The room is gone for the viewer: Home stops going back to it, and its row and detail go. */
const landGone = (roomId: number, rowsSince: number) => {
  const started = beginRoomRequest();

  mutations.clearLastRoom(roomId);

  if (mutations.setRoomUnavailable(roomId, started, rowsSince)) {
    invalidateRoom(roomId);
  }
};

export const remove = Effect.fn("rooms.remove")(function* (roomId: number) {
  const rowsSince = yield* rowTicket;
  const result = yield* api.removeRoom(roomId);

  landGone(result.roomId, rowsSince);

  return result;
}, Effect.scoped);

/**
 * Takes the viewer out of a room of any kind. The room stays for everyone else (a public channel
 * can be joined again from Browse channels); a group DM's last person deletes it.
 */
export const leave = Effect.fn("rooms.leave")(function* (roomId: number) {
  const rowsSince = yield* rowTicket;
  const result = yield* api.leaveRoom(roomId);

  landGone(result.roomId, rowsSince);

  return result;
}, Effect.scoped);

/** Leaving a group DM: the same as leaving any room. */
export const leaveDirect = leave;

export const githubSubscriptions = Effect.fn("rooms.githubSubscriptions")(function* (
  roomId: number,
) {
  return yield* api.githubSubscriptions(roomId);
});

export const subscribeRepository = Effect.fn("rooms.subscribeRepository")(function* (
  roomId: number,
  body: SubscribeGithubRepository,
) {
  return yield* api.subscribeRepository(roomId, body);
});

export const updateGithubSubscription = Effect.fn("rooms.updateGithubSubscription")(function* (
  roomId: number,
  subscriptionId: number,
  body: UpdateGithubSubscription,
) {
  return yield* api.updateGithubSubscription(roomId, subscriptionId, body);
});

export const unsubscribeRepository = Effect.fn("rooms.unsubscribeRepository")(function* (
  roomId: number,
  subscriptionId: number,
) {
  return yield* api.unsubscribeRepository(roomId, subscriptionId);
});

export const inboundEmail = Effect.fn("rooms.inboundEmail")(function* (roomId: number) {
  return yield* api.inboundEmail(roomId);
});

export const rotateInboundEmail = Effect.fn("rooms.rotateInboundEmail")(function* (roomId: number) {
  return yield* api.rotateInboundEmail(roomId);
});

export const channelWebhooks = Effect.fn("rooms.channelWebhooks")(function* (roomId: number) {
  return yield* api.channelWebhooks(roomId);
});

export const createChannelWebhook = Effect.fn("rooms.createChannelWebhook")(function* (
  roomId: number,
  body: CreateChannelWebhook,
) {
  return yield* api.createChannelWebhook(roomId, body);
});

export const updateChannelWebhook = Effect.fn("rooms.updateChannelWebhook")(function* (
  roomId: number,
  webhookId: number,
  body: UpdateChannelWebhook,
) {
  return yield* api.updateChannelWebhook(roomId, webhookId, body);
});

export const deleteChannelWebhook = Effect.fn("rooms.deleteChannelWebhook")(function* (
  roomId: number,
  webhookId: number,
) {
  return yield* api.deleteChannelWebhook(roomId, webhookId);
});

export const regenerateChannelWebhook = Effect.fn("rooms.regenerateChannelWebhook")(function* (
  roomId: number,
  webhookId: number,
) {
  return yield* api.regenerateChannelWebhook(roomId, webhookId);
});

export const testChannelWebhook = Effect.fn("rooms.testChannelWebhook")(function* (
  roomId: number,
  webhookId: number,
) {
  return yield* api.testChannelWebhook(roomId, webhookId);
});
