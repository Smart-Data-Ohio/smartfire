/**
 * BYO-agent shared summary endpoints: eligible agents, personal summary settings, thread/block
 * summary listing & requests, and cancellation.
 */
import { Effect } from "effect";
import type { RequestSummary } from "../gen/RequestSummary.ts";
import type { Settings } from "../gen/Settings.ts";
import type { SummaryAgentList } from "../gen/SummaryAgentList.ts";
import type { SummaryRequestState } from "../gen/SummaryRequestState.ts";
import type { ThreadSummaryList } from "../gen/ThreadSummaryList.ts";
import type { UpdateSummarySettings } from "../gen/UpdateSummarySettings.ts";
import { call, get, wire } from "./call.ts";

/** `GET /summary_agents?roomId=&threadId=` */
export const summaryAgents = Effect.fn("api.summaryAgents")(function* (scope?: {
  readonly roomId?: number | null;
  readonly threadId?: number | null;
}) {
  const params: Record<string, string> = {};

  if (scope?.roomId !== undefined && scope.roomId !== null) {
    params.roomId = String(scope.roomId);
  }

  if (scope?.threadId !== undefined && scope.threadId !== null) {
    params.threadId = String(scope.threadId);
  }

  return yield* call(get("/summary_agents", params), wire<SummaryAgentList>());
});

/** `PATCH /settings/summary` */
export const updateSummarySettings = Effect.fn("api.updateSummarySettings")(function* (
  body: UpdateSummarySettings,
) {
  return yield* call({ method: "PATCH", path: "/settings/summary", body }, wire<Settings>());
});

/** `GET /threads/:id/summaries` */
export const threadSummaries = Effect.fn("api.threadSummaries")(function* (threadId: number) {
  return yield* call(get(`/threads/${threadId}/summaries`), wire<ThreadSummaryList>());
});

/** `POST /threads/:id/summaries` */
export const requestSummary = Effect.fn("api.requestSummary")(function* (
  threadId: number,
  body: RequestSummary,
  idempotencyKey: string,
) {
  return yield* call(
    {
      method: "POST",
      path: `/threads/${threadId}/summaries`,
      body,
      idempotencyKey,
    },
    wire<SummaryRequestState>(),
  );
});

/** `DELETE /summary_requests/:id` */
export const cancelSummary = Effect.fn("api.cancelSummary")(function* (requestId: number) {
  return yield* call(
    { method: "DELETE", path: `/summary_requests/${requestId}` },
    wire<SummaryRequestState>(),
  );
});
