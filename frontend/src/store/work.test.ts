import { describe, expect, it } from "vitest";
import { userFixture } from "../api/testing.ts";
import { threadFixture } from "../features/threads/test-fixtures.ts";
import {
  factsFixture,
  linkFixture,
  rowFixture,
  threadDetailFixture,
  workDetailFixture,
} from "../features/work/test-fixtures.ts";
import { applyEvents } from "./reducers.ts";
import { initialState, type State } from "./state.ts";
import { loadThreadDetail } from "./threads.ts";
import {
  captureWorkRead,
  countWorkWrite,
  landWorkDetail,
  landWorkList,
  landWorkReply,
  loadWorkThreadDetail,
  optimisticFacts,
  putWorkFacts,
  rollbackWork,
  sameWorkFacts,
  setWorkListFailed,
  setWorkListLoading,
  workDetailStale,
  workListOf,
} from "./work.ts";

const THREAD = 7;

function held(facts = factsFixture()): State {
  const detail = threadDetailFixture(THREAD, facts, workDetailFixture());

  return landWorkDetail(loadThreadDetail(initialState, detail), detail);
}

function updated(state: State, work: ReturnType<typeof factsFixture> | null, seq = 1): State {
  return applyEvents(
    state,
    [
      {
        seq,
        topic: `thread:${THREAD}`,
        type: "thread.updated",
        data: threadFixture(THREAD, { work }),
      },
    ],
    Date.UTC(2026, 9, 6, 11),
  );
}

