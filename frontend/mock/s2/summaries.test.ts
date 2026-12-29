import { describe, expect, it } from "vitest";
import type { SharedSummary } from "../../src/gen/SharedSummary.ts";
import type { SpinOffCreated } from "../../src/gen/SpinOffCreated.ts";
import type { SummaryRequestState } from "../../src/gen/SummaryRequestState.ts";
import type { ThreadSummaryList } from "../../src/gen/ThreadSummaryList.ts";
import type { Json } from "../json.ts";
import { createMockServer, SEED_IDS } from "../server.ts";
import { THREAD_IDS } from "./seed.ts";

const threadId = THREAD_IDS.generalActive;

function client() {
  const server = createMockServer();
  let sent = 0;

  const send = async <T>(method: string, path: string, body?: Json, key?: string) => {
    sent += 1;

    const request = {
      method,
      path: path.startsWith("/__mock") ? path : `/api/v1${path}`,
      headers: {
        "x-csrf-token": server.csrfToken(),
        "idempotency-key": key ?? `request-${sent}`,
      },
    };

    const response = await server.handle(body === undefined ? request : { ...request, body });

    // SAFETY: each caller names the wire type its endpoint answers with.
    return { status: response.status, json: response.json as T };
  };

  const summary = async (): Promise<SharedSummary | undefined> =>
    (await send<ThreadSummaryList>("GET", `/threads/${threadId}/summaries`)).json.summaries[0];

  return { send, summary };
}

describe("mock summaries and spin-offs", () => {
  it("counts newer replies on a ready summary, and drops one whose sources changed", async () => {
    const { send, summary } = client();
    const path = `/threads/${threadId}/summaries`;
    const requested = await send<SummaryRequestState>("POST", path, { scope: "thread" });

    expect(requested.status).toBe(201);

    const reply = await send<{ readonly id: number }>("POST", `/threads/${threadId}/messages`, {
      clientMessageId: "later",
      markdownSource: "One more thing",
    });

    expect(reply.status).toBeLessThan(300);

    const done = await send("POST", "/__mock/complete-summary", {
      requestId: requested.json.id,
      body: "Shipped.",
    });

    expect(done.status).toBe(200);
    expect(await summary()).toMatchObject({
      status: "ready",
      body: "Shipped.",
      stale: true,
      newerCount: 1,
    });

    const own = requested.json.sourceIds.at(-1)!;

    await send("DELETE", `/messages/${own}`);

    expect(await summary()).toMatchObject({ status: "invalidated", body: null, bodyHtml: null });
  });

  it("takes only what a person may ask to summarize", async () => {
    const { send } = client();
    const path = `/threads/${threadId}/summaries`;

    expect((await send("POST", path, { scope: "spin_off_draft" })).status).toBe(422);
    expect((await send("POST", path, { scope: "thread", throughMessageId: 5 })).status).toBe(422);
  });

  it("makes one spin-off for each client message id", async () => {
    const { send } = client();
    const room = SEED_IDS.rooms.general;

    const page = await send<{ readonly messages: readonly { readonly id: number }[] }>(
      "GET",
      `/rooms/${room}/messages`,
    );

    const body = { sourceMessageId: page.json.messages[0]!.id, clientMessageId: "attempt" };
    const first = await send<SpinOffCreated>("POST", `/rooms/${room}/spin_offs`, body);
    const again = await send<SpinOffCreated>("POST", `/rooms/${room}/spin_offs`, body);

    expect([first.status, again.status]).toEqual([201, 200]);
    expect(again.json.id).toBe(first.json.id);
  });
});
