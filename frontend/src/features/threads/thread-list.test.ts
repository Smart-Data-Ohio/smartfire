import { describe, expect, it } from "vitest";
import type { RoomThreadList, Thread, ThreadMembership } from "../../store/model.ts";
import { isThreadTab, visibleThreads } from "./thread-list.ts";

function thread(id: number, status: Thread["status"] = "active"): Thread {
  return {
    id,
    roomId: 1,
    parentMessageId: id * 10,
    creatorId: 2,
    name: `Thread ${id}`,
    status,
    replyCount: 1,
    lastActivityAt: "2026-10-06T09:00:00.000Z",
    autoArchiveAfterMinutes: 1440,
    visibility: "public",
    createdAt: "2026-10-06T08:00:00.000Z",
    work: null,
  };
}

function membership(
  threadId: number,
  involvement: ThreadMembership["involvement"],
): ThreadMembership {
  return { threadId, involvement, unreadAt: null, joinedAt: "2026-10-06T08:00:00.000Z" };
}

const threads = { 1: thread(1), 2: thread(2), 3: thread(3, "closed") };

const memberships = { 1: membership(1, "everything"), 2: membership(2, "mentions"), 3: null };

function list(
  filter: RoomThreadList["filter"],
  ids: readonly number[],
  status: RoomThreadList["status"] = "ready",
): RoomThreadList {
  return { filter, ids, status, pages: 1, nextCursor: null, more: "idle" };
}

const roomId = 1;

describe("isThreadTab", () => {
  it("knows the four tabs", () => {
    expect(isThreadTab("following")).toBe(true);
    expect(isThreadTab("locked")).toBe(false);
  });
});

describe("visibleThreads", () => {
  it("reads as loading until the tab's own filter has a list", () => {
    const active = list("active", [1, 2]);

    expect(visibleThreads("closed", { roomId, list: active, threads, memberships })).toEqual({
      status: "loading",
      threads: [],
      more: null,
    });

    expect(visibleThreads("active", { roomId, list: undefined, threads, memberships }).status).toBe(
      "loading",
    );
  });

  it("lists the threads in the list's order, skipping unknown ids", () => {
    const view = visibleThreads("all", {
      roomId,
      list: list("all", [3, 9, 1]),
      threads,
      memberships,
    });

    expect(view.status).toBe("ready");
    expect(view.threads.map((row) => row.id)).toEqual([3, 1]);
  });

  it("shows only followed threads on the Following tab, with one followed since", () => {
    const following = (listed: readonly number[], held: typeof memberships) =>
      visibleThreads("following", {
        roomId,
        list: list("following", listed),
        threads: { ...threads, 4: { ...thread(4), roomId: 2 } },
        memberships: { ...held, 4: membership(4, "everything") },
      }).threads.map((row) => row.id);

    expect(following([1, 2], memberships)).toEqual([1]);
    expect(following([1], { ...memberships, 2: membership(2, "everything") })).toEqual([2, 1]);
  });

  it("says when there's another page", () => {
    const more = (status?: RoomThreadList["status"], state: RoomThreadList["more"] = "idle") =>
      visibleThreads("all", {
        roomId,
        list: { ...list("all", [1], status), nextCursor: "c1", more: state },
        threads,
        memberships,
      }).more;

    expect(more("ready", "failed")).toEqual({ cursor: "c1", state: "failed" });
    // It waits for a reload, then loads if the end is still in view.
    expect(more("loading")).toEqual({ cursor: "c1", state: "loading" });
    expect(more("ready")).toEqual({ cursor: "c1", state: "idle" });
    // A failed reload offers to try again.
    expect(more("error")).toEqual({ cursor: "c1", state: "failed" });
  });

  it("keeps the rows it had through a reload, and reports errors with them", () => {
    const reloading = list("active", [1], "loading");
    const failed = list("active", [], "error");

    expect(visibleThreads("active", { roomId, list: reloading, threads, memberships }).status).toBe(
      "ready",
    );
    expect(visibleThreads("active", { roomId, list: failed, threads, memberships })).toEqual({
      status: "error",
      threads: [],
      more: null,
    });
  });
});
