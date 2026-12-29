/**
 * The direct-message and quick-switcher actions as Effect programs: each calls its endpoint and
 * lands the reply in the store (users first, so every name and avatar resolves), so the
 * `sidebar.row.upserted` event that follows is a no-op.
 */
import { Clock, Effect } from "effect";
import * as api from "../api/direct-endpoints.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import type { RoomDetail, SidebarRow } from "../store/model.ts";
import { rowWithDetailFacts } from "../store/room-facts.ts";
import { mutations, store } from "../store/store.ts";
import { invalidateRoom } from "./room-refresh.ts";
import { withRowTicket } from "./row-ticket.ts";

/**
 * Upserts `row` through the same reducer the `sidebar.row.upserted` event uses, unless the sync
 * path changed the room's row after `since` (the request's row ticket).
 */
const upsertRow = Effect.fn("directs.upsertRow")(function* (row: SidebarRow, since: number) {
  // A local event: `seq` only matters to the sync cursor, which never sees this one.
  mutations.landReplyRows(
    [{ seq: 0, topic: viewerTopic(), type: "sidebar.row.upserted", data: row }],
    yield* Clock.currentTimeMillis,
    since,
  );
});

/**
 * Takes the room's row out of the sidebar through the `sidebar.row.removed` reducer, unless the
 * sync path changed it after `since`. The room itself stays readable: closing isn't leaving.
 */
const removeRow = Effect.fn("directs.removeRow")(function* (roomId: number, since: number) {
  mutations.landReplyRows(
    [{ seq: 0, topic: viewerTopic(), type: "sidebar.row.removed", data: { roomId } }],
    yield* Clock.currentTimeMillis,
    since,
  );
});

function viewerTopic(): string {
  const viewerId = store.getState().me?.user.id ?? store.getState().boot?.user.id ?? 0;

  return `user:${viewerId}`;
}

/** A renamed or grown DM's header data, mirrored onto its sidebar row (label and avatars). */
const landDetail = Effect.fn("directs.landDetail")(function* (detail: RoomDetail, since: number) {
  const started = beginRoomRequest();

  if (!mutations.setRoomDetail(detail, started)) {
    return detail;
  }

  const row = store.getState().sidebar.rows[detail.room.id];

  if (row !== undefined) {
    yield* upsertRow(rowWithDetailFacts(row, detail), since);
  }

  invalidateRoom(detail.room.id);

  return detail;
});

/** Everyone the viewer can message (starred first), with their profiles in the store. */
export const candidates = Effect.fn("directs.candidates")(function* () {
  const list = yield* api.directCandidates();

  mutations.mergeUsers(list.users);

  return list.candidates;
});

/** Opens (or finds) the DM with exactly these people; its sidebar row lands at once. */
export const create = Effect.fn("directs.create")(function* (userIds: readonly number[]) {
  return yield* withRowTicket((since) =>
    Effect.gen(function* () {
      const row = yield* api.createDirect(userIds);

      yield* upsertRow(row, since);

      return row;
    }),
  );
});

/** Adds people to a group-capable DM; the header and the sidebar row update at once. */
export const addMembers = Effect.fn("directs.addMembers")(function* (
  roomId: number,
  userIds: readonly number[],
) {
  return yield* withRowTicket((since) =>
    api
      .addDirectMembers(roomId, userIds)
      .pipe(Effect.flatMap((detail) => landDetail(detail, since))),
  );
});

/** Brings one of the viewer's agents into a 1:1 between two people. */
export const addAgent = Effect.fn("directs.addAgent")(function* (roomId: number, agentId: number) {
  return yield* withRowTicket((since) =>
    api.addDirectAgent(roomId, agentId).pipe(Effect.flatMap((detail) => landDetail(detail, since))),
  );
});

/** Takes an agent out of a 1:1 between two people. */
export const removeAgent = Effect.fn("directs.removeAgent")(function* (
  roomId: number,
  agentId: number,
) {
  return yield* withRowTicket((since) =>
    api
      .removeDirectAgent(roomId, agentId)
      .pipe(Effect.flatMap((detail) => landDetail(detail, since))),
  );
});

/** Names a group DM (blank or `null` goes back to the members' names). */
export const rename = Effect.fn("directs.rename")(function* (roomId: number, name: string | null) {
  const trimmed = name?.trim() ?? "";

  return yield* withRowTicket((since) =>
    api
      .renameDirect(roomId, trimmed === "" ? null : trimmed)
      .pipe(Effect.flatMap((detail) => landDetail(detail, since))),
  );
});

/**
 * Closes a DM: its row leaves the sidebar at once (a read made meanwhile doesn't keep it; a newer
 * upsert or reopening message does), Home stops going back to it, and the next message brings it
 * back. Returns whether the row is closed when the reply lands (`false` when a newer message or
 * reopen kept it open).
 */
export const close = Effect.fn("directs.close")(function* (roomId: number) {
  return yield* withRowTicket((since) =>
    api.closeDirect(roomId).pipe(
      Effect.flatMap(() => removeRow(roomId, since)),
      Effect.map(() => {
        const closed = store.getState().sidebar.rows[roomId] === undefined;

        if (closed) {
          mutations.clearLastRoom(roomId);
        }

        return closed;
      }),
    ),
  );
});

/** Puts a closed DM back in the sidebar; its row lands at once. */
export const reopen = Effect.fn("directs.reopen")(function* (roomId: number) {
  return yield* withRowTicket((since) =>
    Effect.gen(function* () {
      const row = yield* api.reopenDirect(roomId);

      yield* upsertRow(row, since);

      return row;
    }),
  );
});

/** The quick switcher's catalogue: rooms, people and recent threads, profiles in the store. */
export const switcherData = Effect.fn("directs.switcherData")(function* () {
  const data = yield* api.switcher();

  mutations.mergeUsers(data.users);

  return data;
});
