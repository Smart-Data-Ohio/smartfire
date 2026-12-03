import { expect, it } from "vitest";
import type { AgentApproval } from "../../src/gen/AgentApproval.ts";
import type { SwarmBoard } from "../../src/gen/SwarmBoard.ts";
import type { SwarmWork } from "../../src/gen/SwarmWork.ts";
import { collect, expectStatus, get, harness, send } from "../s2/testing.ts";
import { AGENT_IDS } from "../s4/agents.ts";
import { BOARD_POST_IDS, BOARD_ROOM_ID } from "./seed.ts";

it("enables, enrolls, opts in, reviews, reopens and fences a retry against the next claim", async () => {
  const { server } = harness();
  const board = `/api/v1/rooms/${BOARD_ROOM_ID}/swarm`;
  const worker = `${board}/agents/${AGENT_IDS.ember}`;
  const taskId = BOARD_POST_IDS.retryBug;
  const work = `/api/v1/work/${taskId}/swarm`;
  const agent = { agentId: AGENT_IDS.ember, taskId };
  const events = collect(server, [`room:${BOARD_ROOM_ID}`]);

  expect(await get<SwarmBoard>(server, board)).toMatchObject({
    enabled: false,
    canManage: true,
    enrolledAgents: [],
    tasks: [],
  });
  expect((await send(server, "POST", worker)).status).toBe(409);
  expect((await send(server, "POST", work, {})).status).toBe(409);
  expect(
    (await expectStatus<SwarmBoard>(server, "PUT", board, { enabled: true }, 200)).enabled,
  ).toBe(true);
  expect(
    (await expectStatus<SwarmBoard>(server, "POST", worker, null, 200)).enrolledAgents,
  ).toEqual([{ id: AGENT_IDS.ember, name: "Ember" }]);
  expect(await get<SwarmWork>(server, work)).toEqual({
    enabled: true,
    canManage: true,
    task: null,
    reports: [],
  });
  const created = await expectStatus<SwarmWork>(server, "POST", work, { stakes: "high" }, 201);

  expect(created.task).toMatchObject({
    phase: "open",
    attempt: 1,
    started: false,
    holdReason: null,
  });
  expect((await send(server, "POST", `${work}/reopen`, {})).status).toBe(422);
  expect((await send(server, "POST", "/__mock/swarm-claim", agent)).status).toBe(200);
  expect(
    (await send(server, "POST", "/__mock/swarm-report", { ...agent, body: "Ready to review." }))
      .status,
  ).toBe(200);

  const reviewing = await get<SwarmWork>(server, work);
  const approvalId = reviewing.task?.approvalId;

  expect(reviewing.task?.phase).toBe("review");
  expect(reviewing.reports[0]).toMatchObject({
    attempt: 1,
    kind: "done",
    body: "Ready to review.",
  });
  expect(approvalId).toEqual(expect.any(Number));

  const reopened = await expectStatus<SwarmWork>(
    server,
    "POST",
    `${work}/reopen`,
    { expectedAttempt: 1 },
    200,
  );

  expect(reopened.task).toMatchObject({
    attempt: 2,
    phase: "open",
    approvalId: null,
    started: false,
  });
  expect((await send(server, "POST", "/__mock/swarm-claim", agent)).status).toBe(200);
  const claimed = await get<SwarmWork>(server, work);

  expect(claimed.task?.lease?.agentId).toBe(AGENT_IDS.ember);
  expect((await send(server, "POST", `${work}/reopen`, { expectedAttempt: 1 })).status).toBe(409);
  expect(await get<SwarmWork>(server, work)).toEqual(claimed);
  expect(
    (await send(server, "POST", "/__mock/swarm-report", { ...agent, body: "Attempt two." })).status,
  ).toBe(200);

  const secondReview = await get<SwarmWork>(server, work);

  const decided = await expectStatus<AgentApproval>(
    server,
    "PATCH",
    `/api/v1/agent_approvals/${secondReview.task?.approvalId}`,
    { decision: "approved" },
    200,
  );

  expect(decided.status).toBe("approved");
  expect((await get<SwarmWork>(server, work)).task?.phase).toBe("closed");
  expect(
    (await expectStatus<SwarmBoard>(server, "DELETE", worker, null, 200)).enrolledAgents,
  ).toEqual([]);
  expect(events.some((event) => event.type === "board.automations.changed")).toBe(true);
});

it("does not offer management actions on closed or locked posts", async () => {
  const { server } = harness();

  for (const id of [BOARD_POST_IDS.pricingPage, BOARD_POST_IDS.iconRefresh]) {
    expect((await get<SwarmWork>(server, `/api/v1/work/${id}/swarm`)).canManage).toBe(false);
  }
});
