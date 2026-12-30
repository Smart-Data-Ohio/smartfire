import type { AgentDirectoryRow } from "../../src/gen/AgentDirectoryRow.ts";
/**
 * Agent storage: `GET /api/v1/storage/:agentId`, `GET /api/v1/storage_preview/:agentId/*path`, and
 * a file's bytes, upload and delete at `/api/v1/storage/:agentId/*path` (raw, so they are served
 * with the byte routes). Ember starts with one file of each kind the pane previews.
 */
import type { StorageAgent } from "../../src/gen/StorageAgent.ts";
import type { StorageDeleted } from "../../src/gen/StorageDeleted.ts";
import type { StorageFile } from "../../src/gen/StorageFile.ts";
import type { StorageFolder } from "../../src/gen/StorageFolder.ts";
import type { StoragePreview } from "../../src/gen/StoragePreview.ts";
import type { StoragePreviewResponse } from "../../src/gen/StoragePreviewResponse.ts";
import type { StorageSaved } from "../../src/gen/StorageSaved.ts";
import { encodeStoragePath, STORAGE_URL } from "../../src/lib/storage-url.ts";
import {
  conflict,
  forbidden,
  headerOf,
  HttpError,
  type MockBinaryRequest,
  type MockBinaryResponse,
  notFound,
  ok,
  plainError,
  queryOf,
  refused,
} from "../http.ts";
import type { Json } from "../json.ts";
import { viewerManages } from "../s4/agents.ts";
import { BOT_ID, timestamp } from "../seed.ts";
import { signupsChartPng } from "./assets.ts";
import { firstId, type Route, route, type S2Context } from "./context.ts";
import { renderDocHtml } from "./room-doc.ts";

const MINUTE = 60_000;

/** What the browser may show in place; everything else is a download. */
const INLINE_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif"]);

const TYPES = new Map([
  ["csv", "text/csv"],
  ["html", "text/html"],
  ["json", "application/json"],
  ["md", "text/markdown"],
  ["png", "image/png"],
  ["txt", "text/plain"],
]);

const REPORT = `# Weekly signups

Signups reached **412** this week, up 9% on last week.

- Most came from the *pricing* page
- Referrals held at 61

Full numbers are in [signups.csv](${STORAGE_URL}${BOT_ID}/reports/signups.csv).`;

const SIGNUPS = `Week,Signups,Referrals
"Nov 30, 2026",352,58
"Dec 7, 2026",371,60
"Dec 14, 2026",378,61
"Dec 21, 2026",412,61
`;

const DASHBOARD = `<!doctype html>
<html>
  <body style="margin: 0; padding: 24px; font-family: sans-serif; background: #f4f7ff">
    <h1 id="title" style="margin: 0; color: #1f3b8f">412 signups</h1>
    <p>Up 9% on last week</p>
    <script>document.getElementById("title").textContent = "Scripts ran";</script>
  </body>
</html>
`;

const SETTINGS = `{"report":"weekly-signups","schedule":{"day":"monday","hour":9},"channels":["marketing"]}`;

interface StoredFile {
  readonly bytes: Uint8Array;
  readonly contentType: string;
  readonly sha256: string;
  readonly updatedAt: string;
}

interface StorageLimits {
  readonly maxFileBytes: number;
  readonly quotaBytes: number;
}

export interface MockStorage {
  readonly routes: readonly Route[];
  /** Serves a stored file's `GET`, `PUT` and `DELETE`; `null` for any other path. */
  handleBinary(request: MockBinaryRequest): MockBinaryResponse | null;
  reset(): void;
}

function typeOf(path: string): string {
  return (
    TYPES.get(path.slice(path.lastIndexOf(".") + 1).toLowerCase()) ?? "application/octet-stream"
  );
}

/** The rows of a CSV file with its quoted cells unwrapped. */
function csvRows(text: string): string[][] {
  return text
    .trimEnd()
    .split("\n")
    .map((line) =>
      [...line.matchAll(/(?:^|,)(?:"([^"]*)"|([^,]*))/g)].map(
        ([, quoted, bare]) => quoted ?? bare ?? "",
      ),
    );
}

function tablePreview(text: string): StoragePreview {
  const [headers = [], ...rows] = csvRows(text);

  return { kind: "table", headers, rows, totalRows: rows.length, truncated: false };
}

