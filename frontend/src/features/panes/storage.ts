/** What the storage pane derives from a listing: crumbs, a folder's entries, file glyphs. */
import type { StorageFile } from "../../gen/StorageFile.ts";
import type { IconName } from "../../ui/icons/icon.tsx";
import type { StorageLocation } from "./pane-store.ts";

export type StorageEntry =
  | {
      readonly kind: "folder";
      readonly name: string;
      readonly path: string;
      readonly fileCount: number;
      readonly sizeBytes: number;
    }
  | {
      readonly kind: "file";
      readonly name: string;
      readonly path: string;
      readonly file: StorageFile;
    };

/** "report.md" of "reports/q4/report.md". */
export function baseName(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1);
}

/** The folder a file or folder is in; empty at the top. */
export function parentFolder(path: string): string {
  return path.slice(0, Math.max(0, path.lastIndexOf("/")));
}

export function joinPath(folder: string, name: string): string {
  return folder === "" ? name : `${folder}/${name}`;
}

interface Crumb {
  readonly label: string;
  readonly location: StorageLocation;
}

/** The agent's name, then each folder down to the file or folder shown. */
export function crumbs(agentName: string, { kind, agentId, path }: StorageLocation): Crumb[] {
  const names = path === "" ? [] : path.split("/");

  return [
    { label: agentName, location: { kind: "folder", agentId, path: "" } },
    ...names.map((label, index) => ({
      label,
      location: {
        kind: index === names.length - 1 ? kind : ("folder" as const),
        agentId,
        path: names.slice(0, index + 1).join("/"),
      },
    })),
  ];
}

/** What sits directly in `folder`: its folders, then its files, each by name. */
export function folderEntries(files: readonly StorageFile[], folder: string): StorageEntry[] {
  const prefix = folder === "" ? "" : `${folder}/`;
  const folders = new Map<string, { fileCount: number; sizeBytes: number }>();
  const entries: StorageEntry[] = [];

  for (const file of files) {
    if (!file.path.startsWith(prefix)) continue;

    const rest = file.path.slice(prefix.length);
    const slash = rest.indexOf("/");

    if (slash === -1) {
      entries.push({ kind: "file", name: rest, path: file.path, file });
      continue;
    }

    const name = rest.slice(0, slash);
    const held = folders.get(name) ?? { fileCount: 0, sizeBytes: 0 };

    folders.set(name, {
      fileCount: held.fileCount + 1,
      sizeBytes: held.sizeBytes + file.sizeBytes,
    });
  }

  const byName = (a: StorageEntry, b: StorageEntry) =>
    a.name.localeCompare(b.name, undefined, { numeric: true });

  return [
    ...[...folders]
      .map(([name, totals]) => ({
        kind: "folder" as const,
        name,
        path: `${prefix}${name}`,
        ...totals,
      }))
      .sort(byName),
    ...entries.sort(byName),
  ];
}

export function storageIcon(contentType: string): IconName {
  if (contentType.startsWith("image/")) return "image";

  return contentType.startsWith("text/") || contentType === "application/json"
    ? "file-text"
    : "file";
}

/** Where a file downloads from: its own URL always sends it, whatever its type. */
export function downloadUrl(file: StorageFile): string {
  return `${file.url}?download=1`;
}

const MIB = 1024 * 1024;

/** "1.2 MiB", "100 MiB", "10 GiB": in the units administrators set the limits in. */
export function formatMebibytes(bytes: number): string {
  const [value, unit] = bytes >= 1024 * MIB ? [bytes / (1024 * MIB), "GiB"] : [bytes / MIB, "MiB"];

  return `${value < 10 ? value.toFixed(1).replace(/\.0$/, "") : Math.round(value)} ${unit}`;
}
