/**
 * Shared versioned channel doc endpoints: read, optimistic-locking update, and history paging.
 * Each types the reply as its generated DTO (see endpoints.ts).
 */
import { Effect } from "effect";
import type { RoomDoc } from "../gen/RoomDoc.ts";
import type { RoomDocVersionList } from "../gen/RoomDocVersionList.ts";
import type { UpdateRoomDoc } from "../gen/UpdateRoomDoc.ts";
import { call, get, wire } from "./call.ts";

/** `GET /rooms/:id/doc` */
export const readRoomDoc = Effect.fn("api.readRoomDoc")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}/doc`), wire<RoomDoc>());
});

/** `PUT /rooms/:id/doc` */
export const updateRoomDoc = Effect.fn("api.updateRoomDoc")(function* (
  roomId: number,
  body: UpdateRoomDoc,
) {
  return yield* call({ method: "PUT", path: `/rooms/${roomId}/doc`, body }, wire<RoomDoc>());
});

/** `GET /rooms/:id/doc/versions?beforeVersion=&limit=` */
export const roomDocVersions = Effect.fn("api.roomDocVersions")(function* (
  roomId: number,
  options?: { readonly beforeVersion?: number | null; readonly limit?: number },
) {
  const params: Record<string, string> = {};

  if (options?.beforeVersion !== undefined && options.beforeVersion !== null) {
    params.beforeVersion = String(options.beforeVersion);
  }

  if (options?.limit !== undefined) {
    params.limit = String(options.limit);
  }

  return yield* call(get(`/rooms/${roomId}/doc/versions`, params), wire<RoomDocVersionList>());
});
