/**
 * In-memory Channel Doc endpoints for the mock server:
 * `GET`/`PUT /api/v1/rooms/:roomId/doc`, `GET /api/v1/rooms/:roomId/doc/versions`,
 * and live `room_doc.updated` fan-out on `room:<id>`.
 */
import type { RoomDoc } from "../../src/gen/RoomDoc.ts";
import type { RoomDocAuthor } from "../../src/gen/RoomDocAuthor.ts";
import type { RoomDocUpdated } from "../../src/gen/RoomDocUpdated.ts";
import type { RoomDocVersion } from "../../src/gen/RoomDocVersion.ts";
import type { RoomDocVersionList } from "../../src/gen/RoomDocVersionList.ts";
import type { User } from "../../src/gen/User.ts";
import { docConflict, forbidden, ok, validation } from "../http.ts";
import { intField, type Json, stringField } from "../json.ts";
import { escapeHtml, renderMarkdown } from "../markdown.ts";
import { timestamp, VIEWER_ID } from "../seed.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";

export const MAX_DOC_BYTES = 65_536;

const DEFAULT_VERSIONS_LIMIT = 20;

const MAX_VERSIONS_LIMIT = 50;

interface StoredVersion {
  readonly version: number;
  readonly body: string;
  readonly authorId: number | null;
  readonly createdAt: string;
}

interface StoredDoc {
  body: string;
  version: number;
  updatedById: number | null;
  updatedAt: string | null;
  readonly versions: StoredVersion[];
}

export interface MockRoomDocs {
  readonly routes: readonly Route[];
  readonly reset: () => void;
  readonly writeAs: (roomId: number, authorId: number, rawBody: string) => RoomDoc;
}

function normalizeBody(raw: string): string {
  return raw.replaceAll("\r\n", "\n").replaceAll("\r", "\n");
}

function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

