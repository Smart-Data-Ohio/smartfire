/**
 * The viewer's Tasks: `GET /tasks`, `/tasks/unread`, `/tasks/:id`, `POST /tasks/read`,
 * `/tasks/:id/actions` and `/tasks/:id/move`, and `tasks.changed`. The seed has agents ask for a
 * choice in a thread, for several in a direct message, and for a reply in a room the viewer has
 * left, with two closed items in the archive. Pending approvals come from approvals.ts.
 */
import type { TaskActionKind } from "../../src/gen/TaskActionKind.ts";
import type { TaskActionResult } from "../../src/gen/TaskActionResult.ts";
import type { TaskAnswer } from "../../src/gen/TaskAnswer.ts";
import type { TaskBlock } from "../../src/gen/TaskBlock.ts";
import type { TaskClosureReason } from "../../src/gen/TaskClosureReason.ts";
import type { TaskDestination } from "../../src/gen/TaskDestination.ts";
import type { TaskDetail } from "../../src/gen/TaskDetail.ts";
import type { TaskItem } from "../../src/gen/TaskItem.ts";
import type { TaskList } from "../../src/gen/TaskList.ts";
import type { TaskMessage } from "../../src/gen/TaskMessage.ts";
import type { TaskOption } from "../../src/gen/TaskOption.ts";
import type { TaskOrder } from "../../src/gen/TaskOrder.ts";
import type { TaskSort } from "../../src/gen/TaskSort.ts";
import type { TaskSource } from "../../src/gen/TaskSource.ts";
import type { TaskUnread } from "../../src/gen/TaskUnread.ts";
import { conflict, headerOf, notFound, ok } from "../http.ts";
import { field, intField, isNumber, type Json, stringArrayField, stringField } from "../json.ts";
import { firstId, type Route, route, type RouteRequest, type S2Context } from "../s2/context.ts";
import { iso, locate, plainDraft } from "../s2/model.ts";
import { MESSAGE_IDS, THREAD_IDS } from "../s2/seed.ts";
import type { Threads } from "../s2/threads.ts";
import { oneOf } from "../s3/model.ts";
import { type RoomRecord, ROOM_IDS, VIEWER_ID } from "../seed.ts";
import { AGENT_IDS, HIDDEN_ROOM } from "./agents.ts";
import type { Approvals } from "./approvals.ts";
import { validation } from "./http.ts";

const MINUTE = 60_000;

const HOUR = 60 * MINUTE;

const DAY = 24 * HOUR;

/** Items made at run time count up from here. */
const FIRST_LIVE_TASK_ID = 100;

const SORTS: readonly TaskSort[] = ["manual", "latest", "channel", "agent"];

const ACTIONS: readonly TaskActionKind[] = ["answer", "done", "dismiss", "restore"];

const CLOSES: Record<Exclude<TaskActionKind, "restore">, TaskClosureReason> = {
  answer: "answered",
  done: "done",
  dismiss: "dismissed",
};

/** The seeded items the tests name. */
export const TASK_IDS = { limit: 1, upgrades: 2, oncall: 3, notes: 4, retro: 5 } as const;

/** Where an answer goes, as the server keeps it. */
interface Place {
  readonly roomId: number | null;
  readonly threadId: number | null;
  readonly messageId: number | null;
}

const DIRECT: Place = { roomId: null, threadId: null, messageId: null };

interface TaskRecord {
  readonly id: number;
  readonly agentId: number;
  readonly title: string;
  readonly description: string | null;
  readonly blocks: readonly TaskBlock[];
  readonly options: readonly TaskOption[];
  readonly multiple: boolean;
  readonly place: Place;
  readonly createdAt: number;
  rank: number;
  version: number;
  unread: boolean;
  closureReason: TaskClosureReason | null;
  closedAt: number | null;
  answer: TaskAnswer | null;
  updatedAt: number;
}

type TaskSeed = Pick<TaskRecord, "id" | "agentId" | "title" | "createdAt"> &
  Partial<Omit<TaskRecord, "rank" | "version" | "updatedAt">>;

/** The Tasks module. */
export interface Tasks {
  readonly routes: readonly Route[];
  /** Seeds the items into a fresh store. */
  seed(): void;
  /** Ember asks something new, answered in its direct message. */
  propose(title: string, optionLabels: readonly string[]): TaskItem;
}

