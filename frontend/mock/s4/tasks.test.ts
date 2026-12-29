import { describe, expect, it } from "vitest";
import type { MessagePage } from "../../src/gen/MessagePage.ts";
import type { TaskActionResult } from "../../src/gen/TaskActionResult.ts";
import type { TaskList } from "../../src/gen/TaskList.ts";
import type { TaskOrder } from "../../src/gen/TaskOrder.ts";
import type { TaskUnread } from "../../src/gen/TaskUnread.ts";
import type { Json } from "../json.ts";
import { errorOf, get, harness, send } from "../s2/testing.ts";
import type { MockServer } from "../server.ts";
import { TASK_IDS } from "./tasks.ts";

function act(server: MockServer, id: number, key: string, body: Json) {
  return server.handle({
    method: "POST",
    path: `/api/v1/tasks/${id}/actions`,
    body,
    headers: { "X-CSRF-Token": server.csrfToken(), "Idempotency-Key": key },
  });
}

describe("the mock's tasks", () => {
  it("lists what's open with the approvals to decide", async () => {
    const { server } = harness();
    const list = await get<TaskList>(server, "/api/v1/tasks");

    expect(list.items.map((item) => item.id)).toEqual([
      TASK_IDS.limit,
      TASK_IDS.upgrades,
      TASK_IDS.oncall,
    ]);
    expect(list.approvals.every((approval) => approval.status === "pending")).toBe(true);
    expect(list.counts).toEqual({ open: 3, archived: 2, pendingApprovals: list.approvals.length });

    const userIds = new Set(list.users.map((user) => user.id));

    expect(list.items.every((item) => userIds.has(item.agentUserId))).toBe(true);
  });

  it("posts an answer once per key and refuses the key for anything else", async () => {
    const { server } = harness();
    const answer = { action: "answer", version: 1, optionIds: ["option-1"], body: "Ship them." };
    const first = await act(server, TASK_IDS.upgrades, "one", answer);
    const again = await act(server, TASK_IDS.upgrades, "one", answer);

    // SAFETY: the mock builds the body from the generated type.
    const { item, message } = first.json as TaskActionResult;

    expect(first.status).toBe(200);
    expect(again.json).toEqual(first.json);
    expect(item).toMatchObject({ state: "closed", closureReason: "answered", version: 2 });

    const page = await get<MessagePage>(server, `/api/v1/rooms/${message?.roomId ?? 0}/messages`);

    expect(
      page.messages.filter((each) => each.markdownSource?.includes("Ship them.")),
    ).toHaveLength(1);

    const other = await act(server, TASK_IDS.limit, "one", { action: "done", version: 1 });

    expect(errorOf(other.json).tag).toBe("Conflict");
  });

  it("refuses a stale version, a lost conversation and a request without a key", async () => {
    const { server } = harness();
    const done = { action: "done", version: 9 };
    const answer = { action: "answer", version: 1, body: "Me" };

    expect((await act(server, TASK_IDS.limit, "a", done)).status).toBe(409);
    expect((await act(server, TASK_IDS.oncall, "b", answer)).status).toBe(409);
    expect(
      (await send(server, "POST", `/api/v1/tasks/${TASK_IDS.limit}/actions`, answer)).status,
    ).toBe(422);
  });

  it("moves an item and counts what was seen", async () => {
    const { server } = harness();
    const path = `/api/v1/tasks/${TASK_IDS.oncall}/move`;
    const body = { orderVersion: 1, beforeId: TASK_IDS.limit };
    const moved = await send(server, "POST", path, body);

    // SAFETY: the mock builds the body from the generated type.
    expect((moved.json as TaskOrder).orderVersion).toBe(2);
    expect((await send(server, "POST", path, body)).status).toBe(409);

    const list = await get<TaskList>(server, "/api/v1/tasks");

    expect(list.items.map((item) => item.id)).toEqual([
      TASK_IDS.oncall,
      TASK_IDS.limit,
      TASK_IDS.upgrades,
    ]);
    await send(server, "POST", "/api/v1/tasks/read", { ids: [TASK_IDS.limit] });
    expect((await get<TaskUnread>(server, "/api/v1/tasks/unread")).unread).toBe(1);
  });
});
