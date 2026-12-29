/** The URLs of files in agents' storage (`crates/richtext/src/storage_path.rs`). */

export const STORAGE_URL = "/api/v1/storage/";

export interface StorageTarget {
  readonly agentId: number;
  /** The file's path; empty for the agent's whole folder. */
  readonly path: string;
}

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

/** What `href` names in this server's storage; `null` for any other link, and for a download. */
export function parseStorageUrl(
  href: string,
  origin = window.location.origin,
): StorageTarget | null {
  if (!URL.canParse(href, origin)) {
    return null;
  }

  const url = new URL(href, origin);
  const match = /^\/api\/v1\/storage\/([1-9][0-9]*)(?:\/(.*))?$/.exec(url.pathname);

  if (match === null || url.origin !== origin || url.search !== "") {
    return null;
  }

  const agentId = Number(match[1]);
  const path = decodePath(match[2] ?? "");

  return path === null || !Number.isSafeInteger(agentId) ? null : { agentId, path };
}
