/** Shared summary requests, cancellation, settings, and live `thread_summaries.updated` watch. */
import * as api from "../api/summary-endpoints.ts";
import type { RequestSummary } from "../gen/RequestSummary.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import type { UpdateSummarySettings } from "../gen/UpdateSummarySettings.ts";

export const agents = (scope?: {
  readonly roomId?: number | null;
  readonly threadId?: number | null;
}) => api.summaryAgents(scope);

export const updateSettings = (body: UpdateSummarySettings) => api.updateSummarySettings(body);

export const list = (threadId: number) => api.threadSummaries(threadId);

export const request = (threadId: number, body: RequestSummary, idempotencyKey: string) =>
  api.requestSummary(threadId, body, idempotencyKey);

export const cancel = (requestId: number) => api.cancelSummary(requestId);

export function summariesUpdatedFor(events: readonly SyncEvent[], threadId: number): boolean {
  for (const event of events) {
    if (event.type === "thread_summaries.updated" && event.data.threadId === threadId) {
      return true;
    }
  }

  return false;
}

export function resyncsThreadSummaries(topics: readonly string[], threadId: number): boolean {
  return topics.includes(`thread:${threadId}`);
}
