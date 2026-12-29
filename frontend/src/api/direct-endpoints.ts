/** The S2 direct-message endpoints and the quick switcher's data. */
import { Effect } from "effect";
import type { DirectCandidateList } from "../gen/DirectCandidateList.ts";
import type { RoomDetail } from "../gen/RoomDetail.ts";
import type { SidebarRow } from "../gen/SidebarRow.ts";
import type { Switcher } from "../gen/Switcher.ts";
import { call, get, noContent, wire } from "./call.ts";

/** `GET /directs/candidates`: everyone the viewer can message. */
export const directCandidates = Effect.fn("api.directCandidates")(function* () {
  return yield* call(get("/directs/candidates"), wire<DirectCandidateList>());
});

/** `POST /directs`: opens (or finds) the DM with exactly these people. */
export const createDirect = Effect.fn("api.createDirect")(function* (userIds: readonly number[]) {
  return yield* call(
    { method: "POST", path: "/directs", body: { userIds: [...userIds] } },
    wire<SidebarRow>(),
  );
});

/** `POST /directs/:id/members`: adds people to a DM (it becomes a group DM). */
export const addDirectMembers = Effect.fn("api.addDirectMembers")(function* (
  roomId: number,
  userIds: readonly number[],
) {
  return yield* call(
    { method: "POST", path: `/directs/${roomId}/members`, body: { userIds: [...userIds] } },
    wire<RoomDetail>(),
  );
});

/** `PATCH /directs/:id`: names a group DM; `null` goes back to the member list. */
export const renameDirect = Effect.fn("api.renameDirect")(function* (
  roomId: number,
  name: string | null,
) {
  return yield* call(
    { method: "PATCH", path: `/directs/${roomId}`, body: { name } },
    wire<RoomDetail>(),
  );
});

/** `POST /rooms/:id/dm_agents`: brings one of your agents into a 1:1 between two people. */
export const addDirectAgent = Effect.fn("api.addDirectAgent")(function* (
  roomId: number,
  agentId: number,
) {
  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/dm_agents`, body: { agentId } },
    wire<RoomDetail>(),
  );
});

/** `DELETE /rooms/:id/dm_agents/:agentId`: takes an agent out of a 1:1. */
export const removeDirectAgent = Effect.fn("api.removeDirectAgent")(function* (
  roomId: number,
  agentId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/rooms/${roomId}/dm_agents/${agentId}` },
    wire<RoomDetail>(),
  );
});

/**
 * `POST /directs/:id/close`: takes a DM out of the viewer's sidebar (and marks it read). They stay
 * in it: a new message brings it back. Your note-to-self can't be closed (a 422).
 */
export const closeDirect = Effect.fn("api.closeDirect")(function* (roomId: number) {
  return yield* call({ method: "POST", path: `/directs/${roomId}/close` }, noContent);
});

/** `DELETE /directs/:id/close`: puts a closed DM back in the viewer's sidebar; answers its row. */
export const reopenDirect = Effect.fn("api.reopenDirect")(function* (roomId: number) {
  return yield* call({ method: "DELETE", path: `/directs/${roomId}/close` }, wire<SidebarRow>());
});

/** `GET /switcher`: rooms, people and recent threads; the client ranks. */
export const switcher = Effect.fn("api.switcher")(function* () {
  return yield* call(get("/switcher"), wire<Switcher>());
});
