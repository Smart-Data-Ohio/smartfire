import type { ApprovalDecision } from "../../src/gen/ApprovalDecision.ts";
import type { SwarmBoard } from "../../src/gen/SwarmBoard.ts";
import type { SwarmBudget } from "../../src/gen/SwarmBudget.ts";
import type { SwarmBudgetInput } from "../../src/gen/SwarmBudgetInput.ts";
import type { SwarmReport } from "../../src/gen/SwarmReport.ts";
import type { SwarmTask } from "../../src/gen/SwarmTask.ts";
import type { SwarmWork } from "../../src/gen/SwarmWork.ts";
import { conflict, forbidden, invalidFields, notFound, ok, validation } from "../http.ts";
import { booleanField, field, intField, isNumber, type Json, stringField } from "../json.ts";
import { firstId, route, type S2Context } from "../s2/context.ts";
import type { Threads } from "../s2/threads.ts";
import type { Agents } from "../s4/agents.ts";
import type { Approvals } from "../s4/approvals.ts";
import { emptyWork, holdsCapability } from "../s4/work-model.ts";
import { touchedRow, VIEWER_ID, type World } from "../seed.ts";

const DAY = 86_400_000;

const DEFAULT_BUDGET = { tokens: null, wallSecs: 3600, messages: 24, hops: 4 };

const NO_TALK = { talkCount: 0, outputCount: 0, talkLimit: 6, held: false };

type Task = { summary: SwarmTask; reports: SwarmReport[]; requires: number[] };

function budgetInput(body: Json | undefined): SwarmBudgetInput | null {
  const input = field(body, "budget");

  if (input == null) return null;

  const tokens = field(input, "tokens") == null ? null : intField(input, "tokens");
  const wallSecs = intField(input, "wallSecs");
  const messages = intField(input, "messages");
  const hops = intField(input, "hops");

  if (
    (tokens === null && field(input, "tokens") != null) ||
    (tokens ?? 0) < 0 ||
    wallSecs === null ||
    wallSecs < 1 ||
    messages === null ||
    messages < 0 ||
    hops === null ||
    hops < 0
  ) {
    throw validation("budget", "Enter positive wall seconds and non-negative whole limits");
  }

  return { tokens, wallSecs, messages, hops };
}

function freshBudget(input: SwarmBudgetInput): SwarmBudget {
  return {
    tokens: input.tokens,
    wallSecs: input.wallSecs,
    messages: input.messages,
    hops: input.hops,
    tokensLeft: input.tokens,
    wallSecsLeft: input.wallSecs,
    messagesLeft: input.messages,
    hopsLeft: input.hops,
    tokenMeter: input.tokens === null ? "unmetered" : "runner_attested",
  };
}

function cyclePath(state: Board, taskId: number, predecessor: number): number[] | null {
  const pending = [[taskId, predecessor]];
  const visited = new Set([predecessor]);

  for (const path of pending) {
    const last = path.at(-1);

    if (last === taskId) return path;

    for (const next of last === undefined ? [] : (state.tasks.get(last)?.requires ?? [])) {
      if (visited.has(next)) continue;
      visited.add(next);
      pending.push([...path, next]);
    }

    if (visited.size > 512)
      throw validation("requiresIds", "Dependency traversal exceeds 512 tasks");
  }

  return null;
}

type Board = { enabled: boolean; enrolled: Set<number>; tasks: Map<number, Task> };

export function canManageSwarm(ctx: S2Context, roomId: number | null): boolean {
  const room = roomId === null ? undefined : ctx.world().rooms.get(roomId);
  const viewer = ctx.world().users.get(VIEWER_ID);

  return (
    room?.room.kind === "board" &&
    room.memberIds.includes(VIEWER_ID) &&
    viewer?.status === "active" &&
    viewer.role !== "bot" &&
    (viewer.role === "administrator" || room.room.creatorId === VIEWER_ID)
  );
}