describe("work in the store", () => {
  it("keeps the work facts thread.updated and thread.created carry", () => {
    const facts = factsFixture({ links: [linkFixture(1)], runUrl: "https://ci.example/1" });
    const state = updated(initialState, facts);

    expect(state.threads[THREAD]?.work).toEqual(facts);

    const created = applyEvents(
      initialState,
      [
        {
          seq: 1,
          topic: "room:4",
          type: "thread.created",
          data: threadFixture(THREAD, { work: facts }),
        },
      ],
      0,
    );

    expect(created.threads[THREAD]?.work).toEqual(facts);
    expect(updated(state, null, 2).threads[THREAD]?.work).toBeNull();
  });

  it("holds a landed detail with its facts, and drops it once untracked", () => {
    const state = held();

    expect(state.work.details[THREAD]).toBeDefined();
    expect(state.work.heldFacts[THREAD]?.status).toBe("in_progress");

    const untracked = threadDetailFixture(THREAD, null, null);
    const next = landWorkDetail(state, untracked);

    expect(next.work.details[THREAD]).toBeUndefined();
    expect(next.work.heldFacts[THREAD]).toBeNull();
  });

  it("calls the detail stale when live facts differ, but not while a write is on its way", () => {
    const state = held();

    expect(workDetailStale(state, THREAD)).toBe(false);

    const moved = updated(state, factsFixture({ status: "blocked" }));

    expect(workDetailStale(moved, THREAD)).toBe(true);
    expect(workDetailStale(countWorkWrite(moved, THREAD, 1), THREAD)).toBe(false);
    expect(countWorkWrite(countWorkWrite(moved, THREAD, 1), THREAD, -1).work.writes).toEqual({});
    // A thread no pane holds is never stale.
    expect(workDetailStale(updated(initialState, factsFixture()), THREAD)).toBe(false);
  });

  it("shows optimistic facts on the thread and the held copy alike", () => {
    const state = putWorkFacts(held(), THREAD, factsFixture({ status: "done" }));

    expect(state.threads[THREAD]?.work?.status).toBe("done");
    expect(workDetailStale(state, THREAD)).toBe(false);
    expect(putWorkFacts(initialState, 99, null)).toBe(initialState);
  });

  it("builds optimistic facts for a start, a move and a stop", () => {
    expect(optimisticFacts(null, "planned")).toEqual({
      updatedAt: "0001-01-01T00:00:00.000000Z",
      tags: [],
      messageCount: 0,
      status: "planned",
      owner: null,
      ownerActive: false,
      runUrl: null,
      resultUpdatedAt: null,
      links: [],
    });
    expect(optimisticFacts(factsFixture({ owner: userFixture(3) }), "done")).toMatchObject({
      status: "done",
      owner: { id: 3 },
    });
    expect(optimisticFacts(factsFixture(), null)).toBeNull();
  });

  it("compares facts field by field, links included", () => {
    const facts = factsFixture({ links: [linkFixture(1)] });

    expect(sameWorkFacts(facts, factsFixture({ links: [linkFixture(1)] }))).toBe(true);
    expect(
      sameWorkFacts(
        facts,
        factsFixture({ links: [linkFixture(1, { pullRequestState: "merged" })] }),
      ),
    ).toBe(false);
    expect(sameWorkFacts(facts, factsFixture())).toBe(false);
    expect(sameWorkFacts(null, null)).toBe(true);
    expect(sameWorkFacts(facts, null)).toBe(false);
  });

  it.each([
    { name: "older", updatedAt: "2026-10-06T09:15:00.001000Z", runUrl: null },
    {
      name: "equal",
      updatedAt: "2026-10-06T09:15:00.002000Z",
      runUrl: "https://ci.example/filled",
    },
  ])("keeps newer links when a held $name-revision GET lands", ({ updatedAt, runUrl }) => {
    const facts = factsFixture({
      updatedAt: "2026-10-06T09:15:00.002000Z",
      links: [linkFixture(1, { title: "Captured" })],
    });

    const state = held(facts);
    const read = captureWorkRead(state);
    const newerLinks = [linkFixture(1, { title: "Updated" })];
    const observed = updated(state, { ...facts, links: newerLinks });

    const captured = threadDetailFixture(
      THREAD,
      { ...facts, updatedAt, runUrl: "https://ci.example/filled" },
      workDetailFixture(),
    );

    const landed = loadWorkThreadDetail(observed, captured, read);

    expect(landed.threads[THREAD]?.work).toMatchObject({
      updatedAt: facts.updatedAt,
      links: newerLinks,
      runUrl,
    });
  });

  it("keeps links after an equal observation and a late ABA GET at the same revision", () => {
    const facts = factsFixture({
      updatedAt: "2026-10-06T09:15:00.002000Z",
      links: [linkFixture(1, { pullRequestState: "open" })],
    });

    const state = held(facts);
    const read = captureWorkRead(state);

    const captured = threadDetailFixture(
      THREAD,
      { ...facts, links: [linkFixture(1, { pullRequestState: "merged" })] },
      workDetailFixture(),
    );

    const echoed = updated(state, { ...facts, links: [linkFixture(1)] });
    const landed = loadWorkThreadDetail(echoed, captured, read);

    expect(landed.threads[THREAD]?.work?.links).toEqual(facts.links);
  });

  it("merges freshly observed links from an older work revision without replacing its status", () => {
    const facts = factsFixture({
      updatedAt: "2026-10-06T09:15:00.002000Z",
      status: "done",
      links: [linkFixture(1, { title: "Before" })],
    });

    const state = held(facts);
    const read = captureWorkRead(state);
    const newerLinks = [linkFixture(1, { title: "Updated" })];

    const captured = threadDetailFixture(
      THREAD,
      {
        ...facts,
        updatedAt: "2026-10-06T09:15:00.001000Z",
        status: "planned",
        links: newerLinks,
      },
      workDetailFixture(),
    );

    const landed = loadWorkThreadDetail(state, captured, read);

    expect(landed.threads[THREAD]?.work).toMatchObject({
      updatedAt: facts.updatedAt,
      status: "done",
      links: newerLinks,
    });
  });

  it("keeps observed links in an optimistic status overlay and its rollback", () => {
    const facts = factsFixture({
      updatedAt: "2026-10-06T09:15:00.002000Z",
      links: [linkFixture(1, { title: "Captured" })],
    });

    const state = held(facts);
    const read = captureWorkRead(state);
    const shown = { ...facts, status: "done" as const };
    const pending = putWorkFacts(state, THREAD, shown);
    const newerLinks = [linkFixture(1, { title: "Updated" })];
    const observed = updated(pending, { ...facts, links: newerLinks });

    const landed = loadWorkThreadDetail(
      observed,
      threadDetailFixture(THREAD, facts, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({ status: "done", links: newerLinks });
    expect(rollbackWork(landed, THREAD, shown).threads[THREAD]?.work).toMatchObject({
      status: facts.status,
      links: newerLinks,
    });
  });

  it("keeps observed links when a held status write reply settles the overlay", () => {
    const facts = factsFixture({
      updatedAt: "2026-10-06T09:15:00.002000Z",
      links: [linkFixture(1, { title: "Captured" })],
    });

    const state = held(facts);
    const read = captureWorkRead(state);
    const shown = { ...facts, status: "done" as const };
    const pending = putWorkFacts(state, THREAD, shown);
    const newerLinks = [linkFixture(1, { title: "Updated" })];
    const observed = updated(pending, { ...facts, links: newerLinks });

    const reply = threadDetailFixture(
      THREAD,
      { ...shown, updatedAt: "2026-10-06T09:15:00.003000Z" },
      workDetailFixture(),
    );

    const landed = landWorkReply(observed, reply, shown, read);

    expect(landed.threads[THREAD]?.work).toMatchObject({
      status: "done",
      updatedAt: reply.thread.work?.updatedAt,
      links: newerLinks,
    });
    expect(landed.work.overlays[THREAD]).toBeUndefined();
  });

  it.each(["older first", "newer first"])(
    "keeps the newest overlapping read's owner, links and choices when replies land %s",
    (order) => {
      const before = held();
      const older = captureWorkRead(before);
      const newer = captureWorkRead(before);

      const fresh = factsFixture({
        owner: null,
        ownerActive: false,
        links: [linkFixture(1, { title: "New" })],
      });

      const freshDetail = threadDetailFixture(
        THREAD,
        fresh,
        workDetailFixture({ ownerCandidates: [], handoffReceivers: [] }),
      );

      const oldDetail = threadDetailFixture(THREAD, factsFixture(), workDetailFixture());

      const landed =
        order === "older first"
          ? loadWorkThreadDetail(loadWorkThreadDetail(before, oldDetail, older), freshDetail, newer)
          : loadWorkThreadDetail(
              loadWorkThreadDetail(before, freshDetail, newer),
              oldDetail,
              older,
            );

      expect(landed.threads[THREAD]?.work).toMatchObject({
        owner: null,
        ownerActive: false,
        links: fresh.links,
      });
      expect(landed.work.details[THREAD]?.ownerCandidates).toEqual([]);
      expect(landed.work.details[THREAD]?.handoffReceivers).toEqual([]);
    },
  );

  it("keeps newer eligibility when a delayed status reply settles the same owner", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);
    const shown = { ...facts, status: "done" as const };
    const pending = putWorkFacts(before, THREAD, shown);

    const observed = loadWorkThreadDetail(
      pending,
      threadDetailFixture(THREAD, { ...facts, ownerActive: false }, workDetailFixture()),
      captureWorkRead(pending),
    );

    const landed = landWorkReply(
      observed,
      threadDetailFixture(
        THREAD,
        { ...shown, updatedAt: "2026-10-06T09:01:00.000000Z" },
        workDetailFixture(),
      ),
      shown,
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({ status: "done", ownerActive: false });
  });

  it("keeps a deleted owner when a delayed equal-revision GET lands", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);

    const cleared = loadWorkThreadDetail(
      before,
      threadDetailFixture(
        THREAD,
        { ...facts, owner: null, ownerActive: false },
        workDetailFixture(),
      ),
      captureWorkRead(before),
    );

    const landed = loadWorkThreadDetail(
      cleared,
      threadDetailFixture(THREAD, facts, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work?.owner).toBeNull();
    expect(landed.threads[THREAD]?.work?.ownerActive).toBe(false);
  });

  it("takes a newer revision's owner after a deletion, whichever read started first", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);

    const cleared = loadWorkThreadDetail(
      before,
      threadDetailFixture(
        THREAD,
        { ...facts, owner: null, ownerActive: false },
        workDetailFixture(),
      ),
      captureWorkRead(before),
    );

    // Only an assignment moves the owner forward with the revision.
    const reassigned = {
      ...facts,
      owner: userFixture(3),
      updatedAt: "2026-10-06T09:01:00.000000Z",
    };

    const landed = loadWorkThreadDetail(
      cleared,
      threadDetailFixture(THREAD, reassigned, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work?.owner?.id).toBe(3);
  });

  it("keeps an equal owner observation against a delayed tied ABA GET", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);

    const echoed = loadWorkThreadDetail(
      before,
      threadDetailFixture(THREAD, facts, workDetailFixture()),
      read,
    );

    const landed = loadWorkThreadDetail(
      echoed,
      threadDetailFixture(THREAD, { ...facts, owner: userFixture(3) }, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work?.owner?.id).toBe(2);
  });

  it("keeps newer assignment choices when a delayed tied work detail lands", () => {
    const before = held();
    const read = captureWorkRead(before);
    const choices = workDetailFixture({ ownerCandidates: [], handoffReceivers: [] });

    const observed = loadWorkThreadDetail(
      before,
      threadDetailFixture(THREAD, factsFixture(), choices),
      read,
    );

    const landed = loadWorkThreadDetail(
      observed,
      threadDetailFixture(THREAD, factsFixture(), workDetailFixture()),
      read,
    );

    expect(landed.work.details[THREAD]?.ownerCandidates).toEqual([]);
    expect(landed.work.details[THREAD]?.handoffReceivers).toEqual([]);
  });

  it("keeps a deleted owner when a delayed status reply at the same revision settles", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);
    const shown = { ...facts, status: "done" as const };
    const pending = putWorkFacts(before, THREAD, shown);

    // The status write committed, then the owner was deleted, then this GET read the row.
    const observed = loadWorkThreadDetail(
      pending,
      threadDetailFixture(
        THREAD,
        { ...shown, owner: null, ownerActive: false, updatedAt: "2026-10-06T09:01:00.000000Z" },
        workDetailFixture(),
      ),
      captureWorkRead(pending),
    );

    const landed = landWorkReply(
      observed,
      threadDetailFixture(
        THREAD,
        { ...shown, updatedAt: "2026-10-06T09:01:00.000000Z" },
        workDetailFixture(),
      ),
      shown,
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({
      status: "done",
      owner: null,
      ownerActive: false,
    });
    expect(landed.work.overlays[THREAD]).toBeUndefined();
  });

  it("keeps owner deletion observed after assignment when its delayed reply settles", () => {
    const facts = factsFixture();
    const before = held(facts);
    const read = captureWorkRead(before);
    const shown = { ...facts, owner: userFixture(3) };
    const pending = putWorkFacts(before, THREAD, shown);

    const observed = loadWorkThreadDetail(
      pending,
      threadDetailFixture(
        THREAD,
        { ...facts, owner: null, ownerActive: false, updatedAt: "2026-10-06T09:01:00.000000Z" },
        workDetailFixture(),
      ),
      captureWorkRead(pending),
    );

    const landed = landWorkReply(
      observed,
      threadDetailFixture(
        THREAD,
        { ...shown, updatedAt: "2026-10-06T09:01:00.000000Z" },
        workDetailFixture(),
      ),
      shown,
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({ owner: null, ownerActive: false });
    expect(landed.work.overlays[THREAD]).toBeUndefined();
  });

  it("merges an embedded owner's profile by its own user revision", () => {
    const before = held();
    const owner = { ...userFixture(2, "Renamed"), updatedAt: "2026-10-06T10:00:00.000000Z" };
    const state = { ...before, users: { ...before.users, [owner.id]: owner } };

    const landed = loadWorkThreadDetail(
      state,
      threadDetailFixture(THREAD, factsFixture(), workDetailFixture()),
      captureWorkRead(state),
    );

    expect(landed.threads[THREAD]?.work?.owner?.name).toBe("Renamed");
  });

  it("keeps a deleted owner when a delayed work list row lands", () => {
    const before = held();
    const read = captureWorkRead(before);

    const observed = loadWorkThreadDetail(
      before,
      threadDetailFixture(
        THREAD,
        factsFixture({ owner: null, ownerActive: false }),
        workDetailFixture(),
      ),
      read,
    );

    const loading = setWorkListLoading(observed, "all");

    const landed = landWorkList(
      loading,
      "all",
      { threads: [rowFixture(THREAD)], users: [], nextCursor: null },
      workListOf(loading, "all").generation,
      read,
    );

    expect(workListOf(landed, "all").rows[0]?.thread.work?.owner).toBeNull();
  });

  it("loads lists per filter, keeping rows through a reload and ignoring older replies", () => {
    const loading = setWorkListLoading(initialState, "open");

    expect(workListOf(loading, "open")).toMatchObject({ status: "loading", generation: 1 });

    const landed = landWorkList(
      loading,
      "open",
      { threads: [rowFixture(1)], users: [], nextCursor: null },
      1,
    );

    expect(workListOf(landed, "open").status).toBe("ready");

    const reloading = setWorkListLoading(landed, "open");

    expect(workListOf(reloading, "open")).toMatchObject({ status: "ready", generation: 2 });
    expect(landWorkList(reloading, "open", { threads: [], users: [], nextCursor: null }, 1)).toBe(
      reloading,
    );

    const failed = setWorkListFailed(reloading, "open", "Down", 2);

    expect(workListOf(failed, "open")).toMatchObject({ status: "ready", error: "Down" });
    expect(workListOf(failed, "open").rows).toHaveLength(1);
    expect(
      workListOf(
        setWorkListFailed(setWorkListLoading(initialState, "done"), "done", "x", 1),
        "done",
      ).status,
    ).toBe("error");
  });
});

