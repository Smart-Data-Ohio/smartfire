import { afterEach, describe, expect, it } from "@effect/vitest";
import { Deferred, Effect, Exit, Fiber } from "effect";
import { Conflict, Forbidden, NotFound, Validation } from "../api/errors.ts";
import { FakeApi, meFixture } from "../api/testing.ts";
import type { AgentApproval } from "../gen/AgentApproval.ts";
import { approvalListKey, approvalListOf } from "../store/approvals.ts";
import { isLedgerForbidden, ledgerListKey, ledgerListOf } from "../store/ledger.ts";
import { mutations, store } from "../store/store.ts";
import * as approvals from "./approval-actions.ts";
import * as ledger from "./ledger-actions.ts";

const AGENT = 9;

const pending: AgentApproval = {
  id: 100,
  agentId: AGENT,
  agentUserId: AGENT,
  roomId: 3,
  roomName: "engineering",
  action: "github.merge_pull_request",
  summary: "Merge PR #318 into main",
  status: "pending",
  expiresAt: "2026-10-08T16:30:00.000Z",
  createdAt: "2026-10-06T16:30:00.000Z",
  decidedById: null,
  decidedAt: null,
  decisionNote: null,
  githubLogin: "ember-bot",
  fizzyUserName: null,
  outgoingTexts: [],
  adminOnly: true,
  approvable: true,
  deniable: true,
  updatedAt: "2026-10-06T16:30:00.000000Z",
};

/** The viewer (Ada, user 7) with the agent's pending list loaded. */
const withPending = Effect.gen(function* () {
  const fake = yield* FakeApi;

  mutations.setMe(meFixture);
  yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
    Effect.succeed({ approvals: [pending], users: [], nextCursor: null }),
  );
  yield* approvals.load(AGENT, "pending");

  return fake;
});

function pendingIds(): readonly number[] {
  return approvalListOf(store.getState(), approvalListKey(AGENT, "pending")).ids;
}

