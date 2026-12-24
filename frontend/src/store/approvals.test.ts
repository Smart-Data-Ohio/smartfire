import { describe, expect, it } from "vitest";
import { rowVersionFixture, userFixture } from "../api/testing.ts";
import type { ActivityItem } from "../gen/ActivityItem.ts";
import type { AgentApproval } from "../gen/AgentApproval.ts";
import type { AgentApprovalStatus } from "../gen/AgentApprovalStatus.ts";
import type { AgentLedgerEvent } from "../gen/AgentLedgerEvent.ts";
import {
  applyApproval,
  applyApprovalUpdated,
  approvalListKey,
  approvalListOf,
  captureApprovalRead,
  decidedLocally,
  landApprovalPage,
  markApprovalsStale,
  retireApprovalReads,
  rollbackApproval,
  setApprovalListLoading,
  settleApproval,
  showApproval,
} from "./approvals.ts";
import { retireReads, startRead } from "./freshness.ts";
import {
  isLedgerForbidden,
  landLedgerPage,
  ledgerListKey,
  ledgerListOf,
  setLedgerListFailed,
  setLedgerListLoading,
} from "./ledger.ts";
import { applyEvents } from "./reducers.ts";
import { initialState, type State } from "./state.ts";

const NOW = Date.UTC(2026, 9, 6, 16, 30, 0);

const AGENT = 9;

function at(minute: number): string {
  return new Date(NOW + minute * 60_000).toISOString();
}

function revision(minute: number): string {
  return rowVersionFixture(NOW + minute * 60_000);
}

function approval(id: number, status: AgentApprovalStatus = "pending"): AgentApproval {
  return {
    id,
    agentId: AGENT,
    agentUserId: AGENT,
    roomId: 3,
    roomName: "engineering",
    action: "messages.post",
    summary: `Request ${id}`,
    status,
    expiresAt: at(60 * 48),
    createdAt: at(-id),
    decidedById: null,
    decidedAt: null,
    decisionNote: null,
    githubLogin: null,
    fizzyUserName: null,
    outgoingTexts: [],
    adminOnly: false,
    approvable: true,
    deniable: true,
    updatedAt: revision(status === "pending" ? 0 : 1),
  };
}

/** Both of the agent's lists loaded: every request (3, 2, 1) and the pending ones (3, 2). */
function loaded(): State {
  const all = approvalListKey(AGENT, "all");
  const pending = approvalListKey(AGENT, "pending");

  let state = setApprovalListLoading(
    setApprovalListLoading(initialState, all, false),
    pending,
    false,
  );

  state = landApprovalPage(
    state,
    all,
    { approvals: [approval(3), approval(2), approval(1, "approved")], users: [], nextCursor: null },
    "replace",
    approvalListOf(state, all).generation,
  );

  return landApprovalPage(
    state,
    pending,
    { approvals: [approval(3), approval(2)], users: [userFixture(AGENT)], nextCursor: null },
    "replace",
    approvalListOf(state, pending).generation,
  );
}

function ids(state: State, filter: "all" | AgentApprovalStatus): readonly number[] {
  return approvalListOf(state, approvalListKey(AGENT, filter)).ids;
}

function requestItem(approvalStatus: AgentApprovalStatus): ActivityItem {
  return {
    id: 70,
    eventType: "agent_approval_request",
    state: "unread",
    readAt: null,
    handledAt: null,
    createdAt: at(0),
    updatedAt: at(0),
    source: {
      sourceType: "agent_approval",
      sourceId: 4,
      roomId: 3,
      threadId: null,
      messageId: null,
      eventId: null,
      creatorId: AGENT,
      title: "engineering · Ember",
      body: "Request 4",
      occurredAt: at(0),
      approvalStatus,
      budgetCap: null,
      path: `/agents/${AGENT}/approvals`,
    },
  };
}

