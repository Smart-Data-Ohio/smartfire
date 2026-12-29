/**
 * In-memory shared summaries & spin-offs endpoints for the mock server.
 */
import type { MessageDTO } from "../../src/gen/MessageDTO.ts";
import type { RoomDocAuthor } from "../../src/gen/RoomDocAuthor.ts";
import type { SharedSummary } from "../../src/gen/SharedSummary.ts";
import type { SpinOffCreated } from "../../src/gen/SpinOffCreated.ts";
import type { SpinOffItem } from "../../src/gen/SpinOffItem.ts";
import type { SummaryAgent } from "../../src/gen/SummaryAgent.ts";
import type { SummaryRequestState } from "../../src/gen/SummaryRequestState.ts";
import type { SummaryScope } from "../../src/gen/SummaryScope.ts";
import type { SummarySettings } from "../../src/gen/SummarySettings.ts";
import type { SummaryStatus } from "../../src/gen/SummaryStatus.ts";
import type { User } from "../../src/gen/User.ts";
import { conflict, forbidden, headerOf, notFound, ok, validation } from "../http.ts";
import {
  booleanField,
  intField,
  isNumber,
  isRecord,
  type JsonRecord,
  stringField,
} from "../json.ts";
import { escapeHtml, renderMarkdown } from "../markdown.ts";
import { BOT_ID, timestamp, VIEWER_ID } from "../seed.ts";
import type { Outgoing } from "../sync.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";
import { buildMessage, locate, plainDraft } from "./model.ts";

type SharedScope = Exclude<SummaryScope, "spin_off_draft">;

interface StoredSummary {
  id: number;
  roomId: number;
  threadId: number;
  requesterId: number;
  agentId: number;
  scope: SharedScope;
  scopeKey: string;
  status: SummaryStatus;
  body: string | null;
  errorMessage: string | null;
  modelLabel: string | null;
  sourceIds: number[];
  /** What the covered messages said when it was requested. */
  fingerprint: string | null;
  idempotencyKey: string | null;
  requestKey: string;
  createdAt: string;
  updatedAt: string;
  completedAt: string | null;
  expiresAt: string;
}

interface StoredSpinOff {
  id: number;
  sourceRoomId: number;
  sourceThreadId: number | null;
  sourceMessageId: number;
  childRoomId: number;
  childMessageId: number;
  childThreadId: number | null;
  creatorId: number;
  title: string;
  clientMessageId: string | null;
  createdAt: string;
}

export interface MockSummaries {
  readonly routes: readonly Route[];
  readonly reset: () => void;
  readonly summarySettings: () => SummarySettings;
  /** What a thread's open panes hear after these events, as the server tells them. */
  readonly changedBy: (events: readonly Outgoing[]) => Outgoing[];
  readonly complete: (
    requestId: number,
    body: string | null,
    model: string | null,
    error: string | null,
  ) => SummaryRequestState | null;
}

function authorOf(user: User | undefined, id: number): RoomDocAuthor {
  return {
    id: user?.id ?? id,
    name: user?.name ?? `User ${id}`,
    avatarUrl: user?.avatarUrl ?? "",
    role: user?.role ?? "member",
    bot: user?.role === "bot",
  };
}

function makeScopeKey(scope: SharedScope, messageIds: readonly number[]): string {
  return scope === "block" ? `block:${messageIds[0] ?? 0}` : "thread";
}

function numberArrayField(body: JsonRecord, key: string): number[] {
  const value = body[key];

  return Array.isArray(value) ? value.filter(isNumber) : [];
}

function renderSummaryHtml(source: string): string {
  if (source.trim() === "") return "";

  try {
    return `<div class="markdown-body">${renderMarkdown(source, [])}</div>`;
  } catch {
    return `<div class="markdown-body"><pre><code>${escapeHtml(source)}</code></pre></div>`;
  }
}