export function renderDocHtml(body: string): string {
  if (body.trim() === "") return "";

  const html = body
    .split(/\n{2,}/)
    .map((block) => {
      const heading = /^(#{1,6})\s+(.+)$/.exec(block.trim());

      if (heading !== null && heading[1] !== undefined && heading[2] !== undefined) {
        const level = heading[1].length;

        return `<h${level}>${escapeHtml(heading[2])}</h${level}>`;
      }

      return renderMarkdown(block, []);
    })
    .join("");

  return `<div class="markdown-body">${html}</div>`;
}

function authorFromUser(user: User | undefined): RoomDocAuthor | null {
  if (user === undefined) return null;

  return {
    id: user.id,
    name: user.name,
    avatarUrl: user.avatarUrl,
    role: user.role,
    bot: user.role === "bot",
  };
}

export function createRoomDocs(ctx: S2Context): MockRoomDocs {
  let docs = new Map<number, StoredDoc>();

  const getOrInit = (roomId: number): StoredDoc => {
    const existing = docs.get(roomId);

    if (existing !== undefined) return existing;

    const empty: StoredDoc = {
      body: "",
      version: 0,
      updatedById: null,
      updatedAt: null,
      versions: [],
    };

    docs.set(roomId, empty);

    return empty;
  };

  const toDto = (roomId: number, stored: StoredDoc, canEdit: boolean): RoomDoc => {
    const user =
      stored.updatedById === null ? undefined : ctx.world().users.get(stored.updatedById);

    return {
      roomId,
      body: stored.body,
      bodyHtml: renderDocHtml(stored.body),
      version: stored.version,
      updatedBy: authorFromUser(user),
      updatedAt: stored.updatedAt,
      canEdit,
      maxBytes: MAX_DOC_BYTES,
    };
  };

  const toSyncPayload = (roomId: number, stored: StoredDoc): RoomDocUpdated => {
    const user =
      stored.updatedById === null ? undefined : ctx.world().users.get(stored.updatedById);

    return {
      roomId,
      version: stored.version,
      body: stored.body,
      bodyHtml: renderDocHtml(stored.body),
      updatedBy: authorFromUser(user),
      updatedAt: stored.updatedAt,
    };
  };

  const canEditForViewer = (roomId: number): boolean => {
    const world = ctx.world();
    const record = world.rooms.get(roomId);

    if (record === undefined) {
      ctx.roomOr404(roomId);

      return false;
    }

    if (record.memberIds.includes(VIEWER_ID)) {
      return true;
    }

    if (record.room.kind === "open") {
      return false;
    }

    ctx.roomOr404(roomId);

    return false;
  };

  const show = (roomId: number): RoomDoc => {
    const canEdit = canEditForViewer(roomId);

    return toDto(roomId, getOrInit(roomId), canEdit);
  };

  const save = (
    roomId: number,
    authorId: number,
    rawBody: string,
    baseVersion: number,
    canEdit: boolean,
  ): RoomDoc => {
    const body = normalizeBody(rawBody);

    if (body.includes("\0")) {
      throw validation("body", "cannot contain NUL bytes");
    }

    if (utf8ByteLength(body) > MAX_DOC_BYTES) {
      throw validation("body", `is too long (maximum is ${MAX_DOC_BYTES} bytes)`);
    }

    if (!Number.isInteger(baseVersion) || baseVersion < 0) {
      throw validation("baseVersion", "must be greater than or equal to 0");
    }

    const stored = getOrInit(roomId);

    if (baseVersion <= stored.version && stored.body === body) {
      return toDto(roomId, stored, canEdit);
    }

    if (stored.version !== baseVersion) {
      throw docConflict(
        `The doc was updated to version ${stored.version}.`,
        toDto(roomId, stored, canEdit),
      );
    }

    const nextVersion = stored.version + 1;
    const nowIso = timestamp(ctx.now());

    stored.body = body;
    stored.version = nextVersion;
    stored.updatedById = authorId;
    stored.updatedAt = nowIso;
    stored.versions.push({
      version: nextVersion,
      body,
      authorId,
      createdAt: nowIso,
    });

    ctx.publish([
      {
        topic: `room:${roomId}`,
        type: "room_doc.updated",
        data: toSyncPayload(roomId, stored),
      },
    ]);

    return toDto(roomId, stored, canEdit);
  };

  const update = (roomId: number, requestBody: Json | undefined): RoomDoc => {
    const canEdit = canEditForViewer(roomId);

    if (!canEdit) {
      throw forbidden("Join this channel to edit its doc");
    }

    const rawBody = stringField(requestBody, "body");
    const baseVersion = intField(requestBody, "baseVersion");

    if (rawBody === null) {
      throw validation("body", "must be a string");
    }

    if (baseVersion === null) {
      throw validation("baseVersion", "must be a non-negative integer");
    }

    return save(roomId, VIEWER_ID, rawBody, baseVersion, true);
  };

  const versions = (roomId: number, query: URLSearchParams): RoomDocVersionList => {
    canEditForViewer(roomId);

    const beforeRaw = query.get("beforeVersion") ?? query.get("before_version");
    let beforeVersion: number | null = null;

    if (beforeRaw !== null && beforeRaw !== "") {
      const parsed = Number(beforeRaw);

      if (!Number.isInteger(parsed) || parsed <= 0) {
        throw validation("beforeVersion", "must be a positive integer");
      }

      beforeVersion = parsed;
    }

    const limitRaw = query.get("limit");
    let limit = DEFAULT_VERSIONS_LIMIT;

    if (limitRaw !== null && limitRaw !== "") {
      const parsed = Number(limitRaw);

      if (!Number.isInteger(parsed) || parsed <= 0) {
        throw validation("limit", "must be a positive integer");
      }

      limit = Math.min(MAX_VERSIONS_LIMIT, Math.max(1, parsed));
    }

    const stored = getOrInit(roomId);

    const matching = [...stored.versions]
      .reverse()
      .filter((entry) => beforeVersion === null || entry.version < beforeVersion);

    const hasMore = matching.length > limit;
    const page = matching.slice(0, limit);
    const nextBeforeVersion = hasMore ? (page.at(-1)?.version ?? null) : null;
    const world = ctx.world();

    const mapped: RoomDocVersion[] = page.map((entry) => ({
      version: entry.version,
      body: entry.body,
      bodyHtml: renderDocHtml(entry.body),
      author: authorFromUser(entry.authorId === null ? undefined : world.users.get(entry.authorId)),
      createdAt: entry.createdAt,
    }));

    return {
      roomId,
      versions: mapped,
      hasMore,
      nextBeforeVersion,
    };
  };

  return {
    routes: [
      route("GET", /^\/rooms\/(\d+)\/doc$/, (request) => ok(show(firstId(request)))),
      route("PUT", /^\/rooms\/(\d+)\/doc$/, (request) =>
        ok(update(firstId(request), request.body)),
      ),
      route("GET", /^\/rooms\/(\d+)\/doc\/versions$/, (request) =>
        ok(versions(firstId(request), request.query)),
      ),
    ],
    reset() {
      docs = new Map();
    },
    writeAs(roomId, authorId, rawBody) {
      const stored = getOrInit(roomId);

      return save(roomId, authorId, rawBody, stored.version, true);
    },
  };
}