describe("approval requests in the store", () => {
  it.each(["older first", "newer first"])(
    "keeps the newest overlapping approval presentation when replies land %s",
    (order) => {
      const before = loaded();
      const older = captureApprovalRead(before);
      const newer = captureApprovalRead(before);

      const fresh = {
        ...approval(2),
        roomId: null,
        roomName: null,
        approvable: false,
        deniable: false,
      };

      const landed =
        order === "older first"
          ? applyApproval(
              applyApproval(before, approval(2), undefined, older),
              fresh,
              undefined,
              newer,
            )
          : applyApproval(
              applyApproval(before, fresh, undefined, newer),
              approval(2),
              undefined,
              older,
            );

      expect(landed.approvals.items[2]).toMatchObject({
        roomId: null,
        roomName: null,
        approvable: false,
        deniable: false,
      });
    },
  );

  it.each(["equal", "newer"])(
    "keeps newer presentation fields when a delayed %s-revision page lands",
    (version) => {
      const before = loaded();
      const read = captureApprovalRead(before);

      const fresh = {
        ...approval(2),
        roomId: null,
        roomName: null,
        approvable: false,
        deniable: false,
      };

      const observed = applyApproval(before, fresh, undefined, read);

      const captured = {
        ...approval(2),
        updatedAt: version === "equal" ? approval(2).updatedAt : revision(1),
      };

      const landed = landApprovalPage(
        observed,
        approvalListKey(AGENT, "all"),
        { approvals: [captured], users: [], nextCursor: null },
        "replace",
        approvalListOf(observed, approvalListKey(AGENT, "all")).generation,
        undefined,
        read,
      );

      expect(landed.approvals.items[2]).toMatchObject({
        roomId: null,
        roomName: null,
        approvable: false,
        deniable: false,
        updatedAt: captured.updatedAt,
      });
    },
  );

  it("keeps an equal presentation observation against a delayed tied ABA page", () => {
    const before = loaded();
    const read = captureApprovalRead(before);
    const echoed = applyApproval(before, approval(2), undefined, read);

    const landed = applyApproval(
      echoed,
      { ...approval(2), roomName: "Stale", approvable: false, deniable: false },
      undefined,
      read,
    );

    expect(landed.approvals.items[2]).toMatchObject({
      roomName: "engineering",
      approvable: true,
      deniable: true,
    });
  });

  it("merges newly read presentation fields without replacing a newer decision", () => {
    const decided = applyApproval(loaded(), approval(2, "approved"));
    const read = captureApprovalRead(decided);

    const landed = applyApproval(
      decided,
      { ...approval(2), roomName: null, approvable: false, deniable: false },
      undefined,
      read,
    );

    expect(landed.approvals.items[2]).toMatchObject({
      status: "approved",
      updatedAt: revision(1),
      roomName: null,
      approvable: false,
      deniable: false,
    });
  });

  it("keeps live membership when a page from a retired view lands", () => {
    const key = approvalListKey(AGENT, "approved");
    const loading = setApprovalListLoading(initialState, key, false);
    const read = startRead(loading.freshness, `approvals:${key}`);

    const observed = applyApprovalUpdated(
      { ...loading, freshness: read.freshness },
      {
        approval: approval(2, "approved"),
        users: [],
      },
    );

    const retired = {
      ...observed,
      freshness: retireReads(observed.freshness, `approvals:${key}`).freshness,
    };

    const landed = landApprovalPage(
      retired,
      key,
      { approvals: [], users: [], nextCursor: null },
      "replace",
      approvalListOf(loading, key).generation,
      read.ticket,
    );

    expect(approvalListOf(landed, key).ids).toEqual([2]);
    expect(landed.freshness.reads).toEqual({});
    expect(landed.freshness.deltas).toEqual([]);
  });

  it("stops saying a load is on its way once its view retires the reads", () => {
    const key = approvalListKey(AGENT, "pending");
    const page = { approvals: [approval(100)], users: [], nextCursor: null };
    const loaded = landApprovalPage(initialState, key, page, "replace", 0);
    const reloading = setApprovalListLoading(loaded, key, false);
    const read = startRead(reloading.freshness, `approvals:${key}`);
    const started = approvalListOf(reloading, key).generation;
    const retired = retireApprovalReads({ ...reloading, freshness: read.freshness }, key);

    expect(approvalListOf(retired, key)).toMatchObject({
      ids: [100],
      status: "ready",
      firstPageLoading: false,
    });
    expect(retired.freshness.reads).toEqual({});

    // Its page, if it still comes, doesn't land.
    const late = landApprovalPage(
      retired,
      key,
      { ...page, approvals: [approval(101), approval(100)] },
      "replace",
      started,
      read.ticket,
    );

    expect(approvalListOf(late, key).ids).toEqual([100]);

    // A first load that never finished loads again when next shown.
    const never = retireApprovalReads(setApprovalListLoading(initialState, key, false), key);

    expect(approvalListOf(never, key)).toMatchObject({ status: "idle", firstPageLoading: false });
  });

  it("removes an item from a decided-status list when a newer copy changes its status", () => {
    const key = approvalListKey(AGENT, "approved");
    const loading = setApprovalListLoading(loaded(), key, false);

    const state = landApprovalPage(
      loading,
      key,
      {
        approvals: [{ ...approval(2, "approved"), decidedAt: at(1), updatedAt: revision(1) }],
        users: [],
        nextCursor: null,
      },
      "replace",
      approvalListOf(loading, key).generation,
    );

    const newer = applyApprovalUpdated(state, {
      approval: {
        ...approval(2, "denied"),
        decidedAt: at(2),
        updatedAt: revision(2),
      },
      users: [],
    });

    expect(ids(newer, "approved")).toEqual([]);
    expect(ids(newer, "pending")).toEqual([3]);
    expect(ids(newer, "all")).toEqual([3, 2, 1]);
  });

  it("keeps a local decision through a pending page and still rolls it back on refusal", () => {
    const shown = decidedLocally(approval(2), "approved", 1, "Ok", NOW);
    const optimistic = showApproval(loaded(), shown);

    const landed = landApprovalPage(
      optimistic,
      approvalListKey(AGENT, "pending"),
      { approvals: [approval(2)], users: [], nextCursor: null },
      "replace",
      approvalListOf(optimistic, approvalListKey(AGENT, "pending")).generation,
    );

    expect(landed.approvals.items[2]).toBe(shown);
    expect(ids(landed, "pending")).toEqual([]);
    expect(rollbackApproval(landed, shown, approval(2)).approvals.items[2]).toEqual(approval(2));
  });

  it("never rolls back a newer server echo that confirmed the local decision", () => {
    const before = approval(2);
    const shown = decidedLocally(before, "approved", 1, "Ok", NOW);
    const local = showApproval(loaded(), shown);
    const echoed = applyApproval(local, { ...shown, updatedAt: revision(1) });

    expect(rollbackApproval(echoed, shown, before)).toBe(echoed);
    expect(echoed.approvals.items[2]?.status).toBe("approved");
  });

  it("confirms a tied write reply after a same-base GET changes the shown copy", () => {
    const before = approval(2);
    const shown = decidedLocally(before, "approved", 1, "Ok", NOW);
    const optimistic = showApproval(loaded(), shown);
    const refreshed = applyApproval(optimistic, { ...before, roomName: null });

    expect(refreshed.approvals.items[2]).not.toBe(shown);
    expect(refreshed.approvals.items[2]?.status).toBe("approved");
    expect(refreshed.approvals.overlays[2]).toBeDefined();

    const reply = { ...shown, roomName: null };
    const confirmed = settleApproval(refreshed, reply);

    expect(confirmed.approvals.overlays[2]).toBeUndefined();
    expect(confirmed.approvals.items[2]).toEqual(reply);
  });

  it("keeps a confirmed decision when an earlier Pending GET lands", () => {
    const key = approvalListKey(AGENT, "pending");
    const loading = setApprovalListLoading(loaded(), key, false);
    const generation = approvalListOf(loading, key).generation;

    const confirmed = applyApproval(loading, {
      ...decidedLocally(approval(2), "approved", 1, "Ok", NOW),
      updatedAt: revision(1),
    });

    const landed = landApprovalPage(
      confirmed,
      key,
      { approvals: [approval(2)], users: [], nextCursor: null },
      "replace",
      generation,
    );

    expect(landed.approvals.items[2]?.status).toBe("approved");
    expect(ids(landed, "pending")).toEqual([]);
    expect(ids(landed, "all")).toEqual([3, 2, 1]);
  });

  it("keeps an approval.updated decision when an earlier Pending GET lands", () => {
    const key = approvalListKey(AGENT, "pending");
    const loading = setApprovalListLoading(loaded(), key, false);

    const updated = applyApprovalUpdated(loading, {
      approval: {
        ...approval(2, "denied"),
        decidedAt: at(1),
        updatedAt: revision(1),
      },
      users: [],
    });

    const landed = landApprovalPage(
      updated,
      key,
      { approvals: [approval(2)], users: [], nextCursor: null },
      "replace",
      approvalListOf(loading, key).generation,
    );

    expect(landed.approvals.items[2]?.status).toBe("denied");
    expect(ids(landed, "pending")).toEqual([]);
  });

  it("keeps a newer event when an older event follows", () => {
    const newer = {
      ...approval(2, "denied"),
      decidedAt: at(2),
      updatedAt: revision(2),
      decisionNote: "Newer",
    };

    const updated = applyApprovalUpdated(loaded(), { approval: newer, users: [] });

    const landed = applyApprovalUpdated(updated, {
      approval: {
        ...approval(2, "approved"),
        decidedAt: at(1),
        updatedAt: revision(1),
      },
      users: [],
    });

    expect(landed.approvals.items[2]).toEqual(newer);
    expect(ids(landed, "pending")).toEqual([3]);
  });

  it("reconciles shared records across All, Pending and Approved pages", () => {
    const approved = approvalListKey(AGENT, "approved");
    let state = setApprovalListLoading(loaded(), approved, false);

    state = landApprovalPage(
      state,
      approved,
      {
        approvals: [{ ...approval(2, "approved"), decidedAt: at(1), updatedAt: revision(1) }],
        users: [],
        nextCursor: null,
      },
      "replace",
      approvalListOf(state, approved).generation,
    );
    state = landApprovalPage(
      state,
      approvalListKey(AGENT, "all"),
      { approvals: [approval(2)], users: [], nextCursor: null },
      "replace",
      approvalListOf(state, approvalListKey(AGENT, "all")).generation,
    );
    state = landApprovalPage(
      state,
      approvalListKey(AGENT, "pending"),
      { approvals: [approval(2)], users: [], nextCursor: null },
      "replace",
      approvalListOf(state, approvalListKey(AGENT, "pending")).generation,
    );

    expect(state.approvals.items[2]?.status).toBe("approved");
    expect(ids(state, "all")).toEqual([2]);
    expect(ids(state, "pending")).toEqual([]);
    expect(ids(state, "approved")).toEqual([2]);
  });

  it.each(["approved", "denied", "cancelled", "expired"] as const)(
    "keeps a newer %s revision against an older pending copy without decidedAt",
    (status) => {
      const decided = applyApproval(loaded(), approval(2, status));
      const landed = applyApprovalUpdated(decided, { approval: approval(2), users: [] });

      expect(landed.approvals.items[2]?.status).toBe(status);
      expect(ids(landed, "pending")).toEqual([3]);
    },
  );

  it("land a page's requests and users in their list", () => {
    const state = loaded();

    expect(ids(state, "all")).toEqual([3, 2, 1]);
    expect(ids(state, "pending")).toEqual([3, 2]);
    expect(state.users[AGENT]?.name).toBe("User 9");
  });

  it("move a decided request out of Pending and into a loaded Approved list", () => {
    const approvedKey = approvalListKey(AGENT, "approved");
    let state = setApprovalListLoading(loaded(), approvedKey, false);

    state = landApprovalPage(
      state,
      approvedKey,
      { approvals: [approval(1, "approved")], users: [], nextCursor: null },
      "replace",
      approvalListOf(state, approvedKey).generation,
    );

    const optimistic = decidedLocally(approval(2), "approved", 1, "Ok", NOW);
    const decided = showApproval(state, optimistic);

    expect(ids(decided, "pending")).toEqual([3]);
    expect(ids(decided, "approved")).toEqual([2, 1]);
    expect(ids(decided, "all")).toEqual([3, 2, 1]);
    expect(decided.approvals.items[2]).toMatchObject({
      status: "approved",
      decidedById: 1,
      decisionNote: "Ok",
      approvable: false,
    });

    // Rolled back: pending again, in its place.
    const back = rollbackApproval(decided, optimistic, approval(2));

    expect(ids(back, "pending")).toEqual([3, 2]);
    expect(ids(back, "approved")).toEqual([1]);
  });

  it("apply approval.updated with its users", () => {
    const state = applyEvents(
      loaded(),
      [
        {
          seq: 1,
          topic: "user:1",
          type: "approval.updated",
          data: {
            approval: {
              ...approval(3, "denied"),
              decidedById: 4,
              decidedAt: at(1),
              updatedAt: revision(1),
            },
            users: [userFixture(4, "Priya")],
          },
        },
      ],
      NOW,
    );

    expect(ids(state, "pending")).toEqual([2]);
    expect(state.approvals.items[3]?.status).toBe("denied");
    expect(state.users[4]?.name).toBe("Priya");
  });

  it("go stale when a new request's activity item arrives, not for a decided one", () => {
    const event = (approvalStatus: AgentApprovalStatus) =>
      applyEvents(
        loaded(),
        [
          {
            seq: 1,
            topic: "user:1",
            type: "activity.item",
            data: {
              item: requestItem(approvalStatus),
              unreadCount: 1,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            },
          },
        ],
        NOW,
      );

    const key = approvalListKey(AGENT, "pending");

    expect(approvalListOf(event("pending"), key).stale).toBe(true);
    expect(approvalListOf(event("approved"), key).stale).toBe(false);
    expect(approvalListOf(markApprovalsStale(loaded()), approvalListKey(AGENT, "all")).stale).toBe(
      true,
    );
  });

  it("keeps list membership when a restarted load's records arrive", () => {
    const key = approvalListKey(AGENT, "all");
    const first = setApprovalListLoading(initialState, key, false);
    const { generation } = approvalListOf(first, key);
    const restarted = setApprovalListLoading(first, key, false);

    const landed = landApprovalPage(
      restarted,
      key,
      { approvals: [approval(1)], users: [], nextCursor: null },
      "replace",
      generation,
    );

    expect(approvalListOf(landed, key)).toBe(approvalListOf(restarted, key));
    expect(landed.approvals.items[1]).toEqual(approval(1));
  });
});