/** Creates the Tasks module. */
export function createTasks(ctx: S2Context, approvals: Approvals, threads: Threads): Tasks {
  let records = new Map<number, TaskRecord>();
  let receipts = new Map<string, { readonly payload: string; readonly result: TaskActionResult }>();
  let nextId = FIRST_LIVE_TASK_ID;
  let orderVersion = 1;

  const changed = () =>
    ctx.publish([{ topic: "user", type: "tasks.changed", data: { ownerId: VIEWER_ID } }]);

  const recordOr404 = (id: number) => {
    const record = records.get(id);

    if (record === undefined) throw notFound("Task not found");

    return record;
  };

  // --- presenting ---

  const roomOf = (roomId: number): RoomRecord | null => {
    const record = ctx.world().rooms.get(roomId);

    return record?.memberIds.includes(VIEWER_ID) === true ? record : null;
  };

  const directWith = (agentId: number): RoomRecord | null =>
    [...ctx.world().rooms.values()].find(
      (record) =>
        record.room.kind === "direct" &&
        record.memberIds.length === 2 &&
        record.memberIds.includes(agentId),
    ) ?? null;

  const destination = ({ agentId, place }: TaskRecord): TaskDestination => {
    const { roomId, threadId, messageId } = place;

    if (roomId === null) {
      return {
        ...DIRECT,
        kind: "dm",
        available: true,
        roomId: directWith(agentId)?.room.id ?? null,
        roomName: null,
      };
    }

    const kind = messageId === null ? "room" : "thread";
    const room = roomOf(roomId);

    return room === null
      ? { ...DIRECT, kind, available: false, roomName: null }
      : { kind, available: true, roomId, roomName: ctx.displayName(room), threadId, messageId };
  };

  const source = (messageId: number): TaskSource => {
    const at = locate(ctx.world(), messageId);

    if (at === null || roomOf(at.room.room.id) === null) {
      return { messageId, available: false, preview: null };
    }

    return {
      messageId,
      available: true,
      preview: {
        creatorId: at.message.creatorId,
        roomId: at.message.roomId,
        roomName: ctx.displayName(at.room),
        threadId: at.message.threadId,
        body: at.message.markdownSource ?? "",
        createdAt: at.message.createdAt,
      },
    };
  };

  const present = (record: TaskRecord): TaskItem => ({
    id: record.id,
    agentUserId: record.agentId,
    title: record.title,
    description: record.description,
    blocks: [...record.blocks],
    sources: [
      ...new Set(record.blocks.flatMap((block) => (block.type === "quote" ? block.messageId : []))),
    ].map(source),
    options: [...record.options],
    multiple: record.multiple,
    destination: destination(record),
    state: record.closureReason === null ? "open" : "closed",
    closureReason: record.closureReason,
    answer: record.closureReason === "answered" ? record.answer : null,
    version: record.version,
    unread: record.unread,
    createdAt: iso(record.createdAt),
    updatedAt: iso(record.updatedAt),
    closedAt: record.closedAt === null ? null : iso(record.closedAt),
  });

  const usersOf = (items: readonly TaskItem[]) =>
    items.flatMap((item) => [
      item.agentUserId,
      ...item.sources.flatMap((each) => each.preview?.creatorId ?? []),
    ]);

  // --- reads ---

  const isOpen = (record: TaskRecord) => record.closureReason === null;

  const unread = (): TaskUnread => {
    const open = [...records.values()].filter(isOpen);

    return {
      unread: open.filter((record) => record.unread).length,
      open: open.length,
      pendingApprovals: approvals.pending().length,
    };
  };

  const keyOf = (record: TaskRecord, sort: TaskSort): string | number => {
    switch (sort) {
      case "manual":
        return record.rank;
      case "latest":
        return record.closedAt ?? record.createdAt;
      case "channel":
        return destination(record).roomName?.toLowerCase() ?? "";
      case "agent":
        return ctx.world().users.get(record.agentId)?.name.toLowerCase() ?? "";
    }
  };

  const list = (query: URLSearchParams): TaskList => {
    const archived = query.get("archived") === "true";
    const sort = oneOf(query.get("sort"), SORTS, "manual");
    const fallback = sort === "latest" ? "desc" : "asc";
    const turn = (query.get("direction") ?? fallback) === "desc" ? -1 : 1;

    const items = [...records.values()]
      .filter((record) => isOpen(record) !== archived)
      .sort((left, right) => {
        const [a, b] = [keyOf(left, sort), keyOf(right, sort)];

        return a < b ? -turn : a > b ? turn : left.rank - right.rank;
      })
      .map(present);

    const pending = approvals.pending();
    const { open, pendingApprovals } = unread();

    return {
      items,
      approvals: pending,
      counts: { open, archived: records.size - open, pendingApprovals },
      orderVersion,
      users: ctx.usersFor([...usersOf(items), ...pending.map((approval) => approval.agentUserId)]),
    };
  };

  const detail = (taskId: number): TaskDetail => {
    const item = present(recordOr404(taskId));

    return { item, users: ctx.usersFor(usersOf([item])) };
  };

  // --- writes ---

  const markRead = (body: Json | undefined): TaskUnread => {
    const raw = field(body, "ids");

    if (!Array.isArray(raw) || !raw.every(isNumber) || raw.length > 200) {
      throw validation("ids", "must be at most 200 ids");
    }

    const seen = raw.flatMap((id) => records.get(id) ?? []).filter((record) => record.unread);

    for (const record of seen) record.unread = false;

    if (seen.length > 0) changed();

    return unread();
  };

  /** Posts the answer where it goes. */
  const post = (record: TaskRecord, markdown: string): TaskMessage => {
    const { roomId, threadId, available } = destination(record);
    const draft = plainDraft(VIEWER_ID, markdown, ctx.uuid());

    if (!available) throw conflict("The place this answer goes to is no longer available");

    if (threadId !== null) {
      const thread = threads.threadOr404(threadId);

      if (thread.locked) throw conflict("The place this answer goes to is no longer available");

      const { id } = threads.postReply(thread, draft);

      return { id, roomId: thread.roomId, threadId };
    }

    // The mock opens no direct message: an agent without one is answered in Ember's.
    const { id, ...message } = ctx.postToRoom(ctx.roomOr404(roomId ?? ROOM_IDS.dmEmber), draft);

    return { id, roomId: message.roomId, threadId: null };
  };

  const answer = (record: TaskRecord, body: Json | undefined): TaskAnswer => {
    const text = stringField(body, "body")?.trim() ?? "";
    const optionIds = stringArrayField(body, "optionIds") ?? [];
    const chosen = record.options.filter((option) => optionIds.includes(option.id));

    if (chosen.length !== optionIds.length || (!record.multiple && chosen.length > 1)) {
      throw validation("optionIds", "is invalid");
    }

    if (chosen.length === 0 && text === "") throw validation("body", "can't be blank");

    const labels = chosen.map((option) => (record.multiple ? `- ${option.label}` : option.label));
    const markdown = [labels.join("\n"), text].filter((part) => part !== "").join("\n\n");

    return {
      optionIds: chosen.map((option) => option.id),
      body: text === "" ? null : text,
      message: post(record, markdown),
    };
  };

  const act = ({ body, headers, ...request }: RouteRequest): TaskActionResult => {
    const record = recordOr404(firstId({ ...request, body }));
    const key = headerOf(headers, "idempotency-key");
    const action = ACTIONS.find((each) => each === stringField(body, "action"));
    const payload = JSON.stringify([record.id, body ?? null]);

    if (key === undefined || key === "") {
      throw validation("Idempotency-Key", "must be a header of 1 to 255 characters");
    }

    if (action === undefined) throw validation("action", "is invalid");

    const receipt = receipts.get(key);

    if (receipt !== undefined) {
      if (receipt.payload === payload) return receipt.result;

      throw conflict("Idempotency-Key was already used for a different action");
    }

    if (intField(body, "version") !== record.version) throw conflict("This task has changed");

    if (isOpen(record) !== (action !== "restore")) {
      throw conflict(`This task is already ${isOpen(record) ? "open" : "closed"}`);
    }

    if (action === "restore") {
      record.closureReason = null;
      record.closedAt = null;
    } else {
      if (action === "answer") record.answer = answer(record, body);

      record.closureReason = CLOSES[action];
      record.closedAt = ctx.now();
    }

    record.unread = false;
    record.version += 1;
    record.updatedAt = ctx.now();

    const result: TaskActionResult = {
      item: present(record),
      message: action === "answer" ? (record.answer?.message ?? null) : null,
    };

    receipts.set(key, { payload, result });
    changed();

    return result;
  };

  const move = (taskId: number, body: Json | undefined): TaskOrder => {
    const record = recordOr404(taskId);
    const beforeId = intField(body, "beforeId");
    const otherId = beforeId ?? intField(body, "afterId");

    if (intField(body, "orderVersion") !== orderVersion) throw conflict("The order has changed");

    const rest = [...records.values()]
      .filter((each) => each !== record)
      .sort((left, right) => left.rank - right.rank);

    const at = otherId === null ? rest.length - 1 : rest.indexOf(recordOr404(otherId));

    rest.toSpliced(beforeId === null ? at + 1 : at, 0, record).forEach((each, index) => {
      each.rank = index + 1;
    });
    orderVersion += 1;
    changed();

    return { orderVersion };
  };

  // --- seed ---

  const add = (seed: TaskSeed): TaskRecord => {
    const record: TaskRecord = {
      description: null,
      blocks: [],
      options: [],
      multiple: false,
      place: DIRECT,
      unread: false,
      closureReason: null,
      closedAt: null,
      answer: null,
      ...seed,
      rank: records.size + 1,
      version: 1,
      updatedAt: seed.closedAt ?? seed.createdAt,
    };

    records.set(record.id, record);

    return record;
  };

  const optionsOf = (labels: readonly string[]): TaskOption[] =>
    labels.map((label, index) => ({ id: `option-${index + 1}`, label }));

  const seed = () => {
    const now = ctx.now();

    records = new Map();
    receipts = new Map();
    nextId = FIRST_LIVE_TASK_ID;
    orderVersion = 1;

    add({
      id: TASK_IDS.limit,
      agentId: AGENT_IDS.ember,
      title: "Which rate limit should the import API use?",
      description: "The importer sends bursts of about 300 requests.",
      blocks: [
        { type: "text", text: "Jonah's limiter allows any of these:" },
        { type: "quote", messageId: MESSAGE_IDS.engineeringCode },
        { type: "text", text: "Numbers: https://example.com/import-load" },
      ],
      options: optionsOf(["100 a minute", "300 a minute", "No limit"]),
      place: {
        roomId: ROOM_IDS.general,
        threadId: THREAD_IDS.generalActive,
        messageId: MESSAGE_IDS.generalThreadFunnel,
      },
      unread: true,
      createdAt: now - 35 * MINUTE,
    });
    add({
      id: TASK_IDS.upgrades,
      agentId: AGENT_IDS.scout,
      title: "Which upgrades go out this week?",
      options: optionsOf(["Vite", "Playwright", "The websocket library"]),
      multiple: true,
      unread: true,
      createdAt: now - 3 * HOUR,
    });
    add({
      id: TASK_IDS.oncall,
      agentId: AGENT_IDS.ember,
      title: "Who takes the pager on Friday?",
      blocks: [{ type: "quote", messageId: HIDDEN_ROOM.id }],
      place: { roomId: HIDDEN_ROOM.id, threadId: null, messageId: null },
      createdAt: now - DAY,
    });
    add({
      id: TASK_IDS.notes,
      agentId: AGENT_IDS.ember,
      title: "Publish the release notes today?",
      options: optionsOf(["Yes", "Tomorrow"]),
      place: { roomId: ROOM_IDS.announcements, threadId: null, messageId: null },
      closureReason: "answered",
      answer: { optionIds: ["option-2"], body: "After the demo.", message: null },
      createdAt: now - 2 * DAY,
      closedAt: now - 2 * DAY + HOUR,
    });
    add({
      id: TASK_IDS.retro,
      agentId: AGENT_IDS.scout,
      title: "Move the retro to Thursday?",
      closureReason: "dismissed",
      createdAt: now - 4 * DAY,
      closedAt: now - 3 * DAY,
    });
  };

  return {
    routes: [
      route("GET", /^\/tasks$/, (request) => ok(list(request.query))),
      route("GET", /^\/tasks\/unread$/, () => ok(unread())),
      route("POST", /^\/tasks\/read$/, (request) => ok(markRead(request.body))),
      route("GET", /^\/tasks\/(\d+)$/, (request) => ok(detail(firstId(request)))),
      route("POST", /^\/tasks\/(\d+)\/actions$/, (request) => ok(act(request))),
      route("POST", /^\/tasks\/(\d+)\/move$/, (request) =>
        ok(move(firstId(request), request.body)),
      ),
    ],
    seed,
    propose(title, optionLabels) {
      const record = add({
        id: nextId++,
        agentId: AGENT_IDS.ember,
        title,
        options: optionsOf(optionLabels),
        unread: true,
        createdAt: ctx.now(),
      });

      changed();

      return present(record);
    },
  };
}