describe("approval actions", () => {
  afterEach(() => mutations.reset());

  describe("a next page and a reload of the same list", () => {
    const row = (id: number): AgentApproval => ({ ...pending, id, summary: `Request ${id}` });
    const allKey = approvalListKey(AGENT, "all");
    const all = () => approvalListOf(store.getState(), allKey);

    /** All holds 105 and 104 with more after 104; 106 arrived since. */
    const held = Effect.gen(function* () {
      const fake = yield* FakeApi;

      mutations.setMe(meFixture);
      yield* fake.reply(`GET /agents/${AGENT}/approvals`, {
        approvals: [row(105), row(104)],
        users: [],
        nextCursor: "c104",
      });
      yield* approvals.load(AGENT, "all");

      const reloadStarted = yield* Deferred.make<void>();
      const reloadGate = yield* Deferred.make<void>();
      const moreStarted = yield* Deferred.make<void>();
      const moreGate = yield* Deferred.make<void>();

      yield* fake.route(`GET /agents/${AGENT}/approvals`, (request) => {
        const before = request.query?.before ?? null;

        if (before === null) {
          return Deferred.succeed(reloadStarted, undefined).pipe(
            Effect.andThen(Deferred.await(reloadGate)),
            Effect.as({ approvals: [row(106), row(105)], users: [], nextCursor: "c105" }),
          );
        }

        return Deferred.succeed(moreStarted, undefined).pipe(
          Effect.andThen(Deferred.await(moreGate)),
          Effect.as({
            approvals: before === "c105" ? [row(104), row(103)] : [row(103)],
            users: [],
            nextCursor: null,
          }),
        );
      });

      const befores = fake.requests.pipe(
        Effect.map((requests) =>
          requests.flatMap((request) =>
            request.path === `/agents/${AGENT}/approvals` ? [request.query?.before ?? null] : [],
          ),
        ),
      );

      return { reloadStarted, reloadGate, moreStarted, moreGate, befores };
    });

    it.effect("a next page asked for during a reload waits for it and pages from its cursor", () =>
      Effect.gen(function* () {
        const { reloadStarted, reloadGate, moreStarted, moreGate, befores } = yield* held;

        const reloading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

        yield* Deferred.await(reloadStarted);

        const paging = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));
        // The pager asks again on every render meanwhile; one page waits.
        const again = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

        yield* Effect.yieldNow;
        yield* Fiber.join(again);
        expect(yield* befores).toEqual([null, null]);

        yield* Deferred.succeed(reloadGate, undefined);
        yield* Fiber.join(reloading);
        yield* Deferred.await(moreStarted);

        expect(all().ids).toEqual([106, 105]);
        expect(yield* befores).toEqual([null, null, "c105"]);

        yield* Deferred.succeed(moreGate, undefined);
        yield* Fiber.join(paging);

        expect(all()).toMatchObject({ ids: [106, 105, 104, 103], nextCursor: null });
        expect(yield* befores).toEqual([null, null, "c105"]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );

    it.effect("a next page waiting on a reload that fails pages from the list it kept", () =>
      Effect.gen(function* () {
        const fake = yield* FakeApi;
        const { reloadStarted, reloadGate, moreGate, befores } = yield* held;

        yield* fake.route(`GET /agents/${AGENT}/approvals`, (request) =>
          (request.query?.before ?? null) === null
            ? Deferred.succeed(reloadStarted, undefined).pipe(
                Effect.andThen(Deferred.await(reloadGate)),
                Effect.andThen(Effect.fail(new Conflict({ message: "Try again" }))),
              )
            : Effect.succeed({ approvals: [row(103)], users: [], nextCursor: null }),
        );

        const reloading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

        yield* Deferred.await(reloadStarted);

        const paging = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

        yield* Effect.yieldNow;
        expect(yield* befores).toEqual([null, null]);

        yield* Deferred.succeed(reloadGate, undefined);
        yield* Deferred.succeed(moreGate, undefined);
        yield* Fiber.join(reloading);
        // The waiter settles, and the failed reload left the held rows and their cursor.
        yield* Fiber.join(paging);

        expect(all()).toMatchObject({ ids: [105, 104, 103], nextCursor: null });
        expect(yield* befores).toEqual([null, null, "c104"]);
        expect(store.getState().freshness.reads).toEqual({});
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );

    it.effect("an interrupted waiter lets the next page asked for wait in its place", () =>
      Effect.gen(function* () {
        const { reloadStarted, reloadGate, moreStarted, moreGate, befores } = yield* held;

        const reloading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

        yield* Deferred.await(reloadStarted);

        const interrupted = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

        yield* Effect.yieldNow;
        yield* Fiber.interrupt(interrupted);

        // The pager unmounted and mounted again while the reload is still out.
        const paging = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

        yield* Effect.yieldNow;
        expect(yield* befores).toEqual([null, null]);

        yield* Deferred.succeed(reloadGate, undefined);
        yield* Fiber.join(reloading);
        yield* Deferred.await(moreStarted);
        expect(yield* befores).toEqual([null, null, "c105"]);

        yield* Deferred.succeed(moreGate, undefined);
        yield* Fiber.join(paging);

        expect(all()).toMatchObject({ ids: [106, 105, 104, 103], nextCursor: null });
        expect(store.getState().freshness.reads).toEqual({});
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );

    it.effect("retiring the list's reads releases its waiter, and a later reload goes ahead", () =>
      Effect.gen(function* () {
        const { reloadStarted, reloadGate, moreStarted, moreGate, befores } = yield* held;

        const reloading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

        yield* Deferred.await(reloadStarted);

        const paging = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

        yield* Effect.yieldNow;
        // The filter changed (or the tab unmounted): the view retires the list's reads.
        mutations.retireReads(`approvals:${allKey}`);
        yield* Deferred.await(moreStarted);
        expect(yield* befores).toEqual([null, null, "c104"]);

        yield* Deferred.succeed(moreGate, undefined);
        yield* Fiber.join(paging);
        yield* Deferred.succeed(reloadGate, undefined);
        yield* Fiber.join(reloading);

        // The retired reload merged its records but not its membership.
        expect(all()).toMatchObject({ ids: [105, 104, 103], nextCursor: null });
        expect(store.getState().approvals.items[106]).toBeDefined();

        // Shown again: a new reload replaces the list, and its next page follows.
        yield* approvals.load(AGENT, "all");
        expect(all()).toMatchObject({ ids: [106, 105], nextCursor: "c105" });
        yield* approvals.loadMore(AGENT, "all");
        expect(all()).toMatchObject({ ids: [106, 105, 104, 103], nextCursor: null });
        expect(yield* befores).toEqual([null, null, "c104", null, "c105"]);
        expect(store.getState().freshness.reads).toEqual({});
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );

    for (const first of ["next page", "reload"] as const) {
      it.effect(`a reload started during a next page wins when the ${first} lands first`, () =>
        Effect.gen(function* () {
          const { reloadStarted, reloadGate, moreStarted, moreGate } = yield* held;

          const paging = yield* Effect.forkChild(approvals.loadMore(AGENT, "all"));

          yield* Deferred.await(moreStarted);

          const reloading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

          yield* Deferred.await(reloadStarted);

          if (first === "next page") {
            yield* Deferred.succeed(moreGate, undefined);
            yield* Fiber.join(paging);
            yield* Deferred.succeed(reloadGate, undefined);
            yield* Fiber.join(reloading);
          } else {
            yield* Deferred.succeed(reloadGate, undefined);
            yield* Fiber.join(reloading);
            yield* Deferred.succeed(moreGate, undefined);
            yield* Fiber.join(paging);
          }

          // The page from the replaced cursor (after 104) never lands under the reloaded rows.
          expect(all()).toMatchObject({ ids: [106, 105], nextCursor: "c105", loadingMore: false });
          expect(store.getState().approvals.items[103]).toBeDefined();
          expect(store.getState().freshness.reads).toEqual({});
        }).pipe(Effect.provide(FakeApi.layerClient)),
      );
    }
  });

  it.effect("keeps an event's presentation fields after a delayed tied page", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ approvals: [pending], users: [], nextCursor: null }),
        ),
      );

      const loading = yield* Effect.forkChild(approvals.load(AGENT, "pending"));

      yield* Deferred.await(started);
      mutations.applyEvents(
        [
          {
            seq: 1,
            topic: "user:7",
            type: "approval.updated",
            data: {
              approval: { ...pending, roomName: null, approvable: false, deniable: false },
              users: [],
            },
          },
        ],
        0,
      );
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(loading);

      expect(store.getState().approvals.items[100]).toMatchObject({
        roomName: null,
        approvable: false,
        deniable: false,
      });
      expect(store.getState().freshness.reads).toEqual({});
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keeps freshly read presentation when a delayed decision reply lands", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      const reply = {
        ...pending,
        status: "approved" as const,
        decidedById: 7,
        decidedAt: "2026-10-06T16:31:00.000Z",
        updatedAt: "2026-10-06T16:31:00.000000Z",
      };

      yield* fake.route("PATCH /agent_approvals/100", () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as(reply),
        ),
      );

      const deciding = yield* Effect.forkChild(approvals.decide(100, "approved", null));

      yield* Deferred.await(started);
      yield* fake.reply(`GET /agents/${AGENT}/approvals`, {
        approvals: [{ ...pending, roomName: null, approvable: false, deniable: false }],
        users: [],
        nextCursor: null,
      });
      yield* approvals.load(AGENT, "all");
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(deciding);

      expect(store.getState().approvals.items[100]).toMatchObject({
        status: "approved",
        roomName: null,
        approvable: false,
        deniable: false,
      });
      expect(store.getState().approvals.overlays[100]).toBeUndefined();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a live Approved member after a late empty reload without another GET", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      const decided: AgentApproval = {
        ...pending,
        status: "approved",
        decidedAt: "2026-10-06T16:31:00.000Z",
        updatedAt: "2026-10-06T16:31:00.000000Z",
      };

      yield* fake.reply(`GET /agents/${AGENT}/approvals`, {
        approvals: [],
        users: [],
        nextCursor: null,
      });
      yield* approvals.load(AGENT, "approved");
      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ approvals: [], users: [], nextCursor: null }),
        ),
      );

      const loading = yield* Effect.forkChild(approvals.load(AGENT, "approved"));

      yield* Deferred.await(started);
      mutations.applyEvents(
        [
          {
            seq: 1,
            topic: "user:7",
            type: "approval.updated",
            data: { approval: decided, users: [] },
          },
        ],
        0,
      );
      yield* fake.route(`GET /agents/${AGENT}/approvals`, () => {
        expect(approvalListOf(store.getState(), approvalListKey(AGENT, "approved")).ids).toEqual([
          100,
        ]);

        return Effect.succeed({ approvals: [decided], users: [], nextCursor: null });
      });
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(loading);

      expect(approvalListOf(store.getState(), approvalListKey(AGENT, "approved")).ids).toEqual([
        100,
      ]);
      expect((yield* fake.requests).length).toBe(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep Pending's last loaded row after a late All page and page before it", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();

      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ approvals: [{ ...pending, id: 51 }], users: [], nextCursor: null }),
        ),
      );

      const loading = yield* Effect.forkChild(approvals.load(AGENT, "all"));

      yield* Deferred.await(started);
      yield* fake.reply(`GET /agents/${AGENT}/approvals`, {
        approvals: Array.from({ length: 50 }, (_, index) => ({ ...pending, id: 100 - index })),
        users: [],
        nextCursor: "51",
      });
      yield* approvals.load(AGENT, "pending");
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(loading);

      expect(pendingIds()).toEqual(Array.from({ length: 50 }, (_, index) => 100 - index));

      yield* fake.reply(`GET /agents/${AGENT}/approvals`, {
        approvals: [{ ...pending, id: 50 }],
        users: [],
        nextCursor: null,
      });
      yield* approvals.loadMore(AGENT, "pending");

      expect(pendingIds().slice(-2)).toEqual([51, 50]);
      expect((yield* fake.requests).at(-1)?.query?.before).toBe("51");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  for (const refusal of [
    ...["approved", "denied", "cancelled"].map((status) => {
      const message = `Request is already ${status}`;

      return new Validation({ message, fields: { base: [message] } });
    }),
    new Validation({ message: "Request has expired", fields: { base: ["Request has expired"] } }),
    new Validation({
      message: "Decision note is too long (maximum is 200 characters)",
      fields: { base: ["Decision note is too long (maximum is 200 characters)"] },
    }),
    new Validation({ message: "A different validation refusal", fields: {} }),
    new Conflict({ message: "This request changed" }),
    new NotFound({ message: "Not found" }),
  ]) {
    it.effect(`refetch the decided copy after ${refusal._tag}: ${refusal.message}`, () =>
      Effect.gen(function* () {
        const fake = yield* withPending;

        const decided: AgentApproval = {
          ...pending,
          status: refusal.message.includes("expired") ? "expired" : "denied",
          decidedById: refusal.message.includes("expired") ? null : 4,
          updatedAt: "2026-10-06T16:31:00.000000Z",
          decidedAt: refusal.message.includes("expired") ? null : "2026-10-06T16:31:00.000Z",
        };

        yield* fake.route("PATCH /agent_approvals/100", () => Effect.fail(refusal));
        yield* fake.route(`GET /agents/${AGENT}/approvals`, (request) =>
          Effect.succeed({
            approvals: request.query?.status === "pending" ? [] : [decided],
            users: [],
            nextCursor: null,
          }),
        );

        const mark = store.getState().tasks.mark;
        const error = yield* Effect.flip(approvals.decide(100, "approved", null));

        expect(store.getState().tasks.mark).toBeGreaterThan(mark);
        expect(error).toBe(refusal);
        expect(store.getState().approvals.items[100]).toEqual(decided);
        expect(pendingIds()).toEqual([]);
        expect(
          (yield* fake.requests)
            .filter((request) => request.method === "GET")
            .map((request) => request.query?.status ?? null),
        ).toEqual(["pending", null, "pending"]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
    );
  }

  it.effect("show a decision at once, then land the server's copy", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const gate = yield* Deferred.make<void>();

      const reply: AgentApproval = {
        ...pending,
        status: "approved",
        decidedById: 7,
        decidedAt: "2026-10-06T16:31:00.000Z",
        updatedAt: "2026-10-06T16:31:00.000000Z",
        decisionNote: "Ship it",
      };

      yield* fake.route("PATCH /agent_approvals/100", (request) => {
        expect(request.body).toEqual({ decision: "approved", note: "Ship it" });

        return Deferred.await(gate).pipe(Effect.as(reply));
      });

      const mark = store.getState().tasks.mark;
      const deciding = yield* Effect.forkChild(approvals.decide(100, "approved", "Ship it"));

      yield* Effect.yieldNow;

      expect(store.getState().approvals.items[100]).toMatchObject({
        status: "approved",
        decidedById: 7,
      });
      expect(pendingIds()).toEqual([]);

      yield* Deferred.succeed(gate, undefined);

      const decided = yield* Fiber.join(deciding);

      expect(store.getState().tasks.mark).toBeGreaterThan(mark);
      expect(decided.decidedAt).toBe(reply.decidedAt);
      expect(store.getState().approvals.items[100]?.decidedAt).toBe(reply.decidedAt);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("refreshes the Tasks badge when a decision is interrupted", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const mark = store.getState().tasks.mark;
      const started = yield* Deferred.make<void>();

      yield* fake.route("PATCH /agent_approvals/100", () =>
        Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
      );
      const deciding = yield* Effect.forkChild(approvals.decide(100, "approved", null));

      yield* Deferred.await(started);
      yield* Fiber.interrupt(deciding);
      expect(store.getState().tasks.mark).toBeGreaterThan(mark);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("put a refused decision back, and fail with the server's error", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;

      yield* fake.route("PATCH /agent_approvals/100", () =>
        Effect.fail(
          new Forbidden({ message: "Only an administrator can approve GitHub write actions" }),
        ),
      );

      const exit = yield* Effect.exit(approvals.decide(100, "approved", null));

      expect(Exit.isFailure(exit)).toBe(true);
      expect(store.getState().approvals.items[100]).toEqual(pending);
      expect(pendingIds()).toEqual([100]);

      expect((yield* fake.requests).filter((request) => request.method === "GET").length).toBe(1);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("returns a successful decision while its one fallback page load is held", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();
      const returned = yield* Deferred.make<AgentApproval>();

      const reply: AgentApproval = {
        ...pending,
        status: "approved",
        updatedAt: "2026-10-06T16:29:00.000000Z",
      };

      yield* fake.reply("PATCH /agent_approvals/100", reply);
      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ approvals: [{ ...pending, id: 200 }], users: [], nextCursor: "older" }),
        ),
      );

      const deciding = yield* Effect.forkChild(
        approvals
          .decide(100, "approved", null)
          .pipe(Effect.tap((decided) => Deferred.succeed(returned, decided))),
      );

      yield* Deferred.await(started);

      const returnedBeforeLoad = yield* Deferred.isDone(returned);

      yield* Deferred.succeed(gate, undefined);

      const result = yield* Effect.exit(Fiber.join(deciding));

      yield* Effect.yieldNow;

      expect(returnedBeforeLoad).toBe(true);
      expect(Exit.isSuccess(result)).toBe(true);
      expect(store.getState().approvals.items[100]?.status).toBe("approved");
      expect(store.getState().approvals.overlays[100]).toBeDefined();
      expect(approvalListOf(store.getState(), approvalListKey(AGENT, "all"))).toMatchObject({
        status: "ready",
        ids: [200],
        nextCursor: "older",
      });
      expect(
        (yield* fake.requests)
          .filter((request) => request.method === "GET")
          .map((request) => request.query?.status ?? null),
      ).toEqual(["pending", null]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keeps a successful decision when its one background fallback load fails", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const loaded = yield* Deferred.make<void>();

      const reply: AgentApproval = {
        ...pending,
        status: "approved",
        updatedAt: "2026-10-06T16:29:00.000000Z",
      };

      yield* fake.reply("PATCH /agent_approvals/100", reply);
      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(loaded, undefined).pipe(
          Effect.andThen(Effect.fail(new Forbidden({ message: "Approvals are unavailable" }))),
        ),
      );

      const decided = yield* approvals.decide(100, "approved", null);

      yield* Deferred.await(loaded);
      yield* Effect.yieldNow;

      expect(decided).toEqual(reply);
      expect(store.getState().approvals.items[100]?.status).toBe("approved");
      expect(approvalListOf(store.getState(), approvalListKey(AGENT, "all"))).toMatchObject({
        status: "error",
        error: "Approvals are unavailable",
      });
      expect((yield* fake.requests).filter((request) => request.method === "GET")).toHaveLength(2);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a newer copy that arrived meanwhile, and reload after a 404", () =>
    Effect.gen(function* () {
      const fake = yield* withPending;
      const gate = yield* Deferred.make<void>();

      const elsewhere: AgentApproval = {
        ...pending,
        status: "denied",
        decidedById: 4,
        updatedAt: "2026-10-06T16:31:00.000000Z",
      };

      yield* fake.route("PATCH /agent_approvals/100", () =>
        Deferred.await(gate).pipe(
          Effect.andThen(Effect.fail(new NotFound({ message: "Not found" }))),
        ),
      );

      const deciding = yield* Effect.forkChild(
        Effect.exit(approvals.decide(100, "approved", null)),
      );

      yield* Effect.yieldNow;
      mutations.applyApproval(elsewhere);
      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(deciding);

      expect(store.getState().approvals.items[100]).toEqual(elsewhere);
      expect(approvalListOf(store.getState(), approvalListKey(AGENT, "pending")).stale).toBe(false);
      expect(pendingIds()).toEqual([]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("a new request that arrives while a list loads", () => {
  afterEach(() => mutations.reset());

  it.effect("keeps the list stale when the older page lands, so it loads again", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;
      const started = yield* Deferred.make<void>();
      const gate = yield* Deferred.make<void>();
      const key = approvalListKey(AGENT, "pending");

      mutations.setMe(meFixture);
      yield* fake.route(`GET /agents/${AGENT}/approvals`, () =>
        Deferred.succeed(started, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.as({ approvals: [pending], users: [], nextCursor: null }),
        ),
      );

      const loading = yield* Effect.forkChild(approvals.load(AGENT, "pending"));

      yield* Deferred.await(started);

      // A new request publishes only its activity item, after the page was read.
      mutations.applyEvents(
        [
          {
            seq: 1,
            topic: "user",
            type: "activity.item",
            data: {
              item: {
                id: 1,
                eventType: "agent_approval_request",
                state: "unread",
                readAt: null,
                handledAt: null,
                createdAt: pending.createdAt,
                updatedAt: pending.createdAt,
                source: {
                  sourceType: "agent_approval",
                  sourceId: 101,
                  roomId: 3,
                  threadId: null,
                  messageId: null,
                  eventId: null,
                  creatorId: AGENT,
                  title: "engineering",
                  body: "Deploy to production",
                  occurredAt: pending.createdAt,
                  approvalStatus: "pending",
                  budgetCap: null,
                  path: "/",
                },
              },
              unreadCount: 1,
              unreadRevision: 1,
              evaluatedAt: "2026-10-10T12:00:00.000000000Z",
            },
          },
        ],
        Date.now(),
      );

      yield* Deferred.succeed(gate, undefined);
      yield* Fiber.join(loading);

      expect(approvalListOf(store.getState(), key)).toMatchObject({
        status: "ready",
        ids: [100],
        stale: true,
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});

describe("ledger actions", () => {
  afterEach(() => mutations.reset());

  it.effect("mark a refused ledger forbidden, and open it again once a page lands", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.route(`GET /agents/${AGENT}/events`, () =>
        Effect.fail(new Forbidden({ message: "Only an administrator or its owner" })),
      );
      yield* ledger.load(AGENT, "all");

      expect(isLedgerForbidden(store.getState(), AGENT)).toBe(true);

      yield* fake.route(`GET /agents/${AGENT}/events`, () =>
        Effect.succeed({ events: [], users: [], nextCursor: null }),
      );
      yield* ledger.load(AGENT, "all");

      expect(isLedgerForbidden(store.getState(), AGENT)).toBe(false);
      expect(ledgerListOf(store.getState(), ledgerListKey(AGENT, "all")).status).toBe("ready");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