export function createSwarm(
  ctx: S2Context,
  agents: Agents,
  approvals: Approvals,
  threads: Threads,
) {
  const worlds = new WeakMap<World, Map<number, Board>>();

  const board = (roomId: number) => {
    const world = ctx.world();
    const room = world.rooms.get(roomId);
    const viewer = world.users.get(VIEWER_ID);

    if (
      room?.room.kind !== "board" ||
      !room.memberIds.includes(VIEWER_ID) ||
      viewer?.status !== "active" ||
      viewer.role === "bot"
    )
      throw notFound("Board not found");

    const states = worlds.get(world) ?? new Map<number, Board>();
    const state = states.get(roomId) ?? { enabled: false, enrolled: new Set(), tasks: new Map() };
    states.set(roomId, state);
    worlds.set(world, states);

    return { room, state, canManage: canManageSwarm(ctx, roomId) };
  };

  const eligible = (roomId: number, agentId: number) => {
    const row = agents.record(agentId);
    const user = row === null ? undefined : ctx.world().users.get(row.userId);
    const members = ctx.world().rooms.get(roomId)?.memberIds;

    return row?.kind === "workspace" &&
      !row.suspended &&
      user?.status === "active" &&
      members?.includes(user.id) &&
      holdsCapability(ctx.world(), roomId, agentId, "read_messages")
      ? { id: agentId, name: user.name }
      : null;
  };

  const presentTask = (state: Board, task: Task): SwarmTask => {
    const lease = task.summary.lease;

    const blockedBy = task.requires.flatMap((threadId) => {
      const parent = state.tasks.get(threadId);

      if (parent === undefined) return [];

      const report = parent.reports[0];
      const phase = parent.summary.phase;

      const reportKind =
        report?.attempt === parent.summary.attempt && phase !== "open" ? report.kind : null;

      return [
        {
          threadId,
          name: ctx.world().threads.get(threadId)?.name ?? "Retired task",
          phase,
          reportKind,
          satisfied:
            ctx.world().threads.has(threadId) && phase === "closed" && reportKind === "done",
        },
      ];
    });

    return {
      ...task.summary,
      name: ctx.world().threads.get(task.summary.taskId)?.name ?? task.summary.name,
      blockedBy,
      blocks: [...state.tasks.values()].flatMap((candidate) =>
        candidate.requires.includes(task.summary.taskId) ? [candidate.summary.taskId] : [],
      ),
      unresolvedBlockerCount: blockedBy.filter(({ satisfied }) => !satisfied).length,
      lease: state.enabled && lease !== null && lease.untilMs > ctx.now() ? lease : null,
    };
  };

  const changed = (roomId: number) => {
    const state = worlds.get(ctx.world())?.get(roomId);

    if (state === undefined) return;

    const updates = [...state.tasks.values()].flatMap((task) => {
      const thread = ctx.world().threads.get(task.summary.taskId);

      if (thread === undefined) return [];

      const summary = presentTask(state, task);
      const count = summary.unresolvedBlockerCount;

      if (summary.phase === "open" && count > 0) {
        task.summary.started = false;
        task.summary.lease = null;
      }

      const status =
        summary.phase === "closed"
          ? "done"
          : summary.phase !== "open" || summary.holdReason !== null || count > 0
            ? "blocked"
            : task.summary.started
              ? "in_progress"
              : "planned";

      const work = thread.work ?? emptyWork(thread.createdAt);

      if (work.status === status && work.unresolvedBlockerCount === count) return [];
      work.status = status;
      work.unresolvedBlockerCount = count;
      work.updatedAt = touchedRow(ctx.now(), work.updatedAt);
      thread.work = work;

      return threads.updated(thread);
    });

    ctx.publish([
      ...updates,
      { topic: `room:${roomId}`, type: "board.automations.changed", data: { roomId } },
    ]);
  };

  const settings = (roomId: number): SwarmBoard => {
    const { room, state, canManage } = board(roomId);

    const enrolledAgents = [...state.enrolled].flatMap((id) => {
      const bot = agents.record(id);
      const user = bot === null ? undefined : ctx.world().users.get(bot.userId);

      return user === undefined ? [] : [{ id, name: user.name }];
    });

    const eligibleAgents = room.memberIds.flatMap((id) => {
      const agentId = ctx.world().users.get(id)?.agent?.agentId;

      if (agentId === undefined || state.enrolled.has(agentId)) return [];

      const worker = eligible(roomId, agentId);

      return worker === null ? [] : [worker];
    });

    const byName = (a: { id: number; name: string }, b: { id: number; name: string }) =>
      a.name.localeCompare(b.name) || a.id - b.id;

    return {
      enabled: state.enabled,
      canManage,
      enrolledAgents: canManage ? enrolledAgents.sort(byName) : [],
      eligibleAgents: canManage ? eligibleAgents.sort(byName) : [],
      tasks: [...state.tasks.values()]
        .map((task) => presentTask(state, task))
        .sort((a, b) => a.taskId - b.taskId),
    };
  };

  const requireManager = (canManage: boolean) => {
    if (!canManage) throw forbidden("Managed board access denied");
  };

  const writable = (closed: boolean, locked: boolean) => {
    if (closed || locked) throw validation("base", "Only open public board posts can be managed");
  };

  const work = (taskId: number) => {
    const thread = ctx.world().threads.get(taskId);

    if (thread?.visibility !== "public" || thread.parentMessageId !== null)
      throw notFound("Managed task not found");

    const { state, canManage } = board(thread.roomId);

    return { thread, state, canManage, task: state.tasks.get(taskId) };
  };

  const detail = (taskId: number): SwarmWork => {
    const { task, state, canManage, thread } = work(taskId);

    return {
      enabled: state.enabled,
      canManage: canManage && !thread.closed && !thread.locked,
      task: task === undefined ? null : presentTask(state, task),
      reports: task?.reports ?? [],
    };
  };

  const deadline = (body: Json | undefined) => {
    const raw = field(body, "deadlineMs") ?? field(body, "deadline_ms");
    const at = raw == null ? ctx.now() + DAY : Number(raw);

    if ((raw != null && !isNumber(raw)) || !Number.isInteger(at) || at <= ctx.now())
      throw validation("deadlineMs", "The deadline must be in the future");

    return at;
  };

  const nextAttempt = (task: Task, deadlineMs: number, budget: SwarmBudgetInput | null = null) => {
    task.summary = {
      ...task.summary,
      phase: "open",
      attempt: task.summary.attempt + 1,
      lease: null,
      approvalId: null,
      holdReason: null,
      started: false,
      deadlineMs,
      budget: freshBudget(budget ?? task.summary.budget ?? DEFAULT_BUDGET),
      bureaucracy: { ...NO_TALK },
    };
  };

  const enroll = (roomId: number, agentId: number, enrolling: boolean) => {
    const { state, canManage } = board(roomId);
    requireManager(canManage);

    if (enrolling) {
      if (!state.enabled) throw conflict("Managed execution is disabled");

      if (eligible(roomId, agentId) === null)
        throw validation(
          "agentId",
          "Only active workspace agents with access to this board can enroll",
        );

      state.enrolled.add(agentId);
    } else {
      state.enrolled.delete(agentId);

      for (const task of state.tasks.values()) {
        if (task.summary.lease?.agentId === agentId) task.summary.lease = null;
      }
    }

    changed(roomId);

    return ok(settings(roomId));
  };

  return {
    routes: [
      route("GET", /^\/rooms\/(\d+)\/swarm$/, (req) => ok(settings(firstId(req)))),
      route("PUT", /^\/rooms\/(\d+)\/swarm$/, (req) => {
        const roomId = firstId(req);
        const enabled = booleanField(req.body, "enabled");

        if (enabled === null) throw validation("enabled", "must be a boolean");

        const { state, canManage } = board(roomId);
        requireManager(canManage);
        state.enabled = enabled;

        if (!enabled) {
          for (const task of state.tasks.values()) task.summary.lease = null;
        }

        changed(roomId);

        return ok(settings(roomId));
      }),
      route("POST", /^\/rooms\/(\d+)\/swarm\/agents\/(\d+)$/, (req) =>
        enroll(firstId(req), req.ids[1] ?? 0, true),
      ),
      route("DELETE", /^\/rooms\/(\d+)\/swarm\/agents\/(\d+)$/, (req) =>
        enroll(firstId(req), req.ids[1] ?? 0, false),
      ),
      route("GET", /^\/work\/(\d+)\/swarm$/, (req) => ok(detail(firstId(req)))),
      route("POST", /^\/work\/(\d+)\/swarm$/, (req) => {
        const taskId = firstId(req);
        const { thread, state, canManage, task } = work(taskId);
        requireManager(canManage);
        writable(thread.closed, thread.locked);

        if (!state.enabled || task !== undefined) throw conflict("The task cannot be opted in");

        const stakes = field(req.body, "stakes") ?? "normal";

        if (stakes !== "low" && stakes !== "normal" && stakes !== "high")
          throw validation("stakes", "must be low, normal, or high");

        state.tasks.set(taskId, {
          summary: {
            taskId,
            phase: "open",
            attempt: 1,
            stakes,
            deadlineMs: deadline(req.body),
            lease: null,
            approvalId: null,
            holdReason: null,
            started: false,
            name: thread.name,
            parentTaskId: null,
            childTaskIds: [],
            blockedBy: [],
            blocks: [],
            unresolvedBlockerCount: 0,
            budget: freshBudget(budgetInput(req.body) ?? DEFAULT_BUDGET),
            bureaucracy: { ...NO_TALK },
          },
          reports: [],
          requires: [],
        });
        changed(thread.roomId);

        return ok(detail(taskId), 201);
      }),
      route("PATCH", /^\/work\/(\d+)\/swarm$/, (req) => {
        const taskId = firstId(req);
        const { thread, state, canManage, task } = work(taskId);
        requireManager(canManage);
        writable(thread.closed, thread.locked);

        if (task === undefined) throw notFound("Managed task not found");

        if (!state.enabled || task.summary.phase !== "open") throw conflict("Task is unavailable");

        const input = budgetInput(req.body);

        if (input === null) throw validation("budget", "is required");
        task.summary.budget = freshBudget(input);
        changed(thread.roomId);

        return ok(detail(taskId));
      }),
      route("POST", /^\/work\/(\d+)\/swarm\/clear_hold$/, (req) => {
        const taskId = firstId(req);
        const { thread, state, canManage, task } = work(taskId);
        requireManager(canManage);
        writable(thread.closed, thread.locked);

        if (task === undefined) throw notFound("Managed task not found");

        if (!state.enabled || task.summary.phase !== "open") throw conflict("Task is unavailable");

        if (task.summary.bureaucracy.held) {
          task.summary.holdReason = null;
          task.summary.bureaucracy = {
            ...NO_TALK,
            talkLimit: task.summary.bureaucracy.talkLimit,
          };
          changed(thread.roomId);
        }

        return ok(detail(taskId));
      }),
      route("PUT", /^\/work\/(\d+)\/dependencies$/, (req) => {
        const taskId = firstId(req);
        const { thread, state, canManage, task } = work(taskId);
        requireManager(canManage);
        writable(thread.closed, thread.locked);

        if (task === undefined) throw notFound("Managed task not found");

        if (!state.enabled || task.summary.phase === "closed")
          throw validation(
            "requiresIds",
            "Dependencies can only be edited on active managed tasks",
          );

        const raw = field(req.body, "requiresIds");

        if (!Array.isArray(raw) || raw.length > 64)
          throw validation("requiresIds", "Choose up to 64 tasks");

        const requires = new Set<number>();

        for (const predecessor of raw) {
          if (
            !isNumber(predecessor) ||
            !Number.isSafeInteger(predecessor) ||
            !state.tasks.has(predecessor) ||
            !ctx.world().threads.has(predecessor)
          )
            throw validation("requiresIds", "Choose an active task on this board");

          const cycle = cyclePath(state, taskId, predecessor);

          if (cycle !== null) {
            return {
              status: 422,
              json: {
                error: invalidFields(
                  "These dependencies form a cycle",
                  new Map([["cyclePath", cycle.map(String)]]),
                ).error,
                cyclePath: cycle,
              },
            };
          }

          const count = [...state.tasks.values()].filter(
            (candidate) => candidate !== task && candidate.requires.includes(predecessor),
          ).length;

          if (count >= 128)
            throw validation("requiresIds", "A task can have at most 128 dependants");
          requires.add(predecessor);
        }

        task.requires = [...requires].sort((a, b) => a - b);
        changed(thread.roomId);

        return ok(detail(taskId));
      }),
      route("POST", /^\/work\/(\d+)\/swarm\/reopen$/, (req) => {
        const taskId = firstId(req);
        const expected = intField(req.body, "expectedAttempt");

        if (expected === null) throw validation("expectedAttempt", "is required");

        const { thread, canManage, task } = work(taskId);
        requireManager(canManage);
        writable(thread.closed, thread.locked);

        if (task === undefined) throw notFound("Managed task not found");

        if (task.summary.attempt !== expected) throw conflict("The task attempt changed");

        const until = deadline(req.body);
        const budget = budgetInput(req.body);

        if (task.summary.approvalId !== null)
          approvals.settle(task.summary.approvalId, "cancelled", null);

        nextAttempt(task, until, budget);
        changed(thread.roomId);

        return ok(detail(taskId));
      }),
    ],
    decide(roomId: number, approvalId: number, decision: ApprovalDecision) {
      const { state } = board(roomId);

      const task = [...state.tasks.values()].find(
        (value) => value.summary.approvalId === approvalId,
      );

      if (task === undefined) throw conflict("The task attempt changed");

      const { thread } = work(task.summary.taskId);

      if (decision === "denied") {
        writable(thread.closed, thread.locked);
        nextAttempt(task, ctx.now() + DAY);
      } else {
        task.summary = { ...task.summary, phase: "closed", approvalId: null };
      }

      changed(roomId);
    },
    claim(taskId: number, workerId: number) {
      const { thread, state, task } = work(taskId);
      const worker = eligible(thread.roomId, workerId);

      if (worker === null || !state.enabled || !state.enrolled.has(workerId)) throw forbidden();

      if (task === undefined) throw notFound("Managed task not found");

      if (
        task.summary.phase !== "open" ||
        task.summary.holdReason !== null ||
        presentTask(state, task).lease !== null ||
        presentTask(state, task).unresolvedBlockerCount > 0 ||
        task.summary.deadlineMs <= ctx.now()
      )
        throw conflict("Task is unavailable");

      task.summary.started = true;
      task.summary.lease = {
        agentId: worker.id,
        agentName: worker.name,
        untilMs: Math.min(ctx.now() + 60_000, task.summary.deadlineMs),
      };
      changed(thread.roomId);
    },
    talk(taskId: number, workerId: number) {
      const { thread, state, task } = work(taskId);

      if (
        !state.enabled ||
        !state.enrolled.has(workerId) ||
        eligible(thread.roomId, workerId) === null
      )
        throw forbidden();

      if (task === undefined || task.summary.phase !== "open")
        throw conflict("Task is unavailable");
      const counters = task.summary.bureaucracy;

      if (counters.held) throw validation("base", "bureaucracy_hold");
      counters.talkCount++;

      if (counters.talkCount - counters.outputCount > counters.talkLimit) {
        counters.held = true;
        task.summary.holdReason = "bureaucracy";
      }

      changed(thread.roomId);
    },
    report(taskId: number, workerId: number, input: Json | undefined) {
      const { thread, state, task } = work(taskId);
      const body = stringField(input, "body");
      const kind = stringField(input, "kind") ?? "done";

      if (
        body === null ||
        (kind !== "done" &&
          kind !== "blocked" &&
          kind !== "infeasible" &&
          kind !== "partial" &&
          kind !== "failed")
      )
        throw validation("report", "Expected a report kind and body");
      const needsEvidence = kind === "infeasible" || kind === "partial";
      const raw = field(input, "evidence");
      const obstacle = stringField(raw, "obstacle");
      const attempted = stringField(raw, "attempted");
      const alternatives = stringField(raw, "alternatives");

      if (needsEvidence && (!obstacle || !attempted || !alternatives))
        throw validation("evidence", "Evidence requires an obstacle, attempts and alternatives");

      if (task === undefined || presentTask(state, task).lease?.agentId !== workerId)
        throw conflict("The worker no longer holds this lease");

      const reportId = task.reports.length + 1;
      task.reports.unshift({
        id: reportId,
        attempt: task.summary.attempt,
        kind,
        body,
        evidence:
          obstacle && attempted && alternatives ? { obstacle, attempted, alternatives } : null,
        submittedMs: ctx.now(),
      });
      task.summary = {
        ...task.summary,
        lease: null,
        holdReason: null,
        bureaucracy: {
          ...task.summary.bureaucracy,
          outputCount: task.summary.bureaucracy.outputCount + 1,
          held: false,
        },
      };

      if (kind === "blocked") {
        task.summary.holdReason = "agent_reported_blocker";
      } else if (needsEvidence || (kind === "done" && task.summary.stakes === "high")) {
        const approval = approvals.request(
          workerId,
          "swarm.review_report",
          "Review a managed task report",
          thread.roomId,
          taskId,
        );

        task.summary.phase = "review";
        task.summary.approvalId = approval.id;
      } else if (kind === "done") {
        task.summary.phase = "closed";
      }

      changed(thread.roomId);
    },
  };
}