/** The path a request names, refused where the server's validator refuses it. */
function decodedPath(encoded: string): string {
  const path = decodeURIComponent(encoded);

  if (path.split("/").some((segment) => segment === "" || segment === "." || segment === "..")) {
    throw refused("That path isn't allowed");
  }

  return path;
}

const inFolder = (path: string, folder: string) => folder === "" || path.startsWith(`${folder}/`);

function jsonBytes({ status, json }: { readonly status: number; readonly json: Json }) {
  return {
    status,
    contentType: "application/json",
    bytes: new TextEncoder().encode(JSON.stringify(json)),
    headers: {},
  };
}

export function createStorage(
  ctx: S2Context,
  agentRow: (agentId: number) => AgentDirectoryRow | null,
  limits: () => StorageLimits,
  csrf: () => string,
): MockStorage {
  let folders = new Map<number, Map<string, StoredFile>>();

  const store = (agentId: number, path: string, bytes: Uint8Array, at = ctx.now()) => {
    const files = folders.get(agentId) ?? new Map<string, StoredFile>();
    const contentType = typeOf(path);

    files.set(path, { bytes, contentType, sha256: ctx.hex(64), updatedAt: timestamp(at) });
    folders.set(agentId, files);
  };

  const seed = () => {
    const text = new TextEncoder();

    const samples = [
      ["charts/weekly-signups.png", signupsChartPng(), 12],
      ["dashboard.html", text.encode(DASHBOARD), 45],
      ["reports/signups.csv", text.encode(SIGNUPS), 14],
      ["reports/weekly-signups.md", text.encode(REPORT), 11],
      ["reports/archive.bin", new Uint8Array(2048), 26 * 60],
      ["settings.json", text.encode(SETTINGS), 3 * 24 * 60],
    ] as const;

    for (const [path, bytes, minutesAgo] of samples) {
      store(BOT_ID, path, bytes, ctx.now() - minutesAgo * MINUTE);
    }
  };

  const agentOr404 = (agentId: number) => {
    const row = agentRow(agentId);
    const user = row === null ? undefined : ctx.world().users.get(row.userId);

    if (row === null || user === undefined) throw notFound();

    const agent: StorageAgent = { id: agentId, name: user.name, avatarUrl: user.avatarUrl };

    return { agent, canWrite: viewerManages(ctx, row), files: folders.get(agentId) ?? new Map() };
  };

  const usedBytes = (agentId: number) =>
    [...(folders.get(agentId)?.values() ?? [])].reduce((sum, file) => sum + file.bytes.length, 0);

  const fileDto = (agentId: number, path: string, file: StoredFile): StorageFile => ({
    path,
    sizeBytes: file.bytes.length,
    contentType: file.contentType,
    sha256: file.sha256,
    updatedAt: file.updatedAt,
    url: `${STORAGE_URL}${agentId}/${encodeStoragePath(path)}`,
  });

  const list = (agentId: number, prefix: string): StorageFolder => {
    const { agent, canWrite, files } = agentOr404(agentId);
    const { maxFileBytes, quotaBytes } = limits();

    return {
      agent,
      prefix,
      usedBytes: usedBytes(agentId),
      quotaBytes,
      maxFileBytes,
      canWrite,
      files: [...files]
        .filter(([path]) => inFolder(path, prefix))
        .sort(([left], [right]) => (left < right ? -1 : 1))
        .map(([path, file]) => fileDto(agentId, path, file)),
    };
  };

  const previewOf = (file: StoredFile, url: string): StoragePreview => {
    if (INLINE_TYPES.has(file.contentType)) return { kind: "image", src: url };

    const text = new TextDecoder().decode(file.bytes);

    switch (file.contentType) {
      case "text/markdown":
        return { kind: "markdown", bodyHtml: renderDocHtml(text), truncated: false };
      case "text/html":
        return { kind: "html", source: text, truncated: false };
      case "text/csv":
        return tablePreview(text);
      case "application/json":
        return {
          kind: "code",
          language: "json",
          text: JSON.stringify(JSON.parse(text), null, 2),
          truncated: false,
        };
      case "text/plain":
        return { kind: "code", language: "text", text, truncated: false };
      default:
        return { kind: "binary" };
    }
  };

  const preview = (agentId: number, path: string): StoragePreviewResponse => {
    const { agent, canWrite, files } = agentOr404(agentId);
    const stored = files.get(path);

    if (stored === undefined) throw notFound();

    const file = fileDto(agentId, path, stored);

    return { agent, file, canWrite, preview: previewOf(stored, file.url) };
  };

  const serve = (agentId: number, path: string, download: boolean): MockBinaryResponse => {
    const file = agentOr404(agentId).files.get(path);

    if (file === undefined) throw notFound();

    const name = encodeURIComponent(path.slice(path.lastIndexOf("/") + 1));
    const disposition = !download && INLINE_TYPES.has(file.contentType) ? "inline" : "attachment";

    return {
      status: 200,
      contentType: file.contentType,
      bytes: file.bytes,
      headers: {
        "Cache-Control": "private, no-cache",
        "Content-Disposition": `${disposition}; filename*=UTF-8''${name}`,
        "Content-Security-Policy": "default-src 'none'; sandbox",
        "X-Content-Type-Options": "nosniff",
      },
    };
  };

  const save = (agentId: number, path: string, bytes: Uint8Array): StorageSaved => {
    const { files } = agentOr404(agentId);
    const { maxFileBytes, quotaBytes } = limits();
    const replaced = files.get(path)?.bytes.length ?? 0;

    if (quotaBytes === 0) {
      throw refused("Agent storage is turned off");
    }

    if (bytes.length > maxFileBytes) {
      throw plainError(413, "PayloadTooLarge", "That file is too large");
    }

    for (const held of files.keys()) {
      if (inFolder(held, path) || inFolder(path, held)) {
        throw conflict(`${path} conflicts with ${held}`);
      }
    }

    if (usedBytes(agentId) - replaced + bytes.length > quotaBytes) {
      throw refused("That would go over the agent's storage quota");
    }

    store(agentId, path, bytes);

    const stored = folders.get(agentId)?.get(path);

    if (stored === undefined) throw notFound();

    return { file: fileDto(agentId, path, stored), usedBytes: usedBytes(agentId), quotaBytes };
  };

  const remove = (agentId: number, path: string): StorageDeleted => {
    const { files } = agentOr404(agentId);
    const doomed = [...files.keys()].filter((held) => held === path || inFolder(held, path));
    const before = usedBytes(agentId);

    if (doomed.length === 0) throw notFound();

    for (const held of doomed) files.delete(held);

    const left = usedBytes(agentId);

    return { deletedCount: doomed.length, freedBytes: before - left, usedBytes: left };
  };

  const answer = (request: MockBinaryRequest, agentId: number, path: string) => {
    if (request.method === "GET" || request.method === "HEAD") {
      return serve(
        agentId,
        path,
        queryOf({ method: "GET", path: request.path }).get("download") === "1",
      );
    }

    if (headerOf(request.headers, "x-csrf-token") !== csrf()) {
      throw plainError(422, "InvalidAuthenticityToken", "Can't verify CSRF token authenticity.");
    }

    if (!agentOr404(agentId).canWrite) throw forbidden();

    if (request.method === "PUT") {
      return jsonBytes(ok(save(agentId, path, request.bytes ?? new Uint8Array())));
    }

    if (request.method === "DELETE") return jsonBytes(ok(remove(agentId, path)));

    throw notFound();
  };

  seed();

  return {
    routes: [
      route("GET", /^\/storage\/(\d+)$/, (request) =>
        ok(list(firstId(request), request.query.get("prefix") ?? "")),
      ),
      route("GET", /^\/storage_preview\/(\d+)\/.+$/, (request) => {
        const encoded = request.path.replace(/^\/storage_preview\/\d+\//, "");

        return ok(preview(firstId(request), decodedPath(encoded)));
      }),
    ],
    handleBinary(request) {
      const match = /^\/api\/v1\/storage\/(\d+)\/([^?]+)/.exec(request.path);

      if (match?.[1] === undefined || match[2] === undefined) return null;

      try {
        return answer(request, Number(match[1]), decodedPath(match[2]));
      } catch (error) {
        if (error instanceof HttpError) {
          return jsonBytes({ status: error.status, json: { error: error.error } });
        }

        throw error;
      }
    },
    reset() {
      folders = new Map();
      seed();
    },
  };
}
