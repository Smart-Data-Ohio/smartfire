import { Effect, Schema } from "effect";
import type { CreateSwarmTask } from "../gen/CreateSwarmTask.ts";
import type { ReopenSwarmTask } from "../gen/ReopenSwarmTask.ts";
import type { SwarmBoard } from "../gen/SwarmBoard.ts";
import type { SwarmWork } from "../gen/SwarmWork.ts";
import { call, get } from "./call.ts";
import type { Assert, Pinned } from "./schema/pin.ts";
import { wire } from "./wire.ts";

const agent = Schema.Struct({ id: Schema.Int, name: Schema.String });

const lease = Schema.Struct({
  agentId: Schema.Int,
  agentName: Schema.String,
  untilMs: Schema.Int,
});

const task = Schema.Struct({
  taskId: Schema.Int,
  phase: Schema.Literals(["open", "verifying", "review", "closed", "expired"]),
  attempt: Schema.Int,
  stakes: Schema.Literals(["low", "normal", "high"]),
  deadlineMs: Schema.Int,
  lease: Schema.NullOr(lease),
  approvalId: Schema.NullOr(Schema.Int),
  holdReason: Schema.NullOr(Schema.String),
  started: Schema.Boolean,
});

const evidence = Schema.Struct({
  obstacle: Schema.String,
  attempted: Schema.String,
  alternatives: Schema.String,
});

const report = Schema.Struct({
  id: Schema.Int,
  attempt: Schema.Int,
  kind: Schema.Literals(["done", "partial", "infeasible", "failed", "blocked"]),
  body: Schema.NullOr(Schema.String),
  evidence: Schema.NullOr(evidence),
  submittedMs: Schema.Int,
});

const boardSchema = Schema.Struct({
  enabled: Schema.Boolean,
  canManage: Schema.Boolean,
  enrolledAgents: Schema.Array(agent),
  eligibleAgents: Schema.Array(agent),
  tasks: Schema.Array(task),
});

const workSchema = Schema.Struct({
  enabled: Schema.Boolean,
  canManage: Schema.Boolean,
  task: Schema.NullOr(task),
  reports: Schema.Array(report),
});

export type SwarmBoardPin = Assert<Pinned<typeof boardSchema, SwarmBoard>>;

export type SwarmWorkPin = Assert<Pinned<typeof workSchema, SwarmWork>>;

const boardWire = wire<SwarmBoard>(boardSchema);

const workWire = wire<SwarmWork>(workSchema);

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