export function createSummaries(ctx: S2Context): MockSummaries {
  let nextSummaryId = 1;
  let nextSpinOffId = 1;
  let requests: StoredSummary[] = [];
  let spinOffs: StoredSpinOff[] = [];
  /** The message each `<spin-off>-<reply>` was shared as. */
  let shares = new Map<string, number>();

  let pref: SummarySettings = {
    summaryAgentId: null,
    summaryPrompt: "",
    maxPromptChars: 2000,
  };

  const agentCandidate = (): SummaryAgent | null => {
    const bot = ctx.world().users.get(BOT_ID);

    if (bot === undefined) return null;

    return {
      id: 1,
      userId: bot.id,
      name: bot.name,
      avatarUrl: bot.avatarUrl,
      source: "personal",
    };
  };

  const agentAuthor = () => {
    const bot = ctx.world().users.get(BOT_ID);

    return {
      id: 1,
      name: bot?.name ?? "Agent",
      avatarUrl: bot?.avatarUrl ?? "",
    };
  };

  const findMessage = (id: number): MessageDTO | undefined => locate(ctx.world(), id)?.message;

  const summariesUpdated = ({ roomId, threadId }: StoredSummary): Outgoing => ({
    topic: `thread:${threadId}`,
    type: "thread_summaries.updated",
    data: { roomId, threadId },
  });

  /** The thread a spin-off came from: the one its source is in, or began. */
  const sourceThreadOf = (row: StoredSpinOff) =>
    row.sourceThreadId === null
      ? [...ctx.world().threads.values()].find(
          (thread) => thread.parentMessageId === row.sourceMessageId,
        )
      : ctx.world().threads.get(row.sourceThreadId);

  const spinOffsUpdated = (row: StoredSpinOff): Outgoing[] => {
    const thread = sourceThreadOf(row);

    return thread === undefined
      ? []
      : [
          {
            topic: `thread:${thread.id}`,
            type: "thread_spin_offs.updated",
            data: { roomId: row.sourceRoomId, threadId: thread.id },
          },
        ];
  };

  const changedBy = (events: readonly Outgoing[]): Outgoing[] => {
    const changed: Outgoing[] = [];

    for (const event of events) {
      if (
        event.type !== "message.created" &&
        event.type !== "message.updated" &&
        event.type !== "message.removed"
      ) {
        continue;
      }

      const { id: messageId, threadId } = event.data;

      const summarized = requests.find(
        (row) =>
          row.threadId === threadId ||
          ctx.world().threads.get(row.threadId)?.parentMessageId === messageId,
      );

      if (summarized !== undefined) changed.push(summariesUpdated(summarized));

      if (event.type === "message.removed") {
        const gone = spinOffs.filter(
          (row) => row.childMessageId === messageId || row.sourceMessageId === messageId,
        );

        changed.push(...gone.flatMap(spinOffsUpdated));
        spinOffs = spinOffs.filter((row) => !gone.includes(row));
      }
    }

    return changed;
  };

  /** `null` once a covered message is gone. */
  const fingerprintOf = (sourceIds: readonly number[]): string | null => {
    const sources = sourceIds.map(findMessage);

    return sources.includes(undefined)
      ? null
      : JSON.stringify(sources.map((source) => [source?.markdownSource, source?.bodyHtml]));
  };

  const effectiveStatus = (row: StoredSummary): SummaryStatus => {
    if (row.status !== "pending" && row.status !== "ready") return row.status;

    if (row.status === "pending" && Date.parse(row.expiresAt) <= ctx.now()) return "expired";

    return row.fingerprint !== null && fingerprintOf(row.sourceIds) === row.fingerprint
      ? row.status
      : "invalidated";
  };

  const toRequestState = (row: StoredSummary): SummaryRequestState => ({
    id: row.id,
    roomId: row.roomId,
    threadId: row.threadId,
    scope: row.scope,
    scopeKey: row.scopeKey,
    status: effectiveStatus(row),
    agent: agentAuthor(),
    requesterId: row.requesterId,
    body: row.body,
    bodyHtml: row.body === null ? null : renderSummaryHtml(row.body),
    modelLabel: row.modelLabel,
    errorMessage: row.errorMessage,
    sourceIds: row.sourceIds,
    createdAt: row.createdAt,
    updatedAt: row.updatedAt,
    completedAt: row.completedAt,
    expiresAt: row.expiresAt,
  });

  const toSpinOffItem = (row: StoredSpinOff): SpinOffItem => {
    const world = ctx.world();

    const childThread =
      row.childThreadId === null ? undefined : world.threads.get(row.childThreadId);

    return {
      id: row.id,
      parentMessageId: row.sourceMessageId,
      childRoomId: row.childRoomId,
      childMessageId: row.childMessageId,
      childThreadId: row.childThreadId,
      title: row.title,
      creator: authorOf(world.users.get(row.creatorId), row.creatorId),
      createdAt: row.createdAt,
      replyCount: childThread?.messages.length ?? 0,
      lastReplyAt: childThread?.lastActivityAt ?? null,
    };
  };

  const canCopy = (sourceRoomId: number, sourceThreadId: number | null, destRoomId: number) => {
    const world = ctx.world();

    if (sourceThreadId !== null) {
      const thread = world.threads.get(sourceThreadId);

      if (thread?.visibility === "private") return false;
    }

    if (sourceRoomId === destRoomId) return true;

    const sourceRoom = world.rooms.get(sourceRoomId);
    const destRoom = world.rooms.get(destRoomId);

    return sourceRoom?.room.kind === "open" && destRoom?.room.kind !== "direct";
  };

  const routes: Route[] = [
    route("GET", /^\/summary_agents$/, () => {
      const candidate = agentCandidate();

      return ok({ agents: candidate === null ? [] : [candidate] });
    }),

    route("GET", /^\/threads\/(\d+)\/summaries$/, (req) => {
      const threadId = firstId(req);
      const thread = ctx.world().threads.get(threadId);

      if (thread === undefined) throw notFound("Not found");

      const grouped = new Map<string, StoredSummary[]>();

      for (const row of [...requests].reverse()) {
        if (row.threadId !== threadId) continue;

        const bucket = grouped.get(row.scopeKey) ?? [];

        bucket.push(row);
        grouped.set(row.scopeKey, bucket);
      }

      const summaries: SharedSummary[] = [];

      for (const [scopeKey, bucket] of grouped) {
        const latest = bucket[0]!;
        const ready = bucket.find((row) => effectiveStatus(row) === "ready") ?? null;
        const display = ready ?? latest;
        const latestStatus = effectiveStatus(latest);
        const status = latestStatus === "invalidated" && ready !== null ? "ready" : latestStatus;
        const requested = latest.requesterId === VIEWER_ID;

        const newerCount =
          latest.scope === "thread"
            ? thread.messages.filter((message) => !display.sourceIds.includes(message.id)).length
            : 0;

        summaries.push({
          scope: latest.scope,
          scopeKey,
          status,
          requestId: latest.id,
          requesterId: latest.requesterId,
          canCancel: requested && status === "pending",
          agent: agentAuthor(),
          body: ready?.body ?? null,
          bodyHtml: ready?.body ? renderSummaryHtml(ready.body) : null,
          modelLabel: ready?.modelLabel ?? null,
          errorMessage: requested && status === "failed" ? latest.errorMessage : null,
          sourceIds: display.sourceIds,
          newerCount,
          stale: newerCount > 0,
          updatedAt: latest.updatedAt,
          completedAt: ready?.completedAt ?? null,
          expiresAt: latest.expiresAt,
        });
      }

      return ok({
        roomId: thread.roomId,
        threadId,
        summaries,
        hasEligibleAgent: agentCandidate() !== null,
      });
    }),

    route("POST", /^\/threads\/(\d+)\/summaries$/, (req) => {
      const threadId = firstId(req);
      const thread = ctx.world().threads.get(threadId);

      if (thread === undefined) throw notFound("Not found");

      const idempotencyKey = headerOf(req.headers, "idempotency-key")?.trim() ?? "";

      if (idempotencyKey === "") {
        throw validation("idempotencyKey", "is required");
      }

      const body = isRecord(req.body) ? req.body : {};
      const scope = stringField(body, "scope");

      if (scope !== "thread" && scope !== "block") {
        throw validation("scope", "must be thread or block");
      }

      if (intField(body, "throughMessageId") !== null) {
        throw validation("throughMessageId", "is not accepted for this scope");
      }

      const messageIds = numberArrayField(body, "messageIds");
      const refresh = booleanField(body, "refresh") ?? false;
      const requestKey = JSON.stringify([threadId, scope, messageIds, refresh]);

      const existing = requests.find(
        (r) => r.requesterId === VIEWER_ID && r.idempotencyKey === idempotencyKey,
      );

      if (existing !== undefined) {
        if (existing.requestKey === requestKey) {
          return ok(toRequestState(existing));
        }

        throw conflict("Idempotency-Key was already used with a different summary request");
      }

      const scopeKey = makeScopeKey(scope, messageIds);

      const sourceIds =
        scope === "block"
          ? messageIds
          : [thread.parentMessageId, ...thread.messages.map((m) => m.id)].filter(isNumber);

      const fingerprint = fingerprintOf(sourceIds);

      if (!refresh) {
        const cached = [...requests]
          .reverse()
          .find(
            (r) =>
              r.threadId === threadId &&
              r.scopeKey === scopeKey &&
              r.sourceIds.join() === sourceIds.join() &&
              ["ready", "pending"].includes(effectiveStatus(r)),
          );

        if (cached !== undefined) {
          return ok(toRequestState(cached));
        }
      }

      const nowMs = ctx.now();
      const createdAt = timestamp(nowMs);

      const row: StoredSummary = {
        id: nextSummaryId++,
        roomId: thread.roomId,
        threadId,
        requesterId: VIEWER_ID,
        agentId: 1,
        scope,
        scopeKey,
        status: "pending",
        body: null,
        errorMessage: null,
        modelLabel: null,
        sourceIds,
        fingerprint,
        idempotencyKey,
        requestKey,
        createdAt,
        updatedAt: createdAt,
        completedAt: null,
        expiresAt: timestamp(nowMs + 600_000),
      };

      requests.push(row);
      ctx.publish([summariesUpdated(row)]);

      return ok(toRequestState(row), 201);
    }),

    route("DELETE", /^\/summary_requests\/(\d+)$/, (req) => {
      const id = firstId(req);
      const row = requests.find((r) => r.id === id);

      if (row === undefined || row.requesterId !== VIEWER_ID) {
        throw notFound("Not found");
      }

      if (row.status === "cancelled") {
        return ok(toRequestState(row));
      }

      if (row.status !== "pending") {
        throw conflict(`Summary request is already ${row.status}`);
      }

      const now = timestamp(ctx.now());

      row.status = "cancelled";
      row.updatedAt = now;
      row.completedAt = now;

      ctx.publish([summariesUpdated(row)]);

      return ok(toRequestState(row));
    }),

    route("POST", /^\/rooms\/(\d+)\/spin_offs$/, (req) => {
      const world = ctx.world();
      const destRoomId = firstId(req);
      const destRoom = world.rooms.get(destRoomId);

      if (destRoom === undefined) throw notFound("Not found");

      const body = isRecord(req.body) ? req.body : {};
      const sourceMessageId = intField(body, "sourceMessageId");

      if (sourceMessageId === null) {
        throw validation("sourceMessageId", "is required");
      }

      const source = findMessage(sourceMessageId);

      if (source === undefined) throw notFound("Not found");

      const copiedSource = canCopy(source.roomId, source.threadId, destRoomId);
      const clientMessageId = stringField(body, "clientMessageId");

      const made = (record: StoredSpinOff, message: MessageDTO): SpinOffCreated => ({
        id: record.id,
        sourceRoomId: record.sourceRoomId,
        sourceThreadId: record.sourceThreadId,
        sourceMessageId: record.sourceMessageId,
        childRoomId: record.childRoomId,
        childMessageId: record.childMessageId,
        childThreadId: record.childThreadId,
        title: record.title,
        copiedSource,
        draftRequestId: null,
        message,
      });

      const earlier = spinOffs.find(
        (row) =>
          clientMessageId !== null &&
          row.clientMessageId === clientMessageId &&
          row.childRoomId === destRoomId &&
          row.sourceMessageId === source.id,
      );

      const earlierMessage =
        earlier === undefined ? undefined : findMessage(earlier.childMessageId);

      if (earlier !== undefined && earlierMessage !== undefined) {
        return ok(made(earlier, earlierMessage));
      }

      const explicitTitle = stringField(body, "title")?.trim() ?? "";
      const explicitBody = stringField(body, "body")?.trim() ?? "";

      const title =
        explicitTitle !== ""
          ? explicitTitle.slice(0, 160)
          : copiedSource
            ? (source.markdownSource ?? "Spin-off").split("\n")[0]!.slice(0, 160) || "Spin-off"
            : "Spin-off";

      const childText =
        explicitBody !== ""
          ? explicitBody
          : copiedSource
            ? `> ${source.markdownSource ?? ""}`
            : "Spun off from another conversation.";

      const now = timestamp(ctx.now());
      const childId = world.nextMessageId++;
      const spinOffId = nextSpinOffId++;
      const sourceRoom = world.rooms.get(source.roomId);

      const origin = {
        id: spinOffId,
        sourceMessageId: source.id,
        sourceRoomId: source.roomId,
        sourceThreadId: source.threadId,
        title: sourceRoom?.room.name ?? "Direct message",
        spinOffTitle: title,
        canRename: true,
      };

      const childMessage = buildMessage(
        childId,
        destRoomId,
        null,
        plainDraft(VIEWER_ID, childText, clientMessageId ?? `spin-off-${spinOffId}`),
        now,
        ctx.mentionables(),
      );

      childMessage.spunOffFrom = origin;
      destRoom.messages.push(childMessage);

      const record: StoredSpinOff = {
        id: spinOffId,
        sourceRoomId: source.roomId,
        sourceThreadId: source.threadId,
        sourceMessageId: source.id,
        childRoomId: destRoomId,
        childMessageId: childId,
        childThreadId: null,
        creatorId: VIEWER_ID,
        title,
        clientMessageId,
        createdAt: now,
      };

      spinOffs.push(record);
      ctx.publish([
        { topic: `room:${destRoomId}`, type: "message.created", data: childMessage },
        ...spinOffsUpdated(record),
      ]);

      return ok(made(record, childMessage), 201);
    }),

    route("GET", /^\/threads\/(\d+)\/spin_offs$/, (req) => {
      const threadId = firstId(req);
      const thread = ctx.world().threads.get(threadId);

      if (thread === undefined) throw notFound("Not found");

      const items = spinOffs
        .filter(
          (row) =>
            row.sourceThreadId === threadId ||
            (thread.parentMessageId !== null && row.sourceMessageId === thread.parentMessageId),
        )
        .map(toSpinOffItem);

      return ok({ spinOffs: items });
    }),

    route("GET", /^\/messages\/(\d+)\/spin_offs$/, (req) => {
      const messageId = firstId(req);

      if (findMessage(messageId) === undefined) throw notFound("Not found");

      return ok({
        spinOffs: spinOffs.filter((row) => row.sourceMessageId === messageId).map(toSpinOffItem),
      });
    }),

    route("PATCH", /^\/messages\/(\d+)\/spin_off$/, (req) => {
      const childMessageId = firstId(req);
      const row = spinOffs.find((s) => s.childMessageId === childMessageId);

      if (row === undefined) throw notFound("Not found");

      if (row.creatorId !== VIEWER_ID) throw forbidden("Only the starter can rename it");

      const body = isRecord(req.body) ? req.body : {};
      const rawTitle = stringField(body, "title")?.trim() ?? "";

      if (rawTitle === "" || rawTitle.includes("\n") || rawTitle.length > 160) {
        throw validation("title", "must be a single line up to 160 characters");
      }

      row.title = rawTitle;

      const msg = findMessage(childMessageId);

      if (msg !== undefined && msg.spunOffFrom !== undefined) {
        msg.spunOffFrom = { ...msg.spunOffFrom, spinOffTitle: rawTitle };
        msg.updatedAt = timestamp(ctx.now());
        ctx.publish([
          { topic: `room:${row.childRoomId}`, type: "message.updated", data: msg },
          ...spinOffsUpdated(row),
        ]);
      }

      return ok(toSpinOffItem(row));
    }),

    route("POST", /^\/spin_offs\/(\d+)\/share_to_parent$/, (req) => {
      const world = ctx.world();
      const spinOffId = firstId(req);
      const row = spinOffs.find((s) => s.id === spinOffId);

      if (row === undefined) throw notFound("Not found");

      const body = isRecord(req.body) ? req.body : {};
      const replyId = intField(body, "messageId");

      if (replyId === null) throw validation("messageId", "is required");

      const reply = findMessage(replyId);

      if (reply === undefined || reply.threadId === null) throw notFound("Not found");

      const sourceThread = sourceThreadOf(row);

      if (sourceThread === undefined) {
        throw validation("messageId", "parent thread not available");
      }

      const sourceThreadId = sourceThread.id;
      const shareKey = `${spinOffId}-${replyId}`;
      const shared = shares.get(shareKey);

      if (shared !== undefined && findMessage(shared) !== undefined) {
        return ok({ sourceRoomId: row.sourceRoomId, sourceThreadId, messageId: shared });
      }

      const link = `/app/r/${row.childRoomId}/t/${reply.threadId}?m=${reply.id}`;
      const postedId = world.nextMessageId++;

      const posted = buildMessage(
        postedId,
        row.sourceRoomId,
        sourceThreadId,
        plainDraft(
          VIEWER_ID,
          `Shared from spin-off [${row.title}](${link})`,
          `spin-off-share-${shareKey}`,
        ),
        timestamp(ctx.now()),
        ctx.mentionables(),
      );

      shares.set(shareKey, posted.id);
      sourceThread.messages.push(posted);
      sourceThread.lastActivityAt = posted.createdAt;
      ctx.publish([{ topic: `thread:${sourceThreadId}`, type: "message.created", data: posted }]);

      return ok(
        {
          sourceRoomId: row.sourceRoomId,
          sourceThreadId,
          messageId: posted.id,
        },
        201,
      );
    }),
  ];

  const complete = (
    requestId: number,
    body: string | null,
    model: string | null,
    error: string | null,
  ): SummaryRequestState | null => {
    const row = requests.find((r) => r.id === requestId);

    if (row === undefined || effectiveStatus(row) !== "pending") return null;

    const now = timestamp(ctx.now());

    if (body !== null) {
      row.status = "ready";
      row.body = body;
      row.modelLabel = model;
      row.errorMessage = null;
    } else {
      row.status = "failed";
      row.errorMessage = error ?? "Failed";
    }

    row.updatedAt = now;
    row.completedAt = now;

    ctx.publish([summariesUpdated(row)]);

    return toRequestState(row);
  };

  return {
    routes,
    reset: () => {
      nextSummaryId = 1;
      nextSpinOffId = 1;
      requests = [];
      spinOffs = [];
      shares = new Map();
      pref = { summaryAgentId: null, summaryPrompt: "", maxPromptChars: 2000 };
    },
    summarySettings: () => pref,
    changedBy,
    complete,
  };
}