describe("board work metadata with tied revisions", () => {
  it("keeps event tags and a decreased message count over a late detail read", () => {
    const facts = factsFixture({ tags: ["api"], messageCount: 5 });
    const before = held(facts);
    const read = captureWorkRead(before);
    const live = updated(before, { ...facts, tags: ["infra"], messageCount: 2 });

    const landed = loadWorkThreadDetail(
      live,
      threadDetailFixture(THREAD, facts, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({ tags: ["infra"], messageCount: 2 });
    expect(workDetailStale(landed, THREAD)).toBe(false);
  });

  it("accepts freshly read tags and counts without treating them as a detail change", () => {
    const facts = factsFixture({ tags: ["api"], messageCount: 5 });
    const before = held(facts);
    const read = captureWorkRead(before);

    const landed = loadWorkThreadDetail(
      before,
      threadDetailFixture(THREAD, { ...facts, tags: [], messageCount: 1 }, workDetailFixture()),
      read,
    );

    expect(landed.threads[THREAD]?.work).toMatchObject({ tags: [], messageCount: 1 });
    expect(workDetailStale(landed, THREAD)).toBe(false);
  });
});

it("keeps live thread headers over a late detail while accepting an unchanged field's reply", () => {
  const before = held();
  const read = captureWorkRead(before);
  const old = threadDetailFixture(THREAD, factsFixture(), workDetailFixture());

  const live = applyEvents(
    before,
    [
      {
        seq: 3,
        topic: `thread:${THREAD}`,
        type: "thread.updated",
        data: { ...old.thread, name: "Live name", status: "locked", parentMessageId: null },
      },
    ],
    0,
  );

  const landed = loadWorkThreadDetail(
    live,
    { ...old, thread: { ...old.thread, autoArchiveAfterMinutes: 60 } },
    read,
  );

  expect(landed.threads[THREAD]).toMatchObject({
    name: "Live name",
    status: "locked",
    parentMessageId: null,
    autoArchiveAfterMinutes: 60,
  });
});
