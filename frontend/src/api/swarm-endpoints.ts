import { Effect } from "effect";
import type { CreateSwarmTask } from "../gen/CreateSwarmTask.ts";
import type { ReopenSwarmTask } from "../gen/ReopenSwarmTask.ts";
import type { ReplaceSwarmDependencies } from "../gen/ReplaceSwarmDependencies.ts";
import type { SwarmBoard } from "../gen/SwarmBoard.ts";
import type { SwarmBudgetInput } from "../gen/SwarmBudgetInput.ts";
import type { SwarmWork } from "../gen/SwarmWork.ts";
import { call, get, wire } from "./call.ts";

const boardWire = wire<SwarmBoard>();

const workWire = wire<SwarmWork>();

export const board = Effect.fn("api.swarm.board")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}/swarm`), boardWire);
});

export const enable = Effect.fn("api.swarm.enable")(function* (roomId: number, enabled: boolean) {
  return yield* call(
    { method: "PUT", path: `/rooms/${roomId}/swarm`, body: { enabled } },
    boardWire,
  );
});

export const enroll = Effect.fn("api.swarm.enroll")(function* (
  roomId: number,
  agentId: number,
  enrolled: boolean,
) {
  return yield* call(
    { method: enrolled ? "POST" : "DELETE", path: `/rooms/${roomId}/swarm/agents/${agentId}` },
    boardWire,
  );
});

export const work = Effect.fn("api.swarm.work")(function* (taskId: number) {
  return yield* call(get(`/work/${taskId}/swarm`), workWire);
});

export const create = Effect.fn("api.swarm.create")(function* (
  taskId: number,
  body: CreateSwarmTask,
) {
  return yield* call({ method: "POST", path: `/work/${taskId}/swarm`, body }, workWire);
});

export const reopen = Effect.fn("api.swarm.reopen")(function* (
  taskId: number,
  body: ReopenSwarmTask,
) {
  return yield* call({ method: "POST", path: `/work/${taskId}/swarm/reopen`, body }, workWire);
});

export const replaceDependencies = Effect.fn("api.swarm.replaceDependencies")(function* (
  taskId: number,
  body: ReplaceSwarmDependencies,
) {
  return yield* call({ method: "PUT", path: `/work/${taskId}/dependencies`, body }, workWire);
});

export const updateBudget = Effect.fn("api.swarm.updateBudget")(function* (
  taskId: number,
  budget: SwarmBudgetInput,
) {
  return yield* call(
    { method: "PATCH", path: `/work/${taskId}/swarm`, body: { budget } },
    workWire,
  );
});

export const clearHold = Effect.fn("api.swarm.clearHold")(function* (taskId: number) {
  return yield* call({ method: "POST", path: `/work/${taskId}/swarm/clear_hold` }, workWire);
});