function entry(id: number): AgentLedgerEvent {
  return {
    id,
    eventType: "mention",
    outcome: "delivered",
    createdAt: at(-id),
    roomId: 3,
    roomName: "engineering",
    actorId: 2,
    messageId: 30_000 + id,
    hop: 0,
    detail: null,
    webhookStatus: "delivered",
    webhookAttempts: 1,
    webhookLastError: null,
    external: null,
    handoffSummary: null,
    content: "Hello",
  };
}

describe("the ledger in the store", () => {
  it("lands pages in order, and marks a refused agent forbidden until a page lands", () => {
    const key = ledgerListKey(AGENT, "all");
    let state = setLedgerListLoading(initialState, key, false);

    state = setLedgerListFailed(
      state,
      key,
      AGENT,
      "Forbidden",
      true,
      ledgerListOf(state, key).generation,
      "replace",
    );

    expect(isLedgerForbidden(state, AGENT)).toBe(true);
    expect(ledgerListOf(state, key).status).toBe("error");

    state = setLedgerListLoading(state, key, false);
    state = landLedgerPage(
      state,
      key,
      AGENT,
      { events: [entry(1), entry(2)], users: [userFixture(2)], nextCursor: "next" },
      "replace",
      ledgerListOf(state, key).generation,
    );
    state = setLedgerListLoading(state, key, true);
    state = landLedgerPage(
      state,
      key,
      AGENT,
      { events: [entry(3)], users: [], nextCursor: null },
      "more",
      ledgerListOf(state, key).generation,
    );

    expect(isLedgerForbidden(state, AGENT)).toBe(false);
    expect(ledgerListOf(state, key)).toMatchObject({ ids: [1, 2, 3], nextCursor: null });
    expect(state.ledger.items[3]?.content).toBe("Hello");
  });

  it("keeps a plain failure apart from a refusal", () => {
    const key = ledgerListKey(AGENT, "suppressed");

    const state = setLedgerListFailed(
      initialState,
      key,
      AGENT,
      "Server error",
      false,
      0,
      "replace",
    );

    expect(isLedgerForbidden(state, AGENT)).toBe(false);
    expect(ledgerListOf(state, key).error).toBe("Server error");
  });
});
