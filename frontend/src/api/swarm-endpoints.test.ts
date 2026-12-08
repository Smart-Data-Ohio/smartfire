import { expect, it } from "@effect/vitest";
import { Effect } from "effect";
import type { SwarmWork } from "../gen/SwarmWork.ts";
import { reopen } from "./swarm-endpoints.ts";
import { FakeApi } from "./testing.ts";

it.effect("sends the displayed attempt and decodes managed work with a hold reason", () =>
  Effect.gen(function* () {
    const fake = yield* FakeApi;

    const result: SwarmWork = {
      enabled: true,
      canManage: true,
      task: {
        taskId: 14,
        phase: "open",
        attempt: 2,
        stakes: "high",
        deadlineMs: 1_800_000_000_000,
        lease: null,
        approvalId: null,
        holdReason: "agent_reported_blocker",
        started: true,
        name: "Retry bug",
        parentTaskId: null,
        childTaskIds: [],
        blockedBy: [],
        blocks: [],
        unresolvedBlockerCount: 0,
        budget: null,
        bureaucracy: { talkCount: 0, outputCount: 0, talkLimit: 6, held: false },
      },
      reports: [],
    };

    yield* fake.reply("POST /work/14/swarm/reopen", result);
    expect(yield* reopen(14, { expectedAttempt: 1 })).toEqual(result);
    expect(yield* fake.requests).toEqual([
      { method: "POST", path: "/work/14/swarm/reopen", body: { expectedAttempt: 1 } },
    ]);
  }).pipe(Effect.provide(FakeApi.layerClient)),
);
