/** Channel doc reads, optimistic-locking writes, history paging, and room-topic hold. */
import { Effect } from "effect";
import * as api from "../api/room-doc-endpoints.ts";
import type { RoomDoc } from "../gen/RoomDoc.ts";
import type { RoomDocUpdated } from "../gen/RoomDocUpdated.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import { Topics } from "./topics.ts";

export type SaveRoomDocOutcome =
  | { readonly kind: "saved"; readonly doc: RoomDoc }
  | { readonly kind: "conflict"; readonly doc: RoomDoc; readonly message: string };

export const read = api.readRoomDoc;

/** Saves the room doc, turning HTTP 409 `DocConflict` into a typed conflict result carrying the latest doc. */
export const update = (roomId: number, body: string, baseVersion: number) =>
  api.updateRoomDoc(roomId, { body, baseVersion }).pipe(
    Effect.map((doc): SaveRoomDocOutcome => ({ kind: "saved", doc })),
    Effect.catchTag("DocConflict", (error) =>
      Effect.succeed<SaveRoomDocOutcome>({
        kind: "conflict",
        doc: error.doc,
        message: error.message,
      }),
    ),
  );

export const versions = (
  roomId: number,
  options?: { readonly beforeVersion?: number | null; readonly limit?: number },
) => api.roomDocVersions(roomId, options);

/** Extracts any `room_doc.updated` payloads for `roomId` from an applied sync batch. */
export function roomDocUpdatesFor(
  events: readonly SyncEvent[],
  roomId: number,
): readonly RoomDocUpdated[] {
  const matched: RoomDocUpdated[] = [];

  for (const event of events) {
    if (event.type === "room_doc.updated" && event.data.roomId === roomId) {
      matched.push(event.data);
    }
  }

  return matched;
}

export function resyncsRoomDoc(topics: readonly string[], roomId: number): boolean {
  return topics.includes(`room:${roomId}`);
}

export const holdRoom = (roomId: number) =>
  Topics.use((topics) => topics.acquire(`room:${roomId}`));

export const releaseRoom = (roomId: number) =>
  Topics.use((topics) => topics.release(`room:${roomId}`));
