/** The URLs of files in agents' storage (`crates/richtext/src/storage_path.rs`). */

export const STORAGE_URL = "/api/v1/storage/";

export interface StorageTarget {
  readonly agentId: number;
  /** The file's path; empty for the agent's whole folder. */
  readonly path: string;
}

const MAX_PATH_BYTES = 512;

const MAX_SEGMENT_BYTES = 128;

const MAX_DEPTH = 16;

const utf8 = new TextEncoder();

export function encodeStoragePath(path: string): string {
  return path.split("/").map(encodeURIComponent).join("/");
}

function decodePath(encoded: string): string | null {
  try {
    return decodeURIComponent(encoded);
  } catch {
    return null;
  }
}

/** Matches `crates/richtext/src/storage_path.rs::normalize` so crafted `%2e%2e` links can't traverse. */
function isValidStoragePath(path: string): boolean {
  if (utf8.encode(path).length > MAX_PATH_BYTES || /[\p{Cc}\\#?]/u.test(path)) {
    return false;
  }

  const segments = path.split("/");

  if (segments.length > MAX_DEPTH) {
    return false;
  }

  for (const segment of segments) {
    if (
      segment === "" ||
      segment === "." ||
      segment === ".." ||
      utf8.encode(segment).length > MAX_SEGMENT_BYTES
    ) {
      return false;
    }
  }

  return true;
}

function rawStoragePathname(href: string, origin: string): string | null {
  if (href.startsWith("/") && !href.startsWith("//")) {
    return href;
  }

  const prefix = `${origin.toLowerCase()}/`;

  if (href.toLowerCase().startsWith(prefix)) {
    return href.slice(origin.length);
  }

  return null;
}

/** What `href` names in this server's storage; `null` for any other link, and for a download. */
export function parseStorageUrl(
  href: string,
  origin = window.location.origin,
): StorageTarget | null {
  if (!URL.canParse(href, origin)) {
    return null;
  }

  const url = new URL(href, origin);

  if (url.origin !== origin || url.search !== "" || url.hash !== "") {
    return null;
  }

  const rawPathname = rawStoragePathname(href, origin);

  if (rawPathname === null || /[\s?#\\]/.test(rawPathname)) {
    return null;
  }

  const match = /^\/api\/v1\/storage\/([1-9][0-9]*)(?:\/(.*))?$/.exec(rawPathname);

  if (match === null) {
    return null;
  }

  const agentId = Number(match[1]);

  if (!Number.isSafeInteger(agentId)) {
    return null;
  }

  const rawPath = match[2];

  if (rawPath === undefined) {
    return { agentId, path: "" };
  }

  const path = decodePath(rawPath);

  return path === null || !isValidStoragePath(path) ? null : { agentId, path };
}
