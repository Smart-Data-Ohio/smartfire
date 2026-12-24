import { Effect } from "effect";
import type { CreateWorkLink } from "../gen/CreateWorkLink.ts";
import type { ThreadDetail } from "../gen/ThreadDetail.ts";
import type { WorkLinkForm } from "../gen/WorkLinkForm.ts";
import { call, get, wire } from "./call.ts";

/** `GET /threads/:id/work/links/new?before=`: a page of the events the thread can link to. */
export const workLinkForm = Effect.fn("api.workLinkForm")(function* (
  threadId: number,
  before: string | null = null,
) {
  return yield* call(
    get(`/threads/${threadId}/work/links/new`, before === null ? undefined : { before }),
    wire<WorkLinkForm>(),
  );
});

export const createWorkLink = Effect.fn("api.createWorkLink")(function* (
  threadId: number,
  body: CreateWorkLink,
) {
  return yield* call(
    { method: "POST", path: `/threads/${threadId}/work/links`, body },
    wire<ThreadDetail>(),
  );
});

export const deleteWorkLink = Effect.fn("api.deleteWorkLink")(function* (
  threadId: number,
  linkId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/threads/${threadId}/work/links/${linkId}` },
    wire<ThreadDetail>(),
  );
});
